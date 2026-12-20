use super::*;
use compare::{Choice, Current, Group, Row};
use transaction::Batch;

#[derive(Serialize)]
pub(crate) struct Outcome {
    pub(crate) changed: Vec<Uuid>,
    pub(crate) created: bool,
    name: String,
    copies: Vec<String>,
    kept: usize,
    skipped: usize,
    words: usize,
}

pub(crate) enum Apply {
    Changed(Review),
    Done(Outcome),
}

struct Incoming<'a> {
    package: &'a Package,
    origin: &'a str,
    item: &'a Item,
    row: &'a Row,
    remap: &'a BTreeMap<Uuid, Uuid>,
    choice: Choice,
    space: Option<Uuid>,
}

async fn install_assets(
    from: &Path,
    to: &Path,
    snapshot: &Snapshot,
    installed: &mut HashSet<String>,
) -> io::Result<()> {
    for key in snapshot.assets() {
        if !installed.insert(key.clone()) {
            continue;
        }
        let path = to.join(key);
        if fs::try_exists(&path).await? {
            if transaction::hash_file(&path).await? != *key {
                return Err(invalid());
            }
        } else {
            // The object can be a large drawing bitmap. Keep incomplete
            // copies out of the content-addressed store even after a crash.
            let temp = to.join(format!("{}.part", Uuid::new_v4()));
            let mut input = fs::File::open(from.join(key)).await?;
            let len = input.metadata().await?.len();
            let result = async {
                let mut out = fs::File::create_new(&temp).await?;
                archive::transfer(&mut input, &mut out, len, key).await?;
                out.sync_all().await?;
                drop(out);
                fs::rename(&temp, &path).await
            }
            .await;
            if result.is_err() {
                let _ = fs::remove_file(temp).await;
            }
            result?;
        }
    }
    Ok(())
}

impl Incoming<'_> {
    // Append missing versions once. The existing history UI expects a linear
    // timeline, so re-parent those entries locally while retaining every
    // version UUID and restore reference. Exchange ancestry is independent.
    async fn merge(
        &self,
        dir: &Path,
        timeline: &mut Timeline,
        id: Uuid,
        keep: bool,
    ) -> io::Result<(Snapshot, Vec<Point>, bool)> {
        let existing: HashMap<_, _> = timeline
            .entries
            .iter()
            .enumerate()
            .map(|(i, r)| (r.id, i))
            .collect();
        // Independent edits can produce the same automatic checkpoint.
        // Match only siblings with identical snapshots. Named, pinned and
        // restored versions retain their distinct identities.
        let automatic = |r: &Revision| {
            r.parent.is_some() && r.name.is_none() && !r.pinned && r.restored_from.is_none()
        };
        let siblings: HashMap<_, _> = timeline
            .entries
            .iter()
            .filter(|r| automatic(r))
            .map(|r| (r.parent, r.id))
            .collect();
        let mut aliases = timeline.aliases(self.item);
        let mut coalesced = HashSet::new();
        let from = &self.package.scratch.0;
        let mut installed = HashSet::new();
        let mut last = None;
        for version in &self.item.entries {
            let canonical = aliases.get(&version.id).unwrap_or(&version.id);
            if let Some(&i) = existing.get(canonical) {
                if !keep {
                    let old = &mut timeline.entries[i];
                    old.pinned = version.pinned;
                    old.name = version.name.clone();
                }
                if version.id == self.item.latest().id {
                    // This record's projected content was checked against the
                    // local object in the plan. Preserve local URL spelling on
                    // a name or pin change without appending a body edit.
                    last = Some(Snapshot::read(dir, &timeline.entries[i].snapshot).await?);
                }
                continue;
            }
            let mut snapshot = Snapshot::read(from, &version.snapshot).await?;
            if !self.remap.is_empty() {
                snapshot.translate("", self.remap);
            }
            if snapshot
                .attachments
                .keys()
                .any(|name| markdown::attachment_owner(name) != Some(id))
            {
                return Err(invalid());
            }
            let mut rev = version.clone();
            if !self.remap.is_empty() {
                rev.snapshot = digest(&serde_json::to_vec(&snapshot)?);
            }
            let parent = rev.parent.map(|p| *aliases.get(&p).unwrap_or(&p));
            if let Some(&same) = siblings.get(&parent).filter(|_| automatic(&rev)) {
                let old = &timeline.entries[existing[&same]];
                let mut projected = old.clone();
                if projected.snapshot != rev.snapshot {
                    projected.project(dir, self.origin).await?;
                }
                if projected.snapshot == rev.snapshot {
                    aliases.insert(rev.id, same);
                    coalesced.insert(same);
                    last = Some(Snapshot::read(dir, &old.snapshot).await?);
                    continue;
                }
            }
            install_assets(from, dir, &snapshot, &mut installed).await?;
            rev.snapshot = intern(dir, &serde_json::to_vec(&snapshot)?).await?;
            rev.restored_from = rev.restored_from.map(|p| *aliases.get(&p).unwrap_or(&p));
            rev.number = timeline.entries.len() + 1;
            rev.parent = timeline.entries.last().map(|r| r.id);
            timeline.entries.push(rev);
            last = Some(snapshot);
        }
        let mut chain = self.item.chain.clone();
        for point in &mut chain {
            if let Some(id) = aliases.get(&point.revision) {
                point.revision = *id;
            }
            coalesced.remove(&point.revision);
        }
        // A delete and restore between exchanges can produce identical
        // intermediate checkpoints with distinct local UUIDs. Give each
        // unmapped sibling a shared point before publishing the merged head.
        // Otherwise a later rename or pin makes it look like a new version.
        if !coalesced.is_empty() {
            chain.extend(
                timeline
                    .entries
                    .iter()
                    .filter(|r| coalesced.contains(&r.id))
                    .map(|r| Point {
                        id: Uuid::new_v4(),
                        revision: r.id,
                    }),
            );
        }
        // A resolution can arrive with both branches already linearized on
        // the other server. Reuse that ordering when it includes every local
        // version. Appending the missing branch after our own winning version
        // would otherwise manufacture another copy of the winning checkpoint.
        let order: HashMap<_, _> = self
            .item
            .entries
            .iter()
            .enumerate()
            .map(|(i, r)| (*aliases.get(&r.id).unwrap_or(&r.id), i))
            .collect();
        let extra = timeline.entries.iter().any(|r| !order.contains_key(&r.id));
        if !keep && !extra && order.len() == self.item.entries.len() {
            timeline.entries.sort_by_key(|r| order[&r.id]);
            let mut parent = None;
            for (i, entry) in timeline.entries.iter_mut().enumerate() {
                entry.number = i + 1;
                entry.parent = parent;
                parent = Some(entry.id);
            }
        }
        Ok((
            last.ok_or_else(invalid)?,
            chain,
            extra || !coalesced.is_empty(),
        ))
    }

    async fn stage(
        &self,
        state: &State,
        index: &mut LibraryIndex,
        batch: &mut Batch,
        scratch: &Scratch,
        local: Option<Current>,
        copy: bool,
    ) -> Result<Document, StoreError> {
        let item = self.item;
        let id = if copy || self.remap.contains_key(&item.id) {
            self.remap[&item.id]
        } else {
            item.id
        };
        if local.is_none() && state.index.documents.contains_key(&id) {
            return Err(StoreError::FileChanged);
        }
        let keep = !copy && matches!(self.choice, Choice::Local | Choice::Both);
        let old = state.index.documents.get(&id);
        let now = state.history.now();
        let dir = folder(&state.directory, id);
        fs::create_dir_all(&dir).await?;
        let (mut timeline, prior, disk) = if let Some(mut here) = local {
            if here.history.entries.is_empty() {
                install_assets(
                    &self.package.scratch.0,
                    &dir,
                    &here.snapshot,
                    &mut HashSet::new(),
                )
                .await?;
                here.history
                    .append(&dir, &here.snapshot, now, "Baseline", None, None)
                    .await?;
            }
            here.history
                .checkpoint(&dir, now, "Before Space update")
                .await?;
            if here.external {
                here.history
                    .append(&dir, &here.snapshot, now, "External edit", None, None)
                    .await?;
            }
            (here.history, Some(here.snapshot), Some(here.disk))
        } else {
            (
                Timeline {
                    version: 1,
                    entries: Vec::new(),
                    pending: None,
                    exchange: None,
                },
                None,
                None,
            )
        };
        let (mut snap, incoming_chain, extra) = self.merge(&dir, &mut timeline, id, keep).await?;
        let mut draft = Document::blank(id);
        draft.space_id = self.space;
        draft.created_at = old.map_or(item.created_at, |m| m.created_at);
        draft.updated_at = item.updated_at;
        draft.deleted_at = item.deleted_at;
        let mut filename = self.row.filename.clone();
        if keep {
            snap = prior.ok_or_else(invalid)?;
            let previous = old.ok_or_else(invalid)?;
            draft.updated_at = previous.updated_at;
            draft.deleted_at = previous.deleted_at;
            filename = previous.filename.clone();
        }
        let (mut doc, files) = snap.unpack(&dir, &draft).await?;
        if copy {
            doc.title = self.row.copy_title.clone();
            filename = self.row.copy_filename.clone();
            synchronize_board_heading(&mut doc);
            if let Some(board) = &doc.board_markdown {
                doc.content = board_html(board);
                snap.source = board.clone();
            }
            snap.title = doc.title.clone();
        }
        if snap != timeline.latest(&dir).await? {
            timeline
                .append(
                    &dir,
                    &snap,
                    now,
                    if copy {
                        "Imported copy"
                    } else if keep {
                        "Kept local"
                    } else {
                        "Used incoming"
                    },
                    None,
                    None,
                )
                .await?;
        }
        let chain = if id != item.id {
            vec![timeline.point()?]
        } else if self.row.group == Group::Conflicting
            || extra
            || timeline
                .entries
                .last()
                .is_none_or(|r| Some(r.id) != incoming_chain.last().map(|p| p.revision))
            || timeline
                .exchange
                .as_ref()
                .and_then(|e| e.chain.last())
                .is_some_and(|head| !incoming_chain.contains(head))
        {
            let mut parents = timeline
                .exchange
                .as_ref()
                .map(|x| x.chain.clone())
                .unwrap_or_default();
            let known: HashSet<_> = parents.iter().map(|p| p.id).collect();
            parents.extend(
                incoming_chain
                    .into_iter()
                    .filter(|v| !known.contains(&v.id)),
            );
            if self.row.group == Group::Conflicting
                || extra
                || parents.last().map(|p| p.revision) != timeline.entries.last().map(|r| r.id)
            {
                parents.push(timeline.point()?);
            }
            parents
        } else {
            incoming_chain
        };
        timeline.set_chain(chain)?;
        if copy && self.choice == Choice::Copy {
            timeline.exchange.as_mut().unwrap().copied_from = Some((item.id, item.head().id));
        }
        let generation = Uuid::new_v4();
        timeline.write(&state.directory, id, generation).await?;
        doc.timeline = Some(generation);
        let live = folder_for(&state.directory, &index.spaces, self.space);
        for (name, bytes) in &files {
            if fs::try_exists(live.join(name)).await? {
                if transaction::hash_file(&live.join(name)).await? != digest(bytes)
                    || !old.is_some_and(|m| m.images.contains_key(name))
                {
                    return Err(bad(format!(
                        "Another file occupies {name}. Move it aside and review again."
                    ))
                    .into());
                }
            } else {
                batch.stage(scratch, name.clone(), None, bytes).await?;
            }
        }
        if let Some(meta) = old {
            if filename != meta.filename {
                batch.obsolete(meta.filename.clone(), disk.clone().ok_or_else(invalid)?);
            }
            for name in meta.images.keys().filter(|n| !files.contains_key(*n)) {
                batch.obsolete(
                    name.clone(),
                    transaction::hash_file(&live.join(name)).await?,
                );
            }
        }
        let expected = disk.filter(|_| old.is_some_and(|m| m.filename == filename));
        batch
            .stage(scratch, filename.clone(), expected, doc.source().as_bytes())
            .await?;
        index.documents.insert(
            id,
            DocumentMetadata::from_document(&doc, filename, snap.images),
        );
        Ok(doc)
    }
}

impl Store {
    pub(crate) async fn apply_space(
        &self,
        package: &Package,
        options: &Options,
        origin: &str,
        limit: usize,
    ) -> Result<Apply, StoreError> {
        let mut state = self.state.write().await;
        let mut plan = package.plan(&state, options, origin, limit).await?;
        let review = plan.review;
        if options.token.as_ref() != Some(&review.token) {
            return Ok(Apply::Changed(review));
        }
        let mut index = state.index.clone();
        if review.new_space {
            index.spaces.insert(
                review.space.ok_or_else(invalid)?,
                Space {
                    name: review.name.clone(),
                    folder: review.folder.clone(),
                    watch: false,
                },
            );
        }
        let mut result = Outcome {
            changed: vec![],
            created: review.new_space,
            name: review.name.clone(),
            copies: vec![],
            kept: 0,
            skipped: 0,
            words: review.words,
        };
        let mut batch = Batch::new(review.folder.clone());
        let scratch = Scratch::new().await?;
        let mut staged = Vec::new();
        let mut remap = BTreeMap::new();
        let skip = |row: &Row| package.sync && options.automatic && row.group == Group::Conflicting;
        for row in &review.rows {
            if skip(row) {
                continue;
            }
            let choice = options.choices.get(&row.id);
            if !row.choices.is_empty() && !choice.is_some_and(|c| row.choices.contains(c)) {
                return Err(bad("Resolve each conflict before applying.").into());
            }
            if (review.new_space && review.matched)
                || (row.choices.contains(&Choice::Copy) && choice == Some(&Choice::Copy))
            {
                remap.insert(row.id, package.fresh_id(row.id));
            }
        }
        for (item, row) in package.manifest.documents.iter().zip(&review.rows) {
            if skip(row) || matches!(row.group, Group::LocallyChanged | Group::Unchanged) {
                continue;
            }
            let choice = if row.choices.is_empty() {
                Choice::Incoming
            } else {
                options.choices[&row.id]
            };
            if choice == Choice::Skip {
                result.skipped += 1;
                continue;
            }
            let input = Incoming {
                package,
                origin,
                item,
                row,
                remap: &remap,
                choice,
                space: review.space,
            };
            if choice != Choice::Copy {
                let local = plan.currents.remove(&row.id);
                staged.push(
                    input
                        .stage(&state, &mut index, &mut batch, &scratch, local, false)
                        .await?,
                );
                if matches!(choice, Choice::Local | Choice::Both) {
                    result.kept += 1;
                }
            }
            if matches!(choice, Choice::Both | Choice::Copy) {
                let mut copies = remap.clone();
                copies.insert(row.id, package.fresh_id(row.id));
                let extra = Incoming {
                    remap: &copies,
                    ..input
                };
                staged.push(
                    extra
                        .stage(&state, &mut index, &mut batch, &scratch, None, true)
                        .await?,
                );
                result.copies.push(row.copy_title.clone());
            }
        }
        if review.words != 0 {
            let path = state.directory.join(SPELLING_WORDS_FILE);
            let old = if fs::try_exists(&path).await? {
                Some(transaction::hash_file(&path).await?)
            } else {
                None
            };
            batch
                .stage(
                    &scratch,
                    SPELLING_WORDS_FILE.into(),
                    old,
                    &serde_json::to_vec_pretty(&plan.dictionary).map_err(io::Error::from)?,
                )
                .await?;
        }
        if !staged.is_empty() || result.created || review.words != 0 {
            // Staging large scenes takes time. Recheck after staging as well.
            let fresh = package.plan(&state, options, origin, limit).await?;
            if fresh.review.token != review.token {
                return Ok(Apply::Changed(fresh.review));
            }
            batch
                .commit(&state.directory, &scratch, &mut index, review.new_space)
                .await?;
            state.index = index;
            for mut doc in staged {
                let id = doc.id;
                if let Some((folder, meta)) = state.tracked_markdown(id) {
                    doc.markdown_file = Some(
                        markdown_version(&folder.join(&meta.filename), doc.source().as_bytes())
                            .await,
                    );
                }
                state.history.schedule(id, None);
                result.changed.push(id);
                if let Some(old) = state.documents.insert(id, doc).and_then(|d| d.timeline) {
                    let _ = fs::remove_file(index_path(&state.directory, id, old)).await;
                }
            }
            // Manual imports are local edits, including dictionary-only updates.
            // Wake only this Space through the normal debounce and retry path.
            if !package.sync {
                state.connected.changed(review.space);
            }
        }
        Ok(Apply::Done(result))
    }
}
