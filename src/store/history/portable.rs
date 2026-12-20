//! Exchange one Space by archive or by opt-in synchronization.
//! Only exchange heads and an optional General UUID need extra local storage.
use super::*;
mod apply;
pub(crate) use apply::Apply;
mod archive;
mod compare;
mod links;
pub(crate) mod sync;
#[cfg(test)]
mod tests;
mod transaction;
pub(crate) use archive::{Scratch, MAX_BYTES};
pub(crate) use compare::{Options, Review};
pub(crate) use transaction::{hash_file, recover};

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// Exchange IDs distinguish two resolutions of the same revision. The
// revision UUID names the actual common snapshot in both histories.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Point {
    id: Uuid,
    revision: Uuid,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Exchange {
    // All accepted heads, including both parents of conflict resolutions.
    chain: Vec<Point>,
    // Local fingerprint, including names and pins. Never sent to a peer.
    baseline: String,
    #[serde(default)]
    copied_from: Option<(Uuid, Uuid)>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest<R = Revision> {
    version: u32,
    space: Uuid,
    name: String,
    words: BTreeSet<String>,
    documents: Vec<Item<R>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item<R = Revision> {
    id: Uuid,
    filename: String,
    created_at: u64,
    updated_at: u64,
    deleted_at: Option<u64>,
    chain: Vec<Point>,
    entries: Vec<R>,
}

impl Revision {
    async fn project(&mut self, dir: &Path, origin: &str) -> io::Result<(Snapshot, Vec<u8>)> {
        let mut snapshot = Snapshot::read(dir, &self.snapshot).await?;
        snapshot.translate(origin, &BTreeMap::new());
        let raw = serde_json::to_vec(&snapshot)?;
        self.snapshot = digest(&raw);
        Ok((snapshot, raw))
    }
}

impl Item {
    fn head(&self) -> Point {
        *self.chain.last().expect("validated exchange head")
    }
    fn latest(&self) -> &Revision {
        self.entries.last().expect("validated history")
    }
}

impl Timeline {
    // Identical automatic siblings can have distinct Phase 1 version UUIDs.
    // Match names, pins and restore references by their shared exchange point.
    fn aliases(&self, item: &Item) -> HashMap<Uuid, Uuid> {
        let accepted: HashMap<_, _> = self
            .exchange
            .iter()
            .flat_map(|x| &x.chain)
            .map(|p| (p.id, p.revision))
            .collect();
        item.chain
            .iter()
            .filter_map(|p| accepted.get(&p.id).map(|id| (p.revision, *id)))
            .collect()
    }

    fn point(&self) -> io::Result<Point> {
        Ok(Point {
            id: Uuid::new_v4(),
            revision: self.entries.last().ok_or_else(invalid)?.id,
        })
    }

    fn fingerprint(&self) -> io::Result<String> {
        Ok(digest(&serde_json::to_vec(&(
            &self.entries,
            &self.pending,
        ))?))
    }

    fn set_chain(&mut self, chain: Vec<Point>) -> io::Result<()> {
        let copied_from = self.exchange.as_ref().and_then(|x| x.copied_from);
        self.exchange = Some(Exchange {
            chain,
            baseline: self.fingerprint()?,
            copied_from,
        });
        Ok(())
    }
}

impl Snapshot {
    fn assets(&self) -> impl Iterator<Item = &String> {
        self.attachments
            .values()
            .chain(self.embedded.iter().map(|(_, k)| k))
    }

    fn suffix(&self) -> &'static str {
        if self.kind == Kind::Drawing {
            DRAWING_SUFFIX
        } else {
            MARKDOWN_SUFFIX
        }
    }
}

async fn regular(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path).await?.is_file() {
        return Err(bad(format!(
            "Expected a regular file at {}.",
            path.display()
        )));
    }
    Ok(())
}

impl Store {
    pub(crate) async fn export_space(
        &self,
        space: Option<Uuid>,
        origin: &str,
        scratch: &Scratch,
    ) -> Result<String, StoreError> {
        let mut state = self.state.write().await;
        state.require_space(space)?;
        state.require_available_space(space)?;
        let name = space.map_or_else(
            || "General".to_string(),
            |id| state.index.spaces[&id].name.clone(),
        );
        let identity = if let Some(id) = space.or(state.index.general_id) {
            id
        } else {
            let mut index = state.index.clone();
            let id = Uuid::new_v4();
            index.general_id = Some(id);
            write_data_file(&state.directory.join(INDEX_FILE), &index_bytes(&index)?).await?;
            state.index = index;
            id
        };
        let mut manifest = state.manifest(space, identity, name.clone()).await?;
        let mut objects = BTreeMap::new();
        let ids: Vec<_> = state
            .index
            .documents
            .iter()
            .filter_map(|(&id, m)| (m.space_id == space).then_some(id))
            .collect();
        for &id in &ids {
            let mut item = state.seal(id, false).await?;
            item.project(
                &folder(&state.directory, id),
                origin,
                &scratch.0,
                &mut objects,
            )
            .await?;
            manifest.documents.push(item);
        }
        // External editors do not participate in the store lock. A second
        // pass brackets the snapshot point for every selected body.
        for id in ids {
            state.verify_live(&state.documents[&id]).await?;
        }
        archive::pack(&scratch.0, &manifest, objects).await?;
        Ok(name)
    }
}

impl Item {
    async fn project(
        &mut self,
        dir: &Path,
        origin: &str,
        scratch: &Path,
        objects: &mut BTreeMap<String, PathBuf>,
    ) -> io::Result<()> {
        for version in &mut self.entries {
            let (snapshot, raw) = version.project(dir, origin).await?;
            for key in snapshot.assets() {
                if !archive::key_ok(key) {
                    return Err(invalid());
                }
                objects.entry(key.clone()).or_insert_with(|| dir.join(key));
            }
            intern(scratch, &raw).await?;
            objects.insert(version.snapshot.clone(), scratch.join(&version.snapshot));
        }

        Ok(())
    }
}

impl State {
    async fn manifest(
        &self,
        space: Option<Uuid>,
        identity: Uuid,
        name: String,
    ) -> io::Result<Manifest> {
        Ok(Manifest {
            version: 1,
            space: identity,
            name,
            words: read_spelling_words(&self.directory)
                .await?
                .remove(&spelling_scope(space))
                .unwrap_or_default(),
            documents: Vec::new(),
        })
    }

    async fn seal(&mut self, id: Uuid, scanned: bool) -> Result<Item, StoreError> {
        if !scanned {
            self.check_files(id).await?;
            self.refresh_markdown(id).await?;
        }
        let doc = &self.documents[&id];
        let dir = folder(&self.directory, id);
        let mut timeline = Timeline::load(&self.directory, doc).await?;
        // The sync scanner already observed dedicated files. A clean head
        // needs no extra read of the live body or embedded bitmap.
        let clean = if let Some(exchange) = &timeline.exchange {
            scanned
                && !exchange.chain.is_empty()
                && timeline.pending.is_none()
                && exchange.baseline == timeline.fingerprint()?
        } else {
            false
        };
        if !clean {
            self.verify_live(doc).await?;
            if timeline.entries.is_empty() {
                let snapshot = Snapshot::capture(
                    &dir,
                    self.folder_for(doc.space_id),
                    doc,
                    &self.index.documents[&id].images,
                    &Files::new(),
                )
                .await?;
                timeline
                    .append(&dir, &snapshot, doc.modified_at(), "Baseline", None, None)
                    .await?;
            }
            timeline
                .checkpoint(&dir, self.history.now(), "Space export")
                .await?;
            if !timeline.latest(&dir).await?.matches_source(doc.source()) {
                return Err(StoreError::FileChanged);
            }
            let fingerprint = timeline.fingerprint()?;
            if timeline
                .exchange
                .as_ref()
                .is_none_or(|x| x.chain.is_empty() || x.baseline != fingerprint)
            {
                let mut chain = timeline
                    .exchange
                    .as_ref()
                    .map(|x| x.chain.clone())
                    .unwrap_or_default();
                chain.push(timeline.point()?);
                timeline.set_chain(chain)?;
                let current = doc.clone();
                self.publish(&current, &timeline).await?;
            }
        }
        let doc = &self.documents[&id];
        Ok(Item {
            id,
            filename: self.index.documents[&id].filename.clone(),
            created_at: doc.created_at,
            updated_at: doc.updated_at,
            deleted_at: doc.deleted_at,
            chain: timeline.exchange.ok_or_else(invalid)?.chain,
            entries: timeline.entries,
        })
    }

    async fn check_files(&self, id: Uuid) -> io::Result<()> {
        let meta = &self.index.documents[&id];
        let live = self.folder_for(meta.space_id);
        for name in document_files_for(meta) {
            regular(&live.join(name))
                .await
                .map_err(|e| bad(format!("Check {name} in the Space folder. {e}")))?;
        }
        Ok(())
    }
}

pub(crate) struct Package {
    scratch: Scratch,
    manifest: Manifest,
    warnings: Vec<String>,
    links: links::Headings,
    pub(crate) ticket: Uuid,
    largest_drawing: usize,
    sync: bool,
    partial: bool,
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && s.chars().count() <= 80 && !s.chars().any(char::is_control)
}

impl Package {
    pub(crate) async fn read(scratch: Scratch) -> Result<Self, StoreError> {
        let (manifest, sizes) = archive::unpack(&scratch.0).await?;
        fs::remove_file(scratch.0.join("package")).await?;
        Self::validate(scratch, manifest, sizes, false).await
    }

    async fn validate(
        scratch: Scratch,
        manifest: Manifest,
        sizes: BTreeMap<String, u64>,
        sync: bool,
    ) -> Result<Self, StoreError> {
        if manifest.space.is_nil()
            || !valid_name(&manifest.name)
            || manifest.words.iter().any(|w| !super::super::valid_word(w))
        {
            return Err(bad("Invalid Space identity, name or dictionary.").into());
        }
        let mut active = HashSet::new();
        let mut names = HashSet::new();
        let mut docs = HashSet::new();
        for item in &manifest.documents {
            let mut chain = HashSet::new();
            let history: HashSet<_> = item.entries.iter().map(|r| r.id).collect();
            if item.id.is_nil()
                || !docs.insert(item.id)
                || !names.insert(filename_key(&item.filename))
                || item.chain.is_empty()
                || item
                    .chain
                    .iter()
                    .any(|p| p.id.is_nil() || !history.contains(&p.revision) || !chain.insert(p.id))
                || item.entries.is_empty()
                || item.head().revision != item.latest().id
                || item.created_at > 8_640_000_000_000_000
                || item.updated_at > 8_640_000_000_000_000
                || item.deleted_at.is_some_and(|t| t > 8_640_000_000_000_000)
                || item.deleted_at.is_some() != item.latest().deleted
            {
                return Err(
                    bad("Invalid or duplicate document, filename or exchange identity.").into(),
                );
            }
            if item.deleted_at.is_none() {
                active.insert(item.id);
            }
        }
        let mut used = HashSet::new();
        let mut warnings = BTreeSet::new();
        let mut largest_drawing = 0;
        let mut expanded = 0u64;
        let mut validated = 0u64;
        let mut links = links::Headings::default();
        let physical = sizes.values().sum::<u64>();
        let budget = physical
            .saturating_mul(64)
            .clamp(64 * 1024 * 1024, MAX_BYTES * 8);
        for item in &manifest.documents {
            let mut parent = None;
            let mut versions = HashSet::new();
            let mut checked = HashSet::new();
            let mut installed = HashSet::new();
            for (i, rev) in item.entries.iter().enumerate() {
                if rev.id.is_nil()
                    || rev.at > 8_640_000_000_000_000
                    || rev.number != i + 1
                    || rev.parent != parent
                    || rev.restored_from.is_some_and(|id| !versions.contains(&id))
                    || !versions.insert(rev.id)
                    || rev
                        .name
                        .as_ref()
                        .is_some_and(|n| version_name(n).as_ref() != Some(n))
                    || rev.reason.len() > 120
                    || rev.summary.len() > 1024
                {
                    return Err(bad("Invalid version chain or label.").into());
                }
                parent = Some(rev.id);
                let key = &rev.snapshot;
                if !sizes.contains_key(key) {
                    return Err(bad("A version is missing from the package.").into());
                }
                used.insert(key.clone());
                let raw = object(&scratch.0, key).await?;
                let mut snapshot: Snapshot =
                    serde_json::from_slice(&raw).map_err(io::Error::from)?;
                if serde_json::to_vec(&snapshot).map_err(io::Error::from)? != raw
                    || rev.title != snapshot.title
                    || rev.deleted != snapshot.deleted
                    || (rev.id == item.latest().id
                        && !valid_filename(&item.filename, snapshot.suffix()))
                    || (snapshot.kind != Kind::Drawing && !snapshot.embedded.is_empty())
                    || snapshot
                        .embedded
                        .windows(2)
                        .any(|pair| pair[0].0 >= pair[1].0)
                    || snapshot.embedded.iter().any(|(at, _)| {
                        snapshot
                            .source
                            .get(at.saturating_sub(1)..at.saturating_add(1))
                            != Some("\"\"")
                    })
                    || (snapshot.kind != Kind::Document && !snapshot.images.is_empty())
                    || snapshot
                        .attachments
                        .iter()
                        .any(|(name, key)| !name.contains(key) || !snapshot.source.contains(name))
                    || snapshot.images.values().flatten().any(|attrs| {
                        attrs.iter().any(|(k, v)| {
                            !markdown::IMAGE_ATTRIBUTES.contains(&k.as_str()) || v.len() > 64
                        })
                    })
                {
                    return Err(bad("Invalid snapshot, image layout or portable filename.").into());
                }
                if !checked.insert(key) && rev.id != item.latest().id {
                    continue;
                }
                let image_names = if matches!(snapshot.kind, Kind::Board | Kind::Document) {
                    markdown::image_references(&snapshot.source)
                } else {
                    Vec::new()
                };
                let mut bytes = raw.len() as u64;
                // Include repeated references before the decoder expands them into data URLs.
                for name in &image_names {
                    if let Some(len) = snapshot.attachments.get(name).and_then(|k| sizes.get(k)) {
                        bytes = bytes.saturating_add(*len);
                    }
                }
                // History stores each bitmap once per document. Reusing the
                // same image over a month of edits is not a disk expansion.
                expanded = expanded.saturating_add(raw.len() as u64);
                for asset in snapshot.assets() {
                    let len = sizes.get(asset).ok_or_else(|| {
                        bad(format!("Missing asset in {}. Export again.", rev.title))
                    })?;
                    used.insert(asset.clone());
                    if installed.insert(asset.clone()) {
                        expanded = expanded.saturating_add(*len);
                    }
                    bytes = bytes.saturating_add(*len);
                }
                if rev.id == item.latest().id {
                    expanded = expanded.saturating_add(bytes);
                }
                validated = validated.saturating_add(bytes);
                if validated > MAX_BYTES * 8
                    || expanded > budget
                    || bytes
                        > physical
                            .saturating_mul(32)
                            .max(64 * 1024 * 1024)
                            .min(isize::MAX as u64)
                {
                    return Err(bad("Unreasonable expanded history size.").into());
                }
                let (doc, _) = snapshot
                    .unpack(&scratch.0, &Document::blank(item.id))
                    .await?;
                if let Some(body) = &doc.drawing {
                    largest_drawing = largest_drawing.max(
                        body.source().trim_end().len()
                            + serde_json::to_string(&doc.title)
                                .map_err(io::Error::from)?
                                .len()
                            + 9,
                    );
                }
                if rev.id == item.latest().id {
                    if snapshot.kind == Kind::Document {
                        links.add(item.id, &doc.content);
                    }
                    for (id, anchor) in snapshot.translate("", &BTreeMap::new()) {
                        if !active.contains(&id) {
                            // A delta omits unchanged link targets.
                            if sync {
                                continue;
                            }
                            warnings.insert(format!(
                                "{} links to a deleted, missing or out-of-Space document ({id}).",
                                rev.title
                            ));
                        } else if !anchor.is_empty() {
                            links.targets.insert((rev.title.clone(), id, anchor));
                        }
                    }
                    if matches!(snapshot.kind, Kind::Document | Kind::Board) {
                        for name in image_names
                            .into_iter()
                            .filter(|n| !snapshot.images.contains_key(n))
                        {
                            warnings.insert(format!(
                                "{} has an unavailable image ({name}).",
                                rev.title
                            ));
                        }
                    }
                }
            }
        }
        if used.len() != sizes.len() {
            return Err(bad("Unreferenced files in the package.").into());
        }
        links.retain_targets();
        Ok(Self {
            links,
            scratch,
            manifest,
            warnings: warnings.into_iter().collect(),
            ticket: Uuid::new_v4(),
            largest_drawing,
            sync,
            partial: false,
        })
    }
}

impl Store {
    pub(crate) async fn compare_space_item(
        &self,
        package: &Package,
        id: Uuid,
    ) -> Result<[Preview; 2], StoreError> {
        let state = self.state.read().await;
        let item = package
            .manifest
            .documents
            .iter()
            .find(|i| i.id == id)
            .ok_or(StoreError::FileChanged)?;
        let current = state.documents.get(&id).ok_or(StoreError::FileChanged)?;
        if current.space_id.or(state.index.general_id) != Some(package.manifest.space) {
            return Err(StoreError::FileChanged);
        }
        let here = compare::Current::read(&state, id, &package.scratch.0).await?;
        let there = Snapshot::read(&package.scratch.0, &item.latest().snapshot).await?;
        let local_dir = folder(&state.directory, id);
        async fn view(dir: &Path, id: Uuid, snapshot: Snapshot) -> Result<Preview, StoreError> {
            let (doc, _) = snapshot.unpack(dir, &Document::blank(id)).await?;
            let scene = doc.drawing.as_ref().and_then(|b| b.scene(id));
            Ok(Preview {
                kind: if scene.is_some() {
                    Kind::Drawing
                } else {
                    snapshot.kind
                },
                markdown: scene.is_none().then_some(snapshot.source),
                scene,
                title: doc.title,
                width: doc.paper_width,
                html: doc.content,
                filename: String::new(),
                collision: false,
            })
        }
        Ok([
            view(&local_dir, id, here.snapshot).await?,
            view(&package.scratch.0, id, there).await?,
        ])
    }
}
