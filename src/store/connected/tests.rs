use super::*;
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
