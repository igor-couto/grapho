use super::*;
use crate::store::history::tests::{dialogue, save_dialogue};
use serde_json::json;

struct Library(PathBuf);

impl Library {
    async fn create() -> (Self, Store, Uuid) {
        let root = Self(std::env::temp_dir().join(format!("grapho-scan-{}", Uuid::new_v4())));
        let store = root.load().await;
        store
            .save_space(
                None,
                Space {
                    name: "Project".into(),
                    folder: Some(root.project()),
                    watch: false,
                },
                false,
            )
            .await
            .unwrap();
        let space = store.spaces().await[0].0;
        (root, store, space)
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    async fn load(&self) -> Store {
        Store::load(self.0.join("library")).await.unwrap()
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn adoption_rechecks_an_empty_destination_and_preserves_its_folder() {
    let (root, store, old) = Library::create().await;
    let new = Uuid::new_v4();
    assert!(store.check_adoption(old, old).await.is_err());
    store.check_adoption(old, new).await.unwrap();
    let draft = root.project().join("not indexed.md");
    fs::write(&draft, "Important").await.unwrap();
    assert!(store.adopt_space_id(old, new).await.is_err());
    fs::remove_file(draft).await.unwrap();
    let suffix = crate::extensions::suffix("dialogue").unwrap();
    let conversation = root.project().join(format!("Ada{suffix}"));
    fs::write(&conversation, dialogue("Hello")).await.unwrap();
    assert!(store.adopt_space_id(old, new).await.is_err());
    fs::remove_file(conversation).await.unwrap();
    store.adopt_space_id(old, new).await.unwrap();
    let store = root.load().await;
    let spaces = store.spaces().await;
    assert_eq!(spaces.len(), 1);
    assert_eq!(spaces[0].0, new);
    assert_eq!(spaces[0].1.folder.as_ref(), Some(&root.project()));
    assert!(store.adopt_space_id(old, new).await.is_err());
    store
        .add_spelling_word(Some(new), "Grapho".into())
        .await
        .unwrap();
    assert!(store.check_adoption(new, old).await.is_err());
}

#[tokio::test]
async fn notifications_follow_local_commits_in_selected_spaces_only() {
    let (_root, store, space) = Library::create().await;
    let mut changes = store.subscribe_changes();
    let id = store.create_in_space(Some(space)).await.unwrap().id;
    store.set_connected_spaces([space]).await;
    store.create().await.unwrap();
    assert!(changes.try_recv().is_err());
    store
        .update(id, Some("Notes".into()), None, None)
        .await
        .unwrap();
    assert_eq!(changes.try_recv().unwrap(), space);
    store.delete(id).await.unwrap();
    assert_eq!(changes.try_recv().unwrap(), space);
    assert!(store.adopt_space_id(space, Uuid::new_v4()).await.is_err());
    store.restore(id).await.unwrap();
    assert_eq!(changes.try_recv().unwrap(), space);
    store.set_connected_spaces([]).await;
    store
        .add_spelling_word(Some(space), "Grapho".into())
        .await
        .unwrap();
    assert!(changes.try_recv().is_err());
}

#[tokio::test]
async fn discovery_respects_watch_and_never_adopts_an_ambiguous_rename() {
    let (root, store, space) = Library::create().await;
    store.set_connected_spaces([space]).await;
    let folder = root.project();
    fs::create_dir(folder.join(".grapho")).await.unwrap();
    for file in [
        "new.md",
        ".grapho/internal.md",
        ".grapho-1-0.new",
        "~draft.md",
        "draft.tmp.md",
    ] {
        fs::write(folder.join(file), "New").await.unwrap();
    }
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    store.set_space_watch(space, true).await.unwrap();
    let docs = store.scan_connected(space).await.unwrap();
    assert_eq!(docs.len(), 1);
    let id = docs[0];
    let file = folder.join("new.md");
    let modified = fs::metadata(&file).await.unwrap().modified().unwrap();
    fs::write(&file, "Old").await.unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert_eq!(store.get(id).await.unwrap().source(), "Old");
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    let renamed = folder.join("renamed.md");
    fs::rename(&file, &renamed).await.unwrap();
    assert!(store
        .scan_connected(space)
        .await
        .unwrap_err()
        .to_string()
        .contains("new.md"));
    store.forget_watch_clock(space).await;
    assert!(store.refresh_watched_spaces().await.is_empty());
    fs::rename(renamed, file).await.unwrap();
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    assert_eq!(store.list().await.len(), 1);
    assert!(store.list_deleted().await.is_empty());
}

#[tokio::test]
async fn an_offline_edit_survives_unavailable_startup_and_reconnection() {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    store
        .save_board(id, "# Board\n## Queue\n- A\n".into(), Some(Some(space)), "")
        .await
        .unwrap();
    drop(store);
    let detached = root.0.join("detached");
    fs::rename(root.project(), &detached).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert!(matches!(
        store.scan_connected(space).await,
        Err(StoreError::UnavailableSpace)
    ));
    assert!(!root.project().exists());
    let changed = "# Board\n## Queue\n- B\n";
    fs::write(detached.join("Board.md"), changed).await.unwrap();
    fs::rename(detached, root.project()).await.unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert_eq!(store.get(id).await.unwrap().source(), changed);
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    assert!(store.list_deleted().await.is_empty());
}

#[tokio::test]
async fn connected_dialogue_edits_check_bytes_and_preserve_the_last_valid_version() {
    let (root, store, space) = Library::create().await;
    store.set_connected_spaces([space]).await;
    let id = Uuid::new_v4();
    let old = save_dialogue(&store, id, Some(space), "Old").await;
    let stale = old.file_revision().unwrap();
    let file = root.project().join(format!("Ada{}", old.body_suffix()));
    assert!(store.scan_connected(space).await.unwrap().is_empty());

    // A copy tool can preserve both size and modification time.
    let modified = fs::metadata(&file).await.unwrap().modified().unwrap();
    let changed = dialogue("New");
    fs::write(&file, &changed).await.unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert_eq!(store.open(id).await.unwrap().unwrap().source(), changed);
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    assert!(matches!(
        store
            .save_extension(id, "dialogue", "Ada", dialogue("Stale"), None, Some(&stale))
            .await,
        Err(StoreError::FileChanged)
    ));
    assert_eq!(fs::read_to_string(&file).await.unwrap(), changed);

    fs::write(&file, "{").await.unwrap();
    assert!(store.scan_connected(space).await.is_err());
    assert!(store.backup_snapshot(None).await.is_err());
    assert!(store.move_document(id, None).await.is_err());
    assert_eq!(store.get(id).await.unwrap().source(), changed);
    assert_eq!(fs::read_to_string(&file).await.unwrap(), "{");

    fs::File::create(&file)
        .await
        .unwrap()
        .set_len(extension::MAX_BYTES as u64 + 1)
        .await
        .unwrap();
    assert!(matches!(
        store.open(id).await,
        Err(StoreError::InvalidExtension(_))
    ));
    assert!(matches!(
        store.scan_connected(space).await,
        Err(StoreError::InvalidExtension(_))
    ));
}

#[tokio::test]
async fn incomplete_dialogue_on_restart_does_not_hide_its_space_or_publish_a_blank_page() {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    let saved = save_dialogue(&store, id, Some(space), "Old").await;
    let other = store.create_in_space(Some(space)).await.unwrap();
    let file = root.project().join(format!("Ada{}", saved.body_suffix()));
    drop(store);

    fs::write(&file, "{").await.unwrap();
    let store = root.load().await;
    assert!(store.spaces().await[0].2);
    let list = store.list().await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, other.id);
    assert!(store.open(id).await.is_err());
    assert!(store.search("Ada", None).await.is_empty());

    fs::write(&file, dialogue("Restored")).await.unwrap();
    let list = store.list().await;
    let current = list.iter().find(|doc| doc.id == id).unwrap();
    assert_eq!(current.extension.as_deref(), Some("dialogue"));
    let loaded = store.open(id).await.unwrap().unwrap();
    assert_eq!(loaded.source(), dialogue("Restored"));
    assert_ne!(saved.file_revision(), loaded.file_revision());
}

#[tokio::test]
async fn moving_a_space_reconciles_dialogue_edits_and_preserves_filename_collisions() {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    let doc = save_dialogue(&store, id, Some(space), "First").await;
    let name = format!("Ada{}", doc.body_suffix());
    let file = root.project().join(&name);
    let occupied = root.0.join("library").join(&name);
    fs::write(&occupied, "Unrelated").await.unwrap();
    let general_folder = || Space {
        name: "Project".into(),
        folder: None,
        watch: false,
    };
    fs::write(&file, "{}").await.unwrap();
    assert!(store
        .save_space(Some(space), general_folder(), false)
        .await
        .is_err());
    let edited = dialogue("Outside edit");
    fs::write(&file, &edited).await.unwrap();
    store
        .save_space(Some(space), general_folder(), false)
        .await
        .unwrap();
    assert_eq!(store.open(id).await.unwrap().unwrap().source(), edited);
    assert_eq!(fs::read_to_string(&file).await.unwrap(), edited);
    assert_eq!(fs::read_to_string(&occupied).await.unwrap(), "Unrelated");
    let moved = root
        .0
        .join("library")
        .join(format!("Ada (2){}", doc.body_suffix()));
    assert_eq!(fs::read_to_string(&moved).await.unwrap(), edited);
    drop(store);

    let store = root.load().await;
    assert_eq!(
        store.search("outside edit", Some(Some(space))).await.len(),
        1
    );
    let mut dedicated = general_folder();
    dedicated.folder = Some(root.project());
    store
        .save_space(Some(space), dedicated, false)
        .await
        .unwrap();
    assert!(!moved.exists());
    let moved_again = store.move_document(id, None).await.unwrap().unwrap();
    assert_eq!(moved_again.source(), edited);
    assert_eq!(moved_again.space_id, None);
    assert_eq!(fs::read_to_string(moved).await.unwrap(), edited);
    assert_eq!(fs::read_to_string(file).await.unwrap(), edited);
}

#[tokio::test]
async fn dialogue_mirrors_use_managed_names_and_reopen_without_the_space_folder() {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    let doc = save_dialogue(&store, id, Some(space), "Hello").await;
    let name = format!("{id}{}", doc.body_suffix());
    let snapshot = store.backup_snapshot(None).await.unwrap();
    assert_eq!(managed_file_id(&name), Some(id));
    assert_eq!(snapshot.files[&name], doc.source().as_bytes());
    let backup = root.0.join("mirror");
    fs::create_dir(&backup).await.unwrap();
    fs::write(backup.join(INDEX_FILE), snapshot.index_bytes(None).unwrap())
        .await
        .unwrap();
    fs::write(backup.join(&name), &snapshot.files[&name])
        .await
        .unwrap();
    let restored = Store::load(backup).await.unwrap();
    assert!(restored.spaces().await[0].1.folder.is_none());
    assert_eq!(
        restored.open(id).await.unwrap().unwrap().source(),
        doc.source()
    );
    store.delete(id).await.unwrap();
    let removal = store
        .backup_snapshot(Some(&HashSet::from([id])))
        .await
        .unwrap();
    assert!(removal.obsolete(&name));
    assert!(!removal.obsolete("ada_whitley.json"));
}

#[tokio::test]
async fn changed_drawing_rejects_stale_saves_and_invalid_external_scenes() {
    let (root, store, space) = Library::create().await;
    store.set_connected_spaces([space]).await;
    let id = Uuid::new_v4();
    let scene = json!({"version":19,"elements":[]});
    let draft = || serde_json::from_value(scene.clone()).unwrap();
    let (_, stale) = store
        .save_drawing(id, "Plan", draft(), Some(Some(space)), None)
        .await
        .unwrap()
        .unwrap();
    let file = root.project().join("Plan.drawing.json");
    let changed = json!({"version":19,"elements":[],"background":"grid"}).to_string();
    fs::write(&file, &changed).await.unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert!(matches!(
        store
            .save_drawing(id, "Plan", draft(), None, Some(&stale))
            .await,
        Err(StoreError::FileChanged)
    ));
    fs::write(&file, "not a scene").await.unwrap();
    assert!(matches!(
        store.scan_connected(space).await,
        Err(StoreError::InvalidDrawing)
    ));
    assert_eq!(store.get(id).await.unwrap().source(), changed);
    assert_eq!(fs::read_to_string(file).await.unwrap(), "not a scene");
}

#[tokio::test]
async fn an_offline_scene_change_invalidates_an_editor_left_open_across_restart() {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    let draft = || serde_json::from_value(json!({"version":19,"elements":[]})).unwrap();
    let (_, stale) = store
        .save_drawing(id, "Plan", draft(), Some(Some(space)), None)
        .await
        .unwrap()
        .unwrap();
    drop(store);
    let file = root.project().join("Plan.drawing.json");
    let changed = json!({"version":19,"elements":[],"background":"ruled"}).to_string();
    fs::write(&file, &changed).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    let current = store.get(id).await.unwrap().file_revision().unwrap();
    assert_ne!(current, stale);
    assert!(matches!(
        store
            .save_drawing(id, "Plan", draft(), None, Some(&stale))
            .await,
        Err(StoreError::FileChanged)
    ));
    assert_eq!(fs::read_to_string(&file).await.unwrap(), changed);
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    drop(store);
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    assert_eq!(store.get(id).await.unwrap().file_revision(), Some(current));
}

#[tokio::test]
async fn restart_preserves_a_missing_body_and_checks_referenced_assets_before_exchange() {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    store
        .save_draft_in_space(
            id,
            Some("Notes".into()),
            Some(r#"<p>Before</p><img src="data:image/png;base64,AA==">"#.into()),
            None,
            Some(space),
        )
        .await
        .unwrap();
    let asset = store.state.read().await.index.documents[&id]
        .images
        .keys()
        .next()
        .unwrap()
        .clone();
    let image = root.project().join(&asset);
    let other = Uuid::new_v4();
    store
        .save_draft_in_space(
            other,
            Some("Other".into()),
            Some("<p>Saved</p>".into()),
            None,
            Some(space),
        )
        .await
        .unwrap();
    drop(store);

    let text = root.project().join("Notes.md");
    let next = fs::read_to_string(&text)
        .await
        .unwrap()
        .replace("Before", "After");
    fs::write(&text, &next).await.unwrap();
    fs::remove_file(&image).await.unwrap();
    let missing = root.project().join("Other.md");
    fs::remove_file(&missing).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert!(store.scan_connected(space).await.is_err());
    assert!(!missing.exists());
    fs::write(&missing, "").await.unwrap();
    assert!(store
        .scan_connected(space)
        .await
        .unwrap_err()
        .to_string()
        .contains(&asset));
    fs::write(&image, [1]).await.unwrap();
    assert!(store
        .scan_connected(space)
        .await
        .unwrap_err()
        .to_string()
        .contains("replaced"));
    fs::write(&image, [0]).await.unwrap();
    let observed: HashSet<_> = store
        .scan_connected(space)
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(observed, HashSet::from([id, other]));
    assert_eq!(store.get(id).await.unwrap().source(), next);
    assert_eq!(store.get(other).await.unwrap().source(), "");
    assert_eq!(
        store
            .sync_summary(space, "https://example.test")
            .await
            .unwrap()
            .heads
            .len(),
        2
    );
    assert!(store.scan_connected(space).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_editor_left_open_cannot_overwrite_an_offline_drawing_before_the_first_scan() {
    check_drawing_before_scan(false).await;
    check_drawing_before_scan(true).await;
}

async fn check_drawing_before_scan(block_index: bool) {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    let scene = |background| {
        serde_json::from_value(json!({"version":19,"elements":[],"background":background})).unwrap()
    };
    let (_, stale) = store
        .save_drawing(id, "Plan", scene("grid"), Some(Some(space)), None)
        .await
        .unwrap()
        .unwrap();
    drop(store);

    let file = root.project().join("Plan.drawing.json");
    let changed = json!({"version":19,"elements":[],"background":"ruled"}).to_string();
    fs::write(&file, &changed).await.unwrap();
    let blocked = root.0.join("library/.metadata.json.tmp");
    if block_index {
        fs::create_dir(&blocked).await.unwrap();
    }
    let store = root.load().await;
    if block_index {
        fs::remove_dir(blocked).await.unwrap();
    }
    store.set_connected_spaces([space]).await;
    // The worker can be paused or still waiting for its first exchange.
    let save = store
        .save_drawing(id, "Plan", scene("dots"), None, Some(&stale))
        .await;
    assert!(matches!(save, Err(StoreError::FileChanged)), "{save:?}");
    assert_eq!(fs::read_to_string(&file).await.unwrap(), changed);
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert_eq!(store.get(id).await.unwrap().source(), changed);
}

#[tokio::test]
async fn an_unversioned_drawing_still_rejects_a_stale_tab_after_restart() {
    let (root, store, space) = Library::create().await;
    drop(store);
    let id = Uuid::new_v4();
    let path = root.0.join("library").join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).await.unwrap()).unwrap();
    index["documents"][id.to_string()] = json!({
        "title":"Plan", "filename":"Plan.drawing.json", "space_id":space,
        "created_at":1, "updated_at":2, "drawing":true
    });
    fs::write(&path, serde_json::to_vec(&index).unwrap())
        .await
        .unwrap();
    let file = root.project().join("Plan.drawing.json");
    let scene = |background| json!({"version":19,"elements":[],"background":background});
    fs::write(&file, scene("grid").to_string()).await.unwrap();
    let store = root.load().await;
    let original = store.get(id).await.unwrap();
    assert!(original.timeline.is_none());
    let stale = original.file_revision().unwrap();
    drop(store);
    let changed = scene("ruled").to_string();
    fs::write(&file, &changed).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    let save = store
        .save_drawing(
            id,
            "Plan",
            serde_json::from_value(scene("dots")).unwrap(),
            None,
            Some(&stale),
        )
        .await;
    assert!(matches!(save, Err(StoreError::FileChanged)), "{save:?}");
    assert_eq!(fs::read_to_string(&file).await.unwrap(), changed);
    let current = store.get(id).await.unwrap().file_revision().unwrap();
    store
        .save_drawing(
            id,
            "Plan",
            serde_json::from_value(scene("dots")).unwrap(),
            None,
            Some(&current),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(store.get(id).await.unwrap().timeline.is_some());
}

#[tokio::test]
async fn recovering_an_unversioned_missing_file_never_records_a_blank_placeholder() {
    let (root, store, space) = Library::create().await;
    let neighbor = store.create_in_space(Some(space)).await.unwrap();
    drop(store);
    // Simulate an index written before version history, with one file
    // temporarily absent at startup but another body keeping the Space online.
    let id = Uuid::new_v4();
    let path = root.0.join("library").join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).await.unwrap()).unwrap();
    index["documents"][id.to_string()] = json!({
        "title":"Notes", "filename":"Notes.md", "space_id":space,
        "created_at":1, "updated_at":2
    });
    fs::write(&path, serde_json::to_vec(&index).unwrap())
        .await
        .unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert!(store.scan_connected(space).await.is_err());
    assert!(store.get(neighbor.id).await.is_some());
    fs::write(root.project().join("Notes.md"), "Recovered")
        .await
        .unwrap();
    store.scan_connected(space).await.unwrap();
    store
        .sync_summary(space, "https://example.test")
        .await
        .unwrap();
    let listing = serde_json::to_value(store.versions(id).await.unwrap().unwrap()).unwrap();
    assert_eq!(listing["entries"].as_array().unwrap().len(), 1);
    assert_eq!(listing["entries"][0]["reason"], "Baseline");
    assert_eq!(store.get(id).await.unwrap().source(), "Recovered");
}

async fn notes_with_picture() -> (Library, Store, Uuid, Uuid, PathBuf) {
    let (root, store, space) = Library::create().await;
    let id = Uuid::new_v4();
    store
        .save_draft_in_space(
            id,
            Some("Notes".into()),
            Some(r#"<p>Before</p><img src="data:image/png;base64,AA==">"#.into()),
            None,
            Some(space),
        )
        .await
        .unwrap();
    store.set_connected_spaces([space]).await;
    let asset = root.project().join(
        store.state.read().await.index.documents[&id]
            .images
            .keys()
            .next()
            .unwrap(),
    );
    store.scan_connected(space).await.unwrap();
    (root, store, space, id, asset)
}

async fn assert_picture_in_history(store: &Store, space: Uuid, id: Uuid, hash: &str) {
    let delta = store
        .sync_delta(space, "https://example.test", &[id])
        .await
        .unwrap();
    assert_eq!(fs::read(delta.object(hash).unwrap()).await.unwrap(), [0]);
    assert_eq!(store.get(id).await.unwrap().source(), "No picture");
}

#[tokio::test]
async fn externally_removed_image_references_stop_requiring_the_old_live_asset() {
    let (root, store, space, id, asset) = notes_with_picture().await;
    let hash = history::portable::hash_file(&asset).await.unwrap();
    let before = store
        .sync_summary(space, "https://example.test")
        .await
        .unwrap();
    fs::write(root.project().join("Notes.md"), "No picture")
        .await
        .unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    let after = store
        .sync_summary(space, "https://example.test")
        .await
        .unwrap();
    assert_ne!(before.heads, after.heads);
    // The old image survives in history. Removing the loose file must not
    // block future exchanges once the reference has already gone away.
    fs::remove_file(&asset).await.unwrap();
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    assert_picture_in_history(&store, space, id, &hash).await;
    assert!(!asset.exists());
}

#[tokio::test]
async fn removing_an_image_and_its_reference_requires_an_intact_historical_copy() {
    let (root, store, space, id, asset) = notes_with_picture().await;
    let hash = history::portable::hash_file(&asset).await.unwrap();
    let archived = root
        .0
        .join("library/.grapho/history")
        .join(id.to_string())
        .join(&hash);
    let index = root.0.join("library").join(INDEX_FILE);
    let before = fs::read(&index).await.unwrap();
    fs::write(root.project().join("Notes.md"), "No picture")
        .await
        .unwrap();
    fs::remove_file(&asset).await.unwrap();
    fs::write(&archived, [1]).await.unwrap();
    assert!(store.scan_connected(space).await.is_err());
    assert_eq!(fs::read(&index).await.unwrap(), before);
    fs::write(archived, [0]).await.unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    drop(store);
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert!(store.scan_connected(space).await.unwrap().is_empty());
    assert_picture_in_history(&store, space, id, &hash).await;
}

#[tokio::test]
async fn reconnecting_after_an_offline_image_removal_preserves_the_original_version() {
    let (root, store, space, id, asset) = notes_with_picture().await;
    let hash = history::portable::hash_file(&asset).await.unwrap();
    drop(store);
    let detached = root.0.join("detached");
    fs::rename(root.project(), &detached).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    fs::remove_file(detached.join(asset.file_name().unwrap()))
        .await
        .unwrap();
    fs::write(detached.join("Notes.md"), "No picture")
        .await
        .unwrap();
    fs::rename(detached, root.project()).await.unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert_picture_in_history(&store, space, id, &hash).await;
}

#[tokio::test]
async fn unversioned_images_need_the_original_bytes_before_losing_their_reference() {
    let (root, store, space, id, asset) = notes_with_picture().await;
    let hash = history::portable::hash_file(&asset).await.unwrap();
    drop(store);
    let path = root.0.join("library").join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).await.unwrap()).unwrap();
    index["documents"][id.to_string()]
        .as_object_mut()
        .unwrap()
        .remove("timeline");
    let baseline = serde_json::to_vec(&index).unwrap();
    fs::write(&path, &baseline).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    fs::write(root.project().join("Notes.md"), "No picture")
        .await
        .unwrap();
    fs::remove_file(&asset).await.unwrap();
    assert!(store.scan_connected(space).await.is_err());
    fs::write(&asset, [1]).await.unwrap();
    assert!(matches!(
        store.scan_connected(space).await,
        Err(StoreError::FileChanged)
    ));
    assert_eq!(fs::read(&path).await.unwrap(), baseline);
    fs::write(&asset, [0]).await.unwrap();
    assert_eq!(store.scan_connected(space).await.unwrap(), [id]);
    assert_picture_in_history(&store, space, id, &hash).await;
    assert_eq!(fs::read(asset).await.unwrap(), [0]);
}

#[tokio::test]
async fn a_missing_deleted_duplicate_blocks_discovery_without_touching_its_namesake() {
    let (root, store, space) = Library::create().await;
    let original = Uuid::new_v4();
    let duplicate = Uuid::new_v4();
    for (id, body) in [(original, "Keep"), (duplicate, "Discard")] {
        store
            .save_draft_in_space(
                id,
                Some("Plot".into()),
                Some(format!("<p>{body}</p>")),
                None,
                Some(space),
            )
            .await
            .unwrap();
    }
    store.delete(duplicate).await.unwrap();
    store.set_space_watch(space, true).await.unwrap();
    drop(store);
    let plot = root.project().join("Plot.md");
    let deleted = root.project().join("Plot (2).md");
    let renamed = root.project().join("Unknown.md");
    let bytes = fs::read(&plot).await.unwrap();
    fs::rename(&deleted, &renamed).await.unwrap();
    let store = root.load().await;
    store.set_connected_spaces([space]).await;
    assert!(store
        .scan_connected(space)
        .await
        .unwrap_err()
        .to_string()
        .contains("Plot (2).md"));
    assert!(store.refresh_watched_spaces().await.is_empty());
    assert!(!deleted.exists());
    assert_eq!(fs::read(&plot).await.unwrap(), bytes);
    fs::rename(renamed, deleted).await.unwrap();
    store.scan_connected(space).await.unwrap();
    let summary = store
        .sync_summary(space, "https://example.test")
        .await
        .unwrap();
    assert_eq!(
        summary.heads.keys().copied().collect::<HashSet<_>>(),
        HashSet::from([original, duplicate])
    );
    assert_eq!(store.list().await[0].id, original);
    assert_eq!(store.list_deleted().await[0].id, duplicate);
    assert_eq!(fs::read(plot).await.unwrap(), bytes);
}
