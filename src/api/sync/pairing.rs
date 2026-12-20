//! Browser operations stay behind the existing session and same-origin gate.
use super::*;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct Command {
    id: Option<Uuid>,
    space: Option<Uuid>,
    endpoint: Option<String>,
    code: Option<String>,
    token: Option<String>,
    choices: Option<Value>,
}

async fn identity(state: &AppState) -> Result<Uuid> {
    let path = state
        .settings_file
        .as_deref()
        .filter(|_| state.secrets.available())
        .ok_or_else(|| ApiError::bad_request("Sync requires a writable configuration folder."))?;
    let _settings = state.settings_lock.lock().await;
    if let Some(id) = state.sync.instance.get() {
        return Ok(*id);
    }
    let mut saved = settings::read(path);
    let id = Uuid::new_v4();
    saved.sync_instance = Some(id);
    settings::write(path, &saved).await.map_err(io_error)?;
    let _ = state.sync.instance.set(id);
    Ok(id)
}

async fn unpaired(state: &AppState, id: Uuid) -> Result<String> {
    if state
        .sync
        .pairs
        .lock()
        .await
        .values()
        .any(|p| p.space == id)
    {
        return Err(ApiError::conflict("That Space is already connected."));
    }
    state
        .store
        .spaces()
        .await
        .into_iter()
        .find(|(space, _, available)| *space == id && *available)
        .map(|(_, space, _)| space.name)
        .ok_or_else(|| ApiError::bad_request("Select an available named Space."))
}

fn expire(service: &Arc<Service>, id: Uuid) {
    let weak = Arc::downgrade(service);
    tokio::spawn(async move {
        tokio::time::sleep(TTL).await;
        if let Some(s) = weak.upgrade() {
            if s.invite
                .lock()
                .await
                .take_if(|i| i.id == id && i.expires <= Instant::now())
                .is_some()
            {
                s.signal(&[]);
            }
            s.preview
                .lock()
                .await
                .take_if(|i| i.pair.id == id && i.expires <= Instant::now());
        }
    });
}

async fn invite(state: &AppState, space: Uuid, origin: String) -> Result<Value> {
    let name = unpaired(state, space).await?;
    let instance = identity(state).await?;
    let id = Uuid::new_v4();
    let code = random()?;
    *state.sync.invite.lock().await = Some(Invite {
        id,
        code: code.clone(),
        space,
        origin,
        expires: Instant::now() + TTL,
        grant: None,
    });
    expire(&state.sync, id);
    Ok(json!({"id":id, "instance":instance, "space":space,"code":code,"name":name}))
}

async fn preview(state: &AppState, cmd: Command, origin: String) -> Result<Value> {
    let space = cmd.space.ok_or_else(invalid)?;
    let name = unpaired(state, space).await?;
    let endpoint = client::endpoint(cmd.endpoint.as_deref().ok_or_else(invalid)?)?;
    let code = cmd.code.ok_or_else(invalid)?;
    let instance = identity(state).await?;
    let client = Client::new(state, &endpoint, code)?;
    let (id, remote_instance, token, remote): (Uuid, Uuid, String, Summary) =
        client.call("hello", (instance, space, name)).await?;
    if instance == remote_instance
        || remote_instance.is_nil()
        || id.is_nil()
        || remote.space.is_nil()
    {
        return Err(invalid());
    }
    let local = summary(state, space, &origin).await?;
    if remote.space != space && !remote.heads.is_empty() {
        state
            .store
            .check_adoption(space, remote.space)
            .await
            .map_err(store_error)?;
    }
    let pair = Pair {
        id,
        instance,
        space,
        origin,
        remote_instance,
        remote_space: remote.space,
        remote_name: remote.name.clone(),
        endpoint: Some(endpoint.clone()),
        paused: false,
        activating: false,
        last_success: None,
        receipt: Receipt::default(),
        work: Work::default(),
    };
    let mut client = Client::new(state, &endpoint, token.clone())?;
    client.bind(&pair, true);
    stage_preview(state, client, pair, local, remote, Some(token)).await
}

async fn stage_preview(
    state: &AppState,
    client: Client,
    pair: Pair,
    local: Summary,
    remote: Summary,
    token: Option<String>,
) -> Result<Value> {
    let ids: Vec<_> = remote
        .heads
        .iter()
        .filter_map(|(&id, head)| {
            (local.heads.get(&id) != Some(head) && !pair.receipt.moved.contains(&id)).then_some(id)
        })
        .collect();
    let mut package = client.pull(state, &pair, &remote, &ids).await?;
    if token.is_none() {
        package.partial();
    }
    let mut plan = review(state, &pair, &package).await?;
    plan.omit_shared(&local, &remote);
    let response = json!({"status":pair.status(),"review":plan});
    let id = pair.id;
    *state.sync.preview.lock().await = Some(PreviewSlot {
        pair,
        token,
        package,
        remote,
        local,
        expires: Instant::now() + TTL,
    });
    expire(&state.sync, id);
    Ok(response)
}

async fn fetch_summary(client: &Client, space: Uuid) -> Result<Summary> {
    let response: Summary = client.call("summary", "").await?;
    if response.space != space {
        return Err(invalid());
    }
    Ok(response)
}

async fn confirm(state: &AppState, id: Uuid, cmd: Command, resolve: bool) -> Result<Value> {
    let mut slot = state
        .sync
        .preview
        .lock()
        .await
        .take_if(|v| v.pair.id == id && v.token.is_none() == resolve)
        .filter(|s| s.expires > Instant::now())
        .ok_or_else(changed)?;
    let mut p = slot.pair;
    let client = if let Some(token) = &slot.token {
        let mut client = Client::new(
            state,
            p.endpoint.as_deref().ok_or_else(invalid)?,
            token.clone(),
        )?;
        client.bind(&p, true);
        client
    } else {
        Client::connected(state, &p)?
    };
    if fetch_summary(&client, p.remote_space).await? != slot.remote
        || summary(state, p.space, &p.origin).await? != slot.local
        || cmd.token.as_ref() != Some(&review(state, &p, &slot.package).await?.token)
    {
        return Err(changed());
    }
    if let Some(token) = slot.token {
        let _guard = state.sync.commit.lock().await;
        unpaired(state, p.space).await?;
        if p.space != p.remote_space {
            if slot.remote.heads.is_empty() {
                p.remote_space = p.space;
            } else {
                state
                    .store
                    .adopt_space_id(p.space, p.remote_space)
                    .await
                    .map_err(store_error)?;
                state.backups.mirror_space(vec![]);
                p.space = p.remote_space;
                slot.package.after_adoption(p.space).map_err(store_error)?;
                slot.local.space = p.space;
            }
        }
        // Persist before the first activation call. A lost activation response
        // is retried with the same pair ID and credential after a restart.
        p.activating = true;
        let result = json!(p.status());
        if slot.remote.space == p.remote_space {
            *state.sync.seed.lock().await = Some(Seed {
                id,
                remote: slot.remote,
                local: slot.local,
                package: slot.package,
            });
        }
        if let Err(e) = state.sync.install(state, p, token).await {
            state.sync.seed.lock().await.take_if(|s| s.id == id);
            return Err(e);
        }
        return Ok(result);
    }
    let options =
        serde_json::from_value::<Options>(json!({"token":cmd.token, "choices":cmd.choices}))
            .map_err(|_| invalid())?;
    apply(state, &p, &slot.package, options).await?;
    control(state, id, "now").await
}

async fn control(state: &AppState, id: Uuid, action: &str) -> Result<Value> {
    let _guard = state.sync.commit.lock().await;
    let mut peers = state.sync.pairs.lock().await;
    let pair = peers.get_mut(&id).ok_or_else(revoked)?;
    let old = pair.clone();
    match action {
        "pause" => {
            pair.paused = true;
            pair.work.retry_at = None;
        }
        "resume" => {
            pair.paused = false;
            pair.schedule(Duration::ZERO);
        }
        "now" => {
            pair.ready()?;
            pair.schedule(Duration::ZERO);
        }
        _ => return Err(invalid()),
    }
    if pair.paused != old.paused {
        if let Err(e) = state.sync.save(&peers).await {
            peers.insert(id, old);
            return Err(e);
        }
    }
    state.sync.signal(&[]);
    state.sync.wake.notify_one();
    Ok(json!({}))
}

async fn disconnect(state: &AppState, id: Uuid) -> Result<Value> {
    let p = state.sync.pair(id).await?;
    let client = Client::connected(state, &p).ok();
    {
        let _guard = state.sync.commit.lock().await;
        state.sync.remove(state, id).await?;
    }
    if p.endpoint.is_some() {
        // After removing the local credential, use only this in-flight copy to
        // invalidate the grant on the other server as well.
        let confirmed = match client {
            Some(client) => match client.call::<()>("revoke", ()).await {
                Ok(()) => true,
                Err(e) => e.status == StatusCode::UNAUTHORIZED,
            },
            None => false,
        };
        if !confirmed {
            return Ok(
                json!({"warning": "Disconnected here. The other server could not confirm revocation. Disconnect there too."}),
            );
        }
    }
    Ok(json!({}))
}

async fn perform(state: &AppState, action: &str, cmd: Command, origin: String) -> Result<Value> {
    if action == "invite" {
        return invite(state, cmd.space.ok_or_else(invalid)?, origin).await;
    }
    if action == "preview" {
        let _guard = state.sync.preparation.lock().await;
        return preview(state, cmd, origin).await;
    }
    let id = cmd.id.ok_or_else(invalid)?;
    match action {
        "confirm" | "resolve" => {
            let _guard = state.sync.preparation.lock().await;
            confirm(state, id, cmd, action == "resolve").await
        }
        "review" => {
            let _guard = state.sync.preparation.lock().await;
            let p = state.sync.pair(id).await?;
            p.ready()?;
            let client = Client::connected(state, &p)?;
            let remote = fetch_summary(&client, p.remote_space).await?;
            let local = summary(state, p.space, &p.origin).await?;
            stage_preview(state, client, p, local, remote, None).await
        }
        "cancel" => {
            let _guard = state.sync.commit.lock().await;
            state.sync.invite.lock().await.take_if(|i| i.id == id);
            state.sync.preview.lock().await.take_if(|p| p.pair.id == id);
            Ok(json!({}))
        }
        "disconnect" => disconnect(state, id).await,
        _ => control(state, id, action).await,
    }
}

pub(in crate::api) async fn manage(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(action): Path<String>,
    headers: HeaderMap,
    Json(cmd): Json<Command>,
) -> Result<Json<Value>> {
    if !peer::protected_transport(address, &headers) {
        return Err(ApiError::forbidden(
            "Open Storage over HTTPS or local loopback to manage synchronization.",
        ));
    }
    let origin = portable::origin(&headers);
    tokio::spawn(async move { perform(&state, &action, cmd, origin).await })
        .await
        .map_err(io_error)?
        .map(Json)
        .map_err(|mut e| {
            if e.status == StatusCode::UNAUTHORIZED {
                e.status = StatusCode::CONFLICT;
            }
            e
        })
}

pub(in crate::api) async fn compare(
    State(state): State<AppState>,
    Path((id, doc)): Path<(Uuid, Uuid)>,
) -> Result<Json<[Preview; 2]>> {
    let slot = state.sync.preview.lock().await;
    let view = slot
        .as_ref()
        .filter(|s| s.pair.id == id && s.expires > Instant::now())
        .ok_or_else(changed)?;
    let pair = state
        .store
        .compare_space_item(&view.package, doc)
        .await
        .map_err(store_error)?;
    Ok(Json(pair))
}
