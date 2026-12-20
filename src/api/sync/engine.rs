//! Wake on a committed write or a bounded idle deadline. The initiator pulls
//! first, then offers only the remaining differences. A missing reply simply
//! starts another comparison, never a blind replay of the previous commit.
use super::*;
use sha2::{Digest, Sha256};

const IDLE: Duration = Duration::from_secs(15);
const DEBOUNCE: Duration = Duration::from_millis(850);

pub(super) fn digest(s: &Summary) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(&s.heads, &s.words)).unwrap())
    )
}

pub(super) async fn worker(state: AppState, mut changes: broadcast::Receiver<Uuid>) {
    let service = &state.sync;
    let mut shutdown = state.shutdown.subscribe();
    let mut watching = BTreeSet::new();
    loop {
        let (spaces, next) = {
            let peers = service.pairs.lock().await;
            if peers.is_empty() {
                service.worker.store(false, Ordering::Release);
                drop(peers);
                state.store.set_connected_spaces([]).await;
                return;
            }
            let active = peers.values().filter(|p| !p.paused);
            let spaces: BTreeSet<_> = peers.values().map(|p| p.space).collect();
            let next = active
                .filter(|p| p.endpoint.is_some() || p.work.due.is_some())
                .min_by_key(|p| p.work.due)
                .map(|p| (p.id, p.work.due.unwrap_or_else(Instant::now)));
            (spaces, next)
        };
        if spaces != watching {
            state
                .store
                .set_connected_spaces(spaces.iter().copied())
                .await;
            watching = spaces;
        }
        let wait = async {
            if let Some((id, due)) = next {
                tokio::time::sleep_until(due.into()).await;
                id
            } else {
                std::future::pending().await
            }
        };
        tokio::select! {
            _ = async { let _ = shutdown.wait_for(|stop| *stop).await; } => return,
            _ = service.wake.notified() => {}
            event = changes.recv() => {
                let mut peers = service.pairs.lock().await;
                let mut notify = false;
                for p in peers.values_mut().filter(|p| !matches!(&event, Ok(space) if *space != p.space)) {
                    notify |= !p.work.pending;
                    p.work.pending = true;
                    if !p.paused && p.work.retry_at.is_none() && p.endpoint.is_some() {
                        let due = Instant::now()+DEBOUNCE;
                        p.work.due = Some(p.work.due.map_or(due, |d| d.min(due)));
                    }
                }
                if notify { service.signal(&[]); }
            }
            id = wait => {
                let peer = {
                    let mut peers = service.pairs.lock().await;
                    let Some(p) = peers.get_mut(&id).filter(|p| !p.paused) else { continue };
                    p.work.running = true;
                    p.work.due = None;
                    p.clone()
                };
                if peer.work.pending { service.signal(&[]); }
                // A receiving server checks its local files on startup, resume
                // or an explicit request. Only the initiator has an idle timer.
                if peer.endpoint.is_none() {
                    let result = summary(&state, peer.space, &peer.origin).await;
                    if let Some(p) = service.pairs.lock().await.get_mut(&id) {
                        p.work.running = false;
                        if !p.paused && p.receipt == peer.receipt {
                            match result {
                                Ok(local) => {
                                    p.work.pending = digest(&local) != p.receipt.local;
                                    p.work.error = None;
                                }
                                Err(e) => p.work.error = Some(e.message),
                            }
                        }
                        service.signal(&[]);
                    }
                    continue;
                }
                let result = exchange(&state, &peer).await;
                let mut peers = service.pairs.lock().await;
                if let Some(p) = peers.get_mut(&id) {
                    p.work.running = false;
                    if !p.paused {
                        if let Err(e) = result {
                            p.work.error = Some(e.message);
                            p.work.failures = (p.work.failures+1).min(7);
                            let delay = Duration::from_millis(
                                (1000 << p.work.failures) + u64::from(Uuid::new_v4().as_bytes()[0])*4
                            );
                            p.schedule(delay);
                            p.work.retry_at = Some(now() + delay.as_millis() as u64);
                        } else if p.work.due.is_none() {
                            p.work.due = Some(Instant::now() + IDLE);
                        }
                    }
                    service.signal(&[]);
                }
            }
        }
    }
}

async fn integrate(
    state: &AppState,
    p: &Pair,
    mut package: Package,
    conflicts: &mut BTreeSet<Uuid>,
) -> Result<Summary> {
    package.partial();
    let plan = review(state, p, &package).await?;
    conflicts.extend(plan.conflicts());
    if !plan.unchanged() {
        apply(state, p, &package, plan.auto()).await?;
    }
    summary(state, p.space, &p.origin).await
}

async fn exchange(state: &AppState, p: &Pair) -> Result<()> {
    let seed = state.sync.seed.lock().await.take_if(|s| s.id == p.id);
    let client = Client::connected(state, p)?;
    if p.activating {
        let _: () = client.call("activate", p.space).await?;
    }
    let mut local = summary(state, p.space, &p.origin).await?;
    let local_digest = digest(&local);
    let previous = &p.receipt;
    let known = if !p.activating && previous.local == local_digest {
        &previous.remote
    } else {
        &local_digest
    };
    let response: Option<Summary> = client.call("summary", known).await?;
    if response.is_none() && known == &previous.remote && previous.local == local_digest {
        return record(state, p.id, previous.clone()).await;
    }
    let mut remote = response.unwrap_or_else(|| local.clone());
    if remote.space != p.remote_space {
        return Err(invalid());
    }

    // Only the archive comparator decides who is ahead. The receipt allows
    // skipping the download of a remote record we already acknowledged.
    let mut conflicts: BTreeSet<_> = previous
        .conflicts
        .iter()
        .filter_map(|(&id, (here, there))| {
            (local.heads.get(&id) == Some(here) && remote.heads.get(&id) == Some(there))
                .then_some(id)
        })
        .collect();
    // Leaving the paired Space is not an explicit deletion. Never push a
    // previously shared ID back into a Space it has left, or read its new home.
    let mut moved: BTreeSet<_> = previous
        .heads
        .keys()
        .chain(previous.conflicts.keys())
        .chain(previous.moved.iter())
        .filter(|id| local.heads.contains_key(id) != remote.heads.contains_key(id))
        .copied()
        .collect();
    let pull: Vec<_> = remote
        .heads
        .iter()
        .filter_map(|(&id, head)| {
            (!conflicts.contains(&id)
                && !moved.contains(&id)
                && local.heads.get(&id) != Some(head)
                && previous.heads.get(&id) != Some(head))
            .then_some(id)
        })
        .collect();
    if !pull.is_empty() || remote.words != local.words {
        let package = match seed.filter(|s| s.local == local && s.remote == remote) {
            Some(seed) => seed.package,
            None => client.pull(state, p, &remote, &pull).await?,
        };
        local = integrate(state, p, package, &mut conflicts).await?;
    }
    let push: Vec<_> = local
        .heads
        .iter()
        .filter_map(|(&id, head)| {
            (remote.heads.get(&id) != Some(head)
                && !conflicts.contains(&id)
                && !moved.contains(&id))
            .then_some(id)
        })
        .collect();
    if !push.is_empty() || remote.words != local.words {
        let (result, blocked) = client.push(state, p, &local, &push).await?;
        if result.space != p.remote_space {
            return Err(invalid());
        }
        conflicts.extend(blocked);
        // A reverted edit can leave extra history on the receiver. Its
        // commit then joins both histories under a new tip. Fetch that tip
        // once through the normal comparator before acknowledging anything.
        let merged: Vec<_> = push
            .iter()
            .copied()
            .filter(|id| {
                !conflicts.contains(id)
                    && result.heads.get(id).is_some_and(|head| {
                        local.heads.get(id) != Some(head) && remote.heads.get(id) != Some(head)
                    })
            })
            .collect();
        remote = result;
        if !merged.is_empty() {
            let package = client.pull(state, p, &remote, &merged).await?;
            if summary(state, p.space, &p.origin).await? != local {
                return Err(changed());
            }
            local = integrate(state, p, package, &mut conflicts).await?;
        }
    }

    // A concurrent save, a newer remote response, or a stale offer may have
    // advanced one side while transferring. Only equal tips can be receipted.
    let fresh = summary(state, p.space, &p.origin).await?;
    if fresh != local || local.words != remote.words {
        return Err(changed());
    }
    // A previous acknowledgement may have reached only one peer. Send
    // only tips we can prove match now, never stale tips for conflicts or moves.
    let mut heads = BTreeMap::new();
    for (&id, head) in &local.heads {
        if remote.heads.get(&id) == Some(head) {
            heads.insert(id, head.clone());
            conflicts.remove(&id);
        } else if !conflicts.contains(&id) && !moved.contains(&id) {
            return Err(changed());
        }
    }
    if remote
        .heads
        .keys()
        .any(|id| !local.heads.contains_key(id) && !conflicts.contains(id) && !moved.contains(id))
    {
        return Err(changed());
    }
    let conflicts = conflicts
        .into_iter()
        .filter_map(|id| match (local.heads.get(&id), remote.heads.get(&id)) {
            (Some(a), Some(b)) => Some((id, (a.clone(), b.clone()))),
            _ => {
                moved.insert(id);
                None
            }
        })
        .collect();
    let receipt = Receipt {
        heads,
        conflicts,
        moved,
        local: digest(&local),
        remote: digest(&remote),
    };
    let nonce = Uuid::new_v4();
    let answer: Uuid = client.call("ack", (&receipt, nonce)).await?;
    if answer != nonce {
        return Err(changed());
    }
    record(state, p.id, receipt).await
}

pub(super) async fn record(state: &AppState, id: Uuid, mut receipt: Receipt) -> Result<()> {
    let mut pairs = state.sync.pairs.lock().await;
    let pair = pairs.get_mut(&id).ok_or_else(revoked)?;
    pair.ready()?;
    let old = pair.clone();
    // Remember previously shared documents locally, even when both copies
    // have since left this Space. A one-sided return is still a move.
    for (&id, head) in &old.receipt.heads {
        receipt.heads.entry(id).or_insert_with(|| head.clone());
    }
    let persist = pair.receipt != receipt || pair.activating;
    pair.receipt = receipt;
    pair.activating = false;
    pair.last_success = Some(now());
    pair.work.error = None;
    pair.work.retry_at = None;
    pair.work.failures = 0;
    pair.work.pending = false;
    if persist {
        if let Err(e) = state.sync.save(&pairs).await {
            pairs.insert(id, old);
            return Err(e);
        }
    }
    if old.endpoint.is_none() {
        state.sync.signal(&[]);
    }
    Ok(())
}
