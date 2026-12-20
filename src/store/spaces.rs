use super::{
    copy_document_files, directory_key, document_files_for, filename_key, folder_for, has_suffix,
    index_bytes, load_document, markdown_files, normalize_title, remove_copies, valid_filename,
    write_data_file, Document, DocumentMetadata, FilenameSet, LibraryIndex, MarkdownFile,
    RelocateError, State, Store, StoreError, INDEX_FILE, MARKDOWN_SUFFIX,
};
use crate::markdown;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::fs;
use tokio::time::timeout;
use uuid::Uuid;

const GENERAL: &str = "General";

/// How long a watched Space folder goes unchecked before the next library load
/// looks in it again. Page loads can happen constantly, so this keeps a refresh
/// from reading every watched folder each time.
const WATCH_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Space {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// Look for Markdown files added to this Space's folder outside Grapho.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub watch: bool,
}

#[derive(Serialize)]
pub struct SpaceSummary {
    id: Uuid,
    name: String,
    available: bool,
}

/// A check of one Space folder: the documents it adopted and the files it
/// could not import.
pub struct Reloaded {
    pub documents: Vec<Document>,
    pub problems: Vec<String>,
}

#[derive(Debug)]
pub enum SpaceError {
    Name,
    NameTaken,
    Missing,
    NoFolder,
    Import(String),
    Folder(RelocateError),
    Store(StoreError),
}

impl From<io::Error> for SpaceError {
    fn from(error: io::Error) -> Self {
        Self::Store(error.into())
    }
}

impl Store {
    pub async fn spaces(&self) -> Vec<(Uuid, Space, bool)> {
        let state = self.state.read().await;
        let mut spaces: Vec<_> = state
            .index
            .spaces
            .iter()
            .map(|(&id, space)| (id, space.clone(), state.space_is_available(Some(id))))
            .collect();
        spaces.sort_by_cached_key(|(_, space, _)| space.name.to_lowercase());
        spaces
    }

    pub async fn space_summaries(&self) -> Vec<SpaceSummary> {
        self.spaces()
            .await
            .into_iter()
            .map(|(id, space, available)| SpaceSummary {
                id,
                name: space.name,
                available,
            })
            .collect()
    }

    pub async fn save_space(
        &self,
        id: Option<Uuid>,
        mut space: Space,
        import_markdown: bool,
    ) -> Result<Vec<Uuid>, SpaceError> {
        space.name = space.name.trim().to_owned();
        if space.name.is_empty()
            || space.name.chars().count() > 80
            || space.name.chars().any(char::is_control)
        {
            return Err(SpaceError::Name);
        }
        if import_markdown && (id.is_some() || space.folder.is_none()) {
            return Err(SpaceError::Import(
                "Choose an existing folder when creating a Space to import its Markdown files."
                    .to_owned(),
            ));
        }

        let mut state = self.state.write().await;
        state.require_space(id).map_err(|_| SpaceError::Missing)?;
        state
            .require_available_space(id)
            .map_err(SpaceError::Store)?;
        // Editing the name or folder must not lose the folder check.
        let watch = id
            .and_then(|id| state.index.spaces.get(&id))
            .is_some_and(|space| space.watch);
        let name = space.name.to_lowercase();
        if name == GENERAL.to_lowercase()
            || state
                .index
                .spaces
                .iter()
                .any(|(&other, entry)| Some(other) != id && entry.name.to_lowercase() == name)
        {
            return Err(SpaceError::NameTaken);
        }

        let target_key = folder_key(space.folder.as_deref().unwrap_or(&state.directory)).await?;
        if let Some(folder) = &space.folder {
            if !folder.is_absolute() {
                return Err(SpaceError::Folder(RelocateError::NotAbsolute));
            }
            if target_key == folder_key(&state.directory).await? {
                return Err(SpaceError::Folder(RelocateError::SpaceDirectory));
            }
            state
                .check_space_folders(folder, &target_key, id)
                .await
                .map_err(SpaceError::Folder)?;
        }

        let moving = folder_key(state.folder_for(id)).await? != target_key;
        if moving && id.is_some() {
            // A dedicated folder may contain newer JSON than the in-memory
            // copy. Reconcile it before the destination stops tracking disk
            // edits, and never move a partially written body into the library.
            let extensions: Vec<_> = state
                .index
                .documents
                .iter()
                .filter(|(_, meta)| meta.space_id == id && meta.extension.is_some())
                .map(|(&id, _)| id)
                .collect();
            for doc_id in extensions {
                state
                    .refresh_markdown(doc_id)
                    .await
                    .map_err(SpaceError::Store)?;
            }
        }
        let source = state.folder_for(id);
        let target = space.folder.as_deref().unwrap_or(&state.directory);
        let mut created = Vec::new();
        let mut index = state.index.clone();
        if moving {
            if space.folder.is_some() {
                if fs::try_exists(target.join(INDEX_FILE)).await? {
                    return Err(SpaceError::Folder(RelocateError::SpaceDirectory));
                }
                if !import_markdown {
                    fs::create_dir_all(target)
                        .await
                        .map_err(|error| SpaceError::Folder(RelocateError::io(target, error)))?;
                }
            }

            if let Some(id) = id {
                let copy = async {
                    let mut filenames = FilenameSet::read(target).await?;
                    // Documents that stay in the target folder keep their names
                    // even when their bodies are missing, so never claim one.
                    for entry in state.index.documents.values() {
                        if entry.space_id != Some(id)
                            && folder_for(&state.directory, &state.index.spaces, entry.space_id)
                                == target
                        {
                            filenames.reserve(&entry.filename);
                        }
                    }
                    for (&doc_id, metadata) in index
                        .documents
                        .iter_mut()
                        .filter(|(_, doc)| doc.space_id == Some(id))
                    {
                        let filename = filenames
                            .claim(
                                &metadata.title,
                                metadata.body_suffix(),
                                Some(&metadata.filename),
                                None,
                            )
                            .await?;
                        copy_document_files(
                            metadata,
                            &filename,
                            source,
                            target,
                            false,
                            &mut created,
                            state.documents.get(&doc_id),
                        )
                        .await?;
                        metadata.filename = filename;
                    }
                    Ok::<_, io::Error>(())
                };
                if let Err(error) = copy.await {
                    remove_copies(&created).await;
                    return Err(SpaceError::Folder(RelocateError::io(target, error)));
                }
            }
        }

        let id = id.unwrap_or_else(Uuid::new_v4);
        space.watch = watch;
        let mut imported = if import_markdown {
            read_import(target, id, &mut index).await?
        } else {
            Vec::new()
        };
        let previous = if moving && source == state.directory {
            state
                .index
                .documents
                .iter()
                .filter(|(_, doc)| doc.space_id == Some(id))
                .map(|(id, meta)| (meta.clone(), state.documents.get(id).and_then(move_version)))
                .collect()
        } else {
            Vec::new()
        };
        index.spaces.insert(id, space);
        state.track_imports(&mut index, &mut imported).await?;
        state.commit_index(index, &created).await?;
        if moving {
            for document in state
                .documents
                .values_mut()
                .filter(|doc| doc.space_id == Some(id))
            {
                document.markdown_file = None;
            }
        }
        let imported_ids = imported.iter().map(|document| document.id).collect();
        state
            .documents
            .extend(imported.into_iter().map(|document| (document.id, document)));
        // A dedicated previous folder stays as a copy. The shared folder
        // drops the relocated documents while retaining its other Spaces.
        for (metadata, expected) in previous {
            clean_document_files(&metadata, &state.directory, expected).await;
        }
        state.connected.changed(Some(id));
        Ok(imported_ids)
    }

    pub async fn move_document(
        &self,
        id: Uuid,
        space_id: Option<Uuid>,
    ) -> Result<Option<Document>, StoreError> {
        let mut state = self.state.write().await;
        state.require_space(space_id)?;
        state.require_available_space(space_id)?;
        state.require_document_space(id)?;
        state.refresh_markdown(id).await?;
        let Some(mut document) = state.active_document(id).cloned() else {
            return Ok(None);
        };
        if document.space_id == space_id {
            return Ok(Some(document));
        }

        let source = state.folder_for(document.space_id).to_owned();
        let target = state.folder_for(space_id);
        let moving = source != target;
        let mut created = Vec::new();
        let metadata = state.index.documents[&id].clone();
        let mut index = state.index.clone();
        let updated = index.documents.get_mut(&id).expect("document metadata");
        updated.space_id = space_id;
        if moving {
            if directory_key(&source).await? == directory_key(target).await? {
                return Err(io::Error::other("Space folders resolve to the same location").into());
            }
            let mut filenames = FilenameSet::read(target).await?;
            // A deleted document whose file is gone still owns its name, and a
            // folder cannot hand it to another document.
            for (&other, entry) in &state.index.documents {
                if other != id
                    && folder_for(&state.directory, &state.index.spaces, entry.space_id) == target
                {
                    filenames.reserve(&entry.filename);
                }
            }
            let filename = filenames
                .claim(
                    &metadata.title,
                    metadata.body_suffix(),
                    Some(&metadata.filename),
                    None,
                )
                .await?;
            if let Err(error) = copy_document_files(
                &metadata,
                &filename,
                &source,
                target,
                false,
                &mut created,
                Some(&document),
            )
            .await
            {
                remove_copies(&created).await;
                return Err(error.into());
            }
            updated.filename = filename;
        }

        state.commit_index(index, &created).await?;
        document.space_id = space_id;
        if moving {
            document.markdown_file = None;
        }
        if let Some((folder, metadata)) = state.tracked_markdown(id) {
            if let Ok(Some(current)) =
                markdown_files::load(folder, id, &mut metadata.clone(), None).await
            {
                document = current;
            }
        }
        let previous_file = move_version(&state.documents[&id]);
        state.documents.insert(id, document.clone());
        state.connected.changed(metadata.space_id);
        state.connected.changed(space_id);
        if moving {
            clean_document_files(&metadata, &source, previous_file).await;
        }
        Ok(Some(document))
    }

    /// Add top-level Markdown files that appeared in a Space's own folder since
    /// the index was written.
    ///
    /// A file whose name the index already knows is that document's body, so it
    /// is left alone; only files the library has never seen become documents.
    /// The folder is read without holding the write lock, and the commit checks
    /// the index again, so a save or rename that lands meanwhile still wins.
    pub async fn reload_space(&self, id: Uuid) -> Result<Reloaded, SpaceError> {
        let (folder, known, connected) = {
            let state = self.state.read().await;
            let space = state.index.spaces.get(&id).ok_or(SpaceError::Missing)?;
            let folder = space.folder.clone().ok_or(SpaceError::NoFolder)?;
            state
                .require_available_space(Some(id))
                .map_err(SpaceError::Store)?;
            let known = state
                .index
                .documents
                .values()
                .filter(|metadata| metadata.space_id == Some(id))
                .map(|metadata| filename_key(&metadata.filename))
                .collect();
            (folder, known, state.connected.active.contains(&id))
        };
        let scan = scan_new_markdown(&folder, id, &known, connected).await;
        self.note_watch_attempt(id).await;
        let SpaceScan {
            documents,
            problems,
        } = scan?;
        if documents.is_empty() {
            return Ok(Reloaded {
                documents: Vec::new(),
                problems,
            });
        }

        let mut state = self.state.write().await;
        state
            .require_space(Some(id))
            .map_err(|_| SpaceError::Missing)?;
        state
            .require_available_space(Some(id))
            .map_err(SpaceError::Store)?;
        if state.index.spaces[&id].folder.as_deref() != Some(folder.as_path()) {
            return Err(SpaceError::Import(
                "The Space's folder changed while Grapho was checking it. Try again.".to_owned(),
            ));
        }
        let mut claimed: HashSet<String> = state
            .index
            .documents
            .values()
            .filter(|metadata| metadata.space_id == Some(id))
            .map(|metadata| filename_key(&metadata.filename))
            .collect();
        let mut index = state.index.clone();
        let mut imported = Vec::new();
        for (document, metadata) in documents {
            if !claimed.insert(filename_key(&metadata.filename)) {
                continue;
            }
            index.documents.insert(document.id, metadata);
            imported.push(document);
        }
        if !imported.is_empty() {
            if connected {
                // Never give a possible external rename a second document ID.
                state
                    .require_connected_files(id)
                    .await
                    .map_err(SpaceError::Store)?;
            }
            state.track_imports(&mut index, &mut imported).await?;
            state.commit_index(index, &[]).await?;
            for document in &imported {
                state.documents.insert(document.id, document.clone());
            }
            state.connected.changed(Some(id));
        }
        Ok(Reloaded {
            documents: imported,
            problems,
        })
    }

    /// Check watched Space folders for Markdown added outside Grapho, at most
    /// once per interval. Answers with the IDs of the documents it adopted.
    pub async fn refresh_watched_spaces(&self) -> Vec<Uuid> {
        let due = self.watched_spaces_due().await;
        if due.is_empty() {
            return Vec::new();
        }
        // A burst of page loads should not read the same folders at once.
        let Ok(_guard) = self.watch_lock.try_lock() else {
            return Vec::new();
        };
        let mut imported = Vec::new();
        for id in due {
            if !self.watch_is_due(id).await {
                continue;
            }
            match self.reload_space(id).await {
                Ok(reloaded) => {
                    imported.extend(reloaded.documents.iter().map(|document| document.id));
                }
                Err(error) => eprintln!("couldn't check a watched Space for new files: {error:?}"),
            }
        }
        imported
    }

    /// Turn the folder check on or off for one Space.
    pub async fn set_space_watch(&self, id: Uuid, watch: bool) -> Result<bool, SpaceError> {
        let mut state = self.state.write().await;
        let Some(space) = state.index.spaces.get(&id) else {
            return Err(SpaceError::Missing);
        };
        if watch && space.folder.is_none() {
            return Err(SpaceError::NoFolder);
        }
        if space.watch == watch {
            return Ok(watch);
        }
        let mut index = state.index.clone();
        index.spaces.get_mut(&id).expect("the Space exists").watch = watch;
        state.commit_index(index, &[]).await?;
        // The next library load checks a newly watched folder right away.
        state.last_watch.remove(&id);
        state.connected.changed(Some(id));
        Ok(watch)
    }

    async fn watched_spaces_due(&self) -> Vec<Uuid> {
        let state = self.state.read().await;
        state
            .index
            .spaces
            .iter()
            .filter(|(&id, space)| {
                space.watch
                    && space.folder.is_some()
                    && state.space_is_available(Some(id))
                    && watch_elapsed(&state, id)
            })
            .map(|(&id, _)| id)
            .collect()
    }

    pub(super) async fn watch_is_due(&self, id: Uuid) -> bool {
        let state = self.state.read().await;
        state.index.spaces.get(&id).is_some_and(|space| {
            space.watch
                && space.folder.is_some()
                && state.space_is_available(Some(id))
                && watch_elapsed(&state, id)
        })
    }

    /// Remember that a Space folder was checked, so page loads settle down even
    /// when the folder could not be read.
    async fn note_watch_attempt(&self, id: Uuid) {
        let mut state = self.state.write().await;
        if state.index.spaces.contains_key(&id) {
            state.last_watch.insert(id, Instant::now());
        }
    }
}

/// A watched Space is due until the interval has passed since its last check.
fn watch_elapsed(state: &State, id: Uuid) -> bool {
    state
        .last_watch
        .get(&id)
        .is_none_or(|checked| checked.elapsed() >= WATCH_INTERVAL)
}

impl State {
    pub(super) fn require_space(&self, id: Option<Uuid>) -> Result<(), StoreError> {
        if id.is_none_or(|id| self.index.spaces.contains_key(&id)) {
            Ok(())
        } else {
            Err(StoreError::UnknownSpace)
        }
    }

    pub(super) fn folder_for(&self, space_id: Option<Uuid>) -> &Path {
        folder_for(&self.directory, &self.index.spaces, space_id)
    }

    pub(super) fn space_is_available(&self, id: Option<Uuid>) -> bool {
        id.is_none_or(|id| !self.unavailable_spaces.contains(&id))
    }

    pub(super) fn require_available_space(&self, id: Option<Uuid>) -> Result<(), StoreError> {
        if self.space_is_available(id) {
            Ok(())
        } else {
            Err(StoreError::UnavailableSpace)
        }
    }

    pub(super) fn require_document_space(&self, id: Uuid) -> Result<(), StoreError> {
        self.require_available_space(self.index.documents.get(&id).and_then(|doc| doc.space_id))
    }

    pub(super) async fn check_space_folders(
        &self,
        target: &Path,
        target_key: &Path,
        except: Option<Uuid>,
    ) -> Result<(), RelocateError> {
        for (&id, space) in &self.index.spaces {
            if let Some(path) = space.folder.as_deref().filter(|_| Some(id) != except) {
                if path == target
                    || path == target_key
                    || (self.space_is_available(Some(id))
                        && directory_key(path)
                            .await
                            .map_err(|error| RelocateError::io(path, error))?
                            == target_key)
                {
                    return Err(RelocateError::SpaceDirectory);
                }
            }
        }
        Ok(())
    }

    pub(super) async fn commit_index(
        &mut self,
        index: LibraryIndex,
        created: &[PathBuf],
    ) -> io::Result<()> {
        let path = self.directory.join(INDEX_FILE);
        let write = async { write_data_file(&path, &index_bytes(&index)?).await };
        if let Err(error) = write.await {
            remove_copies(created).await;
            return Err(error);
        }
        self.index = index;
        Ok(())
    }
}

pub(super) async fn load_folder(
    folder: &Path,
    entries: Vec<(Uuid, DocumentMetadata)>,
) -> Result<(PathBuf, Vec<(Document, DocumentMetadata)>), StoreError> {
    let key = timeout(markdown_files::READ_TIMEOUT, async {
        drop(fs::read_dir(folder).await?);
        directory_key(folder).await
    })
    .await
    .map_err(io::Error::from)??;
    let mut documents = Vec::with_capacity(entries.len());
    let mut found_body = false;
    for (id, mut metadata) in entries {
        let loaded = if metadata.drawing {
            let document = timeout(
                markdown_files::READ_TIMEOUT,
                load_document(folder, id, &mut metadata),
            )
            .await
            .map_err(io::Error::from)??;
            Some(document)
        } else {
            match markdown_files::load(folder, id, &mut metadata, None).await {
                Err(error @ (StoreError::InvalidExtension(_) | StoreError::Corrupt { .. }))
                    if metadata.extension.is_some() =>
                {
                    // A partial external write should not hide the rest of the
                    // folder or become a blank revision. Retry on the next read.
                    found_body = true;
                    eprintln!("Could not load {}: {error}", metadata.filename);
                    None
                }
                result => result?,
            }
        };
        let document = if let Some(document) = loaded {
            found_body = true;
            document
        } else {
            let mut placeholder = metadata.document(id, String::new());
            placeholder.board_markdown = metadata.board.then(String::new);
            placeholder
        };
        documents.push((document, metadata));
    }
    if !documents.is_empty() && !found_body {
        // An unmounted network share can leave an empty mount point behind.
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no indexed documents in the Space folder",
        )
        .into());
    }
    Ok((key, documents))
}

async fn folder_key(path: &Path) -> Result<PathBuf, SpaceError> {
    directory_key(path)
        .await
        .map_err(|error| SpaceError::Folder(RelocateError::io(path, error)))
}

struct SpaceScan {
    documents: Vec<(Document, DocumentMetadata)>,
    problems: Vec<String>,
}

/// Read the top-level `.md` files in a Space folder that the index does not
/// describe yet.
///
/// Files that cannot be adopted are reported instead of stopping the scan: a
/// folder shared with another tool can hold an unreadable or oddly named file,
/// and the rest of its Markdown should still come in.
async fn scan_new_markdown(
    folder: &Path,
    space: Uuid,
    known: &HashSet<String>,
    connected: bool,
) -> Result<SpaceScan, SpaceError> {
    let listing = async {
        let mut entries = fs::read_dir(folder).await?;
        let mut files: Vec<String> = Vec::new();
        let mut problems = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            if !entry.file_type().await?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(filename) = name.to_str() else {
                let lossy = name.to_string_lossy();
                if has_suffix(&lossy, MARKDOWN_SUFFIX) {
                    problems.push(format!("“{lossy}” has a name Grapho can't read."));
                }
                continue;
            };
            if has_suffix(filename, MARKDOWN_SUFFIX) {
                if connected && super::connected::temporary(filename) {
                    continue;
                }
                files.push(filename.to_owned());
            }
        }
        Ok::<_, io::Error>((files, problems))
    };
    let (mut files, mut problems) = match timeout(markdown_files::READ_TIMEOUT, listing).await {
        Ok(Ok(listing)) => listing,
        Ok(Err(error)) => {
            return Err(SpaceError::Import(format!(
                "Couldn't read this Space's folder. {error}"
            )))
        }
        Err(_) => {
            return Err(SpaceError::Import(
                "Reading this Space's folder took too long.".to_owned(),
            ))
        }
    };
    // Read in name order, so which file wins never depends on the filesystem's
    // directory order.
    files.sort_by(|left, right| {
        filename_key(left)
            .cmp(&filename_key(right))
            .then_with(|| left.cmp(right))
    });

    let mut claimed = known.clone();
    let mut documents = Vec::new();
    for filename in files {
        if !valid_filename(&filename, MARKDOWN_SUFFIX) {
            problems.push(format!("“{filename}” isn't a portable Markdown filename."));
            continue;
        }
        let key = filename_key(&filename);
        if known.contains(&key) {
            // The index already has a document for this file.
            continue;
        }
        if !claimed.insert(key) {
            problems.push(format!(
                "“{filename}” has the same name as another Markdown file apart from capitalization."
            ));
            continue;
        }
        let (stem, _) = filename
            .rsplit_once('.')
            .expect("validated Markdown filename");
        let mut document = Document::blank(Uuid::new_v4());
        document.space_id = Some(space);
        document.title = normalize_title(stem);
        let placement = markdown::ImageAttributes::new();
        let mut metadata = DocumentMetadata::from_document(&document, filename.clone(), placement);
        match markdown_files::load(folder, document.id, &mut metadata, None).await {
            Ok(Some(document)) => documents.push((document, metadata)),
            Ok(None) => {}
            Err(error) => problems.push(format!("Couldn't read “{filename}”. {error}")),
        }
    }
    Ok(SpaceScan {
        documents,
        problems,
    })
}

/// Adopt the existing bodies by adding their metadata in the Space's index commit.
async fn read_import(
    folder: &Path,
    space: Uuid,
    index: &mut LibraryIndex,
) -> Result<Vec<Document>, SpaceError> {
    let mut entries = fs::read_dir(folder).await.map_err(|error| {
        SpaceError::Import(format!(
            "Couldn't read the Space folder for import. {error}"
        ))
    })?;
    let mut filenames = HashSet::new();
    let mut imported = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            || !entry.file_type().await?.is_file()
        {
            continue;
        }
        let name = entry.file_name();
        let filename = name
            .to_str()
            .filter(|name| valid_filename(name, MARKDOWN_SUFFIX))
            .ok_or_else(|| {
                SpaceError::Import(format!(
                    "Rename “{}” to a portable Markdown filename and try again.",
                    name.to_string_lossy()
                ))
            })?;
        if !filenames.insert(filename_key(filename)) {
            return Err(SpaceError::Import(format!(
                "“{filename}” has the same name as another Markdown file apart from capitalization."
            )));
        }
        let (stem, _) = filename
            .rsplit_once('.')
            .expect("validated Markdown filename");
        let mut document = Document::blank(Uuid::new_v4());
        document.space_id = Some(space);
        document.title = normalize_title(stem);
        let placement = markdown::ImageAttributes::new();
        let mut metadata =
            DocumentMetadata::from_document(&document, filename.to_owned(), placement);
        let document = markdown_files::load(folder, document.id, &mut metadata, None)
            .await
            .map_err(|error| SpaceError::Import(format!("Couldn't import “{filename}”. {error}")))?
            .ok_or_else(|| {
                SpaceError::Import(format!("“{filename}” disappeared during import."))
            })?;
        index.documents.insert(document.id, metadata);
        imported.push(document);
    }
    Ok(imported)
}

fn move_version(document: &Document) -> Option<MarkdownFile> {
    // Extension bodies in the main folder have no dedicated file stamp.
    document.markdown_file.or_else(|| {
        document
            .extension
            .as_ref()
            .map(|body| MarkdownFile::new(body.source.as_bytes(), None))
    })
}

async fn clean_document_files(
    metadata: &DocumentMetadata,
    folder: &Path,
    expected: Option<MarkdownFile>,
) {
    // Keep an outside edit that arrived while the move was being committed.
    if let Some(expected) = expected {
        if markdown_files::checked_bytes(&folder.join(&metadata.filename), expected)
            .await
            .is_err()
        {
            return;
        }
    }
    for name in document_files_for(metadata) {
        super::remove_old_body(folder, name).await;
    }
}
