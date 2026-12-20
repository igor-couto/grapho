use super::*;
use crate::store::history::tests::{dialogue, save_dialogue};
use compare::Choice;

const ORIGIN: &str = "http://127.0.0.1:40001";

struct Peer {
    _root: Scratch,
    store: Store,
    space: Uuid,
}

impl Peer {
    async fn new() -> Self {
        let root = Scratch::new().await.unwrap();
        let store = Store::load(root.0.clone()).await.unwrap();
        store
            .save_space(
                None,
                Space {
                    name: "Project".into(),
                    folder: None,
                    watch: false,
                },
                false,
            )
            .await
            .unwrap();
        let space = store.spaces().await[0].0;
        Self {
            _root: root,
            store,
            space,
        }
    }

    async fn draft(&self, id: Uuid, body: &str) {
        self.store
            .save_draft_in_space(
                id,
                Some(id.to_string()),
                Some(body.into()),
                None,
                Some(self.space),
            )
            .await
            .unwrap();
    }

    async fn summary(&self) -> Summary {
        self.store.sync_summary(self.space, ORIGIN).await.unwrap()
    }

    async fn history_edit(&self, id: Uuid, action: Action) {
        let token = self.store.versions(id).await.unwrap().unwrap().token;
        self.store
            .change_history(id, Change { token, action }, 0)
            .await
            .unwrap()
            .unwrap();
    }

    async fn restore(&self, id: Uuid, version: Uuid) {
        let token = self.store.versions(id).await.unwrap().unwrap().token;
        let preview = self
            .store
            .preview(id, Some(version), &token)
            .await
            .unwrap()
            .unwrap();
        self.history_edit(
            id,
            Action::Restore {
                version,
                filename: preview.filename,
                collision: preview.collision,
            },
        )
        .await;
    }

    async fn receive(&self, from: &Peer, ids: &[Uuid]) -> (Package, usize) {
        let summary = from.summary().await;
        let delta = from
            .store
            .sync_delta(from.space, ORIGIN, ids)
            .await
            .unwrap();
        assert!(delta.offer.matches(&summary));
        let receiver = self
            .store
            .sync_receive(self.space, from.space, delta.offer.clone(), ORIGIN)
            .await
            .unwrap();
        for key in receiver.missing.keys() {
            fs::copy(delta.object(key).unwrap(), receiver.path(key).unwrap())
                .await
                .unwrap();
        }
        let count = receiver.missing.len();
        let mut package = receiver.finish().await.unwrap();
        package.partial();
        (package, count)
    }

    async fn review(&self, package: &Package) -> Review {
        self.store
            .review_space(package, &Options::default(), ORIGIN, 0)
            .await
            .unwrap()
    }

    async fn apply(&self, package: &Package, choice: Option<Choice>) -> Vec<Uuid> {
        let review = self.review(package).await;
        let mut options = review.auto();
        if let Some(choice) = choice {
            assert!(!review.conflicts().is_empty());
            options.automatic = false;
            options
                .choices
                .extend(review.conflicts().into_iter().map(|id| (id, choice)));
        }
        let Apply::Done(done) = self
            .store
            .apply_space(package, &options, ORIGIN, 0)
            .await
            .unwrap()
        else {
            panic!("unexpected stale review");
        };
        done.changed
    }
}

#[tokio::test]
async fn an_external_markdown_edit_after_preview_invalidates_the_plan_and_can_be_kept() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let project = Scratch::new().await.unwrap();
    a.store
        .save_space(
            Some(a.space),
            Space {
                name: "Project".into(),
                folder: Some(project.0.clone()),
                watch: false,
            },
            false,
        )
        .await
        .unwrap();
    a.store.set_connected_spaces([a.space]).await;
    let id = Uuid::new_v4();
    let file = project.0.join(format!("{id}.md"));
    a.draft(id, "Base").await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    b.draft(id, "Remote draft").await;
    let incoming = a.receive(&b, &[id]).await.0;
    let approved = a.review(&incoming).await.auto();

    let markdown = |host: &str| {
        format!(
            "# Rascunho\r\n\r\n``a ` [Example]({ORIGIN}/doc/{id})`` [Open]({host}/doc/{id})  \r\n\
             ````\r\n```\r\n[Literal]({ORIGIN}/doc/{id})\r\n````\r\n\
             \\`[Read]({host}/doc/{id})\\`\r\n\
             `unclosed [Read]({host}/doc/{id})\r\n"
        )
    };
    fs::write(&file, markdown(ORIGIN)).await.unwrap();
    let Apply::Changed(review) = a
        .store
        .apply_space(&incoming, &approved, ORIGIN, 0)
        .await
        .unwrap()
    else {
        panic!("a stale automatic plan overwrote the external edit");
    };
    assert_eq!(review.conflicts(), [id]);
    assert_eq!(fs::read_to_string(&file).await.unwrap(), markdown(ORIGIN));
    assert_eq!(a.store.scan_connected(a.space).await.unwrap(), [id]);
    a.summary().await;
    assert_eq!(a.apply(&incoming, Some(Choice::Local)).await, [id]);
    assert_eq!(fs::read_to_string(&file).await.unwrap(), markdown(ORIGIN));
    let back = b.receive(&a, &[id]).await.0;
    assert_eq!(b.apply(&back, None).await, [id]);
    assert_eq!(b.store.get(id).await.unwrap().source(), markdown(""));
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
}

#[tokio::test]
async fn drawing_link_translation_preserves_repeated_bitmaps_and_literal_labels() {
    use serde_json::json;
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    let first = "data:image/png;base64,QUJD";
    let second = "data:image/png;base64,REVG";
    let mut scene = json!({"version":19,"elements":[
        {"id":Uuid::new_v4(),"type":"image","start":[-10,0],"end":[100,40],"src":first,
         "link":format!("{ORIGIN}/doc/{id}#map"),"alt":"São João","angle":0.25,"flip_x":true},
        {"id":Uuid::new_v4(),"type":"text","at":[3,4],"text":format!("🔎 [Example]({ORIGIN}/doc/{id})")},
        {"id":Uuid::new_v4(),"type":"image","start":[0,1],"end":[50,90],"src":second,
         "link":format!("https://elsewhere.test/doc/{id}"),"locked":true},
        {"id":Uuid::new_v4(),"type":"image","start":[70,3],"end":[120,95],"src":first},
    ]});
    a.store
        .save_drawing(
            id,
            "Map",
            serde_json::from_value(scene.clone()).unwrap(),
            Some(Some(a.space)),
            None,
        )
        .await
        .unwrap();
    let (seed, missing) = b.receive(&a, &[id]).await;
    assert_eq!(missing, 4, "a revision, a scene and two distinct bitmaps");
    assert_eq!(b.apply(&seed, None).await, [id]);
    let read = |doc: Document| serde_json::from_str::<serde_json::Value>(doc.source()).unwrap();
    assert_eq!(read(a.store.get(id).await.unwrap()), scene);
    scene["elements"][0]["link"] = json!(format!("/doc/{id}#map"));
    assert_eq!(read(b.store.get(id).await.unwrap()), scene);
    scene["elements"][2]["src"] = json!(first);
    scene["elements"][3]["src"] = json!(second);
    b.store
        .save_drawing(
            id,
            "Map",
            serde_json::from_value(scene.clone()).unwrap(),
            None,
            None,
        )
        .await
        .unwrap();
    let (back, missing) = a.receive(&b, &[id]).await;
    assert_eq!(
        missing, 2,
        "moving existing bitmaps only needs the new scene and revision"
    );
    assert_eq!(a.apply(&back, None).await, [id]);
    assert_eq!(read(a.store.get(id).await.unwrap()), scene);
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
}

#[tokio::test]
async fn board_links_are_portable_but_code_examples_stay_literal() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    let board = |host: &str| {
        format!(
            "# Roadmap

## To do
- Review
  ````md
  [Open]({host}/doc/{id}#notes)
  [Other](https://elsewhere.test/doc/{id})
  `[Example]({ORIGIN}/doc/{id})` [Read]({host}/doc/{id})
  ```text
  [Example]({ORIGIN}/doc/{id})
  ```
  ````
- Next
  ```
  [Read]({host}/doc/{id})
  ```
- Snippet
  ```
  [Literal]({ORIGIN}/doc/{id})
  ```
  [Below the snippet]({host}/doc/{id})
- Unfinished
  ```markdown
  [Literal]({ORIGIN}/doc/{id})
"
        )
        .replace('\n', "\r\n")
    };
    let source = board(ORIGIN);
    a.store
        .save_board(id, source.clone(), Some(Some(a.space)), "")
        .await
        .unwrap()
        .unwrap();
    let incoming = b.receive(&a, &[id]).await.0;
    assert_eq!(a.store.get(id).await.unwrap().source(), source);
    assert_eq!(b.apply(&incoming, None).await, [id]);
    assert_eq!(b.store.get(id).await.unwrap().source(), board(""));
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
}

#[tokio::test]
async fn image_reuse_stays_in_the_paired_space_and_survives_rename_and_restore() {
    let a = Peer::new().await;
    let mut b = Peer::new().await;
    let id = Uuid::new_v4();
    let other = Uuid::new_v4();
    let image = r#"<img src="data:image/png;base64,QUJD">"#;
    let original = format!("{id}-{}.png", digest(b"ABC"));
    let replacement = format!("{id}-{}.png", digest(b"DEF"));
    b.store
        .save_draft(
            Uuid::new_v4(),
            Some("General".into()),
            Some(image.into()),
            None,
        )
        .await
        .unwrap();
    a.draft(id, image).await;
    let (first, count) = b.receive(&a, &[id]).await;
    assert_eq!(count, 3, "the image in General is out of scope");
    b.apply(&first, None).await;
    let snapshot = b.store.versions(id).await.unwrap().unwrap().entries[0].id;
    a.draft(other, image).await;
    let (shared, count) = b.receive(&a, &[other]).await;
    assert_eq!(count, 2, "same image, different owner in this Space");
    b.apply(&shared, None).await;
    a.store
        .update(
            id,
            Some("Revised".into()),
            Some(image.replace("QUJD", "REVG")),
            None,
        )
        .await
        .unwrap();
    let (changed, count) = b.receive(&a, &[id]).await;
    assert_eq!(count, 3);
    b.apply(&changed, None).await;
    assert_eq!(
        fs::read(b._root.0.join(&replacement)).await.unwrap(),
        b"DEF"
    );
    assert!(!b._root.0.join(&original).exists());
    assert!(!b._root.0.join(format!("{id}.md")).exists());
    assert!(b._root.0.join("Revised.md").exists());
    b.store = Store::load(b._root.0.clone()).await.unwrap();
    b.restore(id, snapshot).await;
    let (back, count) = a.receive(&b, &[id]).await;
    assert_eq!(
        count, 1,
        "the earlier image and snapshot are still in history"
    );
    assert_eq!(a.apply(&back, None).await, [id]);
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    for peer in [&a, &b] {
        assert_eq!(
            fs::read(peer._root.0.join(&original)).await.unwrap(),
            b"ABC"
        );
        assert!(!peer._root.0.join(&replacement).exists());
        assert!(!peer._root.0.join("Revised.md").exists());
        let current = peer.store.get(id).await.unwrap();
        assert!(current.source().contains(&original));
        assert!(current.content.contains("QUJD"));
        assert!(peer
            .store
            .get(other)
            .await
            .unwrap()
            .content
            .contains("QUJD"));
        let versions = peer.store.versions(id).await.unwrap().unwrap();
        assert_eq!(versions.entries.len(), 3);
        assert_eq!(versions.entries[0].restored_from, Some(snapshot));
        let revised = peer
            .store
            .preview(id, Some(versions.entries[1].id), &versions.token)
            .await
            .unwrap()
            .unwrap();
        assert!(revised.html.contains("REVG"));
    }
}

#[tokio::test]
async fn restoring_a_coalesced_checkpoint_keeps_each_peers_local_version_id() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    a.draft(id, "Base").await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    for peer in [&a, &b] {
        peer.draft(id, "Shared edit").await;
        peer.summary().await;
    }
    let first = a.store.versions(id).await.unwrap().unwrap().entries[0].id;
    let second = b.store.versions(id).await.unwrap().unwrap().entries[0].id;
    assert_ne!(first, second);
    a.apply(&a.receive(&b, &[id]).await.0, None).await;
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    b.draft(id, "Newer edit").await;
    b.summary().await;
    b.restore(id, second).await;
    let package = a.receive(&b, &[id]).await.0;
    assert_eq!(a.apply(&package, None).await, [id]);
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    for (peer, version) in [(&a, first), (&b, second)] {
        let listing = peer.store.versions(id).await.unwrap().unwrap();
        assert_eq!(listing.entries.len(), 4);
        assert_eq!(listing.entries[0].restored_from, Some(version));
        assert_eq!(listing.entries[2].id, version);
        assert_eq!(listing.entries[0].snapshot, listing.entries[2].snapshot);
        assert!(peer
            .store
            .get(id)
            .await
            .unwrap()
            .content
            .contains("Shared edit"));
        let preview = peer
            .store
            .preview(id, Some(listing.entries[1].id), &listing.token)
            .await
            .unwrap()
            .unwrap();
        assert!(preview.html.contains("Newer edit"));
    }
}

#[tokio::test]
async fn moving_a_pin_and_name_between_checkpoints_changes_the_sync_head() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    a.draft(id, "First").await;
    a.summary().await;
    a.draft(id, "Second").await;
    a.summary().await;
    let revisions = a.store.versions(id).await.unwrap().unwrap().entries;
    let newest = revisions[0].id;
    let oldest = revisions[1].id;
    let pin = |version, pinned| Action::Pin { version, pinned };
    let name = |version, label: &str| Action::Rename {
        version,
        name: label.into(),
    };
    a.history_edit(id, pin(oldest, true)).await;
    a.history_edit(id, name(oldest, "Release")).await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    let initial = a.summary().await.heads;

    // Both changes happen between exchanges. There is still just one pin and
    // one name, but they now belong to a different checkpoint.
    a.history_edit(id, pin(oldest, false)).await;
    a.history_edit(id, name(oldest, "")).await;
    a.history_edit(id, pin(newest, true)).await;
    a.history_edit(id, name(newest, "Release")).await;
    let moved = a.summary().await.heads;
    assert_ne!(initial, moved);
    let (incoming, missing) = b.receive(&a, &[id]).await;
    assert_eq!(missing, 2, "only the two revised metadata records");
    assert_eq!(b.apply(&incoming, None).await, [id]);
    assert_eq!(b.summary().await.heads, moved);
    let after = b.store.versions(id).await.unwrap().unwrap().entries;
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].id, newest);
    assert!(after[0].pinned);
    assert_eq!(after[0].name.as_deref(), Some("Release"));
    assert_eq!(after[1].id, oldest);
    assert!(!after[1].pinned && after[1].name.is_none());

    b.history_edit(id, pin(newest, false)).await;
    b.history_edit(id, name(newest, "Published")).await;
    let (back, missing) = a.receive(&b, &[id]).await;
    assert_eq!(missing, 1);
    assert_eq!(a.apply(&back, None).await, [id]);
    let last = a.store.versions(id).await.unwrap().unwrap().entries;
    assert_eq!(last.len(), 2);
    assert_eq!(last[0].name.as_deref(), Some("Published"));
    assert!(!last[0].pinned);
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
}

#[tokio::test]
async fn only_missing_objects_travel_and_invalid_scope_or_bytes_abort() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    let private = Uuid::new_v4();
    a.store
        .save_draft(private, Some("Private".into()), None, None)
        .await
        .unwrap();
    a.draft(id, r#"<img src="data:image/png;base64,QUJD">"#)
        .await;
    assert!(a
        .store
        .sync_delta(a.space, ORIGIN, &[private])
        .await
        .is_err());
    let delta = a.store.sync_delta(a.space, ORIGIN, &[id]).await.unwrap();
    assert!(delta.object("../metadata.json").is_none());
    assert!(b
        .store
        .sync_receive(b.space, Uuid::new_v4(), delta.offer.clone(), ORIGIN)
        .await
        .is_err());
    let receiver = b
        .store
        .sync_receive(b.space, a.space, delta.offer.clone(), ORIGIN)
        .await
        .unwrap();
    assert!(receiver.path("../metadata.json").is_none());
    for (key, &size) in &receiver.missing {
        fs::write(receiver.path(key).unwrap(), vec![0; size as usize])
            .await
            .unwrap();
    }
    assert!(receiver.finish().await.is_err());
    assert!(b.store.get(id).await.is_none());
    let (seed, count) = b.receive(&a, &[id]).await;
    assert_eq!(count, 3);
    assert_eq!(b.apply(&seed, None).await, [id]);
    let (repeat, count) = b.receive(&a, &[id]).await;
    assert_eq!(count, 0);
    assert!(b.apply(&repeat, None).await.is_empty());
    a.draft(
        id,
        r#"<p>One line</p><img src="data:image/png;base64,QUJD">"#,
    )
    .await;
    let (increment, count) = b.receive(&a, &[id]).await;
    assert_eq!(count, 2, "only new revision and snapshot");
    b.apply(&increment, None).await;
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
}

#[tokio::test]
async fn sync_rechecks_external_dialogue_changes_before_applying_a_review() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    save_dialogue(&a.store, id, Some(a.space), "Base").await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    save_dialogue(&b.store, id, Some(b.space), "Remote").await;
    let incoming = a.receive(&b, &[id]).await.0;
    let approved = a.review(&incoming).await.auto();
    let file = a
        ._root
        .0
        .join(a.store.versions(id).await.unwrap().unwrap().filename);

    fs::write(&file, "{").await.unwrap();
    assert!(a
        .store
        .apply_space(&incoming, &approved, ORIGIN, 0)
        .await
        .is_err());
    assert_eq!(fs::read_to_string(&file).await.unwrap(), "{");

    let external = dialogue("External edit");
    fs::write(&file, &external).await.unwrap();
    let Apply::Changed(review) = a
        .store
        .apply_space(&incoming, &approved, ORIGIN, 0)
        .await
        .unwrap()
    else {
        panic!("a stale automatic review replaced the dialogue");
    };
    assert_eq!(review.conflicts(), [id]);
    assert_eq!(fs::read_to_string(&file).await.unwrap(), external);
    a.apply(&incoming, Some(Choice::Local)).await;
    assert_eq!(a.store.get(id).await.unwrap().source(), external);
}

#[tokio::test]
async fn dialogue_sync_previews_both_branches_and_preserves_the_losing_edit() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    save_dialogue(&a.store, id, Some(a.space), "Base").await;
    let seed = b.receive(&a, &[id]).await.0;
    assert_eq!(b.apply(&seed, None).await, [id]);
    assert_eq!(b.store.get(id).await.unwrap().source(), dialogue("Base"));

    save_dialogue(&a.store, id, Some(a.space), "Desktop edit").await;
    save_dialogue(&b.store, id, Some(b.space), "Travel edit").await;
    a.summary().await;
    let incoming = a.receive(&b, &[id]).await.0;
    assert_eq!(a.review(&incoming).await.conflicts(), [id]);
    assert!(a.apply(&incoming, None).await.is_empty());
    let [here, there] = a.store.compare_space_item(&incoming, id).await.unwrap();
    assert_eq!(
        here.body.unwrap()["data"]["nodes"][0]["text"],
        "Desktop edit"
    );
    assert_eq!(
        there.body.unwrap()["data"]["nodes"][0]["text"],
        "Travel edit"
    );
    assert_eq!(a.apply(&incoming, Some(Choice::Incoming)).await, [id]);
    let receipt = b.receive(&a, &[id]).await.0;
    b.apply(&receipt, None).await;
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    for peer in [&a, &b] {
        assert_eq!(
            peer.store.get(id).await.unwrap().source(),
            dialogue("Travel edit")
        );
        let history = peer.store.versions(id).await.unwrap().unwrap();
        let before = peer
            .store
            .preview(id, Some(history.entries[1].id), &history.token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            before.body.unwrap()["data"]["nodes"][0]["text"],
            "Desktop edit"
        );
    }
}

#[tokio::test]
async fn resolving_a_branch_converges_on_first_return_without_extra_versions() {
    for choice in [Choice::Local, Choice::Incoming, Choice::Both] {
        let a = Peer::new().await;
        let b = Peer::new().await;
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        a.draft(id, "Base").await;
        b.apply(&b.receive(&a, &[id]).await.0, None).await;
        a.draft(id, "First").await;
        b.draft(id, "Second").await;
        b.draft(other, "No conflict").await;
        a.summary().await;
        let transfer = a.receive(&b, &[id, other]).await.0;
        assert_eq!(a.apply(&transfer, None).await, [other]);
        let affected = a.apply(&transfer, Some(choice)).await;
        assert_eq!(affected.len(), if choice == Choice::Both { 2 } else { 1 });
        let back = b.receive(&a, &affected).await.0;
        assert!(b.review(&back).await.conflicts().is_empty());
        b.apply(&back, None).await;
        assert_eq!(a.summary().await.heads, b.summary().await.heads);
        assert!(b.apply(&back, None).await.is_empty());
        let here = a.store.versions(id).await.unwrap().unwrap();
        let there = b.store.versions(id).await.unwrap().unwrap();
        assert_eq!(
            here.entries.len(),
            if choice == Choice::Incoming { 3 } else { 4 }
        );
        assert_eq!(here.entries.len(), there.entries.len());
        assert!(there
            .entries
            .iter()
            .zip(&here.entries)
            .all(|(r, s)| s.id == r.id && s.snapshot == r.snapshot));
        for text in ["First", "Second"] {
            let mut found = false;
            for entry in &there.entries {
                let preview = b
                    .store
                    .preview(id, Some(entry.id), &there.token)
                    .await
                    .unwrap()
                    .unwrap();
                found |= preview.html.contains(text);
            }
            assert!(found, "{text}");
        }
    }
}

#[tokio::test]
async fn label_only_changes_keep_link_spelling_and_do_not_create_body_edits() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    a.draft(
        id,
        &format!(r#"<p><a href="{ORIGIN}/doc/{id}#notes">Open</a></p>"#),
    )
    .await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    let original = b.store.versions(id).await.unwrap().unwrap();
    let version = original.entries[0].id;
    let named = b
        .store
        .change_history(
            id,
            Change {
                token: original.token,
                action: Action::Rename {
                    version,
                    name: "Milestone".into(),
                },
            },
            0,
        )
        .await
        .unwrap()
        .unwrap();
    b.store
        .change_history(
            id,
            Change {
                token: named.token,
                action: Action::Pin {
                    version,
                    pinned: true,
                },
            },
            0,
        )
        .await
        .unwrap();
    let (incoming, count) = a.receive(&b, &[id]).await;
    assert_eq!(count, 1, "transfer the revised label record only");
    assert_eq!(a.apply(&incoming, None).await, [id]);
    let after = a.store.versions(id).await.unwrap().unwrap();
    assert_eq!(after.entries.len(), 1);
    assert!(after.entries[0].pinned);
    assert_eq!(after.entries[0].name.as_deref(), Some("Milestone"));
    assert!(a.store.get(id).await.unwrap().content.contains(ORIGIN));
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
}

#[tokio::test]
async fn identical_link_edits_coalesce_but_divergent_labels_on_the_alias_conflict() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let id = Uuid::new_v4();
    a.draft(id, "Base").await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    let link = format!(r#"<p><a href="{ORIGIN}/doc/{id}#notes">Open</a></p>"#);
    a.draft(id, &link).await;
    b.draft(id, &link.replace(ORIGIN, "")).await;
    a.summary().await;
    a.apply(&a.receive(&b, &[id]).await.0, None).await;
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    for (peer, label) in [(&a, "PC"), (&b, "Pi")] {
        let listing = peer.store.versions(id).await.unwrap().unwrap();
        assert_eq!(listing.entries.len(), 2);
        peer.store
            .change_history(
                id,
                Change {
                    token: listing.token,
                    action: Action::Rename {
                        version: listing.entries[0].id,
                        name: label.into(),
                    },
                },
                0,
            )
            .await
            .unwrap();
    }
    a.summary().await;
    let p = a.receive(&b, &[id]).await.0;
    assert_eq!(a.review(&p).await.conflicts(), [id]);
    a.apply(&p, Some(Choice::Local)).await;
    b.apply(&b.receive(&a, &[id]).await.0, None).await;
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    assert_eq!(
        b.store.versions(id).await.unwrap().unwrap().entries[0]
            .name
            .as_deref(),
        Some("PC")
    );
}

#[tokio::test]
async fn independent_renames_and_divergent_drawing_moves_require_review() {
    let a = Peer::new().await;
    let b = Peer::new().await;
    let page = Uuid::new_v4();
    let drawing = Uuid::new_v4();
    let image = Uuid::new_v4();
    let scene = |x: i32| {
        serde_json::from_value(serde_json::json!({
            "version":19, "elements":[{"id":image, "type":"image", "start":[x,0], "end":[x+120,100],
            "src":"data:image/png;base64,AA=="}]
        }))
        .unwrap()
    };
    a.draft(
        page,
        &format!(r#"<p><a href="{ORIGIN}/doc/{page}#notes">Open</a></p>"#),
    )
    .await;
    a.store
        .save_drawing(drawing, "Map", scene(0), Some(Some(a.space)), None)
        .await
        .unwrap();
    b.apply(&b.receive(&a, &[page, drawing]).await.0, None)
        .await;
    for (peer, title, offset) in [(&a, "Local", 2), (&b, "Remote", 7)] {
        peer.store
            .update(
                page,
                Some(title.into()),
                Some(format!("<p>{title}</p>")),
                None,
            )
            .await
            .unwrap();
        peer.store
            .save_drawing(drawing, "Map", scene(offset), None, None)
            .await
            .unwrap();
    }
    a.summary().await;
    let (p, missing) = a.receive(&b, &[page, drawing]).await;
    assert_eq!(missing, 4, "two new records and two compact snapshots");
    assert_eq!(a.review(&p).await.conflicts(), [page, drawing]);
    assert!(a.apply(&p, None).await.is_empty());
    assert_eq!(a.store.get(page).await.unwrap().title, "Local");
    let local = a.store.get(drawing).await.unwrap();
    let remote = b.store.get(drawing).await.unwrap();
    assert_ne!(local.source(), remote.source());
    a.apply(&p, Some(Choice::Incoming)).await;
    b.apply(&b.receive(&a, &[page, drawing]).await.0, None)
        .await;
    assert_eq!(a.summary().await.heads, b.summary().await.heads);
    assert_eq!(
        a.store.get(drawing).await.unwrap().source(),
        remote.source()
    );
    assert_eq!(a.store.get(page).await.unwrap().title, "Remote");
}

#[tokio::test]
async fn missing_ancestry_needs_review_and_duplicate_edits_share_the_next_exchange() {
    for common in [false, true] {
        let a = Peer::new().await;
        let b = Peer::new().await;
        let id = Uuid::new_v4();
        if common {
            a.draft(id, "Base").await;
            b.apply(&b.receive(&a, &[id]).await.0, None).await;
        }
        a.draft(id, "Same content").await;
        a.summary().await;
        b.draft(id, "Same content").await;
        let p = a.receive(&b, &[id]).await.0;
        assert_eq!(a.review(&p).await.conflicts().is_empty(), common);
        a.apply(&p, (!common).then_some(Choice::Local)).await;
        b.apply(&b.receive(&a, &[id]).await.0, None).await;
        assert_eq!(a.summary().await.heads, b.summary().await.heads);
        a.draft(id, "Next edit").await;
        let next = b.receive(&a, &[id]).await.0;
        assert_eq!(b.apply(&next, None).await, [id]);
        assert_eq!(a.summary().await.heads, b.summary().await.heads);
        if common {
            assert_eq!(
                b.store.versions(id).await.unwrap().unwrap().entries.len(),
                3
            );
        }
    }
}
