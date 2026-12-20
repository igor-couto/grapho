//! Comparison has no commit side effects and knows nothing about HTTP or tar.
use super::*;

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Group {
    Added,
    Updated,
    Renamed,
    Unchanged,
    LocallyChanged,
    Deleted,
    Restored,
    Conflicting,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Choice {
    Local,
    Incoming,
    Both,
    Copy,
    Skip,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Options {
    #[serde(skip)]
    pub(super) automatic: bool,
    #[serde(default)]
    pub(crate) folder: Option<PathBuf>,
    #[serde(default)]
    pub(super) fork: bool,
    #[serde(default)]
    pub(super) choices: BTreeMap<Uuid, Choice>,
    pub(super) token: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Row {
    pub id: Uuid,
    pub group: Group,
    pub filename: String,
    pub copy_filename: String,
    pub copy_title: String,
    pub reason: String,
    pub incoming: String,
    pub local: String,
    pub choices: Vec<Choice>,
}

#[derive(Serialize)]
pub(crate) struct Review {
    ticket: Uuid,
    pub(crate) token: String,
    pub(super) name: String,
    pub(super) space: Option<Uuid>,
    pub(super) new_space: bool,
    pub(super) matched: bool,
    pub(super) folder: Option<PathBuf>,
    pub(super) rows: Vec<Row>,
    links: links::Headings,
    warnings: Vec<String>,
    pub(super) words: usize,
}

pub(super) struct Current {
    pub history: Timeline,
    pub snapshot: Snapshot,
    pub disk: String,
    pub external: bool,
}

impl Current {
    // A UUID is a claim of ancestry, not proof of content. Check each reused
    // revision and each alias created by identical edits against our own
    // immutable snapshot, after the same origin translation as on export.
    async fn verify_common(&self, item: &Item, dir: &Path, origin: &str) -> io::Result<()> {
        let local: HashMap<_, _> = self.history.entries.iter().map(|r| (r.id, r)).collect();
        let points: HashMap<_, _> = self
            .history
            .exchange
            .iter()
            .flat_map(|x| &x.chain)
            .map(|p| (p.id, p.revision))
            .collect();
        let incoming: HashMap<_, _> = item.entries.iter().map(|r| (r.id, r)).collect();
        let aliases = item
            .chain
            .iter()
            .filter_map(|p| points.get(&p.id).map(|id| (*id, incoming[&p.revision])));
        let mut projected = HashMap::new();
        for (id, version) in item
            .entries
            .iter()
            .filter(|r| local.contains_key(&r.id))
            .map(|r| (r.id, r))
            .chain(aliases)
        {
            let here = local.get(&id).ok_or_else(invalid)?;
            if here.snapshot != version.snapshot {
                if let std::collections::hash_map::Entry::Vacant(slot) = projected.entry(id) {
                    let mut record = (*here).clone();
                    record.project(dir, origin).await?;
                    slot.insert(record.snapshot);
                }
                if projected[&id] != version.snapshot {
                    return Err(bad(
                        "A shared version has inconsistent content. Check both histories.",
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) async fn read(state: &State, id: Uuid, scratch: &Path) -> Result<Self, StoreError> {
        state.check_files(id).await?;
        let doc = &state.documents[&id];
        let meta = &state.index.documents[&id];
        let dir = folder(&state.directory, id);
        let live = state.folder_for(doc.space_id);
        let history = Timeline::load(&state.directory, doc).await?;
        let mut snapshot = if history.entries.is_empty() {
            Snapshot::capture(scratch, live, doc, &meta.images, &Files::new()).await?
        } else {
            history.latest(&dir).await?
        };
        let disk = transaction::hash_file(&live.join(&meta.filename)).await?;
        let external = disk != digest(doc.source().as_bytes());
        if external {
            if state.tracked_markdown(id).is_none() && !matches!(snapshot.kind, Kind::Extension(_))
            {
                return Err(bad(format!(
                    "{} changed outside Grapho. Restart and review again.",
                    meta.filename
                ))
                .into());
            }
            snapshot.source = fs::read_to_string(live.join(&meta.filename)).await?;
            if digest(snapshot.source.as_bytes()) != disk {
                return Err(StoreError::FileChanged);
            }
            if let Kind::Extension(kind) = &snapshot.kind {
                // Never append a malformed local edit as a version during a merge.
                ExtensionBody::from_source(kind, snapshot.source.clone())?;
            }
            snapshot
                .attachments
                .retain(|name, _| snapshot.source.contains(name));
            snapshot
                .images
                .retain(|name, _| snapshot.attachments.contains_key(name));
        } else if !snapshot.matches_source(doc.source()) {
            return Err(StoreError::FileChanged);
        }
        for name in meta.images.keys() {
            if !name.contains(&transaction::hash_file(&live.join(name)).await?) {
                return Err(bad(format!(
                    "The image {name} has changed. Recover the original before importing."
                ))
                .into());
            }
        }
        Ok(Self {
            history,
            snapshot,
            disk,
            external,
        })
    }
}

struct Decision {
    group: Group,
    reason: &'static str,
    unrelated: bool,
}

impl Decision {
    fn new(group: Group) -> Self {
        Self {
            group,
            reason: "",
            unrelated: false,
        }
    }
    fn unrelated() -> Self {
        Self {
            group: Group::Conflicting,
            reason: "No shared history for this UUID. Only a separate copy is safe.",
            unrelated: true,
        }
    }
}

// A receipt for an earlier head always wins over wall clocks. Unpublished
// edits (including pending checkpoints and external files) dirty the local tip.
fn compare(
    item: &Item,
    incoming: &Snapshot,
    local: &Current,
    origin: &str,
) -> io::Result<Decision> {
    use Group::*;
    let Some(exchange) = &local.history.exchange else {
        return Ok(Decision::unrelated());
    };
    let prior = exchange.chain.last().ok_or_else(invalid)?;
    let dirty = local.external || exchange.baseline != local.history.fingerprint()?;
    if exchange.chain.iter().any(|p| p.id == item.head().id) {
        return Ok(Decision::new(if !dirty && prior.id == item.head().id {
            Unchanged
        } else {
            LocallyChanged
        }));
    }
    let incoming_heads: HashMap<_, _> = item.chain.iter().map(|p| (p.id, p.revision)).collect();
    let Some(base) = exchange
        .chain
        .iter()
        .rev()
        .find(|p| incoming_heads.contains_key(&p.id))
    else {
        return Ok(Decision::unrelated());
    };
    let mut here = local.snapshot.clone();
    here.translate(origin, &BTreeMap::new());
    let ancestor = &item
        .entries
        .iter()
        .find(|r| r.id == incoming_heads[&base.id])
        .ok_or_else(invalid)?
        .snapshot;
    if dirty || prior != base {
        // The history metadata can change without a body edit. Do not lose
        // locally edited names or pins when another device also advanced.
        let labels: HashMap<_, _> = local.history.entries.iter().map(|r| (r.id, r)).collect();
        let aliases = local.history.aliases(item);
        if item.entries.iter().any(|r| {
            labels
                .get(aliases.get(&r.id).unwrap_or(&r.id))
                .is_some_and(|old| old.name != r.name || old.pinned != r.pinned)
        }) {
            return Ok(Decision {
                group: Conflicting,
                reason: "The copies also differ in version names or pins. Choose which labels to retain.",
                unrelated: false,
            });
        }
    }
    let local_changed =
        (dirty || prior != base) && digest(&serde_json::to_vec(&here)?) != *ancestor;
    let incoming_changed = item.latest().snapshot != *ancestor;
    if local_changed && !incoming_changed {
        return Ok(Decision::new(LocallyChanged));
    }
    if local_changed && here != *incoming {
        return Ok(Decision {
            group: Conflicting,
            reason: "Both copies changed since their last common exchange.",
            unrelated: false,
        });
    }
    if here == *incoming {
        return Ok(Decision {
            group: Updated,
            reason: "Identical content. Combine version histories.",
            unrelated: false,
        });
    }
    Ok(Decision::new(if incoming.deleted && !here.deleted {
        Deleted
    } else if !incoming.deleted && here.deleted {
        Restored
    } else if incoming.title != here.title {
        Renamed
    } else {
        Updated
    }))
}

fn describe(snapshot: &Snapshot) -> String {
    let kind = match snapshot.kind {
        Kind::Board => "Board",
        Kind::Document => "Document",
        Kind::Extension(ref id) => crate::extensions::by_type(id).map_or(id.as_str(), |m| m.label),
        _ => "Drawing",
    };
    let detail = match snapshot.kind {
        Kind::Drawing | Kind::Legacy => Cow::Owned(snapshot.summary(None)),
        Kind::Extension(_) => Cow::Owned(snapshot.words()),
        _ => Cow::Borrowed(snapshot.source.as_str()),
    }
    .split_whitespace()
    .take(36)
    .collect::<Vec<_>>()
    .join(" ")
    .chars()
    .take(180)
    .collect::<String>();
    format!(
        "{} · {kind}{} · {detail}",
        snapshot.title,
        if snapshot.deleted { " · Deleted" } else { "" }
    )
}

pub(super) struct Plan {
    pub review: Review,
    pub currents: HashMap<Uuid, Current>,
    pub dictionary: SpellingWords,
}

impl Package {
    pub(super) fn fresh_id(&self, id: Uuid) -> Uuid {
        let bytes = Sha256::digest([self.ticket.as_bytes().as_slice(), id.as_bytes()].concat());
        Uuid::from_bytes(bytes[..16].try_into().unwrap())
    }

    pub(super) async fn plan(
        &self,
        state: &State,
        options: &Options,
        origin: &str,
        limit: usize,
    ) -> Result<Plan, StoreError> {
        use Group::*;
        if limit > 0 && self.largest_drawing > limit.saturating_mul(1024 * 1024) {
            return Err(StoreError::VersionTooLarge);
        }
        let m = &self.manifest;
        let general = state.index.general_id == Some(m.space);
        let matched = general || state.index.spaces.contains_key(&m.space);
        if self.sync && (!matched || general || options.fork || options.folder.is_some()) {
            return Err(StoreError::UnknownSpace);
        }
        let fork = options.fork && matched;
        let new_space = !matched || fork;
        let space = if fork {
            Some(self.fresh_id(m.space))
        } else if general {
            None
        } else {
            Some(m.space)
        };
        let (name, folder) = if new_space {
            let taken = |s: &str| {
                s.eq_ignore_ascii_case("General")
                    || state
                        .index
                        .spaces
                        .values()
                        .any(|v| v.name.to_lowercase() == s.to_lowercase())
            };
            let mut name = m.name.clone();
            for n in 1.. {
                if !taken(&name) {
                    break;
                }
                name = format!(
                    "{} (import {n})",
                    m.name.chars().take(58).collect::<String>().trim_end()
                );
            }
            if let Some(path) = &options.folder {
                if !path.is_absolute() || path.as_os_str().len() > 4096 {
                    return Err(bad("Enter an absolute destination folder on this server.").into());
                }
                let key = directory_key(path).await?;
                if key == directory_key(&state.directory).await?
                    || key.starts_with(directory_key(&state.directory).await?.join(".grapho"))
                    || fs::try_exists(path.join(INDEX_FILE)).await?
                    || state.check_space_folders(path, &key, None).await.is_err()
                {
                    return Err(
                        bad("Choose a separate folder without another library or Space.").into(),
                    );
                }
            }
            (name, options.folder.clone())
        } else {
            state.require_available_space(space)?;
            if options.folder.is_some() {
                return Err(bad("An update keeps its local folder.").into());
            }
            space.map_or_else(
                || ("General".into(), None),
                |id| {
                    let s = &state.index.spaces[&id];
                    (s.name.clone(), s.folder.clone())
                },
            )
        };
        let live = folder.as_deref().unwrap_or(&state.directory);
        let mut names = if new_space && !fs::try_exists(live).await? {
            FilenameSet::empty(live)
        } else {
            FilenameSet::read(live).await?
        };
        let mut titles = HashSet::new();
        let mut copies = HashSet::new();
        for (&id, meta) in &state.index.documents {
            if state.folder_for(meta.space_id) == live {
                names.reserve(&meta.filename);
            }
            if meta.space_id == space {
                titles.insert(meta.title.clone());
                if !new_space && !self.sync && meta.timeline.is_some() {
                    let t = Timeline::load(&state.directory, &state.documents[&id]).await?;
                    if let Some(pair) = t.exchange.and_then(|e| e.copied_from) {
                        copies.insert(pair);
                    }
                }
            }
        }
        let mut dictionary = read_spelling_words(&state.directory).await?;
        let mut stamp = Sha256::new();
        stamp.update(
            serde_json::to_vec(&(
                directory_key(live).await?,
                &dictionary.get(&spelling_scope(space)),
            ))
            .map_err(io::Error::from)?,
        );
        let words = dictionary.entry(spelling_scope(space)).or_default();
        let before = words.len();
        words.extend(m.words.iter().cloned());
        let mut review = Review {
            ticket: self.ticket,
            token: String::new(),
            name,
            space,
            new_space,
            matched,
            folder: folder.clone(),
            rows: Vec::new(),
            links: self.links.clone(),
            warnings: self.warnings.clone(),
            words: words.len() - before,
        };
        let mut currents = HashMap::new();
        for item in &m.documents {
            let id = item.id;
            let incoming = Snapshot::read(&self.scratch.0, &item.latest().snapshot).await?;
            let suffix = incoming.suffix()?;
            let mut local = String::new();
            let mut owned = None;
            let mut decision = if fork || !state.index.documents.contains_key(&id) {
                Decision::new(if incoming.deleted { Deleted } else { Added })
            } else if copies.contains(&(id, item.head().id)) {
                Decision::new(Unchanged)
            } else if state.index.documents[&id].space_id != space {
                Decision::unrelated()
            } else {
                let current = Current::read(state, id, &self.scratch.0).await?;
                let meta = &state.index.documents[&id];
                stamp.update(
                    serde_json::to_vec(&(meta, &current.history, &current.disk))
                        .map_err(io::Error::from)?,
                );
                owned = Some(meta.filename.as_str());
                local = describe(&current.snapshot);
                current
                    .verify_common(item, &super::folder(&state.directory, id), origin)
                    .await?;
                let mut d = compare(item, &incoming, &current, origin)?;
                if self.sync && d.unrelated {
                    // This is an explicit pairing, never a guess by name.
                    // Present both branches for a human decision.
                    d.unrelated = false;
                    d.reason = "No shared history. Compare the two versions before choosing.";
                }
                currents.insert(id, current);
                d
            };
            let mut filename = item.filename.clone();
            if !decision.unrelated && !matches!(decision.group, LocallyChanged | Unchanged) {
                // Folder contents differ between hosts. Keep an existing
                // local filename for ordinary edits, including prior claims
                // such as Notes (2).md. Title changes still go through the
                // ancestry comparison above.
                if self.sync
                    && owned.is_some()
                    && state.index.documents[&id].title == incoming.title
                {
                    let local = &state.index.documents[&id].filename;
                    if valid_filename(local, suffix) {
                        filename = local.clone();
                    }
                }
                filename = names
                    .claim(&incoming.title, suffix, Some(&filename), owned)
                    .await?;
                if !self.sync && filename_key(&filename) != filename_key(&item.filename) {
                    decision.group = Conflicting;
                    decision.reason =
                        "Filename taken. Accepting this version will use the alternative name shown here.";
                }
            }
            let mut copy_filename = String::new();
            let mut copy_name = String::new();
            let choices = if decision.unrelated {
                vec![Choice::Skip, Choice::Copy]
            } else if decision.group == Conflicting && owned.is_none() {
                vec![Choice::Skip, Choice::Incoming]
            } else if decision.group == Conflicting {
                vec![Choice::Local, Choice::Incoming, Choice::Both]
            } else {
                vec![]
            };
            if choices.contains(&Choice::Copy) || choices.contains(&Choice::Both) {
                copy_name = copy_title(
                    &incoming.title,
                    &titles.iter().map(String::as_str).collect(),
                );
                titles.insert(copy_name.clone());
                copy_filename = names.claim(&copy_name, suffix, None, None).await?;
            }
            review.rows.push(Row {
                id,
                group: decision.group,
                filename,
                copy_filename,
                copy_title: copy_name,
                reason: decision.reason.into(),
                incoming: describe(&incoming),
                local,
                choices,
            });
        }
        if !new_space && !self.partial {
            let present: HashSet<_> = m.documents.iter().map(|i| i.id).collect();
            for (&id, meta) in &state.index.documents {
                if meta.space_id == space && !present.contains(&id) {
                    review.rows.push(Row {
                        id,
                        group: LocallyChanged,
                        filename: meta.filename.clone(),
                        local: meta.title.clone(),
                        incoming: String::new(),
                        copy_filename: String::new(),
                        copy_title: String::new(),
                        choices: vec![],
                        reason: if self.sync {
                            "Only on this server.".into()
                        } else {
                            "Only on this server. Leave it in place.".into()
                        },
                    });
                }
            }
        }
        stamp.update(serde_json::to_vec(&review).map_err(io::Error::from)?);
        review.token = format!("{:x}", stamp.finalize());
        Ok(Plan {
            review,
            currents,
            dictionary,
        })
    }
}

impl Store {
    pub(crate) async fn review_space(
        &self,
        package: &Package,
        options: &Options,
        origin: &str,
        limit: usize,
    ) -> Result<Review, StoreError> {
        let state = self.state.read().await;
        Ok(package.plan(&state, options, origin, limit).await?.review)
    }
}
