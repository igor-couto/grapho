use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

struct Library(PathBuf);
impl Library {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("grapho-history-{}", Uuid::new_v4())))
    }
    async fn load(&self) -> Store {
        Store::load(self.0.clone()).await.unwrap()
    }
    async fn at(&self, time: &Arc<AtomicU64>) -> Store {
        let clock = time.clone();
        let scheduler = Scheduler {
            clock: Arc::new(move || clock.load(Ordering::SeqCst)),
            ..Scheduler::default()
        };
        Store::load_with_scheduler(self.0.clone(), scheduler)
            .await
            .unwrap()
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn listing(store: &Store, id: Uuid) -> Listing {
    store.versions(id).await.unwrap().unwrap()
}

async fn edit(store: &Store, id: Uuid, value: &str) {
    store
        .update(id, None, Some(format!("<p>{value}</p>")), None)
        .await
        .unwrap()
        .unwrap();
}

async fn change(store: &Store, id: Uuid, action: Action) -> Listing {
    let token = listing(store, id).await.token;
    store
        .change_history(id, Change { token, action }, 0)
        .await
        .unwrap()
        .unwrap()
}

async fn restore_request(store: &Store, id: Uuid, version: Uuid) -> Change {
    let token = listing(store, id).await.token;
    let item = store
        .preview(id, Some(version), &token)
        .await
        .unwrap()
        .unwrap();
    Change {
        token,
        action: Action::Restore {
            version,
            filename: item.filename,
            collision: item.collision,
        },
    }
}

pub(in crate::store) fn dialogue(line: &str) -> String {
    json!({
        "version": 1, "filename": "ada_whitley.json", "profile": "generic", "draft": false,
        "data": {"version": 1, "entity": "Ada", "start": "greeting",
                 "nodes": [{"id": "greeting", "text": line, "choices": []}]}
    })
    .to_string()
}

pub(in crate::store) async fn save_dialogue(
    store: &Store,
    id: Uuid,
    space: Option<Uuid>,
    line: &str,
) -> Document {
    let revision = store.get(id).await.and_then(|doc| doc.file_revision());
    store
        .save_extension(
            id,
            "dialogue",
            "Ada",
            dialogue(line),
            space.map(Some),
            revision.as_deref(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn dialogue_restore_preserves_the_graph_and_checkpoints_unfinished_edits() {
    let root = Library::new();
    let store = root.load().await;
    let id = Uuid::new_v4();
    let graph = json!({
        "version": 1, "profile": "generic", "filename": "ada_whitley.json", "draft": false,
        "data": {"version": 2, "entity": "Ada", "start": "greeting", "nodes": [{
            "id": "greeting", "text": "Olá, viajante!", "position": {"x": 12, "y": -42},
            "choices": [{
                "id": "after-dark", "text": "After midnight?", "next": null,
                "when": {"all": [{"type": "trait", "trait": "Night Owl", "is": true}]},
                "effects": [{"type": "relationship", "state": "friend"}]
            }]
        }]}
    });
    let original = serde_json::to_string_pretty(&graph).unwrap();
    store
        .save_extension(id, "dialogue", "Ada", original.clone(), None, None)
        .await
        .unwrap();
    let first = listing(&store, id).await.entries[0].id;
    let changed = save_dialogue(&store, id, None, "Good evening.").await;
    let history = listing(&store, id).await;
    assert!(history.pending);
    let old = store
        .preview(id, Some(first), &history.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.kind, "extension");
    assert_eq!(old.extension.as_deref(), Some("dialogue"));
    assert_eq!(old.body.unwrap(), graph);
    assert!(old.text.unwrap().contains("Olá, viajante!"));
    assert!(old.markdown.is_none() && old.html.is_empty() && old.scene.is_none());
    assert_eq!(old.filename, history.filename);
    assert!(!old.collision);
    let request = restore_request(&store, id, first).await;
    let restored = store.change_history(id, request, 0).await.unwrap().unwrap();
    assert_eq!(restored.entries[0].restored_from, Some(first));
    assert_eq!(restored.entries[1].reason, "Before restore");
    assert_ne!(restored.revision, changed.file_revision());
    let saved = store
        .preview(id, Some(restored.entries[1].id), &restored.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.body.unwrap()["data"]["nodes"][0]["text"],
        "Good evening."
    );
    drop(store);
    let reopened = root.load().await.get(id).await.unwrap();
    assert_eq!(reopened.source(), original);
    assert_eq!(reopened.extension.unwrap().kind, "dialogue");
}

#[tokio::test]
async fn dialogue_external_edits_rotate_the_revision_on_restart() {
    let root = Library::new();
    let store = root.load().await;
    let id = Uuid::new_v4();
    save_dialogue(&store, id, None, "Good morning.").await;
    let first = listing(&store, id).await;
    drop(store);
    fs::write(root.0.join(&first.filename), dialogue("Good night."))
        .await
        .unwrap();
    let store = root.load().await;
    let after = listing(&store, id).await;
    assert_ne!(after.revision, first.revision);
    assert_eq!(after.entries[0].reason, "External edit");
    assert_eq!(after.entries[1].id, first.entries[0].id);
    assert_eq!(
        store.get(id).await.unwrap().source(),
        dialogue("Good night.")
    );
}

#[tokio::test]
async fn idle_and_continuous_deadlines_survive_closed_tabs_restarts_and_overlap() {
    let root = Library::new();
    let time = Arc::new(AtomicU64::new(0));
    let store = root.at(&time).await;
    let id = store.create().await.unwrap().id;
    edit(&store, id, "One").await;
    time.store(1000, Ordering::SeqCst);
    edit(&store, id, "Two").await;
    time.store(IDLE, Ordering::SeqCst);
    edit(&store, id, "Two").await; // identical saves cannot push out the deadline
    drop(store);
    time.store(IDLE + 999, Ordering::SeqCst);
    let store = root.at(&time).await;
    assert!(listing(&store, id).await.pending);
    time.store(IDLE + 1000, Ordering::SeqCst);
    store.state.write().await.run_due().await;
    assert_eq!(listing(&store, id).await.entries[0].reason, "Idle");
    assert_eq!(listing(&store, id).await.entries.len(), 2);
    let start = IDLE + 5000;
    for minute in 0..30 {
        time.store(start + minute * 60_000, Ordering::SeqCst);
        edit(&store, id, &minute.to_string()).await;
    }
    time.store(start + CONTINUOUS - 1, Ordering::SeqCst);
    store.state.write().await.run_due().await;
    assert_eq!(listing(&store, id).await.entries.len(), 2);
    time.store(start + CONTINUOUS, Ordering::SeqCst);
    edit(&store, id, "next interval").await;
    let current = listing(&store, id).await;
    assert_eq!(current.entries[0].reason, "Continuous editing");
    assert_eq!(current.entries.len(), 3);
    assert!(current.pending);
    for minute in 1..=25 {
        time.store(start + CONTINUOUS + minute * 60_000, Ordering::SeqCst);
        edit(&store, id, &minute.to_string()).await;
    }
    drop(store);
    time.store(start + 2 * CONTINUOUS, Ordering::SeqCst);
    let store = root.at(&time).await;
    store.state.write().await.run_due().await;
    assert_eq!(listing(&store, id).await.entries.len(), 4);
    assert!(!listing(&store, id).await.pending);
    edit(&store, id, "temporary").await;
    edit(&store, id, "25").await;
    assert!(!listing(&store, id).await.pending);
    for _ in 0..2 {
        change(
            &store,
            id,
            Action::Save {
                name: "Same bytes".into(),
            },
        )
        .await;
    }
    let current = listing(&store, id).await;
    assert_eq!(current.entries.len(), 6);
    assert_eq!(current.entries[0].snapshot, current.entries[1].snapshot);
    assert_ne!(current.entries[0].id, current.entries[1].id);
}

#[tokio::test]
async fn stale_concurrent_and_failed_restores_cannot_destroy_the_live_document() {
    let root = Library::new();
    let store = root.load().await;
    let id = store.create().await.unwrap().id;
    edit(&store, id, "original").await;
    let version = change(
        &store,
        id,
        Action::Save {
            name: "First".into(),
        },
    )
    .await
    .entries[0]
        .id;
    edit(&store, id, "more").await;
    let stale = restore_request(&store, id, version).await;
    edit(&store, id, "latest").await;
    assert!(matches!(
        store.change_history(id, stale, 0).await,
        Err(StoreError::FileChanged)
    ));
    let blocked = root.0.join(".metadata.json.tmp");
    fs::create_dir(&blocked).await.unwrap();
    let failed = restore_request(&store, id, version).await;
    assert!(store.change_history(id, failed, 0).await.is_err());
    fs::remove_dir(&blocked).await.unwrap();
    let store = root.load().await;
    assert_eq!(store.get(id).await.unwrap().content, "<p>latest</p>");
    let a = restore_request(&store, id, version).await;
    let b = restore_request(&store, id, version).await;
    let (a, b) = tokio::join!(
        store.change_history(id, a, 0),
        store.change_history(id, b, 0)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let saved = listing(&store, id).await;
    assert_eq!(saved.entries.len(), 4);
    assert_eq!(saved.entries[0].restored_from, Some(version));
    assert_eq!(saved.entries[1].reason, "Before restore");
    let previous = store
        .preview(id, Some(saved.entries[1].id), &saved.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(previous.html, "<p>latest</p>");
    let doc = store.get(id).await.unwrap();
    let index = index_path(&root.0, id, doc.timeline.unwrap());
    fs::write(index, "broken").await.unwrap();
    let store = root.load().await;
    assert!(store.versions(id).await.is_err());
    assert!(store
        .update(id, None, Some("lost".into()), None)
        .await
        .is_err());
    assert_eq!(
        store.open(id).await.unwrap().unwrap().content,
        "<p>original</p>"
    );
}

#[tokio::test]
async fn disk_observations_preserve_verbatim_markdown_and_reject_stale_writes() {
    let root = Library::new();
    let project = Library::new();
    fs::create_dir(&project.0).await.unwrap();
    let file = project.0.join("Note.md");
    let initial = "# Note\r\n\r\n*   Original **text**.\r\n";
    fs::write(&file, initial).await.unwrap();
    let store = root.load().await;
    let id = store
        .save_space(
            None,
            Space {
                name: "Test".into(),
                folder: Some(project.0.clone()),
                watch: false,
            },
            true,
        )
        .await
        .unwrap()[0];
    let version = listing(&store, id).await.entries[0].id;
    let stale = restore_request(&store, id, version).await;
    let revision = store.open(id).await.unwrap().unwrap().file_revision();
    fs::write(&file, "On disk\n").await.unwrap();
    assert!(matches!(
        store.change_history(id, stale, 0).await,
        Err(StoreError::FileChanged)
    ));
    assert!(matches!(
        store
            .save(
                id,
                None,
                Some("stale".into()),
                None,
                None,
                revision.as_deref()
            )
            .await,
        Err(StoreError::FileChanged)
    ));
    assert_eq!(fs::read_to_string(&file).await.unwrap(), "On disk\n");
    edit(&store, id, "new local work").await;
    drop(store);
    fs::write(&file, "New external edit\n").await.unwrap();
    let store = root.load().await;
    let history = listing(&store, id).await;
    assert_eq!(history.entries.len(), 4);
    assert_eq!(history.entries[0].reason, "External edit");
    assert_eq!(history.entries[1].reason, "Before external edit");
    assert_eq!(
        store
            .preview(id, Some(history.entries[1].id), &history.token)
            .await
            .unwrap()
            .unwrap()
            .html,
        "<p>new local work</p>"
    );
    store
        .change_history(id, restore_request(&store, id, version).await, 0)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&file).await.unwrap(), initial);
    assert!(!project.0.join(".grapho").exists());
}

#[tokio::test]
async fn all_kinds_keep_assets_links_and_identity_through_moves_deletion_and_restore() {
    let root = Library::new();
    let project = Library::new();
    let moved = Library::new();
    let store = root.load().await;
    let text = Uuid::new_v4();
    let board = Uuid::new_v4();
    let drawing = Uuid::new_v4();
    let incoming = Uuid::new_v4();
    let link = format!("<a href=\"/doc/{text}#notes\">Notes</a>");
    let body=format!("<h2>Notes</h2><p>{link}</p><table><thead><tr><th>Topic</th></tr></thead><tbody><tr><td>UniqueBefore</td></tr></tbody></table><img class=\"wrap-right\" data-width=\"50\" src=\"data:image/png;base64,AA==\">");
    store
        .save_draft(
            incoming,
            Some("Incoming".into()),
            Some(format!("<p>{link}</p>")),
            None,
        )
        .await
        .unwrap();
    store
        .save_draft(text, Some("Text".into()), Some(body.clone()), Some(880))
        .await
        .unwrap();
    let markdown = fs::read(root.0.join("Text.md")).await.unwrap();
    let source = "# Board\r\n\r\n## Queue\r\n- One\r\n- Two\r\n";
    store
        .save_board(board, source.into(), Some(None), "")
        .await
        .unwrap();
    let mut scene = json!({"version":19,"elements":[{"id":Uuid::new_v4(),"type":"image","start":[0,0],"end":[120,100],
        "src":"data:image/png;base64,AA==","crop":{"size":[120,100],"insets":[3,4,0,0]}}]});
    let original = scene.clone();
    store
        .save_drawing(
            drawing,
            "Sketch",
            serde_json::from_value(scene.clone()).unwrap(),
            Some(None),
            None,
        )
        .await
        .unwrap();
    store
        .update(
            text,
            None,
            Some(
                body.replace("AA==", "AQ==")
                    .replace("UniqueBefore", "UniqueAfter"),
            ),
            Some(1000),
        )
        .await
        .unwrap();
    store
        .save_board(
            board,
            source.replace("One\r\n- Two", "Two\r\n- One"),
            None,
            "",
        )
        .await
        .unwrap();
    scene["elements"][0]["crop"]["insets"] = json!([8, 1, 7, 0]);
    store
        .save_drawing(
            drawing,
            "Sketch",
            serde_json::from_value(scene).unwrap(),
            None,
            None,
        )
        .await
        .unwrap();
    store
        .save_space(
            None,
            Space {
                name: "Project".into(),
                folder: Some(project.0.clone()),
                watch: false,
            },
            false,
        )
        .await
        .unwrap();
    let space = store.spaces().await[0].0;
    for id in [text, board, drawing] {
        let version = listing(&store, id).await.entries[0].id;
        change(
            &store,
            id,
            Action::Rename {
                version,
                name: "Start".into(),
            },
        )
        .await;
        change(
            &store,
            id,
            Action::Pin {
                version,
                pinned: true,
            },
        )
        .await;
        store
            .update(id, Some(format!("Renamed {id}")), None, None)
            .await
            .unwrap();
        store.move_document(id, Some(space)).await.unwrap();
        store.delete(id).await.unwrap();
        assert!(store.versions(id).await.unwrap().is_none());
    }
    store.relocate(moved.0.clone()).await.unwrap();
    drop(store);
    let store = moved.load().await;
    assert_eq!(store.list_deleted().await.len(), 3);
    fs::write(project.0.join("Text.md"), "occupied")
        .await
        .unwrap();
    for id in [text, board, drawing] {
        store.restore(id).await.unwrap();
        let history = listing(&store, id).await;
        let first = history.entries.last().unwrap();
        assert_eq!(first.name.as_deref(), Some("Start"));
        assert!(first.pinned);
        assert!(history.entries[1].deleted);
        let request = restore_request(&store, id, first.id).await;
        if id == text {
            assert!(matches!(
                &request.action,
                Action::Restore {
                    collision: true,
                    ..
                }
            ));
        }
        let result = store.change_history(id, request, 0).await.unwrap().unwrap();
        assert_eq!(result.entries[0].number, history.entries[0].number + 1);
        assert_eq!(result.entries[0].parent, Some(history.entries[0].id));
        assert_eq!(result.entries[0].restored_from, Some(first.id));
    }
    drop(store);
    let store = moved.load().await;
    for id in [text, board, drawing] {
        assert_eq!(store.open(id).await.unwrap().unwrap().space_id, Some(space));
    }
    let doc = store.open(text).await.unwrap().unwrap();
    assert_eq!(doc.paper_width, Some(880));
    assert!(
        doc.content.contains("AA==")
            && doc.content.contains("wrap-right")
            && doc.content.contains("<table>")
    );
    assert!(store
        .get(incoming)
        .await
        .unwrap()
        .content
        .contains(&format!("/doc/{text}#notes")));
    assert_eq!(store.search("UniqueBefore", None).await.len(), 1);
    assert!(store.search("UniqueAfter", None).await.is_empty());
    assert_eq!(
        fs::read(project.0.join("Text (2).md")).await.unwrap(),
        markdown
    );
    assert_eq!(
        fs::read_to_string(project.0.join("Text.md")).await.unwrap(),
        "occupied"
    );
    assert_eq!(
        store.get(board).await.unwrap().board_markdown.as_deref(),
        Some(source)
    );
    let data = store
        .get(drawing)
        .await
        .unwrap()
        .drawing_data(Some(19))
        .unwrap()
        .unwrap();
    assert_eq!(serde_json::to_value(data).unwrap(), original);
    let backup = store.backup_snapshot(None).await.unwrap();
    assert_eq!(backup.files[&format!("{text}.md")], markdown);
    assert!(!String::from_utf8(backup.index_bytes(None).unwrap())
        .unwrap()
        .contains("timeline"));
}

#[tokio::test]
async fn repeated_image_edits_reuse_one_immutable_bitmap() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let root = Library::new();
    let store = root.load().await;
    let id = Uuid::new_v4();
    let image = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(vec![37; 1024 * 1024])
    );
    let mut scene = json!({"version":19,"elements":[{"id":Uuid::new_v4(),"type":"image","start":[0,0],"end":[120,100],"src":image}]});
    let dir = folder(&root.0, id);
    let measure = || async {
        let mut bytes = 0;
        let mut large = 0;
        let mut entries = fs::read_dir(&dir).await.unwrap();
        while let Some(file) = entries.next_entry().await.unwrap() {
            let size = file.metadata().await.unwrap().len();
            bytes += size;
            large += usize::from(size > 1024 * 1024);
        }
        (bytes, large)
    };
    let mut times = Vec::new();
    let mut baseline = 0;
    for i in 0..=12 {
        scene["elements"][0]["end"][0] = json!(120 + i);
        let data = serde_json::from_value(scene.clone()).unwrap();
        let start = Instant::now();
        store
            .save_drawing(id, "Heavy", data, Some(None), None)
            .await
            .unwrap();
        if i == 0 {
            baseline = measure().await.0;
        } else {
            times.push(start.elapsed().as_micros());
        }
    }
    let pending = measure().await;
    assert_eq!(pending.1, 1);
    assert!(pending.0 - baseline < 8192);
    for i in 0..4 {
        change(
            &store,
            id,
            Action::Save {
                name: format!("Marker {i}"),
            },
        )
        .await;
        if i == 3 {
            break;
        }
        scene["elements"][0]["end"][1] = json!(110 + i);
        store
            .save_drawing(
                id,
                "Heavy",
                serde_json::from_value(scene.clone()).unwrap(),
                None,
                None,
            )
            .await
            .unwrap();
    }
    let named = measure().await;
    assert_eq!(named.1, 1);
    assert!(named.0 - baseline < 16384);
    times.sort_unstable();
    println!("Drawing store: 12 ordinary saves (microseconds) {times:?}, history bytes at creation {baseline}, after 12 edits {}, after four checkpoints {}, image object count {}",pending.0,named.0,named.1);
    let history = listing(&store, id).await;
    let version = history.entries.last().unwrap().id;
    let request = restore_request(&store, id, version).await;
    assert!(matches!(
        store.change_history(id, request, 1).await,
        Err(StoreError::VersionTooLarge)
    ));
    assert_eq!(listing(&store, id).await.token, history.token);
}

#[tokio::test]
async fn first_edit_of_an_untracked_library_preserves_a_baseline_across_conversion() {
    let root = Library::new();
    let id = Uuid::new_v4();
    let mut doc = Document::blank(id);
    doc.title = "Imported".into();
    let source = "# Imported\r\n\r\n## Queue\r\n- One\r\n";
    let mut index = LibraryIndex::default();
    index.documents.insert(
        id,
        DocumentMetadata::from_document(&doc, "Imported.md".into(), ImageAttributes::new()),
    );
    fs::create_dir(&root.0).await.unwrap();
    fs::write(root.0.join(INDEX_FILE), index_bytes(&index).unwrap())
        .await
        .unwrap();
    fs::write(root.0.join("Imported.md"), source).await.unwrap();
    let store = root.load().await;
    let before = listing(&store, id).await;
    assert!(before.entries.is_empty());
    assert_eq!(
        store
            .preview(id, None, &before.token)
            .await
            .unwrap()
            .unwrap()
            .markdown
            .as_deref(),
        Some(source)
    );
    assert!(!folder(&root.0, id).exists());
    store.convert_to_board(id).await.unwrap().unwrap();
    let current = listing(&store, id).await;
    assert_eq!(current.entries[0].reason, "Baseline");
    let request = restore_request(&store, id, current.entries[0].id).await;
    store.change_history(id, request, 0).await.unwrap().unwrap();
    let store = root.load().await;
    assert!(store.get(id).await.unwrap().board_markdown.is_none());
    assert_eq!(
        fs::read_to_string(root.0.join("Imported.md"))
            .await
            .unwrap(),
        source
    );
}

#[tokio::test]
async fn a_damaged_image_cannot_replace_the_latest_file_or_pass_as_a_good_checkpoint() {
    let root = Library::new();
    let store = root.load().await;
    let id = Uuid::new_v4();
    let content = "<img src=\"data:image/png;base64,AA==\">";
    store
        .save_draft(id, Some("Pictures".into()), Some(content.into()), None)
        .await
        .unwrap();
    let first = listing(&store, id).await.entries[0].id;
    let asset = folder(&root.0, id).join(digest(&[0]));
    fs::write(&asset, [1]).await.unwrap();
    assert!(store
        .update(id, None, Some("<p>different</p>".into()), None)
        .await
        .is_err());
    let history = listing(&store, id).await;
    assert!(store
        .preview(id, Some(first), &history.token)
        .await
        .is_err());
    assert!(store
        .change_history(
            id,
            Change {
                token: history.token,
                action: Action::Save {
                    name: "Invalid".into()
                }
            },
            0
        )
        .await
        .is_err());
    assert_eq!(listing(&store, id).await.entries.len(), 1);
    let doc = root.load().await.open(id).await.unwrap().unwrap();
    assert!(doc.content.contains("AA=="));
}
