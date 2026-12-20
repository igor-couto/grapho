use super::*;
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
