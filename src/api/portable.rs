//! The upload is held in one private temporary directory, never in the
//! destination. Dropping, cancelling or replacing the preview releases it.
use super::*;
use crate::store::history::portable::{Apply, Options, Package, Scratch, MAX_BYTES};
use futures_util::{stream, StreamExt};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) fn origin(headers: &HeaderMap) -> String {
    if let Some(value) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        return value.trim_end_matches('/').to_owned();
    }
    let scheme = if headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v == "https")
    {
        "https"
    } else {
        "http"
    };
    format!(
        "{scheme}://{}",
        headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    )
}

fn error(e: impl fmt::Display) -> ApiError {
    ApiError::bad_request(format!("Space transfer failed. {e}"))
}

fn expired() -> ApiError {
    ApiError::conflict("This preview expired. Choose the file again.")
}

pub(super) async fn export(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let space = if raw == "general" {
        None
    } else {
        Some(Uuid::parse_str(&raw).map_err(error)?)
    };
    let temp = Scratch::new().await.map_err(error)?;
    let name = state
        .store
        .export_space(space, &origin(&headers), &temp)
        .await
        .map_err(error)?;
    let file = fs::File::open(temp.0.join("package"))
        .await
        .map_err(error)?;
    let len = file.metadata().await.map_err(error)?.len();
    let data = stream::try_unfold((file, temp), |(mut file, temp)| async move {
        let mut buf = vec![0; 128 * 1024];
        let n = file.read(&mut buf).await?;
        buf.truncate(n);
        Ok::<_, std::io::Error>((n > 0).then_some((buf, (file, temp))))
    });
    let filename = format!(
        "attachment; filename=\"Space.grapho\"; filename*=UTF-8''{}.grapho",
        encode_query_value(&name)
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, len.to_string()),
            (header::CONTENT_DISPOSITION, filename),
        ],
        Body::from_stream(data),
    )
        .into_response())
}

pub(super) async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let mut slot = state.transfer.lock().await;
    let temp = Scratch::new().await.map_err(error)?;
    let mut file = fs::File::create_new(temp.0.join("package"))
        .await
        .map_err(error)?;
    let mut stream = body.into_data_stream();
    let mut total = 0;
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(error)?;
        total += bytes.len() as u64;
        if total > MAX_BYTES {
            return Err(error("A package cannot exceed 32 GiB."));
        }
        file.write_all(&bytes).await.map_err(error)?;
    }
    file.flush().await.map_err(error)?;
    drop(file);
    let package = Package::read(temp).await.map_err(error)?;
    let review = state
        .store
        .review_space(
            &package,
            &Options::default(),
            &origin(&headers),
            state.drawing_limit_mib.load(Ordering::Relaxed),
        )
        .await
        .map_err(error)?;
    let ticket = package.ticket;
    *slot = Some(package);
    let weak = Arc::downgrade(&state.transfer);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        if let Some(transfer) = weak.upgrade() {
            transfer.lock().await.take_if(|p| p.ticket == ticket);
        }
    });
    Ok(Json(review).into_response())
}

pub(super) async fn cancel(State(state): State<AppState>, Path(ticket): Path<Uuid>) -> StatusCode {
    state.transfer.lock().await.take_if(|p| p.ticket == ticket);
    StatusCode::NO_CONTENT
}

pub(super) async fn review(
    State(state): State<AppState>,
    Path(ticket): Path<Uuid>,
    headers: HeaderMap,
    Json(options): Json<Options>,
) -> Result<Response, ApiError> {
    let slot = state.transfer.lock().await;
    let package = slot
        .as_ref()
        .filter(|p| p.ticket == ticket)
        .ok_or_else(expired)?;
    if let Some(folder) = &options.folder {
        state
            .backups
            .validate_data_folder(folder)
            .await
            .map_err(backup_error)?;
    }
    let review = state
        .store
        .review_space(
            package,
            &options,
            &origin(&headers),
            state.drawing_limit_mib.load(Ordering::Relaxed),
        )
        .await
        .map_err(error)?;
    Ok(Json(review).into_response())
}

pub(super) async fn apply(
    State(state): State<AppState>,
    Path(ticket): Path<Uuid>,
    headers: HeaderMap,
    Json(options): Json<Options>,
) -> Result<Response, ApiError> {
    // A disconnected phone must not cancel a partially executed transaction.
    tokio::spawn(async move {
        let mut slot = state.transfer.lock().await;
        let package = slot
            .as_ref()
            .filter(|p| p.ticket == ticket)
            .ok_or_else(expired)?;
        let _settings = state.settings_lock.lock().await;
        if let Some(folder) = &options.folder {
            state
                .backups
                .validate_data_folder(folder)
                .await
                .map_err(backup_error)?;
        }
        let result = state
            .store
            .apply_space(
                package,
                &options,
                &origin(&headers),
                state.drawing_limit_mib.load(Ordering::Relaxed),
            )
            .await
            .map_err(error)?;
        Ok(match result {
            Apply::Changed(review) => (StatusCode::CONFLICT, Json(review)).into_response(),
            Apply::Done(done) => {
                if done.created || !done.changed.is_empty() {
                    state.backups.mirror_space(done.changed.clone());
                    if state.sync.active() {
                        state.sync.signal(&done.changed);
                    }
                }
                slot.take();
                Json(done).into_response()
            }
        })
    })
    .await
    .map_err(error)?
}

pub(super) async fn compare(
    State(state): State<AppState>,
    Path((ticket, id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let slot = state.transfer.lock().await;
    let package = slot
        .as_ref()
        .filter(|p| p.ticket == ticket)
        .ok_or_else(expired)?;
    let views = state
        .store
        .compare_space_item(package, id)
        .await
        .map_err(error)?;
    Ok(Json(views).into_response())
}
