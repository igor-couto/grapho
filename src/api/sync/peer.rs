//! This router accepts only the Space credential, never a browser session.
//! A one-time code grants read-only preview until the PC confirms the pairing.
use super::*;
use serde::de::DeserializeOwned;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub(super) struct Transfer {
    pub pair: Uuid,
    ticket: Uuid,
    contents: Contents,
    _expiry: Expiry,
}

struct Expiry(tokio::task::JoinHandle<()>);

impl Drop for Expiry {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum Contents {
    Pull(Delta),
    Push(Receiver),
}

fn parse<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    serde_json::from_slice(data).map_err(|_| invalid())
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(revoked)
}

fn uuid(headers: &HeaderMap, name: &str) -> Result<Uuid> {
    header(headers, name)?.parse().map_err(|_| revoked())
}

fn authorized(token: &str, secret: &str) -> bool {
    secret.len() == 64 && bool::from(token.as_bytes().ct_eq(secret.as_bytes()))
}

pub(super) fn protected_transport(address: SocketAddr, headers: &HeaderMap) -> bool {
    if auth::request_is_secure(headers) {
        return true;
    }
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
    else {
        return false;
    };
    let host = host.host().trim_matches(['[', ']']).to_ascii_lowercase();
    address.ip().is_loopback()
        && (host == "localhost"
            || host.ends_with(".localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|addr| addr.is_loopback()))
}

pub(in crate::api) async fn peer(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(action): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response> {
    if !protected_transport(address, &headers)
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::COOKIE)
    {
        return Err(revoked());
    }
    if header(&headers, "x-grapho-protocol")? != PROTOCOL {
        return Err(ApiError {
            status: StatusCode::UPGRADE_REQUIRED,
            message: "Unsupported sync protocol.".into(),
        });
    }
    let token = header(&headers, "authorization")?
        .strip_prefix("Bearer ")
        .ok_or_else(revoked)?;
    authenticate(&state, &headers, &action, token).await?;
    // Bound memory before buffering a request, even for an authenticated peer.
    let operation = state
        .sync
        .peer_operation
        .clone()
        .try_lock_owned()
        .map_err(|_| ApiError {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "Another sync is in progress. Try again shortly.".into(),
        })?;
    let limit = match action.as_str() {
        "offer" | "pull" | "ack" => MAX_CONTROL,
        "put" => CHUNK,
        _ => 4096,
    };
    let bytes = tokio::time::timeout(Duration::from_secs(60), axum::body::to_bytes(body, limit))
        .await
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?;
    // One staged transfer per server. Do not let a network cancellation
    // interrupt a disk commit or a settings change.
    tokio::spawn(async move {
        let _operation = operation;
        let token = header(&headers, "authorization")?
            .strip_prefix("Bearer ")
            .ok_or_else(revoked)?;
        let Some(p) = authenticate(&state, &headers, &action, token).await? else {
            return hello(&state, &bytes, token).await;
        };
        let result = handle(&state, &action, &headers, &bytes, &p).await;
        if let Err(e) = &result {
            if let Some(pair) = state.sync.pairs.lock().await.get_mut(&p.id) {
                pair.work.error = Some(e.message.clone());
                state.sync.signal(&[]);
            }
        }
        result
    })
    .await
    .map_err(io_error)?
    .map_err(|mut e| {
        // Keep local paths and filenames out of peer responses.
        if e.message.starts_with("Check the Space folder") {
            e.status = StatusCode::UNPROCESSABLE_ENTITY;
        }
        e.message = "Peer request could not be completed.".into();
        e
    })
}

async fn authenticate(
    state: &AppState,
    h: &HeaderMap,
    action: &str,
    token: &str,
) -> Result<Option<Pair>> {
    if action == "hello" {
        let slot = state.sync.invite.lock().await;
        slot.as_ref()
            .filter(|i| {
                Instant::now() < i.expires && i.grant.is_none() && authorized(token, &i.code)
            })
            .ok_or_else(revoked)?;
        return Ok(None);
    }
    let id = uuid(h, "x-grapho-pair")?;
    let p = if let Ok(p) = state.sync.pair(id).await {
        let secret = state.secrets.get(id).ok_or_else(revoked)?;
        if p.endpoint.is_some() || !authorized(token, &secret.client_secret) {
            return Err(revoked());
        }
        p
    } else {
        if !matches!(action, "summary" | "pull" | "get" | "activate" | "revoke") {
            return Err(revoked());
        }
        let slot = state.sync.invite.lock().await;
        let grant = slot
            .as_ref()
            .filter(|i| i.id == id && Instant::now() < i.expires)
            .and_then(|i| i.grant.as_ref())
            .filter(|(_, key)| authorized(token, key))
            .ok_or_else(revoked)?;
        grant.0.clone()
    };
    let space = uuid(h, "x-grapho-space")?;
    if (p.space != space && !(action == "activate" && p.remote_space == space))
        || p.instance != uuid(h, "x-grapho-target")?
        || p.remote_instance != uuid(h, "x-grapho-instance")?
    {
        return Err(revoked());
    }
    if action != "revoke" {
        p.ready()?;
    }
    Ok(Some(p))
}

async fn hello(state: &AppState, bytes: &[u8], code: &str) -> Result<Response> {
    let (remote_instance, remote_space, remote_name): (Uuid, Uuid, String) = parse(bytes)?;
    let instance = *state.sync.instance.get().ok_or_else(revoked)?;
    if remote_instance.is_nil()
        || remote_space.is_nil()
        || remote_instance == instance
        || remote_name.is_empty()
        || remote_name.chars().count() > 80
    {
        return Err(invalid());
    }
    let mut slot = state.sync.invite.lock().await;
    let invite = slot
        .as_mut()
        .filter(|i| i.grant.is_none() && i.expires > Instant::now() && authorized(code, &i.code))
        .ok_or_else(revoked)?;
    let p = Pair {
        id: invite.id,
        instance,
        space: invite.space,
        origin: invite.origin.clone(),
        remote_instance,
        remote_space,
        remote_name,
        endpoint: None,
        paused: false,
        activating: false,
        last_success: None,
        receipt: Receipt::default(),
        work: Work::default(),
    };
    let token = random()?;
    let s = summary(state, p.space, &p.origin).await?;
    if p.space != remote_space && s.heads.is_empty() {
        state
            .store
            .check_adoption(p.space, remote_space)
            .await
            .map_err(store_error)?;
    }
    invite.grant = Some((p, token.clone()));
    invite.code.clear();
    Ok(Json((invite.id, instance, token, s)).into_response())
}

async fn activate(state: &AppState, p: &Pair, space: Uuid) -> Result<()> {
    let _commit = state.sync.commit.lock().await;
    if let Ok(existing) = state.sync.pair(p.id).await {
        if existing.space != space {
            return Err(revoked());
        }
        return Ok(());
    }
    let mut slot = state.sync.invite.lock().await;
    let (_, token) = slot
        .as_ref()
        .filter(|i| i.id == p.id && i.expires > Instant::now())
        .and_then(|i| i.grant.as_ref())
        .ok_or_else(revoked)?;
    if space != p.space {
        if space != p.remote_space {
            return Err(revoked());
        }
        state
            .store
            .adopt_space_id(p.space, space)
            .await
            .map_err(store_error)?;
        state.backups.mirror_space(vec![]);
    }
    let mut pair = p.clone();
    pair.space = space;
    pair.remote_space = space;
    state.sync.install(state, pair, token.clone()).await?;
    slot.take();
    Ok(())
}

async fn stage(state: &AppState, id: Uuid, contents: Contents) -> Uuid {
    let ticket = Uuid::new_v4();
    let weak = Arc::downgrade(&state.sync);
    let expiry = tokio::spawn(async move {
        tokio::time::sleep(TTL).await;
        if let Some(service) = weak.upgrade() {
            service.inbound.lock().await.take_if(|t| t.ticket == ticket);
        }
    });
    *state.sync.inbound.lock().await = Some(Transfer {
        pair: id,
        ticket,
        contents,
        _expiry: Expiry(expiry),
    });
    ticket
}

async fn handle(
    state: &AppState,
    action: &str,
    headers: &HeaderMap,
    bytes: &[u8],
    p: &Pair,
) -> Result<Response> {
    match action {
        "activate" => activate(state, p, parse(bytes)?).await?,
        "revoke" => {
            let _guard = state.sync.commit.lock().await;
            if state
                .sync
                .invite
                .lock()
                .await
                .take_if(|i| i.id == p.id)
                .is_none()
            {
                state.sync.remove(state, p.id).await?;
            }
        }
        "summary" => {
            let known: String = parse(bytes)?;
            let s = summary(state, p.space, &p.origin).await?;
            let actual = engine::digest(&s);
            if actual == p.receipt.local && known == actual {
                engine::record(state, p.id, p.receipt.clone()).await?;
            }
            return Ok(Json((known != actual).then_some(s)).into_response());
        }
        "pull" => {
            let ids: Vec<Uuid> = parse(bytes)?;
            let delta = state
                .store
                .sync_delta(p.space, &p.origin, &ids)
                .await
                .map_err(store_error)?;
            let offer = delta.offer.clone();
            let ticket = stage(state, p.id, Contents::Pull(delta)).await;
            return Ok(Json((ticket, offer)).into_response());
        }
        "offer" => {
            let receiver = state
                .store
                .sync_receive(p.space, p.remote_space, parse(bytes)?, &p.origin)
                .await
                .map_err(store_error)?;
            let missing = receiver.missing.clone();
            let ticket = stage(state, p.id, Contents::Push(receiver)).await;
            return Ok(Json((ticket, missing)).into_response());
        }
        "put" | "get" => {
            let ticket = uuid(headers, "x-grapho-transfer")?;
            let key = header(headers, "x-grapho-object")?;
            let offset = header(headers, "x-grapho-offset")?
                .parse::<u64>()
                .map_err(|_| invalid())?;
            let slot = state.sync.inbound.lock().await;
            let transfer = slot
                .as_ref()
                .filter(|t| t.pair == p.id && t.ticket == ticket)
                .ok_or_else(changed)?;
            match &transfer.contents {
                Contents::Pull(delta) if action == "get" => {
                    let path = delta.object(key).ok_or_else(invalid)?;
                    let mut file = tokio::fs::File::open(path).await.map_err(io_error)?;
                    if offset >= delta.offer.objects[key] {
                        return Err(invalid());
                    }
                    file.seek(std::io::SeekFrom::Start(offset))
                        .await
                        .map_err(io_error)?;
                    let mut part =
                        vec![0; (delta.offer.objects[key] - offset).min(CHUNK as u64) as usize];
                    file.read_exact(&mut part).await.map_err(io_error)?;
                    return Ok(part.into_response());
                }
                Contents::Push(receiver) if action == "put" => {
                    let path = receiver.path(key).ok_or_else(invalid)?;
                    if bytes.is_empty()
                        || offset.saturating_add(bytes.len() as u64) > receiver.missing[key]
                    {
                        return Err(invalid());
                    }
                    let mut file = tokio::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .await
                        .map_err(io_error)?;
                    if file.metadata().await.map_err(io_error)?.len() != offset {
                        return Err(changed());
                    }
                    file.write_all(bytes).await.map_err(io_error)?;
                    file.flush().await.map_err(io_error)?;
                }
                _ => return Err(invalid()),
            }
        }
        "commit" => {
            let ticket: Uuid = parse(bytes)?;
            let session = state
                .sync
                .inbound
                .lock()
                .await
                .take_if(|t| t.pair == p.id && t.ticket == ticket)
                .ok_or_else(changed)?;
            let Contents::Push(receiver) = session.contents else {
                return Err(invalid());
            };
            let mut package = receiver.finish().await.map_err(store_error)?;
            package.partial();
            let plan = review(state, p, &package).await?;
            if !plan.unchanged() {
                apply(state, p, &package, plan.auto()).await?;
            }
            let s = summary(state, p.space, &p.origin).await?;
            return Ok(Json((s, plan.conflicts())).into_response());
        }
        "ack" => {
            let (mut receipt, nonce): (Receipt, Uuid) = parse(bytes)?;
            let s = summary(state, p.space, &p.origin).await?;
            if receipt.remote != engine::digest(&s)
                || receipt.heads.iter().any(|(id, head)| {
                    s.heads.get(id) != Some(head) && p.receipt.heads.get(id) != Some(head)
                })
            {
                return Err(changed());
            }
            std::mem::swap(&mut receipt.local, &mut receipt.remote);
            for (here, there) in receipt.conflicts.values_mut() {
                std::mem::swap(here, there);
            }
            engine::record(state, p.id, receipt).await?;
            return Ok(Json(nonce).into_response());
        }
        _ => return Err(invalid()),
    }
    Ok(Json(()).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_needs_tls_or_a_local_connection_and_host() {
        let local = "127.0.0.1:25266".parse().unwrap();
        let remote = "192.0.2.1:25265".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert(
            header::HOST,
            HeaderValue::from_static("grapho.localhost:25266"),
        );
        assert!(protected_transport(local, &h));
        assert!(!protected_transport(remote, &h));
        h.insert(header::HOST, HeaderValue::from_static("grapho.example.org"));
        assert!(!protected_transport(local, &h));
        assert!(!protected_transport(remote, &h));
        h.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(protected_transport(remote, &h));
    }
}
