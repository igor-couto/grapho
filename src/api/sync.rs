//! Server-to-server Space synchronization. Only the initiator dials out.
//! The store's portable exchange owns all content decisions and transactions.
use super::*;
use crate::store::history::portable::{Apply, Options, Package, Review};
use crate::store::sync::{Delta, Offer, Receiver, Summary};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, Mutex, Notify};

mod client;
mod engine;
mod pairing;
mod peer;

use client::Client;
pub(super) use pairing::{compare, manage};
pub(super) use peer::peer;

const TTL: Duration = Duration::from_secs(600);
const CHUNK: usize = 1024 * 1024;
const MAX_CONTROL: usize = 24 * CHUNK;
const PROTOCOL: &str = "1";

type Result<T> = std::result::Result<T, ApiError>;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn io_error(_: impl fmt::Display) -> ApiError {
    ApiError::server_error(
        "Could not save sync data. Check free space and permissions on this server.",
    )
}

fn changed() -> ApiError {
    ApiError::conflict("A copy changed during the exchange. Review the current copies and retry.")
}

fn revoked() -> ApiError {
    ApiError::unauthorized(
        "Pairing expired or access was revoked. Disconnect and create a new code.",
    )
}

fn invalid() -> ApiError {
    ApiError::bad_request(
        "Invalid sync request. Check that both instances run compatible versions.",
    )
}

fn store_error(e: StoreError) -> ApiError {
    ApiError::conflict(format!(
        "Check the Space folder and history, then retry. {e}"
    ))
}

fn random() -> Result<String> {
    auth::random_token()
        .map_err(|_| ApiError::server_error("Could not create a pairing credential."))
}

#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
struct Receipt {
    // An unresolved head never displaces a previously agreed one.
    heads: BTreeMap<Uuid, String>,
    conflicts: BTreeMap<Uuid, (String, String)>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    moved: BTreeSet<Uuid>,
    // Skip repeated deliveries of exactly the same unresolved branches.
    local: String,
    remote: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pair {
    id: Uuid,
    instance: Uuid,
    space: Uuid,
    origin: String,
    remote_instance: Uuid,
    remote_space: Uuid,
    remote_name: String,
    endpoint: Option<String>,
    paused: bool,
    activating: bool,
    last_success: Option<u64>,
    receipt: Receipt,
    #[serde(skip)]
    work: Work,
}

#[derive(Default, Clone)]
struct Work {
    pending: bool,
    running: bool,
    error: Option<String>,
    retry_at: Option<u64>,
    failures: u32,
    due: Option<Instant>,
}

#[derive(Serialize)]
pub(super) struct Status {
    id: Uuid,
    instance: Uuid,
    space: Uuid,
    remote_instance: Uuid,
    remote_space: Uuid,
    remote_name: String,
    endpoint: Option<String>,
    paused: bool,
    last_success: Option<u64>,
    pending: bool,
    running: bool,
    error: Option<String>,
    retry_at: Option<u64>,
    conflicts: usize,
}

impl Pair {
    fn status(&self) -> Status {
        Status {
            id: self.id,
            instance: self.instance,
            space: self.space,
            remote_instance: self.remote_instance,
            remote_space: self.remote_space,
            remote_name: self.remote_name.clone(),
            endpoint: self.endpoint.clone(),
            paused: self.paused,
            last_success: self.last_success,
            pending: self.work.pending || self.activating,
            running: self.work.running,
            error: self.work.error.clone().or_else(|| {
                self.receipt.moved.first().map(|id| format!(
                    "Document {id} left this Space on one server. Move it back there to resume syncing it. Other documents still sync."
                ))
            }),
            retry_at: self.work.retry_at,
            conflicts: self.receipt.conflicts.len(),
        }
    }

    fn schedule(&mut self, delay: Duration) {
        self.work.pending = true;
        self.work.due = Some(Instant::now() + delay);
    }

    fn ready(&self) -> Result<()> {
        if self.paused {
            return Err(ApiError {
                status: StatusCode::LOCKED,
                message: "Sync is paused. Resume it in Storage.".into(),
            });
        }
        Ok(())
    }
}

struct Invite {
    id: Uuid,
    code: String,
    space: Uuid,
    origin: String,
    expires: Instant,
    grant: Option<(Pair, String)>,
}

struct PreviewSlot {
    pair: Pair,
    token: Option<String>,
    package: Package,
    remote: Summary,
    local: Summary,
    expires: Instant,
}

struct Seed {
    id: Uuid,
    local: Summary,
    remote: Summary,
    package: Package,
}

type Pairs = BTreeMap<Uuid, Pair>;

pub(super) struct Service {
    file: Option<PathBuf>,
    instance: OnceLock<Uuid>,
    pairs: Mutex<Pairs>,
    enabled: AtomicBool,
    worker: AtomicBool,
    wake: Notify,
    events: broadcast::Sender<String>,
    change: AtomicU64,
    invite: Mutex<Option<Invite>>,
    preview: Mutex<Option<PreviewSlot>>,
    seed: Mutex<Option<Seed>>,
    inbound: Mutex<Option<peer::Transfer>>,
    // The local commit and revocation boundary. Never held over the network.
    commit: Mutex<()>,
    // Serialize the bounded receive slot and preview preparation.
    peer_operation: Arc<Mutex<()>>,
    preparation: Mutex<()>,
}

impl Service {
    pub(super) fn load(settings: Option<&std::path::Path>, identity: Option<Uuid>) -> Arc<Self> {
        let file = settings.map(|p| p.with_file_name("sync.json"));
        let instance = OnceLock::new();
        let mut pairs = Pairs::new();
        if let (Some(id), Some(path)) = (identity, &file) {
            let _ = instance.set(id);
            if let Ok(bytes) = std::fs::read(path) {
                match serde_json::from_slice::<Pairs>(&bytes) {
                    Ok(mut saved) => {
                        saved.retain(|key, p| p.instance == id && p.id == *key && !key.is_nil());
                        for receiver in saved
                            .values_mut()
                            .filter(|p| p.endpoint.is_none() && !p.paused)
                        {
                            // Rebuild pending status from the durable timeline even
                            // if the initiator is still offline after this restart.
                            receiver.work.due = Some(Instant::now());
                        }
                        pairs = saved;
                    }
                    Err(_) => eprintln!("Could not read sync.json. Sync is disabled."),
                }
            }
        }
        Arc::new(Self {
            file,
            instance,
            enabled: AtomicBool::new(!pairs.is_empty()),
            change: AtomicU64::new(if pairs.is_empty() {
                0
            } else {
                Uuid::new_v4().as_u64_pair().0
            }),
            pairs: Mutex::new(pairs),
            worker: AtomicBool::new(false),
            wake: Notify::new(),
            events: broadcast::channel(32).0,
            preview: Mutex::new(None),
            seed: Mutex::new(None),
            invite: Mutex::new(None),
            inbound: Mutex::new(None),
            commit: Mutex::new(()),
            peer_operation: Arc::new(Mutex::new(())),
            preparation: Mutex::new(()),
        })
    }

    pub(super) fn active(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(super) async fn statuses(&self) -> Vec<Status> {
        if !self.active() {
            return vec![];
        }
        self.pairs.lock().await.values().map(Pair::status).collect()
    }

    // Compare the start of a document read with the start of its event stream.
    // Status updates alone never invalidate a view. Use strings on the wire
    // so JavaScript can compare the full token, including across restarts.
    pub(super) fn change(&self) -> u64 {
        self.change.load(Ordering::Acquire)
    }

    pub(super) fn signal(&self, changed: &[Uuid]) {
        let mut event = json!({"status":true, "active": self.active(), "changed": changed});
        if !changed.is_empty() {
            let previous = self.change.fetch_add(1, Ordering::AcqRel);
            event["change"] = json!(previous.wrapping_add(1).to_string());
        }
        let _ = self.events.send(event.to_string());
    }

    async fn save(&self, pairs: &Pairs) -> Result<()> {
        settings::write_json(self.file.as_deref().ok_or_else(invalid)?, pairs)
            .await
            .map_err(io_error)
    }

    async fn pair(&self, id: Uuid) -> Result<Pair> {
        self.pairs
            .lock()
            .await
            .get(&id)
            .cloned()
            .ok_or_else(revoked)
    }

    async fn install(&self, state: &AppState, pair: Pair, token: String) -> Result<()> {
        let mut current = self.pairs.lock().await;
        if current.contains_key(&pair.id)
            || current.values().any(|p| p.space == pair.space)
            || state.secrets.get(pair.id).is_some()
        {
            return Err(ApiError::conflict(
                "This Space is already connected. Disconnect it before pairing again.",
            ));
        }
        let mut next = current.clone();
        let id = pair.id;
        next.insert(id, pair);
        state
            .secrets
            .set(
                id,
                Secret {
                    client_secret: token,
                    ..Secret::default()
                },
            )
            .await
            .map_err(io_error)?;
        if let Err(e) = self.save(&next).await {
            let _ = state.secrets.remove(id).await;
            return Err(e);
        }
        *current = next;
        self.enabled.store(true, Ordering::Release);
        drop(current);
        start(state);
        self.wake.notify_one();
        self.signal(&[]);
        Ok(())
    }

    async fn remove(&self, state: &AppState, id: Uuid) -> Result<()> {
        let mut current = self.pairs.lock().await;
        let mut next = current.clone();
        next.remove(&id).ok_or_else(revoked)?;
        self.save(&next).await?;
        *current = next;
        self.enabled.store(!current.is_empty(), Ordering::Release);
        drop(current);
        self.inbound.lock().await.take_if(|t| t.pair == id);
        self.preview.lock().await.take_if(|p| p.pair.id == id);
        self.seed.lock().await.take_if(|s| s.id == id);
        self.wake.notify_one();
        self.signal(&[]);
        state.secrets.remove(id).await.map_err(io_error)
    }
}

pub(super) async fn list(State(state): State<AppState>) -> Json<Vec<Status>> {
    Json(state.sync.statuses().await)
}

pub(super) async fn events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use futures_util::{stream, StreamExt};
    let mut shutdown = state.shutdown.subscribe();
    let receiver = state.sync.events.subscribe();
    if !state.sync.active() {
        return StatusCode::NO_CONTENT.into_response();
    }
    let cookie = auth::session_token(&headers);
    // Subscribe before sampling the token so no commit falls between them.
    let initial = json!({
        "status": true,
        "changed": [],
        "refresh": headers.contains_key("last-event-id"),
        "change": state.sync.change().to_string(),
    })
    .to_string();
    let stream = stream::unfold((receiver, Some(initial)), move |(mut rx, first)| {
        let auth = state.auth.clone();
        let cookie = cookie.clone();
        async move {
            let message = if let Some(initial) = first {
                initial
            } else {
                match rx.recv().await {
                    Ok(message) => message,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        json!({"status":true,"changed":[],"refresh":true}).to_string()
                    }
                    Err(_) => return None,
                }
            };
            if auth.is_some_and(|a| !cookie.as_ref().is_some_and(|t| a.session_active(t))) {
                return None;
            }
            let event = Event::default()
                .id(Uuid::new_v4().to_string())
                .data(message);
            Some((Ok::<_, std::convert::Infallible>(event), (rx, None)))
        }
    });
    let stream = stream.take_until(async move {
        let _ = shutdown.wait_for(|stop| *stop).await;
    });
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

pub(super) fn start(state: &AppState) {
    if state.sync.active() && !state.sync.worker.swap(true, Ordering::AcqRel) {
        tokio::spawn(engine::worker(
            state.clone(),
            state.store.subscribe_changes(),
        ));
    }
}

async fn summary(state: &AppState, space: Uuid, origin: &str) -> Result<Summary> {
    let ids = state
        .store
        .scan_connected(space)
        .await
        .map_err(store_error)?;
    if !ids.is_empty() {
        state.backups.mirror_space(ids.clone());
        if state.sync.active() {
            state.sync.signal(&ids);
        }
    }
    state
        .store
        .sync_summary(space, origin)
        .await
        .map_err(store_error)
}

async fn review(state: &AppState, p: &Pair, package: &Package) -> Result<Review> {
    state
        .store
        .review_space(
            package,
            &Options::default(),
            &p.origin,
            state.drawing_limit_mib.load(Ordering::Relaxed),
        )
        .await
        .map_err(store_error)
}

async fn apply(state: &AppState, p: &Pair, package: &Package, options: Options) -> Result<()> {
    let _commit = state.sync.commit.lock().await;
    state.sync.pair(p.id).await?.ready()?;
    let _settings = state.settings_lock.lock().await;
    match state
        .store
        .apply_space(
            package,
            &options,
            &p.origin,
            state.drawing_limit_mib.load(Ordering::Relaxed),
        )
        .await
        .map_err(store_error)?
    {
        Apply::Changed(_) => Err(changed()),
        Apply::Done(done) => {
            if !done.changed.is_empty() {
                state.backups.mirror_space(done.changed.clone());
                state.sync.signal(&done.changed);
            }
            Ok(())
        }
    }
}
