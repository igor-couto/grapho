//! The local index is the commit point. Before any live replacement, journal
//! the expected old and new hashes. Restart can then undo the incomplete batch
//! or finish cleanup, without deleting a file subsequently edited by its owner.
use super::*;
use tokio::io::AsyncReadExt;

const JOURNAL: &str = ".grapho/space-transaction.json";

pub(crate) async fn hash_file(path: &Path) -> io::Result<String> {
    regular(path).await?;
    let mut file = fs::File::open(path).await?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

async fn inspect(path: &Path) -> io::Result<Option<String>> {
    match hash_file(path).await {
        Ok(hash) => Ok(Some(hash)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Serialize, Deserialize)]
struct Change {
    name: String,
    old: Option<String>,
    new: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Batch {
    id: Uuid,
    folder: Option<PathBuf>,
    #[serde(default)]
    marked: bool,
    #[serde(default)]
    staged: bool,
    files: Vec<Change>,
}

impl Batch {
    pub(super) fn new(folder: Option<PathBuf>) -> Self {
        Self {
            id: Uuid::new_v4(),
            marked: folder.is_some(),
            staged: true,
            folder,
            files: Vec::new(),
        }
    }

    // Before publication every destination has its own .new file. The
    // marker separates a crash during staging from a successful rename.
    fn ready(&self, root: &Path) -> PathBuf {
        root.join(".grapho").join(format!("{}.ready", self.id))
    }

    // A disconnected mount can leave an empty directory at the same path.
    // Even an import containing only new files must roll back on the original
    // volume. Keep the marker from before the journal until after its removal.
    fn marker(&self) -> Option<PathBuf> {
        self.folder
            .as_ref()
            .filter(|_| self.marked && self.files.iter().any(|c| c.name != SPELLING_WORDS_FILE))
            .map(|dir| dir.join(format!(".grapho-{}.pending", self.id)))
    }

    async fn journal(&self, root: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        let marker = self.marker();
        if let Some(path) = &marker {
            write_new_data_file(path, self.id.as_bytes()).await?;
        }
        let result = write_data_file(&root.join(JOURNAL), &bytes).await;
        if result.is_err() {
            if let Some(path) = marker {
                let _ = fs::remove_file(path).await;
            }
        }
        result
    }

    async fn check_folder(&self, root: &Path, committed: bool) -> io::Result<()> {
        let Some(dir) = &self.folder else {
            return Ok(());
        };
        let missing = || {
            bad("Reconnect the original Space folder and restart Grapho to recover the transfer.")
        };
        if let Some(marker) = self.marker() {
            if inspect(&marker).await? != Some(digest(self.id.as_bytes())) {
                return Err(missing());
            }
        } else if !fs::metadata(dir).await.is_ok_and(|m| m.is_dir()) {
            return Err(missing());
        }
        // Older journals have no marker. Check the files required by the
        // selected index before removing any rollback copies. Preserve an
        // external edit by comparing hashes separately during cleanup.
        for (i, change) in self.files.iter().enumerate() {
            let expected = if committed { &change.new } else { &change.old };
            if expected.is_some() && change.name != SPELLING_WORDS_FILE {
                regular(&self.paths(root, i)?.0)
                    .await
                    .map_err(|_| missing())?;
            }
        }
        Ok(())
    }

    fn paths(&self, root: &Path, i: usize) -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        let name = &self.files[i].name;
        let dir = if name == SPELLING_WORDS_FILE {
            root
        } else {
            if !valid_filename(name, MARKDOWN_SUFFIX)
                && !valid_filename(name, DRAWING_SUFFIX)
                && !crate::extensions::json_suffix(name)
                    .is_some_and(|suffix| valid_filename(name, suffix))
                && markdown::attachment_owner(name).is_none()
            {
                return Err(invalid());
            }
            self.folder.as_deref().unwrap_or(root)
        };
        let base = format!(".grapho-{}-{i}", self.id);
        Ok((
            dir.join(name),
            dir.join(format!("{base}.new")),
            dir.join(format!("{base}.old")),
        ))
    }

    pub(super) async fn stage(
        &mut self,
        scratch: &Scratch,
        name: String,
        old: Option<String>,
        bytes: &[u8],
    ) -> io::Result<()> {
        let key = digest(bytes);
        if old.as_ref() == Some(&key) {
            return Ok(());
        }
        write_new_data_file(&scratch.0.join(self.files.len().to_string()), bytes).await?;
        self.files.push(Change {
            name,
            old,
            new: Some(key),
        });
        Ok(())
    }

    pub(super) fn obsolete(&mut self, name: String, old: String) {
        self.files.push(Change {
            name,
            old: Some(old),
            new: None,
        });
    }

    async fn publish(
        &self,
        root: &Path,
        scratch: &Scratch,
        index: &LibraryIndex,
    ) -> io::Result<()> {
        for (i, change) in self.files.iter().enumerate() {
            if change.new.is_none() {
                continue;
            }
            let (_, temp, _) = self.paths(root, i)?;
            let mut input = fs::File::open(scratch.0.join(i.to_string())).await?;
            let mut file = fs::File::create_new(&temp).await?;
            tokio::io::copy(&mut input, &mut file).await?;
            file.sync_all().await?;
            drop(file);
        }
        write_new_data_file(&self.ready(root), b"").await?;
        for (i, change) in self.files.iter().enumerate() {
            let (path, temp, undo) = self.paths(root, i)?;
            let Some(key) = &change.new else { continue };
            if hash_file(&temp).await? != *key {
                return Err(invalid());
            }
            if let Some(expected) = &change.old {
                let mut old = fs::File::open(&path).await?;
                let mut backup = fs::File::create_new(&undo).await?;
                tokio::io::copy(&mut old, &mut backup).await?;
                backup.sync_all().await?;
                drop(backup);
                drop(old);
                if hash_file(&undo).await? != *expected || hash_file(&path).await? != *expected {
                    return Err(bad("A file changed during apply. Review the Space again."));
                }
                // Rust's rename replaces a file atomically on Windows and Unix.
                fs::rename(temp, path).await?;
            } else {
                // A concurrent creator must win even after our last check.
                publish_new(&temp, &path).await?;
            }
        }
        for (i, c) in self.files.iter().enumerate() {
            let (path, _, _) = self.paths(root, i)?;
            if inspect(&path).await?.as_ref() != c.new.as_ref().or(c.old.as_ref()) {
                return Err(bad("A file changed during apply. Review the Space again."));
            }
        }
        write_data_file(&root.join(INDEX_FILE), &index_bytes(index)?).await
    }

    pub(super) async fn commit(
        &self,
        root: &Path,
        scratch: &Scratch,
        index: &mut LibraryIndex,
        new_space: bool,
    ) -> io::Result<()> {
        fs::create_dir_all(root.join(".grapho")).await?;
        if let Some(dir) = &self.folder {
            if new_space {
                fs::create_dir_all(dir).await?;
            } else if !fs::metadata(dir).await?.is_dir() {
                return Err(bad("The Space folder is unavailable. Reconnect it first."));
            }
        }
        if fs::try_exists(root.join(JOURNAL)).await? {
            return Err(bad("Restart Grapho to finish the previous Space transfer."));
        }
        // Check the whole write set before reserving any new name. In
        // particular a failed create must never un-link an existing file.
        for (i, c) in self.files.iter().enumerate() {
            let (path, _, _) = self.paths(root, i)?;
            if inspect(&path).await? != c.old {
                return Err(bad("A destination changed. Review the Space again."));
            }
        }
        index.last_transfer = Some(self.id);
        self.journal(root).await?;
        if let Err(e) = self.publish(root, scratch, index).await {
            self.finish(root, false).await?;
            return Err(e);
        }
        if let Err(e) = self.finish(root, true).await {
            eprintln!("Space committed. Restart to finish cleanup: {e}");
        }
        Ok(())
    }

    async fn rollback(&self, root: &Path) -> io::Result<()> {
        for (i, change) in self.files.iter().enumerate().rev() {
            if change.new.is_none() {
                continue;
            }
            let (path, temp, undo) = self.paths(root, i)?;
            if inspect(&path).await? != change.new {
                continue;
            }
            // A concurrent creator can win even with byte-identical data.
            // A successful replacement consumes the temporary name.
            if change.old.is_some() {
                if fs::try_exists(&temp).await? {
                    continue;
                }
                if inspect(&undo).await? != change.old {
                    return Err(bad("Cannot recover the Space. Keep the transaction files and restore the backup."));
                }
                fs::rename(&undo, path).await?;
            } else if published_new(&temp, &path).await? {
                fs::remove_file(path).await?;
            }
        }
        Ok(())
    }

    async fn finish(&self, root: &Path, committed: bool) -> io::Result<()> {
        self.check_folder(root, committed).await?;
        if !committed && (!self.staged || fs::try_exists(self.ready(root)).await?) {
            self.rollback(root).await?;
        }
        // A restart during cleanup must never re-interpret a discarded
        // staging file as a successful publish.
        if self.staged {
            remove_if_present(&self.ready(root)).await?;
        }
        for (i, change) in self.files.iter().enumerate().rev() {
            let (path, temp, undo) = self.paths(root, i)?;
            if committed && change.new.is_none() && inspect(&path).await? == change.old {
                fs::remove_file(path).await?;
            }
            remove_if_present(&temp).await?;
            remove_if_present(&undo).await?;
        }
        let marker = self.marker();
        if let Some(path) = &marker {
            if inspect(path).await? != Some(digest(self.id.as_bytes())) {
                return Err(bad(
                    "Reconnect the original Space folder and restart Grapho to finish cleanup.",
                ));
            }
        }
        fs::remove_file(root.join(JOURNAL)).await?;
        if let Some(path) = marker {
            let _ = fs::remove_file(path).await;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
async fn publish_new(temp: &Path, path: &Path) -> io::Result<()> {
    fs::hard_link(temp, path).await
}

// On Unix the temporary name stays linked until cleanup. Require both
// names to identify the same file, including for a pre-staging journal.
#[cfg(unix)]
async fn published_new(temp: &Path, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let a = match fs::symlink_metadata(temp).await {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    let b = fs::symlink_metadata(path).await?;
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

#[cfg(not(unix))]
async fn published_new(temp: &Path, _path: &Path) -> io::Result<bool> {
    Ok(!fs::try_exists(temp).await?)
}

// Some Windows project folders allow regular files but forbid hard links.
// MoveFileW is a same-directory rename that fails if the name now exists.
#[cfg(windows)]
async fn publish_new(temp: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(src: *const u16, dst: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    // A UUID plus the image digest can take an ordinary Space past MAX_PATH.
    // Unlike Rust's filesystem functions, MoveFileW needs a verbatim path
    // here. Resolve only the common parent, never a competing destination.
    let (src, dst) = if path.as_os_str().len().max(temp.as_os_str().len()) >= 260 {
        let parent = fs::canonicalize(path.parent().ok_or_else(invalid)?).await?;
        (
            wide(&parent.join(temp.file_name().ok_or_else(invalid)?)),
            wide(&parent.join(path.file_name().ok_or_else(invalid)?)),
        )
    } else {
        (wide(temp), wide(path))
    };
    tokio::task::spawn_blocking(move || {
        // SAFETY: both UTF-16 buffers are NUL terminated and live through the call.
        if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
    .await?
}

async fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path).await {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(crate) async fn recover(root: &Path) -> Result<(), StoreError> {
    let path = root.join(JOURNAL);
    if fs::try_exists(&path).await? {
        regular(&path).await?;
        let batch: Batch =
            serde_json::from_slice(&fs::read(path).await?).map_err(io::Error::from)?;
        let committed = read_index(root).await?.last_transfer == Some(batch.id);
        batch.finish(root, committed).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn publish_long_attachment_paths_without_replacing_another_file() {
        let root = Scratch::new().await.unwrap();
        let dir = root.0.join("notes".repeat(32));
        fs::create_dir(&dir).await.unwrap();
        let temp = dir.join(".grapho-new");
        let path = dir.join(format!("{}-{}.png", Uuid::new_v4(), digest(b"image")));
        fs::write(&temp, b"image").await.unwrap();
        publish_new(&temp, &path).await.unwrap();
        fs::write(&temp, b"second").await.unwrap();
        assert_eq!(
            publish_new(&temp, &path).await.unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(path).await.unwrap(), b"image");
        assert_eq!(fs::read(temp).await.unwrap(), b"second");
    }

    #[tokio::test]
    async fn a_crash_before_publication_or_during_cleanup_never_claims_a_new_file() {
        let root = Scratch::new().await.unwrap();
        let scratch = Scratch::new().await.unwrap();
        fs::create_dir(root.0.join(".grapho")).await.unwrap();
        let mut batch = Batch::new(None);
        for name in ["Partial.md", "External.md"] {
            batch.stage(&scratch, name.into(), None, b"").await.unwrap();
        }
        batch.journal(&root.0).await.unwrap();
        let (_, temp, _) = batch.paths(&root.0, 0).unwrap();
        fs::write(&temp, b"partial").await.unwrap();
        fs::write(root.0.join("External.md"), b"").await.unwrap();
        for _ in 0..2 {
            recover(&root.0).await.unwrap();
            assert!(!temp.exists() && !root.0.join(JOURNAL).exists());
            assert!(!root.0.join("Partial.md").exists());
            assert_eq!(fs::read(root.0.join("External.md")).await.unwrap(), b"");
        }
    }

    #[tokio::test]
    async fn rollback_preserves_an_identical_file_created_during_publication() {
        for replacement in [false, true] {
            let root = Scratch::new().await.unwrap();
            let scratch = Scratch::new().await.unwrap();
            fs::create_dir(root.0.join(".grapho")).await.unwrap();
            let mut batch = Batch::new(None);
            batch
                .stage(&scratch, "First.md".into(), None, b"first")
                .await
                .unwrap();
            let old = replacement.then(|| digest(b"old"));
            batch
                .stage(&scratch, "Race.md".into(), old, b"same")
                .await
                .unwrap();
            batch
                .stage(&scratch, "Later.md".into(), None, b"later")
                .await
                .unwrap();
            let index = LibraryIndex::default();
            fs::write(root.0.join(INDEX_FILE), index_bytes(&index).unwrap())
                .await
                .unwrap();
            if replacement {
                fs::write(root.0.join("Race.md"), b"old").await.unwrap();
            }
            batch.journal(&root.0).await.unwrap();
            // After the initial check a different writer claims the name,
            // for example by creating the same empty Markdown document.
            fs::write(root.0.join("Race.md"), b"same").await.unwrap();
            fs::write(root.0.join("Later.md"), b"later").await.unwrap();
            assert!(batch.publish(&root.0, &scratch, &index).await.is_err());
            assert!(root.0.join("First.md").exists());
            recover(&root.0).await.unwrap();
            assert!(!root.0.join("First.md").exists());
            assert_eq!(fs::read(root.0.join("Race.md")).await.unwrap(), b"same");
            assert_eq!(fs::read(root.0.join("Later.md")).await.unwrap(), b"later");
            assert!(!root.0.join(JOURNAL).exists());
            assert!(!batch.ready(&root.0).exists());
        }
    }

    #[tokio::test]
    async fn recovery_waits_for_the_original_mount_and_preserves_later_edits() {
        for committed in [false, true] {
            let root = Scratch::new().await.unwrap();
            let live = root.0.join("mount");
            let detached = root.0.join("detached");
            fs::create_dir(&live).await.unwrap();
            fs::create_dir(root.0.join(".grapho")).await.unwrap();
            let mut batch = Batch::new(Some(live.clone()));
            let scratch = Scratch::new().await.unwrap();
            for name in ["New.md", "Edited.md"] {
                batch
                    .stage(&scratch, name.into(), None, b"added")
                    .await
                    .unwrap();
                let (path, temp, _) = batch.paths(&root.0, batch.files.len() - 1).unwrap();
                fs::write(&temp, b"added").await.unwrap();
                publish_new(&temp, &path).await.unwrap();
            }
            if committed {
                for name in ["Old.md", "Keep.md"] {
                    batch.obsolete(name.into(), digest(b"obsolete"));
                    fs::write(live.join(name), b"obsolete").await.unwrap();
                }
                fs::write(live.join("Keep.md"), b"external").await.unwrap();
            }
            fs::write(live.join("Edited.md"), b"external")
                .await
                .unwrap();
            let index = LibraryIndex {
                last_transfer: committed.then_some(batch.id),
                ..Default::default()
            };
            fs::write(root.0.join(INDEX_FILE), index_bytes(&index).unwrap())
                .await
                .unwrap();
            batch.journal(&root.0).await.unwrap();
            fs::write(batch.ready(&root.0), b"").await.unwrap();
            fs::rename(&live, &detached).await.unwrap();
            assert!(recover(&root.0).await.is_err());
            assert!(root.0.join(JOURNAL).exists() && !live.exists());
            fs::create_dir(&live).await.unwrap();
            assert!(recover(&root.0).await.is_err());
            assert!(root.0.join(JOURNAL).exists());
            fs::remove_dir(&live).await.unwrap();
            fs::rename(&detached, &live).await.unwrap();
            recover(&root.0).await.unwrap();
            assert_eq!(live.join("New.md").exists(), committed);
            assert_eq!(fs::read(live.join("Edited.md")).await.unwrap(), b"external");
            if committed {
                assert!(!live.join("Old.md").exists());
                assert_eq!(fs::read(live.join("Keep.md")).await.unwrap(), b"external");
            }
            assert!(!root.0.join(JOURNAL).exists() && !batch.marker().unwrap().exists());
        }
    }

    #[tokio::test]
    async fn restart_on_either_side_of_commit_recovers_only_the_affected_files() {
        for committed in [false, true] {
            let root = Scratch::new().await.unwrap();
            let live = Scratch::new().await.unwrap();
            let batch = Batch {
                id: Uuid::new_v4(),
                folder: Some(live.0.clone()),
                marked: false,
                staged: false,
                files: vec![
                    Change {
                        name: "Old.md".into(),
                        old: Some(digest(b"before")),
                        new: Some(digest(b"after")),
                    },
                    Change {
                        name: "New.md".into(),
                        old: None,
                        new: Some(digest(b"added")),
                    },
                    Change {
                        name: "Moved.md".into(),
                        old: Some(digest(b"obsolete")),
                        new: None,
                    },
                ],
            };
            let index = LibraryIndex {
                last_transfer: committed.then_some(batch.id),
                ..Default::default()
            };
            fs::create_dir(root.0.join(".grapho")).await.unwrap();
            fs::write(root.0.join(INDEX_FILE), index_bytes(&index).unwrap())
                .await
                .unwrap();
            fs::write(root.0.join(JOURNAL), serde_json::to_vec(&batch).unwrap())
                .await
                .unwrap();
            let (body, _, undo) = batch.paths(&root.0, 0).unwrap();
            fs::write(&body, b"after").await.unwrap();
            fs::write(&undo, b"before").await.unwrap();
            let (path, temp, _) = batch.paths(&root.0, 1).unwrap();
            fs::write(&temp, b"added").await.unwrap();
            publish_new(&temp, &path).await.unwrap();
            fs::write(live.0.join("Moved.md"), b"obsolete")
                .await
                .unwrap();
            fs::write(live.0.join("sentinel"), b"untouched")
                .await
                .unwrap();
            let detached = root.0.join("detached");
            fs::rename(&live.0, &detached).await.unwrap();
            fs::create_dir(&live.0).await.unwrap();
            assert!(recover(&root.0).await.is_err());
            assert!(root.0.join(JOURNAL).exists());
            fs::remove_dir(&live.0).await.unwrap();
            fs::rename(detached, &live.0).await.unwrap();
            Store::load(root.0.clone()).await.unwrap();
            assert_eq!(
                fs::read_to_string(body).await.unwrap(),
                if committed { "after" } else { "before" }
            );
            assert_eq!(live.0.join("New.md").exists(), committed);
            assert_eq!(live.0.join("Moved.md").exists(), !committed);
            assert_eq!(
                fs::read(live.0.join("sentinel")).await.unwrap(),
                b"untouched"
            );
            assert!(!undo.exists() && !root.0.join(JOURNAL).exists());
        }
    }
}
