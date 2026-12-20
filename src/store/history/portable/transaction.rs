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
    files: Vec<Change>,
}

impl Batch {
    pub(super) fn new(folder: Option<PathBuf>) -> Self {
        Self {
            id: Uuid::new_v4(),
            marked: folder.is_some(),
            folder,
            files: Vec::new(),
        }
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
            let (path, temp, undo) = self.paths(root, i)?;
            let Some(key) = &change.new else { continue };
            let mut input = fs::File::open(scratch.0.join(i.to_string())).await?;
            let mut file = fs::File::create_new(&temp).await?;
            tokio::io::copy(&mut input, &mut file).await?;
            file.sync_all().await?;
            drop(file);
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

    async fn finish(&self, root: &Path, committed: bool) -> io::Result<()> {
        self.check_folder(root, committed).await?;
        for (i, change) in self.files.iter().enumerate().rev() {
            let (path, temp, undo) = self.paths(root, i)?;
            if committed && change.new.is_none() {
                if inspect(&path).await? == change.old {
                    fs::remove_file(path).await?;
                }
            } else if !committed && change.new.is_some() && inspect(&path).await? == change.new {
                if change.old.is_some() {
                    if inspect(&undo).await? != change.old {
                        return Err(bad("Cannot recover the Space. Keep the transaction files and restore the backup."));
                    }
                    fs::rename(&undo, path).await?;
                } else {
                    fs::remove_file(path).await?;
                }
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
    let src = wide(temp);
    let dst = wide(path);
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
                fs::write(live.join(name), b"added").await.unwrap();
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
            fs::write(live.0.join("New.md"), b"added").await.unwrap();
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
