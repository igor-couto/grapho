//! A delta is a portable Space whose version records are also addressed by
//! digest. Only missing objects travel. Both transports use the same timeline
//! seal, URL projection, package validation, comparison and journaled commit.
use super::*;
use compare::Group;
#[cfg(test)]
mod tests;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Summary {
    pub(crate) space: Uuid,
    pub(crate) name: String,
    pub(crate) heads: BTreeMap<Uuid, String>,
    pub(crate) words: String,
}

impl Summary {
    pub(crate) fn is_empty(&self) -> bool {
        // Scoped words travel as a sorted JSON array, even without documents.
        self.heads.is_empty() && self.words == digest(b"[]")
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Offer {
    manifest: Manifest<String>,
    heads: BTreeMap<Uuid, String>,
    assets: BTreeSet<String>,
    pub(crate) objects: BTreeMap<String, u64>,
}

impl Offer {
    pub(crate) fn ids(&self) -> Vec<Uuid> {
        self.manifest.documents.iter().map(|d| d.id).collect()
    }

    pub(crate) fn matches(&self, summary: &Summary) -> bool {
        self.manifest.space == summary.space
            && self.manifest.name == summary.name
            && self.heads.len() == self.manifest.documents.len()
            && self
                .heads
                .iter()
                .all(|(id, head)| summary.heads.get(id) == Some(head))
            && digest(&serde_json::to_vec(&self.manifest.words).unwrap()) == summary.words
    }

    fn check(&self, remote: Uuid) -> io::Result<()> {
        let m = &self.manifest;
        if m.version != 1
            || m.space != remote
            || remote.is_nil()
            || !valid_name(&m.name)
            || self.objects.len() > archive::MAX_OBJECTS
            || self
                .assets
                .iter()
                .any(|key| !self.objects.contains_key(key))
            || self
                .objects
                .iter()
                .any(|(key, size)| !archive::key_ok(key) || *size >= 1 << 33)
            || self.objects.values().sum::<u64>() > MAX_BYTES
            || serde_json::to_vec(self)?.len() as u64 > archive::MAX_MANIFEST
        {
            return Err(bad("Invalid sync manifest, version or Space."));
        }
        let mut budget = archive::MAX_MANIFEST;
        let mut ids = HashSet::new();
        for doc in &m.documents {
            if !ids.insert(doc.id)
                || !self.heads.contains_key(&doc.id)
                || doc.entries.is_empty()
                || doc.chain.is_empty()
            {
                return Err(invalid());
            }
            for record in &doc.entries {
                let size = self.objects.get(record).ok_or_else(invalid)?;
                budget = budget.checked_sub(*size).ok_or_else(invalid)?;
            }
        }
        Ok(())
    }
}

impl<R> Item<R> {
    fn with_entries<T>(self, entries: Vec<T>) -> Item<T> {
        Item {
            id: self.id,
            filename: self.filename,
            created_at: self.created_at,
            updated_at: self.updated_at,
            deleted_at: self.deleted_at,
            chain: self.chain,
            entries,
        }
    }
}

impl Item {
    fn tip(&self) -> io::Result<String> {
        // A shared exchange point may refer to different local version IDs
        // after coalescing identical siblings. Order, local numbering and
        // wall clocks must not turn a receipt into a new edit.
        let mut labels: Vec<_> = self
            .entries
            .iter()
            .filter(|r| r.name.is_some() || r.pinned)
            .map(|r| (&r.name, r.pinned))
            .collect();
        labels.sort_unstable();
        Ok(digest(&serde_json::to_vec(&(
            self.head().id,
            &self.latest().snapshot,
            labels,
        ))?))
    }
}

pub(crate) struct Delta {
    pub(crate) offer: Offer,
    paths: BTreeMap<String, PathBuf>,
    _scratch: Scratch,
}

impl Delta {
    // Never open a path built from a peer's object request. The map contains
    // only objects reachable from the selected records of this Space.
    pub(crate) fn object(&self, key: &str) -> Option<&Path> {
        self.paths.get(key).map(PathBuf::as_path)
    }
}

async fn stage_asset(from: &Path, to: &Path, key: &str) -> io::Result<()> {
    regular(from).await?;
    let mut input = fs::File::open(from).await?;
    let len = input.metadata().await?.len();
    let mut output = fs::File::create_new(to).await?;
    archive::transfer(&mut input, &mut output, len, key).await
}

pub(crate) struct Receiver {
    pub(crate) missing: BTreeMap<String, u64>,
    offer: Offer,
    scratch: Scratch,
    local: Uuid,
}

impl Receiver {
    pub(crate) fn path(&self, key: &str) -> Option<PathBuf> {
        self.missing
            .contains_key(key)
            .then(|| self.scratch.0.join(key))
    }

    // Restrict local deduplication to objects reachable in this Space. A
    // guessed digest must never be an oracle into another document library.
    async fn reuse(
        &mut self,
        root: &Path,
        id: Uuid,
        history: Timeline,
        origin: &str,
    ) -> io::Result<()> {
        let dir = folder(root, id);
        for mut record in history.entries {
            if self.missing.is_empty() {
                break;
            }
            let (snapshot, raw) = record.project(&dir, origin).await?;
            if self.missing.remove(&record.snapshot).is_some() {
                intern(&self.scratch.0, &raw).await?;
            }
            let raw = serde_json::to_vec(&record)?;
            if self.missing.remove(&digest(&raw)).is_some() {
                intern(&self.scratch.0, &raw).await?;
            }
            for key in snapshot.assets() {
                if self.missing.remove(key).is_some() {
                    stage_asset(&dir.join(key), &self.scratch.0.join(key), key).await?;
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn finish(self) -> Result<Package, StoreError> {
        let Self {
            offer,
            scratch,
            local,
            ..
        } = self;
        let mut sizes = offer.objects;
        for (key, &size) in &sizes {
            let file = fs::symlink_metadata(scratch.0.join(key)).await?;
            if !file.is_file() || file.len() != size {
                return Err(invalid().into());
            }
        }
        let mut documents = Vec::new();
        for item in offer.manifest.documents {
            let mut entries = Vec::new();
            for key in &item.entries {
                // Keep both may share a prefix of revision records. All keys
                // have already been checked against the original size map.
                sizes.remove(key);
                let bytes = object(&scratch.0, key).await?;
                let record: Revision = serde_json::from_slice(&bytes).map_err(io::Error::from)?;
                if serde_json::to_vec(&record).map_err(io::Error::from)? != bytes {
                    return Err(invalid().into());
                }
                entries.push(record);
            }
            let item = item.with_entries(entries);
            if item.tip()? != offer.heads[&item.id] {
                return Err(StoreError::FileChanged);
            }
            documents.push(item);
        }
        let manifest = Manifest {
            version: 1,
            space: local,
            name: offer.manifest.name,
            words: offer.manifest.words,
            documents,
        };
        Package::validate(scratch, manifest, sizes, true).await
    }
}

impl State {
    fn sync_space(&self, id: Uuid) -> Result<String, StoreError> {
        self.require_space(Some(id))?;
        self.require_available_space(Some(id))?;
        Ok(self.index.spaces[&id].name.clone())
    }
}

impl Store {
    pub(crate) async fn sync_summary(
        &self,
        space: Uuid,
        origin: &str,
    ) -> Result<Summary, StoreError> {
        let mut state = self.state.write().await;
        let name = state.sync_space(space)?;
        let words = state
            .manifest(Some(space), space, name.clone())
            .await?
            .words;
        let mut heads = BTreeMap::new();
        let ids: Vec<_> = state
            .index
            .documents
            .iter()
            .filter_map(|(&id, m)| (m.space_id == Some(space)).then_some(id))
            .collect();
        for id in ids {
            let mut item = state.seal(id, true).await?;
            item.entries
                .last_mut()
                .ok_or_else(invalid)?
                .project(&folder(&state.directory, id), origin)
                .await?;
            heads.insert(id, item.tip()?);
        }
        Ok(Summary {
            space,
            name,
            heads,
            words: digest(&serde_json::to_vec(&words).map_err(io::Error::from)?),
        })
    }

    pub(crate) async fn sync_delta(
        &self,
        space: Uuid,
        origin: &str,
        ids: &[Uuid],
    ) -> Result<Delta, StoreError> {
        let (root, manifest) = {
            let mut state = self.state.write().await;
            let name = state.sync_space(space)?;
            let mut manifest = state.manifest(Some(space), space, name).await?;
            let mut unique = HashSet::new();
            if ids.iter().any(|id| {
                !unique.insert(*id)
                    || !state
                        .documents
                        .get(id)
                        .is_some_and(|d| d.space_id == Some(space))
            }) {
                return Err(StoreError::FileChanged);
            }
            for &id in ids {
                manifest.documents.push(state.seal(id, false).await?);
            }
            (state.directory.clone(), manifest)
        };
        // The sealed objects are immutable. Never hold a library lock across
        // the transfer, even if a large drawing takes minutes to send.
        let scratch = Scratch::new().await?;
        let mut paths = BTreeMap::new();
        let mut heads = BTreeMap::new();
        let mut documents = Vec::new();
        for mut item in manifest.documents {
            item.project(&folder(&root, item.id), origin, &scratch.0, &mut paths)
                .await?;
            heads.insert(item.id, item.tip()?);
            let mut entries = Vec::new();
            for record in &item.entries {
                let key = intern(
                    &scratch.0,
                    &serde_json::to_vec(record).map_err(io::Error::from)?,
                )
                .await?;
                paths.insert(key.clone(), scratch.0.join(&key));
                entries.push(key);
            }
            documents.push(item.with_entries(entries));
        }
        let mut objects = BTreeMap::new();
        let mut assets = BTreeSet::new();
        for (key, path) in &mut paths {
            let target = scratch.0.join(key);
            if *path != target {
                assets.insert(key.clone());
                stage_asset(path, &target, key).await?;
                *path = target;
            }
            objects.insert(key.clone(), fs::metadata(path).await?.len());
        }
        let offer = Offer {
            manifest: Manifest {
                version: 1,
                space,
                name: manifest.name,
                words: manifest.words,
                documents,
            },
            heads,
            assets,
            objects,
        };
        offer.check(space)?;
        Ok(Delta {
            offer,
            paths,
            _scratch: scratch,
        })
    }

    pub(crate) async fn sync_receive(
        &self,
        local: Uuid,
        remote: Uuid,
        offer: Offer,
        origin: &str,
    ) -> Result<Receiver, StoreError> {
        offer.check(remote)?;
        let mut receiver = Receiver {
            missing: offer.objects.clone(),
            offer,
            scratch: Scratch::new().await?,
            local,
        };
        let others = {
            let state = self.state.read().await;
            state.sync_space(local)?;
            state
                .documents
                .values()
                .filter(|d| d.space_id == Some(local) && !receiver.offer.heads.contains_key(&d.id))
                .map(|d| d.id)
                .collect::<Vec<_>>()
        };
        // Keep only one existing timeline in memory. An ordinary text edit
        // need not open the histories of other files in the Space. Visit them
        // only if another document may already own a required picture.
        for id in receiver.offer.ids().into_iter().chain(others) {
            if receiver.missing.is_empty()
                || (!receiver.offer.heads.contains_key(&id)
                    && !receiver
                        .offer
                        .assets
                        .iter()
                        .any(|key| receiver.missing.contains_key(key)))
            {
                break;
            }
            let (root, history) = {
                let state = self.state.read().await;
                let Some(doc) = state
                    .documents
                    .get(&id)
                    .filter(|d| d.space_id == Some(local))
                else {
                    continue;
                };
                (
                    state.directory.clone(),
                    Timeline::load(&state.directory, doc).await?,
                )
            };
            receiver.reuse(&root, id, history, origin).await?;
        }
        Ok(receiver)
    }
}

impl Package {
    pub(crate) fn partial(&mut self) {
        self.partial = true;
    }

    // Only the confirmed, empty destination can adopt the source UUID.
    // Reuse its validated preview instead of downloading all assets twice.
    pub(crate) fn after_adoption(&mut self, space: Uuid) -> Result<(), StoreError> {
        if !self.sync || self.manifest.space == space {
            return Err(StoreError::FileChanged);
        }
        self.manifest.space = space;
        Ok(())
    }
}

impl Review {
    pub(crate) fn omit_shared(&mut self, local: &Summary, remote: &Summary) {
        // The archive UI includes local-only rows. Equal records were omitted
        // from the delta, so they aren't local-only additions.
        self.rows
            .retain(|row| local.heads.get(&row.id) != remote.heads.get(&row.id));
    }

    pub(crate) fn conflicts(&self) -> Vec<Uuid> {
        self.rows
            .iter()
            .filter(|row| row.group == Group::Conflicting)
            .map(|row| row.id)
            .collect()
    }

    pub(crate) fn unchanged(&self) -> bool {
        self.words == 0
            && self
                .rows
                .iter()
                .all(|row| matches!(row.group, Group::Unchanged | Group::LocallyChanged))
    }

    pub(crate) fn auto(&self) -> Options {
        Options {
            token: Some(self.token.clone()),
            automatic: true,
            ..Default::default()
        }
    }
}
