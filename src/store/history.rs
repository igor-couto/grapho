//! Private per-document history. A live save stages a fresh generation before
//! touching the body. The ordinary metadata commit selects it atomically.
//! Checkpoints that leave the live files alone just replace that generation.
use super::*;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::sync::Notify;

pub(crate) mod portable;
#[cfg(test)]
pub(super) mod tests;

const IDLE: u64 = 5 * 60_000;
const CONTINUOUS: u64 = 30 * 60_000;

pub(super) struct Scheduler {
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    deadlines: HashMap<Uuid, u64>,
    wake: Arc<Notify>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            clock: Arc::new(now_millis),
            deadlines: HashMap::new(),
            wake: Arc::new(Notify::new()),
        }
    }
}

impl Scheduler {
    fn now(&self) -> u64 {
        (self.clock)()
    }

    pub(super) fn schedule(&mut self, id: Uuid, deadline: Option<u64>) {
        if let Some(at) = deadline {
            self.deadlines.insert(id, at);
        } else {
            self.deadlines.remove(&id);
        }
        self.wake.notify_one();
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid version history")
}

fn folder(root: &Path, id: Uuid) -> PathBuf {
    root.join(".grapho/history").join(id.to_string())
}

pub(super) fn index_path(root: &Path, id: Uuid, generation: Uuid) -> PathBuf {
    folder(root, id).join(format!("{generation}.json"))
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

async fn object(dir: &Path, key: &str) -> io::Result<Vec<u8>> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let bytes = fs::read(dir.join(key)).await?;
    if digest(&bytes) != key {
        return Err(invalid());
    }
    Ok(bytes)
}

async fn intern(dir: &Path, bytes: &[u8]) -> io::Result<String> {
    let key = digest(bytes);
    let path = dir.join(&key);
    match fs::read(&path).await {
        Ok(existing) if existing == bytes => {}
        Ok(_) => return Err(invalid()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => write_data_file(&path, bytes).await?,
        Err(e) => return Err(e),
    }
    Ok(key)
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Document,
    Board,
    Drawing,
    Legacy,
    // Keep existing unit variants byte-identical for content-addressed history.
    Extension(String),
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Snapshot {
    title: String,
    kind: Kind,
    width: Option<u32>,
    deleted: bool,
    source: String,
    // Offsets into the compact source, in bytes. No magic placeholder strings
    // are interpreted in user text. Reassembly preserves the original JSON.
    embedded: Vec<(usize, String)>,
    images: ImageAttributes,
    attachments: BTreeMap<String, String>,
}

type Files = BTreeMap<String, Vec<u8>>;

impl Document {
    pub(super) fn source(&self) -> &str {
        self.board_markdown
            .as_deref()
            .or_else(|| self.drawing.as_ref().map(DrawingBody::source))
            .or_else(|| self.extension.as_ref().map(|body| body.source.as_str()))
            .or(self.raw_markdown.as_deref())
            .unwrap_or_default()
    }
}

impl Snapshot {
    async fn capture(
        dir: &Path,
        live: &Path,
        doc: &Document,
        images: &ImageAttributes,
        files: &Files,
    ) -> io::Result<Self> {
        fs::create_dir_all(dir).await?;
        let kind = match &doc.drawing {
            Some(DrawingBody::LegacyMarkdown(_)) => Kind::Legacy,
            Some(_) => Kind::Drawing,
            None if doc.board_markdown.is_some() => Kind::Board,
            None => doc
                .extension
                .as_ref()
                .map_or(Kind::Document, |body| Kind::Extension(body.kind.clone())),
        };
        let mut embedded = Vec::new();
        let mut source = String::new();
        let mut rest = doc.source();
        if kind == Kind::Drawing {
            while let Some(at) = rest.find("\"data:image/") {
                source.push_str(&rest[..=at]);
                rest = &rest[at + 1..];
                let end = rest.find('"').ok_or_else(invalid)?;
                let key = intern(dir, &rest.as_bytes()[..end]).await?;
                embedded.push((source.len(), key));
                rest = &rest[end..];
            }
        }
        source.push_str(rest);
        let mut attachments = BTreeMap::new();
        for name in images.keys().filter(|name| source.contains(*name)) {
            let from_disk;
            let bytes = if let Some(bytes) = files.get(name) {
                bytes
            } else {
                from_disk = fs::read(live.join(name)).await?;
                &from_disk
            };
            attachments.insert(name.clone(), intern(dir, bytes).await?);
        }
        let mut images = images.clone();
        images.retain(|name, _| attachments.contains_key(name));
        Ok(Self {
            title: doc.title.clone(),
            kind,
            width: doc.paper_width,
            deleted: doc.deleted_at.is_some(),
            source,
            embedded,
            images,
            attachments,
        })
    }

    async fn read(dir: &Path, key: &str) -> io::Result<Self> {
        Ok(serde_json::from_slice(&object(dir, key).await?)?)
    }

    fn check_attachment_names(&self) -> Result<(), StoreError> {
        if self
            .attachments
            .iter()
            .any(|(name, key)| !name.contains(key))
        {
            return Err(StoreError::FileChanged);
        }
        Ok(())
    }

    // When a reference disappears, history may be the only remaining copy.
    // This applies to outside edits as well as saves through the editor.
    async fn verify_removed_assets(&self, dir: &Path, next: &Self) -> io::Result<()> {
        for key in self
            .attachments
            .values()
            .chain(self.embedded.iter().map(|(_, key)| key))
        {
            if !next.attachments.values().any(|k| k == key)
                && !next.embedded.iter().any(|(_, k)| k == key)
            {
                object(dir, key).await?;
            }
        }
        Ok(())
    }

    fn matches_source(&self, mut live: &str) -> bool {
        let mut start = 0;
        for (at, key) in &self.embedded {
            let Some(prefix) = self.source.get(start..*at) else {
                return false;
            };
            let Some(rest) = live.strip_prefix(prefix) else {
                return false;
            };
            let Some(end) = rest.find('"') else {
                return false;
            };
            if digest(&rest.as_bytes()[..end]) != *key {
                return false;
            }
            live = &rest[end..];
            start = *at;
        }
        live == &self.source[start..]
    }

    async fn unpack(
        &self,
        dir: &Path,
        current: &Document,
    ) -> Result<(Document, Files), StoreError> {
        if self.images.keys().ne(self.attachments.keys())
            || normalize_title(&self.title) != self.title
            || self.width.map(bounded_paper_width) != self.width
            || (matches!(self.kind, Kind::Extension(_))
                && (!self.images.is_empty() || !self.embedded.is_empty()))
        {
            return Err(invalid().into());
        }
        let mut files = Files::new();
        for (name, key) in &self.attachments {
            if markdown::attachment_owner(name) != Some(current.id) {
                return Err(invalid().into());
            }
            files.insert(name.clone(), object(dir, key).await?);
        }
        let mut source = String::new();
        let mut pos = 0;
        for (at, key) in &self.embedded {
            source.push_str(self.source.get(pos..*at).ok_or_else(invalid)?);
            source.push_str(std::str::from_utf8(&object(dir, key).await?).map_err(|_| invalid())?);
            pos = *at;
        }
        source.push_str(&self.source[pos..]);
        let mut doc = current.clone();
        doc.title = self.title.clone();
        doc.paper_width = self.width;
        doc.drawing = None;
        doc.extension = None;
        doc.board_markdown = None;
        doc.raw_markdown = None;
        doc.content.clear();
        match self.kind {
            Kind::Document => {
                doc.content =
                    sanitize_document_content(markdown::decode(&source, &files, &self.images));
                doc.raw_markdown = Some(source.into());
            }
            Kind::Board => {
                doc.content = board_html(&source);
                doc.board_markdown = Some(source);
            }
            Kind::Extension(ref kind) => {
                doc.extension = Some(ExtensionBody::from_source(kind, source)?);
            }
            Kind::Drawing | Kind::Legacy => {
                let body = if self.kind == Kind::Drawing {
                    DrawingBody::Json(source)
                } else {
                    DrawingBody::LegacyMarkdown(source)
                };
                body.scene(doc.id).ok_or(StoreError::InvalidDrawing)?;
                doc.drawing = Some(body);
            }
        }
        Ok((doc, files))
    }

    fn words(&self) -> String {
        match self.kind {
            Kind::Document | Kind::Board => html_to_text(&board_html(&self.source)),
            Kind::Extension(ref kind) => ExtensionBody::from_source(kind, self.source.clone())
                .map(|body| body.search_text())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn summary(&self, previous: Option<&Self>) -> String {
        fn count(n: usize, what: &str) -> String {
            format!("{n} {what}{}", if n == 1 { "" } else { "s" })
        }
        match self.kind {
            Kind::Drawing | Kind::Legacy => {
                let objects = self.source.matches("\"type\"").count();
                format!(
                    "{} · {}",
                    count(objects, "object"),
                    count(self.embedded.len(), "image")
                )
            }
            Kind::Board => {
                let mut columns = 0;
                let mut cards = 0;
                let mut fence = None;
                for line in self.source.lines() {
                    if let Some(marker) = fence {
                        if closes_fence(line, marker) {
                            fence = None;
                        }
                    } else if let Some(marker) = opening_fence(line) {
                        fence = Some(marker);
                    } else if column_heading(line) {
                        columns += 1;
                    } else if columns > 0 && line.trim_start().starts_with("- ") {
                        cards += 1;
                    }
                }
                format!("{} · {}", count(columns, "column"), count(cards, "card"))
            }
            Kind::Document | Kind::Extension(_) => {
                let before = previous.map(Self::words).unwrap_or_default();
                let after = self.words();
                let mut counts = HashMap::<&str, i64>::new();
                for word in before.split_whitespace() {
                    *counts.entry(word).or_default() -= 1;
                }
                for word in after.split_whitespace() {
                    *counts.entry(word).or_default() += 1;
                }
                let added = counts.values().filter(|v| **v > 0).sum::<i64>();
                let removed = -counts.values().filter(|v| **v < 0).sum::<i64>();
                if added + removed == 0 && previous.is_some_and(|p| p.title != self.title) {
                    return "Title changed".into();
                }
                let changes = format!("+{added} / −{removed} words");
                if self.images.is_empty() {
                    changes
                } else {
                    format!(
                        "{changes} · {}",
                        count(self.images.values().map(Vec::len).sum(), "image")
                    )
                }
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    id: Uuid,
    parent: Option<Uuid>,
    number: usize,
    at: u64,
    reason: String,
    name: Option<String>,
    pinned: bool,
    restored_from: Option<Uuid>,
    title: String,
    deleted: bool,
    summary: String,
    snapshot: String,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    first: u64,
    last: u64,
    snapshot: Snapshot,
}

impl Pending {
    fn deadline(&self) -> u64 {
        self.last
            .saturating_add(IDLE)
            .min(self.first.saturating_add(CONTINUOUS))
    }
}

#[derive(Serialize, Deserialize)]
struct Timeline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exchange: Option<portable::Exchange>,
    version: u8,
    entries: Vec<Revision>,
    pending: Option<Pending>,
}

impl Timeline {
    async fn load(root: &Path, doc: &Document) -> io::Result<Self> {
        let Some(generation) = doc.timeline else {
            return Ok(Self {
                version: 1,
                exchange: None,
                entries: Vec::new(),
                pending: None,
            });
        };
        let bytes = fs::read(index_path(root, doc.id, generation)).await?;
        let history: Self = serde_json::from_slice(&bytes)?;
        let mut parent = None;
        let mut seen = HashSet::new();
        if history.version != 1 || history.entries.is_empty() {
            return Err(invalid());
        }
        for (i, item) in history.entries.iter().enumerate() {
            if item.number != i + 1 || item.parent != parent || !seen.insert(item.id) {
                return Err(invalid());
            }
            parent = Some(item.id);
        }
        Ok(history)
    }

    async fn write(&self, root: &Path, id: Uuid, generation: Uuid) -> io::Result<()> {
        write_data_file(
            &index_path(root, id, generation),
            &serde_json::to_vec(self)?,
        )
        .await
    }

    async fn latest(&self, dir: &Path) -> io::Result<Snapshot> {
        if let Some(pending) = &self.pending {
            return Ok(pending.snapshot.clone());
        }
        Snapshot::read(dir, &self.entries.last().ok_or_else(invalid)?.snapshot).await
    }

    async fn append(
        &mut self,
        dir: &Path,
        snapshot: &Snapshot,
        at: u64,
        reason: &str,
        name: Option<String>,
        restored_from: Option<Uuid>,
    ) -> io::Result<()> {
        let previous = match self.entries.last() {
            Some(last) => Some(Snapshot::read(dir, &last.snapshot).await?),
            None => None,
        };
        let key = intern(dir, &serde_json::to_vec(snapshot)?).await?;
        self.entries.push(Revision {
            id: Uuid::new_v4(),
            parent: self.entries.last().map(|r| r.id),
            number: self.entries.len() + 1,
            at,
            reason: reason.into(),
            name,
            pinned: false,
            restored_from,
            title: snapshot.title.clone(),
            deleted: snapshot.deleted,
            summary: snapshot.summary(previous.as_ref()),
            snapshot: key,
        });
        self.pending = None;
        Ok(())
    }

    async fn checkpoint(&mut self, dir: &Path, at: u64, reason: &str) -> io::Result<()> {
        if let Some(pending) = self.pending.take() {
            self.append(dir, &pending.snapshot, at, reason, None, None)
                .await?;
        }
        Ok(())
    }

    async fn due(&mut self, dir: &Path, now: u64) -> io::Result<()> {
        if let Some(pending) = &self.pending {
            let at = pending.deadline();
            if now >= at {
                let reason = if at == pending.last.saturating_add(IDLE) {
                    "Idle"
                } else {
                    "Continuous editing"
                };
                self.checkpoint(dir, at, reason).await?;
            }
        }
        Ok(())
    }
}

pub(super) struct Restore {
    source: Uuid,
    pub(super) images: ImageAttributes,
    pub(super) files: Files,
    pub(super) filename: String,
}

impl State {
    // All operations run under the store write lock, including the timer. A
    // failed live save never publishes its staged history or a new deadline.
    pub(super) async fn stage_history(
        &self,
        doc: &Document,
        attrs: &ImageAttributes,
        files: &Files,
        restore: Option<&Restore>,
    ) -> io::Result<(Uuid, Option<u64>)> {
        let dir = folder(&self.directory, doc.id);
        let live = self.folder_for(doc.space_id);
        let now = self.history.now();
        let old = self.documents.get(&doc.id);
        let mut history = Timeline::load(&self.directory, doc).await?;
        if history.entries.is_empty() {
            if let Some(old) = old {
                let previous = Snapshot::capture(
                    &dir,
                    live,
                    old,
                    &self.index.documents[&doc.id].images,
                    &Files::new(),
                )
                .await?;
                history
                    .append(&dir, &previous, old.modified_at(), "Baseline", None, None)
                    .await?;
            }
        }
        let next = Snapshot::capture(&dir, live, doc, attrs, files).await?;
        if old.is_some() {
            history
                .latest(&dir)
                .await?
                .verify_removed_assets(&dir, &next)
                .await?;
        }
        history.due(&dir, now).await?;
        if let Some(restore) = restore {
            history.checkpoint(&dir, now, "Before restore").await?;
            history
                .append(&dir, &next, now, "Restored", None, Some(restore.source))
                .await?;
        } else if let Some(old) = old {
            if doc.deleted_at != old.deleted_at {
                history
                    .checkpoint(&dir, now, "Before deletion change")
                    .await?;
                let reason = if next.deleted { "Deleted" } else { "Recovered" };
                history.append(&dir, &next, now, reason, None, None).await?;
            } else {
                let key = digest(&serde_json::to_vec(&next)?);
                if history.entries.last().is_some_and(|r| r.snapshot == key) {
                    history.pending = None;
                } else {
                    let first = history.pending.as_ref().map_or(now, |p| p.first);
                    history.pending = Some(Pending {
                        first,
                        last: now,
                        snapshot: next,
                    });
                }
            }
        } else {
            history
                .append(&dir, &next, now, "Created", None, None)
                .await?;
        }
        let generation = Uuid::new_v4();
        history.write(&self.directory, doc.id, generation).await?;
        Ok((generation, history.pending.as_ref().map(Pending::deadline)))
    }

    async fn publish(&mut self, doc: &Document, history: &Timeline) -> io::Result<()> {
        let id = doc.id;
        let generation = doc.timeline.unwrap_or(id);
        history.write(&self.directory, id, generation).await?;
        if doc.timeline.is_none() {
            let mut index = self.index.clone();
            index.documents.get_mut(&id).ok_or_else(invalid)?.timeline = Some(generation);
            write_data_file(&self.directory.join(INDEX_FILE), &index_bytes(&index)?).await?;
            self.index = index;
            self.documents.get_mut(&id).ok_or_else(invalid)?.timeline = Some(generation);
        }
        self.history
            .schedule(id, history.pending.as_ref().map(Pending::deadline));
        Ok(())
    }

    pub(super) async fn observe(&mut self, mut doc: Document) -> Result<(), StoreError> {
        let id = doc.id;
        let old = &self.documents[&id];
        // A partially written scene or an edited content-addressed asset
        // must never become an invalid, unexportable historical revision.
        if doc
            .drawing
            .as_ref()
            .is_some_and(|body| body.scene(id).is_none())
        {
            return Err(StoreError::InvalidDrawing);
        }
        let dir = folder(&self.directory, id);
        let live = self.folder_for(doc.space_id);
        let mut history = Timeline::load(&self.directory, old).await?;
        // A missing file at startup leaves an empty placeholder in the map.
        // Its first readable body is the baseline, not an edit of a blank page.
        let placeholder = old.markdown_file.is_none()
            && old.raw_markdown.is_none()
            && old.source().is_empty()
            && self.tracked_markdown(id).is_some();
        if history.entries.is_empty() && !placeholder {
            let previous = Snapshot::capture(
                &dir,
                live,
                old,
                &self.index.documents[&id].images,
                &Files::new(),
            )
            .await?;
            previous.check_attachment_names()?;
            history
                .append(&dir, &previous, old.modified_at(), "Baseline", None, None)
                .await?;
        }
        let now = self.history.now();
        let next = Snapshot::capture(
            &dir,
            live,
            &doc,
            &self.index.documents[&id].images,
            &Files::new(),
        )
        .await?;
        next.check_attachment_names()?;
        let changed = if history.entries.is_empty() {
            history
                .append(&dir, &next, doc.modified_at(), "Baseline", None, None)
                .await?;
            true
        } else {
            let prior = history.latest(&dir).await?;
            let changed = next != prior;
            if changed {
                prior.verify_removed_assets(&dir, &next).await?;
                history.due(&dir, now).await?;
                history
                    .checkpoint(&dir, now, "Before external edit")
                    .await?;
                history
                    .append(&dir, &next, now, "External edit", None, None)
                    .await?;
            }
            changed
        };
        // On startup a dedicated JSON body already contains the new bytes.
        // Its timeline still identifies the older version in an open editor.
        // Rotate now, even when the first sync scan has not run yet.
        let rotate = (doc.drawing.is_some() || doc.extension.is_some())
            && (changed || doc.source() != old.source() || self.connected.recheck.contains(&id));
        if rotate || self.index.documents[&id].images != next.images {
            // Atomically publish the observed generation and its live image
            // ownership, leaving the external files themselves untouched.
            let generation = Uuid::new_v4();
            history.write(&self.directory, id, generation).await?;
            let mut index = self.index.clone();
            let meta = index.documents.get_mut(&id).ok_or_else(invalid)?;
            meta.timeline = Some(generation);
            meta.images = next.images;
            self.commit_index(index, &[index_path(&self.directory, id, generation)])
                .await?;
            self.history
                .schedule(id, history.pending.as_ref().map(Pending::deadline));
            if let Some(previous) = doc.timeline {
                let _ = fs::remove_file(index_path(&self.directory, id, previous)).await;
            }
        } else if changed {
            self.publish(&doc, &history).await?;
        }
        doc.timeline = self.index.documents[&id].timeline;
        if changed {
            self.connected.observed(id, doc.space_id);
        }
        self.connected.recheck.remove(&id);
        self.documents.insert(id, doc);
        Ok(())
    }

    pub(super) async fn resume_history(&mut self, space: Option<Uuid>) {
        let ids: Vec<_> = self
            .documents
            .values()
            .filter(|d| d.timeline.is_some() && in_space(d, space.map(Some)))
            .map(|d| d.id)
            .collect();
        for id in ids {
            let resume = async {
                let doc = &self.documents[&id];
                let history = Timeline::load(&self.directory, doc).await?;
                if let Some(pending) = &history.pending {
                    self.history.schedule(id, Some(pending.deadline()));
                }
                // A missing file in a disconnected Space has no observable
                // state. Never turn its placeholder into an empty revision.
                let available = doc.drawing.is_some()
                    || doc.extension.is_some()
                    || doc.markdown_file.is_some()
                    || self.tracked_markdown(id).is_none();
                if available
                    && !history
                        .latest(&folder(&self.directory, id))
                        .await?
                        .matches_source(doc.source())
                {
                    self.observe(doc.clone()).await?;
                }
                Ok::<_, StoreError>(())
            }
            .await;
            if let Err(e) = resume {
                self.connected.recheck.insert(id);
                eprintln!("Could not resume version history for {id}: {e}");
            }
        }
        self.run_due().await;
    }

    async fn run_due(&mut self) {
        let now = self.history.now();
        let due: Vec<_> = self
            .history
            .deadlines
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(&id, _)| id)
            .collect();
        for id in due {
            let result = async {
                let doc = &self.documents[&id];
                let mut history = Timeline::load(&self.directory, doc).await?;
                history.due(&folder(&self.directory, id), now).await?;
                let space = doc.space_id;
                self.publish(&doc.clone(), &history).await?;
                self.connected.changed(space);
                Ok::<_, io::Error>(())
            }
            .await;
            if let Err(error) = result {
                // Pending is durable. Also retry on the next save or restart.
                eprintln!("Could not checkpoint {id}: {error}");
                self.history.schedule(id, Some(now.saturating_add(60_000)));
            }
        }
    }
}

impl Store {
    pub fn start_history_worker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(store) = weak.upgrade() {
                let (wake, wait) = {
                    let mut state = store.state.write().await;
                    state.run_due().await;
                    let scheduler = &state.history;
                    let wait = scheduler
                        .deadlines
                        .values()
                        .min()
                        .map(|at| Duration::from_millis(at.saturating_sub(scheduler.now())));
                    (scheduler.wake.clone(), wait)
                };
                drop(store);
                match wait {
                    Some(delay) => {
                        let _ = tokio::time::timeout(delay, wake.notified()).await;
                    }
                    None => wake.notified().await,
                }
            }
        });
    }
}

// Only private generations and their content objects move with the main data
// directory. Never traverse a user-supplied path from a history manifest.
pub(super) async fn copy_library(
    root: &Path,
    target: &Path,
    index: &LibraryIndex,
) -> io::Result<()> {
    for (&id, metadata) in &index.documents {
        let Some(generation) = metadata.timeline else {
            continue;
        };
        let from = folder(root, id);
        let to = folder(target, id);
        fs::create_dir_all(&to).await?;
        let mut items = fs::read_dir(&from).await?;
        while let Some(item) = items.next_entry().await? {
            let name = item.file_name();
            let key = name.to_string_lossy();
            if key.len() == 64
                && key.bytes().all(|c| c.is_ascii_hexdigit())
                && item.file_type().await?.is_file()
            {
                let data = object(&from, &key).await?;
                write_data_file(&to.join(name), &data).await?;
            }
        }
        let bytes = fs::read(index_path(root, id, generation)).await?;
        write_data_file(&index_path(target, id, generation), &bytes).await?;
    }
    Ok(())
}

impl State {
    pub(super) async fn track_imports(
        &self,
        index: &mut LibraryIndex,
        docs: &mut [Document],
    ) -> io::Result<()> {
        for doc in docs {
            let (generation, _) = self
                .stage_history(doc, &ImageAttributes::new(), &Files::new(), None)
                .await?;
            doc.timeline = Some(generation);
            index
                .documents
                .get_mut(&doc.id)
                .ok_or_else(invalid)?
                .timeline = doc.timeline;
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct Listing {
    entries: Vec<Revision>,
    token: String,
    revision: Option<String>,
    title: String,
    filename: String,
    pending: bool,
    updated_at: u64,
    space: String,
}

#[derive(Serialize)]
pub(crate) struct Preview {
    title: String,
    kind: &'static str,
    width: Option<u32>,
    filename: String,
    collision: bool,
    html: String,
    markdown: Option<String>,
    scene: Option<drawing::DrawingScene>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extension: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl Preview {
    // History and Space conflict reviews expose the same read-only projection.
    fn new(doc: Document, filename: String, collision: bool) -> Result<Self, StoreError> {
        let mut preview = Self {
            title: doc.title,
            kind: "document",
            width: doc.paper_width,
            filename,
            collision,
            html: doc.content,
            markdown: None,
            scene: None,
            extension: None,
            body: None,
            text: None,
        };
        if let Some(body) = doc.extension {
            preview.kind = "extension";
            preview.body = Some(serde_json::from_str(&body.source).map_err(io::Error::from)?);
            preview.text = Some(body.search_text());
            preview.extension = Some(body.kind);
        } else if let Some(body) = doc.drawing {
            preview.kind = "drawing";
            preview.scene = Some(body.scene(doc.id).ok_or(StoreError::InvalidDrawing)?);
        } else if let Some(board) = doc.board_markdown {
            preview.kind = "board";
            preview.markdown = Some(board);
        } else {
            preview.markdown = Some(doc.raw_markdown.as_deref().unwrap_or_default().into());
        }
        Ok(preview)
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Action {
    Save {
        name: String,
    },
    Rename {
        version: Uuid,
        name: String,
    },
    Pin {
        version: Uuid,
        pinned: bool,
    },
    Restore {
        version: Uuid,
        filename: String,
        collision: bool,
    },
}

#[derive(Deserialize)]
pub(crate) struct Change {
    token: String,
    #[serde(flatten)]
    pub(crate) action: Action,
}

fn version_name(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty() && name.chars().count() <= 100).then_some(name)
}

impl Timeline {
    fn token(&self, doc: &Document) -> String {
        format!(
            "{}:{}:{}",
            doc.file_revision().unwrap_or_default(),
            doc.space_id.unwrap_or_default(),
            self.entries.last().map(|r| r.id).unwrap_or_default()
        )
    }
    fn listing(mut self, state: &State, doc: &Document) -> Listing {
        let token = self.token(doc);
        self.entries.reverse();
        Listing {
            token,
            entries: self.entries,
            revision: doc.file_revision(),
            title: doc.title.clone(),
            filename: state.index.documents[&doc.id].filename.clone(),
            pending: self.pending.is_some(),
            updated_at: doc.modified_at(),
            space: doc
                .space_id
                .and_then(|id| state.index.spaces.get(&id))
                .map_or_else(|| "General".to_string(), |s| s.name.clone()),
        }
    }
}

impl State {
    async fn restore_target(&self, doc: &Document) -> io::Result<(String, bool)> {
        let filename = self.choose_filename(doc).await?;
        let target = filenames::preferred(&doc.title, doc.body_suffix());
        let duplicate = self
            .index
            .documents
            .iter()
            .any(|(&id, m)| id != doc.id && m.title.to_lowercase() == doc.title.to_lowercase());
        let collision = duplicate || filename_key(&target) != filename_key(&filename);
        Ok((filename, collision))
    }

    async fn verify_live(&self, doc: &Document) -> Result<(), StoreError> {
        let folder = self.folder_for(doc.space_id);
        let metadata = &self.index.documents[&doc.id];
        if fs::read(folder.join(&metadata.filename)).await? != doc.source().as_bytes() {
            return Err(StoreError::FileChanged);
        }
        for name in metadata.images.keys().filter(|n| doc.source().contains(*n)) {
            let bytes = fs::read(folder.join(name)).await?;
            if !name.contains(&digest(&bytes)) {
                return Err(StoreError::FileChanged);
            }
        }
        Ok(())
    }
}

impl Store {
    pub(crate) async fn versions(&self, id: Uuid) -> Result<Option<Listing>, StoreError> {
        let mut state = self.state.write().await;
        state.require_document_space(id)?;
        if state.active_document(id).is_none() {
            return Ok(None);
        }
        state.refresh_markdown(id).await?;
        let doc = &state.documents[&id];
        let history = Timeline::load(&state.directory, doc).await?;
        Ok(Some(history.listing(&state, doc)))
    }

    // No disk reconciliation, writes or scheduled work on the preview path.
    pub(crate) async fn preview(
        &self,
        id: Uuid,
        version: Option<Uuid>,
        token: &str,
    ) -> Result<Option<Preview>, StoreError> {
        let state = self.state.read().await;
        state.require_document_space(id)?;
        let Some(current) = state.active_document(id) else {
            return Ok(None);
        };
        let history = Timeline::load(&state.directory, current).await?;
        if history.token(current) != token {
            return Err(StoreError::FileChanged);
        }
        let doc = if let Some(version) = version {
            let Some(entry) = history.entries.iter().find(|r| r.id == version) else {
                return Ok(None);
            };
            let dir = folder(&state.directory, id);
            Snapshot::read(&dir, &entry.snapshot)
                .await?
                .unpack(&dir, current)
                .await?
                .0
        } else {
            current.clone()
        };
        let (filename, collision) = state.restore_target(&doc).await?;
        Ok(Some(Preview::new(doc, filename, collision)?))
    }

    pub(crate) async fn change_history(
        &self,
        id: Uuid,
        change: Change,
        limit_mib: usize,
    ) -> Result<Option<Listing>, StoreError> {
        let mut state = self.state.write().await;
        state.require_document_space(id)?;
        if state.active_document(id).is_none() {
            return Ok(None);
        }
        state.refresh_markdown(id).await?;
        let doc = state.documents[&id].clone();
        let mut history = Timeline::load(&state.directory, &doc).await?;
        if history.token(&doc) != change.token {
            return Err(StoreError::FileChanged);
        }
        let dir = folder(&state.directory, id);
        let now = state.history.now();
        match change.action {
            Action::Save { name } => {
                let name = version_name(&name).ok_or(StoreError::InvalidVersionName)?;
                state.verify_live(&doc).await?;
                let snapshot = Snapshot::capture(
                    &dir,
                    state.folder_for(doc.space_id),
                    &doc,
                    &state.index.documents[&id].images,
                    &Files::new(),
                )
                .await?;
                history
                    .append(&dir, &snapshot, now, "Named", Some(name), None)
                    .await?;
            }
            Action::Rename { version, name } => {
                let Some(entry) = history.entries.iter_mut().find(|r| r.id == version) else {
                    return Ok(None);
                };
                entry.name = if name.trim().is_empty() {
                    None
                } else {
                    Some(version_name(&name).ok_or(StoreError::InvalidVersionName)?)
                };
            }
            Action::Pin { version, pinned } => {
                let Some(entry) = history.entries.iter_mut().find(|r| r.id == version) else {
                    return Ok(None);
                };
                entry.pinned = pinned;
            }
            Action::Restore {
                version,
                filename,
                collision,
            } => {
                let Some(entry) = history.entries.iter().find(|r| r.id == version) else {
                    return Ok(None);
                };
                let snapshot = Snapshot::read(&dir, &entry.snapshot).await?;
                let (mut restored, files) = snapshot.unpack(&dir, &doc).await?;
                if state.restore_target(&restored).await? != (filename.clone(), collision) {
                    return Err(StoreError::FileChanged);
                }
                if let Some(body) = restored.drawing.as_ref().filter(|_| limit_mib != 0) {
                    // Match the complete compact save payload including the
                    // escaped title, even when restoring a legacy scene.
                    #[derive(Serialize)]
                    struct DrawingRequest<'a> {
                        title: &'a str,
                        #[serde(flatten)]
                        scene: drawing::DrawingScene,
                    }
                    let payload = DrawingRequest {
                        title: &restored.title,
                        scene: body.scene(id).ok_or(StoreError::InvalidDrawing)?,
                    };
                    if serde_json::to_vec(&payload).map_err(io::Error::from)?.len()
                        > limit_mib.saturating_mul(1024 * 1024)
                    {
                        return Err(StoreError::VersionTooLarge);
                    }
                }
                state.verify_live(&doc).await?;
                restored.updated_at = now.max(doc.updated_at.saturating_add(1));
                let restore = Restore {
                    source: version,
                    images: snapshot.images,
                    files,
                    filename,
                };
                let saved = state.persist_version(restored, Some(restore)).await?;
                let history = Timeline::load(&state.directory, &saved).await?;
                return Ok(Some(history.listing(&state, &saved)));
            }
        }
        state.publish(&doc, &history).await?;
        state.connected.changed(doc.space_id);
        Ok(Some(history.listing(&state, &state.documents[&id])))
    }
}
