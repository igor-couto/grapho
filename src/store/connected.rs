//! No watcher thread. Only the worker for a paired Space asks for a scan.
//! Unpublished changes are durable in the timelines. Notifications are hints
//! and may be coalesced or lost without changing the next comparison.
use super::*;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::timeout;

#[cfg(test)]
mod tests;

pub(super) type Changes = Arc<OnceLock<broadcast::Sender<Uuid>>>;

#[derive(Default)]
pub(super) struct Connected {
    events: Changes,
    pub(super) active: HashSet<Uuid>,
    observed: HashSet<Uuid>,
    pub(super) recheck: HashSet<Uuid>,
    verified: HashMap<Uuid, Verification>,
}

// Don't parse or hash a large embedded picture on every idle check. A full
// pass also catches replacements that preserved both size and modification
// time. These hints never participate in a replacement or conflict decision.
struct Verification {
    folder: PathBuf,
    since: Instant,
    files: HashMap<String, FileStamp>,
}

impl Connected {
    pub(super) fn new(events: Changes) -> Self {
        Self {
            events,
            ..Self::default()
        }
    }

    pub(super) fn changed(&self, space: Option<Uuid>) {
        if let (Some(id), Some(sender)) = (space, self.events.get()) {
            if self.active.contains(&id) {
                let _ = sender.send(id);
            }
        }
    }

    pub(super) fn observed(&mut self, id: Uuid, space: Option<Uuid>) {
        // Includes observations made on startup, before the worker starts.
        if space.is_some() {
            self.observed.insert(id);
        }
        self.changed(space);
    }
}

impl Store {
    pub(crate) fn subscribe_changes(&self) -> broadcast::Receiver<Uuid> {
        self.changes
            .get_or_init(|| broadcast::channel(64).0)
            .subscribe()
    }

    pub(crate) async fn set_connected_spaces(&self, ids: impl IntoIterator<Item = Uuid>) {
        let active: HashSet<_> = ids.into_iter().collect();
        let mut state = self.state.write().await;
        state.connected.verified.retain(|id, _| active.contains(id));
        state.connected.active = active;
    }

    pub(crate) async fn check_adoption(&self, old: Uuid, new: Uuid) -> Result<(), StoreError> {
        self.state.read().await.check_adoption(old, new).await
    }

    // Only an explicitly selected, still empty destination can take the
    // source's portable identity. Never remap documents or guess from names.
    pub(crate) async fn adopt_space_id(&self, old: Uuid, new: Uuid) -> Result<(), StoreError> {
        let mut state = self.state.write().await;
        state.check_adoption(old, new).await?;
        let mut index = state.index.clone();
        let space = index.spaces.remove(&old).ok_or(StoreError::UnknownSpace)?;
        index.spaces.insert(new, space);
        state.commit_index(index, &[]).await?;
        state.last_watch.remove(&old);
        state.connected.verified.remove(&old);
        Ok(())
    }

    pub(crate) async fn scan_connected(&self, space: Uuid) -> Result<Vec<Uuid>, StoreError> {
        let (folder, watch, entries, mut verified, unavailable) = {
            let mut state = self.state.write().await;
            let entry = state
                .index
                .spaces
                .get(&space)
                .ok_or(StoreError::UnknownSpace)?;
            let Some(folder) = entry.folder.clone() else {
                return Ok(Vec::new());
            };
            let watch = entry.watch && state.connected.active.contains(&space);
            let entries: Vec<_> = state
                .index
                .documents
                .iter()
                .filter(|(_, meta)| meta.space_id == Some(space))
                .map(|(&id, meta)| (id, meta.clone()))
                .collect();
            let verified = state
                .connected
                .verified
                .remove(&space)
                .filter(|v| v.folder == folder && v.since.elapsed() < Duration::from_secs(300))
                .unwrap_or_else(|| Verification {
                    folder: folder.clone(),
                    since: Instant::now(),
                    files: HashMap::new(),
                });
            (
                folder,
                watch,
                entries,
                verified,
                state.unavailable_spaces.contains(&space),
            )
        };
        // Never create a missing project directory, even for an empty Space.
        drop(
            timeout(markdown_files::READ_TIMEOUT, fs::read_dir(&folder))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(StoreError::UnavailableSpace)?,
        );
        if unavailable {
            self.reconnect_folder(space, &folder, &entries).await?;
        }

        let previous = std::mem::take(&mut verified.files);
        for (id, meta) in &entries {
            let name = &meta.filename;
            let current = stamp(&folder, name).await?;
            if meta.drawing {
                verified.files.insert(name.clone(), current);
                if previous.get(name) == Some(&current) {
                    continue;
                }
            }
            // An outside edit can remove the reference and the image at
            // once. The previous snapshot protects the old image, while the
            // current body determines which live files are still required.
            let source = read_source(&folder, name).await?;
            for asset in meta.images.keys().filter(|name| source.contains(*name)) {
                let stamp = stamp(&folder, asset).await?;
                if previous.get(asset) != Some(&stamp)
                    && !asset.contains(&history::portable::hash_file(&folder.join(asset)).await?)
                {
                    return Err(io::Error::other(format!(
                        "The image {asset} was replaced outside Grapho. Restore the original and insert the new image in the editor."
                    )).into());
                }
                verified.files.insert(asset.clone(), stamp);
            }
            self.inspect_body(&folder, *id, meta, source).await?;
        }

        // Only look for new names after verifying all existing ones. A
        // missing body could have been renamed, not deleted.
        let mut changed = Vec::new();
        if watch {
            let _guard = self.watch_lock.lock().await;
            if self.watch_is_due(space).await {
                let imported = self
                    .reload_space(space)
                    .await
                    .map_err(|error| match error {
                        SpaceError::Store(error) => error,
                        SpaceError::Import(message) => io::Error::other(message).into(),
                        _ => StoreError::FileChanged,
                    })?;
                changed.extend(imported.documents.into_iter().map(|d| d.id));
            }
        }
        let mut state = self.state.write().await;
        if state.connected.active.contains(&space) {
            state.connected.verified.insert(space, verified);
        }
        changed.extend(
            entries
                .into_iter()
                .filter_map(|(id, _)| state.connected.observed.remove(&id).then_some(id)),
        );
        Ok(changed)
    }

    // A disconnected mount can leave an empty directory in its place.
    // No discovery or adoption until every indexed file is back.
    async fn reconnect_folder(
        &self,
        space: Uuid,
        folder: &Path,
        entries: &[(Uuid, DocumentMetadata)],
    ) -> Result<(), StoreError> {
        for (_, meta) in entries {
            stamp(folder, &meta.filename).await?;
            if !meta.images.is_empty() {
                let source = read_source(folder, &meta.filename).await?;
                for name in meta.images.keys().filter(|name| source.contains(*name)) {
                    stamp(folder, name).await?;
                }
            }
        }
        let (key, loaded) = spaces::load_folder(folder, entries.to_vec()).await?;
        let mut state = self.state.write().await;
        if !state.unavailable_spaces.contains(&space)
            || state.folder_for(Some(space)) != folder
            || key == directory_key(&state.directory).await?
            || state
                .check_space_folders(folder, &key, Some(space))
                .await
                .is_err()
        {
            return Err(StoreError::UnavailableSpace);
        }
        for (doc, meta) in loaded {
            state.index.documents.insert(doc.id, meta);
            state.documents.insert(doc.id, doc);
        }
        state.unavailable_spaces.remove(&space);
        state.resume_history(Some(space)).await;
        Ok(())
    }

    // Compare bytes even for same-size, same-time Markdown and extension edits. Read
    // outside the write lock and recheck before publishing a change.
    async fn inspect_body(
        &self,
        folder: &Path,
        id: Uuid,
        meta: &DocumentMetadata,
        source: String,
    ) -> Result<(), StoreError> {
        {
            let state = self.state.read().await;
            let doc = state.documents.get(&id).ok_or(StoreError::FileChanged)?;
            if (meta.drawing || doc.markdown_file.is_some())
                && doc.source() == source
                && !state.connected.recheck.contains(&id)
            {
                if meta.timeline.is_none()
                    && doc.drawing.as_ref().is_some_and(|b| b.scene(id).is_none())
                {
                    return Err(StoreError::InvalidDrawing);
                }
                return Ok(());
            }
        }
        let mut state = self.state.write().await;
        let current = state
            .index
            .documents
            .get(&id)
            .ok_or(StoreError::FileChanged)?;
        if current.space_id != meta.space_id
            || current.filename != meta.filename
            || state.folder_for(meta.space_id) != folder
        {
            return Err(StoreError::FileChanged);
        }
        if meta.drawing {
            let doc = load_document(folder, id, &mut current.clone()).await?;
            if doc.source() != source {
                return Err(StoreError::FileChanged);
            }
            drop(source);
            state.observe(doc).await
        } else {
            state.refresh_markdown(id).await
        }
    }
}

async fn read_source(folder: &Path, name: &str) -> Result<String, StoreError> {
    let path = folder.join(name);
    timeout(markdown_files::READ_TIMEOUT, fs::read_to_string(&path))
        .await
        .map_err(io::Error::from)?
        .map_err(|error| StoreError::Corrupt {
            path,
            message: format!("could not read the document's body file: {error}"),
        })
}

async fn stamp(folder: &Path, name: &str) -> Result<FileStamp, StoreError> {
    let metadata = timeout(
        markdown_files::READ_TIMEOUT,
        fs::symlink_metadata(folder.join(name)),
    )
    .await
    .map_err(io::Error::from)?;
    match metadata {
        Ok(meta) if meta.is_file() => {
            if crate::extensions::json_suffix(name).is_some() {
                markdown_files::check_extension_file(&meta)?;
            }
            Ok(FileStamp::read(&meta))
        }
        _ => Err(io::Error::other(format!(
            "Check {name} in the Space folder. It may have been renamed or removed. Restore its original name, then rename or delete it in Grapho."
        )).into()),
    }
}

pub(super) fn temporary(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(['.', '~']) || name.ends_with(".tmp.md") || name.ends_with(".part.md")
}

impl State {
    pub(super) async fn require_connected_files(&self, space: Uuid) -> Result<(), StoreError> {
        let folder = self.folder_for(Some(space));
        for meta in self
            .index
            .documents
            .values()
            .filter(|m| m.space_id == Some(space))
        {
            stamp(folder, &meta.filename).await?;
        }
        Ok(())
    }

    async fn check_adoption(&self, old: Uuid, new: Uuid) -> Result<(), StoreError> {
        self.require_space(Some(old))?;
        self.require_available_space(Some(old))?;
        if new.is_nil()
            || self.index.general_id == Some(new)
            || self.index.spaces.contains_key(&new)
        {
            return Err(io::Error::other("Choose the existing Space with the source UUID.").into());
        }
        let occupied = || {
            StoreError::Io(io::Error::other(
                "Select an empty destination or the Space with the source UUID.",
            ))
        };
        if self
            .index
            .documents
            .values()
            .any(|m| m.space_id == Some(old))
            || read_spelling_words(&self.directory)
                .await?
                .get(&spelling_scope(Some(old)))
                .is_some_and(|w| !w.is_empty())
        {
            return Err(occupied());
        }
        if let Some(folder) = &self.index.spaces[&old].folder {
            let mut files = fs::read_dir(folder)
                .await
                .map_err(|_| StoreError::UnavailableSpace)?;
            while let Some(file) = files.next_entry().await? {
                let name = file.file_name();
                let name = name.to_string_lossy();
                if !temporary(&name)
                    && (has_suffix(&name, MARKDOWN_SUFFIX)
                        || has_suffix(&name, DRAWING_SUFFIX)
                        || crate::extensions::json_suffix(&name).is_some())
                {
                    return Err(occupied());
                }
            }
        }
        Ok(())
    }
}
