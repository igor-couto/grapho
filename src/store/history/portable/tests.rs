use super::*;
use crate::store::history::tests::{dialogue, save_dialogue};
use compare::{Choice, Group};

const ORIGIN: &str = "http://127.0.0.1:39123";

async fn store() -> (Scratch, Store) {
    let root = Scratch::new().await.unwrap();
    let db = Store::load(root.0.clone()).await.unwrap();
    (root, db)
}

async fn export(db: &Store, space: Option<Uuid>) -> Scratch {
    let temp = Scratch::new().await.unwrap();
    db.export_space(space, ORIGIN, &temp).await.unwrap();
    let upload = Scratch::new().await.unwrap();
    fs::copy(temp.0.join("package"), upload.0.join("package"))
        .await
        .unwrap();
    upload
}

async fn package(db: &Store, space: Option<Uuid>) -> Package {
    Package::read(export(db, space).await).await.unwrap()
}

async fn review(db: &Store, p: &Package, options: &mut Options) -> Review {
    let review = db.review_space(p, options, ORIGIN, 0).await.unwrap();
    options.token = Some(review.token.clone());
    review
}

async fn apply(db: &Store, p: &Package, options: &Options) -> Vec<Uuid> {
    let Apply::Done(done) = db.apply_space(p, options, ORIGIN, 0).await.unwrap() else {
        panic!("unexpected stale review")
    };
    done.changed
}

async fn draft(db: &Store, id: Uuid, title: &str, text: &str) {
    db.save_draft(id, Some(title.into()), Some(text.into()), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn dialogue_round_trip_and_fork_leave_script_text_and_original_filename_intact() {
    let (_a, a) = store().await;
    let (b_root, b) = store().await;
    let id = Uuid::new_v4();
    let line = format!("Look at [this]({ORIGIN}/doc/{id})");
    save_dialogue(&a, id, None, &line).await;
    let p = package(&a, None).await;
    let mut options = Options::default();
    let plan = review(&b, &p, &mut options).await;
    let row = &plan.rows[0];
    assert!(row
        .filename
        .ends_with(crate::extensions::suffix("dialogue").unwrap()));
    assert!(row.incoming.contains(&line));
    assert_eq!(apply(&b, &p, &options).await, [id]);
    let returned = package(&b, plan.space).await;
    assert_eq!(
        review(&a, &returned, &mut Options::default()).await.rows[0].group,
        Group::Unchanged
    );
    options.fork = true;
    review(&b, &p, &mut options).await;
    options.choices.insert(id, Choice::Incoming);
    let copy = p.fresh_id(id);
    assert_eq!(apply(&b, &p, &options).await, [copy]);
    drop(b);
    let reopened = Store::load(b_root.0.clone()).await.unwrap();
    for doc in [id, copy] {
        assert_eq!(reopened.get(doc).await.unwrap().source(), dialogue(&line));
    }
}

#[tokio::test]
async fn unsupported_and_malformed_historical_dialogues_fail_before_review() {
    let (_root, db) = store().await;
    let id = Uuid::new_v4();
    save_dialogue(&db, id, None, "One").await;
    save_dialogue(&db, id, None, "Two").await;
    let p = package(&db, None).await;
    let revisions = &p.manifest.documents[0].entries;
    assert_eq!(revisions.len(), 2);
    let first = Snapshot::read(&p.scratch.0, &revisions[0].snapshot)
        .await
        .unwrap();
    let latest = &revisions[1].snapshot;
    for unsupported in [true, false] {
        let mut invalid = first.clone();
        if unsupported {
            invalid.kind = Kind::Extension("unknown".into());
        } else {
            invalid.source = "{}".into();
        }
        let key = intern(&p.scratch.0, &serde_json::to_vec(&invalid).unwrap())
            .await
            .unwrap();
        let mut manifest = p.manifest.clone();
        manifest.documents[0].entries[0].snapshot = key.clone();
        let objects = BTreeMap::from([
            (key.clone(), p.scratch.0.join(key)),
            (latest.clone(), p.scratch.0.join(latest)),
        ]);
        let dir = Scratch::new().await.unwrap();
        archive::pack(&dir.0, &manifest, objects).await.unwrap();
        assert!(Package::read(dir).await.is_err());
    }
}

#[tokio::test]
async fn manual_updates_wake_only_the_selected_connected_space() {
    let (_a, a) = store().await;
    let (_b, b) = store().await;
    let mut changes = b.subscribe_changes();
    let mut options = Options::default();
    let id = Uuid::new_v4();
    draft(&a, id, "Note", "<p>Start</p>").await;
    let first = package(&a, None).await;
    let space = review(&b, &first, &mut options).await.space.unwrap();
    apply(&b, &first, &options).await;
    assert!(changes.try_recv().is_err());
    b.set_connected_spaces([space]).await;

    a.add_spelling_word(None, "Grapho".into()).await.unwrap();
    let words = package(&a, None).await;
    assert_eq!(review(&b, &words, &mut options).await.words, 1);
    assert!(apply(&b, &words, &options).await.is_empty());
    assert_eq!(changes.try_recv().unwrap(), space);
    review(&b, &words, &mut options).await;
    apply(&b, &words, &options).await;
    assert!(changes.try_recv().is_err());

    a.update(id, None, Some("<p>Next</p>".into()), None)
        .await
        .unwrap();
    let next = package(&a, None).await;
    review(&b, &next, &mut options).await;
    assert_eq!(apply(&b, &next, &options).await, [id]);
    assert_eq!(changes.try_recv().unwrap(), space);
    assert!(changes.try_recv().is_err());
}

#[tokio::test]
async fn general_is_distinct_and_a_fork_remaps_history_and_links() {
    let (_a, a) = store().await;
    let (_b, b) = store().await;
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    draft(
        &a,
        first,
        "One",
        &format!(r#"<p><a href="{ORIGIN}/doc/{second}#heading">Next</a></p>"#),
    )
    .await;
    draft(&a, second, "Two", "<h2>Heading</h2>").await;
    b.add_spelling_word(None, "local".into()).await.unwrap();
    let general = package(&b, None).await.manifest.space;
    let p = package(&a, None).await;
    assert_ne!(general, p.manifest.space);
    let mut options = Options::default();
    let preview = review(&b, &p, &mut options).await;
    assert!(preview.new_space);
    assert_eq!(preview.space, Some(p.manifest.space));
    assert!(b.spaces().await.is_empty());
    assert_eq!(apply(&b, &p, &options).await.len(), 2);
    assert_eq!(b.get(first).await.unwrap().space_id, preview.space);
    assert_eq!(b.spelling_words(None).await.unwrap().len(), 1);
    options.fork = true;
    let fork = review(&b, &p, &mut options).await;
    assert_ne!(fork.space, preview.space);
    for row in &fork.rows {
        options.choices.insert(row.id, Choice::Incoming);
    }
    assert_eq!(apply(&b, &p, &options).await.len(), 2);
    let clone = b.get(p.fresh_id(first)).await.unwrap();
    assert!(clone
        .content
        .contains(&format!("/doc/{}#heading", p.fresh_id(second))));
    assert_eq!(clone.space_id, fork.space);
    let returned = package(&b, preview.space).await;
    let mut options = Options::default();
    let dest = review(&a, &returned, &mut options).await;
    assert!(!dest.new_space && dest.space.is_none());
    assert!(apply(&a, &returned, &options).await.is_empty());
}

#[tokio::test]
async fn unrelated_uuid_requires_a_copy_and_never_uses_an_existing_file() {
    let (_a, a) = store().await;
    let (b_root, b) = store().await;
    let id = Uuid::new_v4();
    draft(&a, id, "Page", "<p>New</p>").await;
    draft(&b, id, "Page", "<p>Other</p>").await;
    let p = package(&a, None).await;
    let mut options = Options::default();
    let r = review(&b, &p, &mut options).await;
    assert_eq!(r.rows[0].group, Group::Conflicting);
    options.choices.insert(id, Choice::Incoming);
    assert!(b.apply_space(&p, &options, ORIGIN, 0).await.is_err());
    options.choices.insert(id, Choice::Copy);
    assert_eq!(apply(&b, &p, &options).await.len(), 1);
    drop(b);
    let b = Store::load(b_root.0.clone()).await.unwrap();
    assert!(b.get(id).await.unwrap().content.contains("Other"));
    assert!(b.get(p.fresh_id(id)).await.unwrap().content.contains("New"));
    review(&b, &p, &mut options).await;
    assert!(apply(&b, &p, &options).await.is_empty());
}

#[tokio::test]
async fn explicit_deletion_browser_race_and_absence_are_distinct() {
    let (_a, a) = store().await;
    let (_b, b) = store().await;
    let id = Uuid::new_v4();
    draft(&a, id, "One", "<p>Base</p>").await;
    let p = package(&a, None).await;
    let mut options = Options::default();
    let space = review(&b, &p, &mut options).await.space;
    apply(&b, &p, &options).await;
    let private = Uuid::new_v4();
    b.save_draft_in_space(private, Some("Private".into()), None, None, space)
        .await
        .unwrap();
    a.delete(id).await.unwrap();
    let deleted = package(&a, None).await;
    let r = review(&b, &deleted, &mut options).await;
    assert_eq!(r.rows[0].group, Group::Deleted);
    assert_eq!(r.rows[1].group, Group::LocallyChanged);
    b.update(id, None, Some("<p>Still here</p>".into()), None)
        .await
        .unwrap();
    let Apply::Changed(r) = b.apply_space(&deleted, &options, ORIGIN, 0).await.unwrap() else {
        panic!("lost race")
    };
    assert_eq!(r.rows[0].group, Group::Conflicting);
    options.token = Some(r.token);
    options.choices.insert(id, Choice::Incoming);
    apply(&b, &deleted, &options).await;
    assert!(b.get(id).await.is_none());
    assert!(b.get(private).await.is_some());
    assert_eq!(b.list_deleted().await.len(), 1);
    assert!(b.restore(id).await.unwrap().is_some());
    let history = b.versions(id).await.unwrap().unwrap();
    let mut found = false;
    for rev in history.entries {
        if b.preview(id, Some(rev.id), &history.token)
            .await
            .unwrap()
            .unwrap()
            .html
            .contains("Still here")
        {
            found = true;
        }
    }
    assert!(found);
}

#[tokio::test]
async fn broken_assets_unsupported_formats_and_unsafe_names_fail_before_apply() {
    let (_root, db) = store().await;
    let id = Uuid::new_v4();
    draft(
        &db,
        id,
        "Hello",
        r#"<img src="data:image/png;base64,QUJD">"#,
    )
    .await;
    let p = package(&db, None).await;
    let mut manifest = p.manifest;
    let mut objects = BTreeMap::new();
    for rev in &manifest.documents[0].entries {
        let snap = Snapshot::read(&p.scratch.0, &rev.snapshot).await.unwrap();
        for key in snap.assets().chain(std::iter::once(&rev.snapshot)) {
            objects.insert(key.clone(), p.scratch.0.join(key));
        }
    }
    for i in 0..6 {
        let mut paths = objects.clone();
        let mut m: Manifest =
            serde_json::from_slice(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        match i {
            0 => m.version = 10,
            1 => m.documents[0].filename = "../outside.md".into(),
            2 => m.documents[0].entries[0].parent = Some(id),
            3 => {
                paths.remove(&digest(b"ABC"));
            }
            4 => m.documents[0].chain[0].revision = Uuid::new_v4(),
            _ => m.documents[0].filename = "C:\\notes.md".into(),
        }
        let dir = Scratch::new().await.unwrap();
        archive::pack(&dir.0, &m, paths).await.unwrap();
        assert!(
            Package::read(dir).await.is_err(),
            "accepted damaged manifest {i}"
        );
    }
    let mut other = manifest.documents.remove(0);
    let mut duplicate: Item = serde_json::from_slice(&serde_json::to_vec(&other).unwrap()).unwrap();
    duplicate.filename = "hello.md".into();
    other.id = Uuid::new_v4();
    manifest.documents = vec![other, duplicate];
    let dir = Scratch::new().await.unwrap();
    archive::pack(&dir.0, &manifest, objects).await.unwrap();
    assert!(Package::read(dir).await.is_err());
}

#[tokio::test]
async fn archive_reader_rejects_duplicate_corrupt_truncated_and_link_entries() {
    let (_root, db) = store().await;
    draft(&db, Uuid::new_v4(), "A", "<p>One</p>").await;
    let temp = export(&db, None).await;
    let clean = fs::read(temp.0.join("package")).await.unwrap();
    let first = clean.windows(8).position(|v| v == b"objects/").unwrap();
    for i in 0..6 {
        let mut bytes = clean.clone();
        match i {
            0 => bytes[first + 512] ^= 1,
            1 => bytes[first + 156] = b'2',
            2 => bytes[first..first + 3].copy_from_slice(b"../"),
            3 => {
                bytes.pop();
            }
            4 => bytes
                .splice(
                    first..first,
                    clean[first..clean.len() - 1024].iter().copied(),
                )
                .for_each(drop),
            _ => bytes[first + 8] = b'A',
        }
        let scratch = Scratch::new().await.unwrap();
        fs::write(scratch.0.join("package"), bytes).await.unwrap();
        assert!(
            Package::read(scratch).await.is_err(),
            "accepted corrupt archive {i}"
        );
    }
}

#[tokio::test]
async fn identical_edits_share_one_checkpoint_and_the_next_change_has_a_base() {
    for sealed in [false, true] {
        let (_a, a) = store().await;
        let (_b, b) = store().await;
        let id = Uuid::new_v4();
        draft(&a, id, "One", "<p>Start</p>").await;
        let original = package(&a, None).await;
        let mut options = Options::default();
        let space = review(&b, &original, &mut options).await.space;
        apply(&b, &original, &options).await;
        for db in [&a, &b] {
            db.update(id, None, Some("<p>Same change</p>".into()), None)
                .await
                .unwrap();
        }
        if sealed {
            package(&a, None).await;
        }
        let same = package(&b, space).await;
        review(&a, &same, &mut options).await;
        apply(&a, &same, &options).await;
        assert_eq!(a.versions(id).await.unwrap().unwrap().entries.len(), 2);
        let back = package(&a, None).await;
        assert_eq!(
            review(&b, &back, &mut options).await.rows[0].group,
            Group::Unchanged
        );
        assert!(apply(&b, &back, &options).await.is_empty());
        a.update(id, None, Some("<p>Next change</p>".into()), None)
            .await
            .unwrap();
        let next = package(&a, None).await;
        assert_eq!(
            review(&b, &next, &mut options).await.rows[0].group,
            Group::Updated
        );
        apply(&b, &next, &options).await;
        assert_eq!(b.versions(id).await.unwrap().unwrap().entries.len(), 3);
        assert!(b.get(id).await.unwrap().content.contains("Next change"));
        let old = review(&b, &original, &mut options).await;
        assert_eq!(old.rows[0].group, Group::LocallyChanged);
        assert!(apply(&b, &original, &options).await.is_empty());
    }
}
