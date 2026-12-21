use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use html_escape::encode_text;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::assets;
use crate::auth::{self, Auth};
use crate::backup::{BackupError, BackupMirror};
use crate::disk;
use crate::drive::{self, Drive, OAuthStore, Pending};
use crate::secrets::{Secret, Secrets};
use crate::settings::{self, BackupLocation, BackupTarget, Source};
use crate::store::history::{Action, Change, Listing, Preview};
use crate::store::{
    summary_for, DeletedDocument, Document, DocumentKind, DocumentMatch, DocumentSummary,
    DrawingData, RelocateError, SharedStore, Space, SpaceError, SpaceSummary, StoreError,
};

mod extension;
mod portable;
mod sync;

const BODY_LIMIT_BYTES: usize = 24 * 1024 * 1024;
/// A login is one short JSON object, not a document.
const LOGIN_BODY_LIMIT_BYTES: usize = 4 * 1024;
const CSP: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self'; ",
    "style-src 'self'; ",
    "img-src 'self' data:; ",
    "font-src 'self'; ",
    "connect-src 'self'; ",
    "object-src 'none'; ",
    "base-uri 'none'; ",
    "form-action 'self'; ",
    "frame-ancestors 'none'"
);

/// The version page asks GitHub for the latest release, so its policy allows
/// exactly that one origin. Every other response keeps `connect-src 'self'`.
fn content_security_policy(allows_updates: bool) -> HeaderValue {
    if !allows_updates {
        return HeaderValue::from_static(CSP);
    }

    static WITH_UPDATES: OnceLock<HeaderValue> = OnceLock::new();

    WITH_UPDATES
        .get_or_init(|| {
            HeaderValue::from_str(&CSP.replace(
                "connect-src 'self';",
                "connect-src 'self' https://api.github.com;",
            ))
            .expect("the update policy is a valid header value")
        })
        .clone()
}

#[derive(Clone)]
pub struct AppState {
    pub store: SharedStore,
    pub auth: Option<Arc<Auth>>,
    /// Which rule chose the data folder, so the storage page can explain it.
    pub data_dir_source: Source,
    /// Where a folder chosen on the storage page is remembered. Absent when the
    /// platform gives no per-user configuration directory.
    pub settings_file: Option<PathBuf>,
    pub backups: Arc<BackupMirror>,
    pub drive: Arc<Drive>,
    pub secrets: Arc<Secrets>,
    /// Sign-ins waiting for Google to redirect back.
    oauth: Arc<OAuthStore>,
    /// Settings updates share one file, so a single lock protects their
    /// read-modify-write cycles.
    settings_lock: Arc<tokio::sync::Mutex<()>>,
    /// Zero means unlimited. Drawing saves read this without opening the settings file.
    drawing_limit_mib: Arc<AtomicUsize>,
    transfer: Arc<tokio::sync::Mutex<Option<crate::store::history::portable::Package>>>,
    sync: Arc<sync::Service>,
    shutdown: tokio::sync::watch::Sender<bool>,
}

pub struct ServerOptions {
    pub shutdown: tokio::sync::watch::Sender<bool>,
    pub data_dir_source: Source,
    pub settings_file: Option<PathBuf>,
    pub backups: Arc<BackupMirror>,
    pub drive: Arc<Drive>,
    pub secrets: Arc<Secrets>,
}

pub fn router(store: SharedStore, auth: Option<Arc<Auth>>, options: ServerOptions) -> Router {
    let saved = options
        .settings_file
        .as_deref()
        .map(settings::read)
        .unwrap_or_default();
    let drawing_limit_mib = saved.drawing_limit_mib.unwrap_or_default();
    let state = AppState {
        sync: sync::Service::load(options.settings_file.as_deref(), saved.sync_instance),
        shutdown: options.shutdown,
        store,
        auth,
        data_dir_source: options.data_dir_source,
        settings_file: options.settings_file,
        backups: options.backups,
        drive: options.drive,
        secrets: options.secrets,
        oauth: Arc::new(OAuthStore::new()),
        settings_lock: Arc::new(tokio::sync::Mutex::new(())),
        drawing_limit_mib: Arc::new(AtomicUsize::new(drawing_limit_mib)),
        transfer: Default::default(),
    };
    sync::start(&state);

    // Everything that can read or change a document belongs on this router. A
    // route added anywhere else is public, which is why the public list below is
    // deliberately short.
    let protected = Router::new()
        .route("/", get(home_page))
        .merge(extension::routes())
        .route("/doc/new", get(new_document_page))
        .route("/doc/new/{id}", get(draft_page))
        .route("/doc/{id}", get(editor_page))
        // The storage page reveals a filesystem path and can move the library,
        // so it is as private as the documents themselves.
        .route("/storage", get(storage_page))
        .route("/shortcuts", get(shortcuts_page))
        .route("/api/storage", get(get_storage).put(update_storage))
        .route("/api/sync", get(sync::list))
        .route("/api/sync/events", get(sync::events))
        .route("/api/sync/{action}", post(sync::manage))
        .route("/api/sync/{id}/compare/{document}", get(sync::compare))
        .route(
            "/api/storage/drawing-limit",
            put(update_drawing_limit).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/api/storage/spaces", post(add_space))
        .route("/api/storage/spaces/{id}/export", post(portable::export))
        .route("/api/storage/import", post(portable::upload))
        .route(
            "/api/storage/import/{ticket}",
            post(portable::review).delete(portable::cancel),
        )
        .route("/api/storage/import/{ticket}/apply", post(portable::apply))
        .route(
            "/api/storage/import/{ticket}/compare/{id}",
            get(portable::compare),
        )
        .route("/api/storage/spaces/{id}", put(update_space))
        // A Space with its own folder can take in Markdown written outside
        // Grapho; the browser asks for that check or leaves it to page loads.
        .route("/api/storage/spaces/{id}/reload", post(reload_space))
        .route("/api/storage/spaces/{id}/watch", put(watch_space))
        .route("/api/storage/backups", post(add_backup))
        .route("/api/storage/backups/ssh", post(add_ssh_backup))
        .route("/api/storage/backups/google", post(start_google_backup))
        .route("/api/storage/backups/{id}", delete(remove_backup))
        // The Extensions dialog's switches are the server's, not a browser's,
        // so they are shared by every device that signs in.
        .route(
            "/api/extensions",
            get(get_extensions)
                .put(update_extensions)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/spelling/words",
            get(get_spelling_words)
                .post(add_spelling_word)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route("/api/documents", get(list_documents).post(create_document))
        .route("/api/documents/search", get(search_documents))
        .route("/api/documents/deleted", get(list_deleted_documents))
        .route(
            "/api/documents/{id}",
            get(get_document)
                .put(update_document)
                .delete(delete_document),
        )
        .route(
            "/api/documents/{id}/history",
            get(versions)
                .post(change_history)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/documents/{id}/history/{version}",
            get(preview_version),
        )
        .route("/api/documents/{id}/draft", put(save_draft))
        .route(
            "/api/documents/{id}/board",
            get(get_board)
                .put(save_board)
                .post(convert_document_to_board),
        )
        .route(
            "/api/documents/{id}/drawing",
            get(get_drawing).merge(put(save_drawing).layer(middleware::from_fn_with_state(
                state.clone(),
                limit_drawing_body,
            ))),
        )
        .route("/api/documents/{id}/title", get(get_document_title))
        // A copy is a new document, so it is created with POST under its source.
        .route("/api/documents/{id}/duplicate", post(duplicate_document))
        .route("/api/documents/{id}/restore", post(restore_document))
        .route("/api/documents/{id}/space", put(move_document))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    let public = Router::new()
        .route("/login", get(login_page))
        .route(
            "/api/session",
            post(open_session)
                .delete(close_session)
                .layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT_BYTES)),
        )
        .route("/api/health", get(health))
        // Build metadata only, and reads no documents, so it can stay public:
        // it answers "which build is this?" without a login.
        .route("/version", get(version_page))
        // Google redirects the browser here from accounts.google.com, and a
        // SameSite=Strict session cookie is not sent on that cross-site
        // navigation. The single-use `state` value is what protects this route.
        .route("/oauth/google/callback", get(google_callback))
        .route("/assets/{*path}", get(asset))
        .fallback(not_found);

    protected
        .merge(public)
        // Separate machine credential. No session or password ever grants a peer call.
        .route("/api/peer/{action}", post(sync::peer))
        .layer(DefaultBodyLimit::max(BODY_LIMIT_BYTES))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn home_page() -> Response {
    with_page_cache(
        (
            [(header::CACHE_CONTROL, "no-cache")],
            Html(assets::versioned_page(assets::INDEX_HTML)),
        )
            .into_response(),
    )
}

#[derive(Deserialize)]
struct SpaceSelection {
    space: Option<Uuid>,
}

#[derive(Deserialize)]
struct LibrarySelection {
    space: Option<String>,
}

impl LibrarySelection {
    fn scope(&self) -> Result<Option<Option<Uuid>>, ApiError> {
        match self.space.as_deref() {
            None => Ok(None),
            Some("general") => Ok(Some(None)),
            Some(id) => Uuid::parse_str(id)
                .map(|id| Some(Some(id)))
                .map_err(|_| ApiError::not_found()),
        }
    }

    fn document_location(&self, path: String) -> Response {
        match self.scope() {
            Ok(None) => redirect_to(&path),
            Ok(Some(None)) => redirect_to(&format!("{path}?space=general")),
            Ok(Some(Some(space))) => redirect_to(&format!("{path}?space={space}")),
            Err(_) => page_not_found(),
        }
    }
}

/// The Space whose custom spelling words an editor is asking for. General is
/// the unnamed Space, so it is what a request without a `space` names.
#[derive(Deserialize, Default)]
struct SpellingSelection {
    space: Option<String>,
}

impl SpellingSelection {
    fn scope(&self) -> Result<Option<Uuid>, ApiError> {
        match self.space.as_deref() {
            None | Some("general") => Ok(None),
            Some(id) => Uuid::parse_str(id)
                .map(Some)
                .map_err(|_| ApiError::bad_request("That Space doesn't exist.")),
        }
    }
}

async fn new_document_page(Query(selection): Query<LibrarySelection>) -> Response {
    selection.document_location(format!("/doc/new/{}", Uuid::new_v4()))
}

async fn draft_page(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    Query(selection): Query<LibrarySelection>,
) -> Response {
    let Some(id) = parse_document_id(&raw_id) else {
        return page_not_found();
    };
    if state.store.contains_active(id).await {
        // A reload can follow an unload save before the browser has updated
        // the address bar. Reopen the document if its first save made it.
        return selection.document_location(format!("/doc/{id}"));
    }
    editor_html()
}

async fn editor_page(State(state): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let id = match parse_document_id(&raw_id) {
        Some(id) => id,
        // A hand-written Markdown link normally names the body file, as it
        // would in any other folder of Markdown files. Resolve an unambiguous
        // name to the document it belongs to, then use the canonical address:
        // the file's name changes with the title and two Spaces may share one.
        None => match state.store.document_by_filename(&raw_id).await {
            Some(id) => return redirect_to(&format!("/doc/{id}")),
            None => return page_not_found(),
        },
    };
    match state.store.active_document_kind(id).await {
        Some(DocumentKind::Extension(manifest)) => extension::page(manifest),
        Some(DocumentKind::Text) => editor_html(),
        None => page_not_found(),
    }
}

fn editor_html() -> Response {
    with_page_cache(Html(assets::versioned_page(assets::EDITOR_HTML)).into_response())
}

async fn storage_page() -> Response {
    with_page_cache(Html(assets::versioned_page(assets::STORAGE_HTML)).into_response())
}

async fn shortcuts_page() -> Response {
    with_page_cache(Html(assets::versioned_page(assets::SHORTCUTS_HTML)).into_response())
}

async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(auth) = state.auth.as_deref() else {
        // Without a password there is nothing to unlock.
        return redirect_to("/");
    };

    if let Some(token) = auth::session_token(&headers) {
        if auth.session_is_valid(&token) {
            return redirect_to("/");
        }
    }

    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(assets::versioned_page(assets::LOGIN_HTML)),
    )
        .into_response()
}

async fn asset(Path(path): Path<String>) -> Response {
    let (path, cache) = match path.strip_prefix(assets::VERSION_PREFIX) {
        Some(path) => (path, "public, max-age=31536000, immutable"),
        None => (path.as_str(), "no-cache"),
    };
    let Some(asset) = assets::find(path) else {
        return page_not_found();
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, asset.content_type)
        .header(header::CACHE_CONTROL, cache)
        .body(Body::from(asset.bytes))
        .expect("static asset response is valid")
}

/// Ask for a session cookie before anything private is served.
///
/// Pages redirect to the login screen so a bookmark still works after signing in;
/// API calls get a 401 the browser UI can act on.
async fn require_auth(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let change = request
        .uri()
        .path()
        .starts_with("/api/documents")
        .then(|| state.sync.change());
    let mut response = authorize(&state, request, next).await;
    if state.sync.active() && response.status().is_success() {
        response
            .headers_mut()
            .insert("x-grapho-sync", HeaderValue::from_static("1"));
        if let Some(change) = change {
            response
                .headers_mut()
                .insert("x-grapho-sync-change", HeaderValue::from(change));
        }
    }
    response
}

async fn authorize(state: &AppState, request: Request, next: Next) -> Response {
    let Some(auth) = &state.auth else {
        return next.run(request).await;
    };

    let token = auth::session_token(request.headers());
    let signed_in = token
        .as_deref()
        .is_some_and(|token| auth.session_is_valid(token));

    if !signed_in {
        return if request.uri().path().starts_with("/api/") {
            ApiError::unauthorized("Your session has ended. Sign in to continue.").into_response()
        } else {
            redirect_to(&login_location(&request))
        };
    }

    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    // These pages belong to whoever is signed in, so no cache may keep a copy.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    response
}

fn login_location(request: &Request) -> String {
    match request.uri().path_and_query() {
        Some(target) if target.as_str() != "/" => {
            format!("/login?next={}", encode_query_value(target.as_str()))
        }
        _ => "/login".to_owned(),
    }
}

/// Percent-encode a path and query so it survives as one query value. Only the
/// unreserved characters are left alone, so nothing can split the value in two.
fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[derive(Serialize)]
struct DocumentList {
    documents: Vec<DocumentSummary>,
    spaces: Vec<SpaceSummary>,
    /// Whether this server asks for a password, so the UI knows to offer sign out.
    auth_required: bool,
}

async fn list_documents(State(state): State<AppState>) -> Json<DocumentList> {
    // Watched Space folders are checked here, so a library page shows files
    // added outside Grapho without the browser asking for a second request.
    let imported = state.store.refresh_watched_spaces().await;
    if !imported.is_empty() {
        state.backups.mirror_space(imported);
    }
    Json(DocumentList {
        documents: state.store.list().await,
        spaces: state.store.space_summaries().await,
        auth_required: state.auth.is_some(),
    })
}

#[derive(Serialize)]
struct DeletedDocumentList {
    documents: Vec<DeletedDocument>,
}

async fn list_deleted_documents(State(state): State<AppState>) -> Json<DeletedDocumentList> {
    Json(DeletedDocumentList {
        documents: state.store.list_deleted().await,
    })
}

#[derive(Deserialize)]
struct DocumentSearch {
    q: String,
    #[serde(flatten)]
    library: LibrarySelection,
}

#[derive(Serialize)]
struct DocumentSearchResults {
    matches: Vec<DocumentMatch>,
}

async fn search_documents(
    State(state): State<AppState>,
    Query(query): Query<DocumentSearch>,
) -> Result<Json<DocumentSearchResults>, ApiError> {
    let scope = query.library.scope()?;
    if let Some(Some(id)) = scope {
        state.store.require_available_space(id).await?;
    }
    Ok(Json(DocumentSearchResults {
        matches: state.store.search(&query.q, scope).await,
    }))
}

#[derive(Serialize)]
struct DocumentView {
    id: Uuid,
    space_id: Option<Uuid>,
    title: String,
    content: String,
    paper_width: Option<u32>,
    created_at: u64,
    updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_revision: Option<String>,
}

impl From<Document> for DocumentView {
    fn from(document: Document) -> Self {
        let updated_at = document.modified_at();
        let file_revision = document.file_revision();
        Self {
            id: document.id,
            space_id: document.space_id,
            title: document.title,
            content: document.content,
            paper_width: document.paper_width,
            created_at: document.created_at,
            updated_at,
            file_revision,
        }
    }
}

async fn create_document(
    State(state): State<AppState>,
    Query(selection): Query<SpaceSelection>,
) -> Result<impl IntoResponse, ApiError> {
    let document = state.store.create_in_space(selection.space).await?;
    state.backups.mirror_document(document.id);
    Ok((StatusCode::CREATED, Json(DocumentView::from(document))))
}

/// Copy a document into a new one.
///
/// The answer is the library summary of the copy rather than the full document:
/// a copy is made from the home page, and the server already derives the
/// preview and excerpt the listing shows, so the browser needs no second
/// request to put the new card on screen.
async fn duplicate_document(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .duplicate(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(document.id);
    Ok((StatusCode::CREATED, Json(summary_for(&document))))
}

async fn get_document(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<DocumentView>, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .open(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(DocumentView::from(document)))
}

async fn versions(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Listing>, ApiError> {
    state
        .store
        .versions(id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
struct PreviewQuery {
    token: String,
}

async fn preview_version(
    State(state): State<AppState>,
    Path((id, raw)): Path<(Uuid, String)>,
    Query(query): Query<PreviewQuery>,
) -> Result<Json<Preview>, ApiError> {
    let version = if raw == "current" {
        None
    } else {
        Some(parse_document_id(&raw).ok_or_else(ApiError::not_found)?)
    };
    state
        .store
        .preview(id, version, &query.token)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn change_history(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(change): Json<Change>,
) -> Result<Json<Listing>, ApiError> {
    let restore = matches!(change.action, Action::Restore { .. });
    let listing = state
        .store
        .change_history(id, change, state.drawing_limit_mib.load(Ordering::Relaxed))
        .await?
        .ok_or_else(ApiError::not_found)?;
    if restore {
        state.backups.mirror_document(id);
    }
    Ok(Json(listing))
}

// Preserve the compact board/drawing response bodies for older clients.
fn with_revision(value: impl Serialize, revision: String) -> Response {
    ([("x-grapho-revision", revision)], Json(value)).into_response()
}

#[derive(Serialize)]
struct BoardDocument {
    title: String,
    markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_revision: Option<String>,
}

impl BoardDocument {
    fn from_document(document: Document) -> Result<Response, ApiError> {
        let revision = document.file_revision().unwrap_or_default();
        let markdown = document.board_markdown.ok_or_else(ApiError::not_found)?;
        Ok(with_revision(
            Self {
                title: document.title,
                markdown,
                file_revision: (!revision.starts_with("local-")).then(|| revision.clone()),
            },
            revision,
        ))
    }
}

async fn get_board(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .open(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    BoardDocument::from_document(document)
}

#[derive(Deserialize)]
struct ExtensionDraftSelection {
    space: Option<Uuid>,
    #[serde(default)]
    draft: bool,
}

#[derive(Deserialize)]
struct SaveBoardRequest {
    markdown: String,
    #[serde(default)]
    file_revision: String,
}

async fn save_board(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    Query(selection): Query<ExtensionDraftSelection>,
    Json(request): Json<SaveBoardRequest>,
) -> Result<Response, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .save_board(
            id,
            request.markdown,
            selection.draft.then_some(selection.space),
            &request.file_revision,
        )
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(id);
    BoardDocument::from_document(document)
}

/// Turn a regular document into a board from its card in the library.
///
/// The server decides whether the document's own Markdown can be a board; the
/// answer is the library summary, so the card can switch its glyph and open
/// label in place without reloading the listing.
async fn convert_document_to_board(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<DocumentSummary>, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .convert_to_board(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(id);
    Ok(Json(summary_for(&document)))
}

#[derive(Deserialize, Serialize)]
struct DrawingDocument {
    title: String,
    #[serde(flatten)]
    data: DrawingData,
}

#[derive(Deserialize)]
struct DrawingSelection {
    #[serde(default)]
    scene: bool,
    version: Option<u32>,
}

async fn limit_drawing_body(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let limit = state.drawing_limit_mib.load(Ordering::Relaxed);
    if limit == 0 {
        DefaultBodyLimit::disable().apply(&mut request);
        return next.run(request).await;
    }

    DefaultBodyLimit::max(limit * settings::BYTES_PER_MIB).apply(&mut request);
    let response = next.run(request).await;
    if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            message: format!(
                "This drawing exceeds the {limit} MiB save limit. Remove some content or change the limit in Storage, then retry."
            ),
        }
        .into_response();
    }
    response
}

async fn get_drawing(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    Query(selection): Query<DrawingSelection>,
) -> Result<Response, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .open(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let data = document
        .drawing_data(selection.scene.then_some(selection.version.unwrap_or(1)))?
        .ok_or_else(ApiError::not_found)?;
    let revision = document.file_revision().unwrap_or_default();
    Ok(with_revision(
        DrawingDocument {
            title: document.title,
            data,
        },
        revision,
    ))
}

async fn save_drawing(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    Query(selection): Query<ExtensionDraftSelection>,
    headers: HeaderMap,
    Json(request): Json<DrawingDocument>,
) -> Result<Response, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let (title, revision) = state
        .store
        .save_drawing(
            id,
            &request.title,
            request.data,
            selection.draft.then_some(selection.space),
            headers
                .get("x-grapho-revision")
                .and_then(|v| v.to_str().ok()),
        )
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(id);
    Ok(with_revision(title, revision))
}

async fn get_document_title(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<String>, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    state.store.require_document_space(id).await?;
    state
        .store
        .title(id)
        .await
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn get_spelling_words(
    State(state): State<AppState>,
    Query(selection): Query<SpellingSelection>,
) -> Result<Json<BTreeSet<String>>, ApiError> {
    state
        .store
        .spelling_words(selection.scope()?)
        .await
        .map(Json)
        .map_err(spelling_error)
}

#[derive(Deserialize)]
struct AddSpellingWordRequest {
    word: String,
}

async fn add_spelling_word(
    State(state): State<AppState>,
    Query(selection): Query<SpellingSelection>,
    Json(payload): Json<AddSpellingWordRequest>,
) -> Result<Json<BTreeSet<String>>, ApiError> {
    let word = payload.word.trim().to_lowercase().replace('\u{2019}', "'");
    if !crate::store::valid_word(&word) {
        return Err(ApiError::bad_request(
            "Add one word of up to 40 characters.",
        ));
    }
    state
        .store
        .add_spelling_word(selection.scope()?, word)
        .await
        .map(Json)
        .map_err(spelling_error)
}

fn spelling_error(error: StoreError) -> ApiError {
    match error {
        StoreError::Io(error) => {
            eprintln!("could not access custom spelling words: {error}");
            ApiError::server_error("Grapho couldn't access your custom dictionary.")
        }
        error => ApiError::from(error),
    }
}

/// The Extensions dialog's switches, as every browser sees them.
async fn get_extensions(State(state): State<AppState>) -> Json<BTreeMap<String, bool>> {
    Json(extension_view(state.store.extensions().await))
}

/// Change one or more switches. Every other switch keeps its current value, so
/// two devices changing different extensions cannot overwrite each other.
async fn update_extensions(
    State(state): State<AppState>,
    Json(changes): Json<BTreeMap<String, bool>>,
) -> Result<Json<BTreeMap<String, bool>>, ApiError> {
    if changes.is_empty() {
        return Err(ApiError::bad_request("Choose an extension to change."));
    }
    let extensions = state.store.set_extensions(&changes).await?;
    Ok(Json(extension_view(extensions)))
}

fn extension_view(extensions: BTreeSet<String>) -> BTreeMap<String, bool> {
    crate::extensions::MANIFESTS
        .iter()
        .map(|m| (m.id.to_owned(), extensions.contains(m.id)))
        .collect()
}

#[derive(Deserialize, Default)]
struct UpdateDocumentRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    paper_width: Option<u32>,
    file_revision: Option<String>,
}

impl UpdateDocumentRequest {
    fn expected_revision(&self) -> Option<&str> {
        // Metadata-only clients can operate on the current disk body.
        // A client submitting a body must identify the version it edited.
        self.file_revision
            .as_deref()
            .or_else(|| self.content.as_ref().map(|_| ""))
    }
}

async fn update_document(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    Json(patch): Json<UpdateDocumentRequest>,
) -> Result<Json<DocumentView>, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let expected = patch.expected_revision().map(str::to_owned);
    let document = state
        .store
        .save(
            id,
            patch.title,
            patch.content,
            patch.paper_width,
            None,
            expected.as_deref(),
        )
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(document.id);
    Ok(Json(DocumentView::from(document)))
}

async fn save_draft(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    Query(selection): Query<SpaceSelection>,
    Json(patch): Json<UpdateDocumentRequest>,
) -> Result<Json<DocumentView>, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let expected = patch.expected_revision().map(str::to_owned);
    let document = state
        .store
        .save(
            id,
            patch.title,
            patch.content,
            patch.paper_width,
            Some(selection.space),
            expected.as_deref(),
        )
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(document.id);
    Ok(Json(DocumentView::from(document)))
}

async fn delete_document(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    if state.store.delete(id).await? {
        state.backups.mirror_document(id);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

async fn restore_document(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<DocumentSummary>, ApiError> {
    let id = parse_document_id(&raw_id).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .restore(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(id);
    Ok(Json(summary_for(&document)))
}

#[derive(Deserialize)]
struct MoveDocumentRequest {
    space_id: Option<Uuid>,
}

async fn move_document(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(payload): Json<MoveDocumentRequest>,
) -> Result<Json<DocumentSummary>, ApiError> {
    let document = state
        .store
        .move_document(id, payload.space_id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    state.backups.mirror_document(id);
    Ok(Json(summary_for(&document)))
}

/// One backup connector as the page shows it.
#[derive(Serialize)]
struct BackupView {
    id: Uuid,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    /// The last failure for this connector, or `None` when the last copy worked.
    error: Option<String>,
}

impl BackupView {
    fn new(backup: &crate::settings::BackupLocation, error: Option<String>) -> Self {
        let mut view = Self {
            id: backup.id,
            kind: "folder",
            path: None,
            host: None,
            port: None,
            user: None,
            dir: None,
            folder: None,
            error,
        };

        match &backup.target {
            BackupTarget::Folder { path } => {
                view.path = Some(path.display().to_string());
            }
            BackupTarget::Ssh {
                host,
                port,
                user,
                dir,
                ..
            } => {
                view.kind = "ssh";
                view.host = Some(host.clone());
                view.port = Some(*port);
                view.user = Some(user.clone());
                view.dir = Some(dir.clone());
            }
            BackupTarget::GoogleDrive { folder, .. } => {
                view.kind = "googledrive";
                view.folder = Some(folder.clone());
            }
        }

        view
    }
}

/// What the storage page shows: where the files are, how much room they take,
/// which folders mirror them, and whether this user can change any of it.
#[derive(Serialize)]
struct StorageView {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sync: Vec<sync::Status>,
    path: String,
    source: Source,
    editable: bool,
    documents: usize,
    bytes: u64,
    drawing_limit_mib: Option<usize>,
    drawing_limit_editable: bool,
    /// Absent when the platform or the folder cannot answer.
    disk: Option<disk::DiskSpace>,
    spaces: Vec<SpaceStorageView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    imported_documents: Option<usize>,
    backups: Vec<BackupView>,
    /// False when the platform gives nowhere to remember backup folders.
    backups_editable: bool,
}

#[derive(Serialize)]
struct SpaceStorageView {
    id: Uuid,
    name: String,
    folder: Option<String>,
    available: bool,
    /// True while the library checks this Space's folder for new Markdown.
    watch: bool,
}

async fn storage_view(state: &AppState) -> StorageView {
    let path = state.store.directory().await;
    let usage = state.store.usage().await;

    // A folder chosen on this page is remembered and becomes the settings
    // source at once, not only after the next start.
    let saved = state
        .settings_file
        .as_deref()
        .map(settings::read)
        .and_then(|settings| settings.data_dir);
    let source = match state.data_dir_source {
        Source::Environment => Source::Environment,
        _ if saved.as_deref() == Some(path.as_path()) => Source::Settings,
        other => other,
    };

    let health = state.backups.health().await;
    let backups = state
        .backups
        .connectors()
        .await
        .into_iter()
        .map(|backup| BackupView::new(&backup, health.get(&backup.id).cloned().flatten()))
        .collect();

    StorageView {
        sync: state.sync.statuses().await,
        path: path.display().to_string(),
        source,
        // A folder chosen in the environment belongs to whoever started Grapho;
        // a build with no per-user configuration directory has nowhere to
        // remember a choice either.
        editable: state.data_dir_source != Source::Environment && state.settings_file.is_some(),
        documents: usage.documents,
        bytes: usage.bytes,
        drawing_limit_mib: std::num::NonZeroUsize::new(
            state.drawing_limit_mib.load(Ordering::Relaxed),
        )
        .map(std::num::NonZeroUsize::get),
        drawing_limit_editable: state.settings_file.is_some(),
        disk: disk::space_for(&path),
        imported_documents: None,
        spaces: state
            .store
            .spaces()
            .await
            .into_iter()
            .map(|(id, space, available)| SpaceStorageView {
                id,
                name: space.name,
                folder: space.folder.map(|folder| folder.display().to_string()),
                available,
                watch: space.watch,
            })
            .collect(),
        backups,
        backups_editable: state.settings_file.is_some(),
    }
}

async fn get_storage(State(state): State<AppState>) -> Json<StorageView> {
    Json(storage_view(&state).await)
}

#[derive(Deserialize)]
struct DrawingLimitRequest {
    // Require an explicit null to turn the limit off.
    #[serde(deserialize_with = "Option::deserialize")]
    limit_mib: Option<usize>,
}

async fn update_drawing_limit(
    State(state): State<AppState>,
    Json(payload): Json<DrawingLimitRequest>,
) -> Result<StatusCode, ApiError> {
    if payload
        .limit_mib
        .is_some_and(|limit| !(1..=settings::MAX_DRAWING_LIMIT_MIB).contains(&limit))
    {
        return Err(ApiError::bad_request(format!(
            "Enter a drawing limit between 1 and {} MiB.",
            settings::MAX_DRAWING_LIMIT_MIB
        )));
    }
    let file = state.settings_file.as_deref().ok_or_else(|| {
        ApiError::bad_request("Grapho can't remember a drawing limit on this system.")
    })?;

    let _guard = state.settings_lock.lock().await;
    let mut saved = settings::read(file);
    saved.drawing_limit_mib = payload.limit_mib;
    settings::write(file, &saved).await.map_err(|error| {
        ApiError::server_error(format!("Grapho couldn't save the drawing limit: {error}"))
    })?;
    state
        .drawing_limit_mib
        .store(payload.limit_mib.unwrap_or_default(), Ordering::Relaxed);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SaveSpaceRequest {
    name: String,
    folder: Option<String>,
    #[serde(default)]
    import_markdown: bool,
}

async fn add_space(
    State(state): State<AppState>,
    Json(payload): Json<SaveSpaceRequest>,
) -> Result<(StatusCode, Json<StorageView>), ApiError> {
    Ok((
        StatusCode::CREATED,
        save_space(&state, None, payload).await?,
    ))
}

async fn update_space(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(payload): Json<SaveSpaceRequest>,
) -> Result<Json<StorageView>, ApiError> {
    save_space(&state, Some(id), payload).await
}

async fn save_space(
    state: &AppState,
    id: Option<Uuid>,
    payload: SaveSpaceRequest,
) -> Result<Json<StorageView>, ApiError> {
    let folder = payload
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty());
    if folder.is_some_and(|path| path.contains('\0') || path.chars().count() > 4096) {
        return Err(ApiError::bad_request("That folder path can't be used."));
    }
    let folder = folder.map(PathBuf::from);
    let imported = {
        let _guard = state.settings_lock.lock().await;
        if let Some(id) = id {
            state.store.require_available_space(id).await?;
        }
        if let Some(path) = &folder {
            state
                .backups
                .validate_data_folder(path)
                .await
                .map_err(backup_error)?;
        }
        state
            .store
            .save_space(
                id,
                Space {
                    name: payload.name,
                    folder,
                    watch: false,
                },
                payload.import_markdown,
            )
            .await
            .map_err(space_error)?
    };
    let count = imported.len();
    state.backups.mirror_space(imported);
    let mut view = storage_view(state).await;
    view.imported_documents = payload.import_markdown.then_some(count);
    Ok(Json(view))
}

fn space_error(error: SpaceError) -> ApiError {
    match error {
        SpaceError::Name => ApiError::bad_request("Enter a Space name of up to 80 characters."),
        SpaceError::NameTaken => ApiError::conflict("That Space name is already in use."),
        SpaceError::Missing => ApiError::not_found(),
        SpaceError::NoFolder => ApiError::bad_request(
            "This Space uses the main data folder, so it has no own folder to check. Give it one in Storage first.",
        ),
        SpaceError::Import(message) => ApiError::bad_request(message),
        SpaceError::Folder(RelocateError::Occupied { .. }) => ApiError::conflict(
            "That folder holds documents from another library or Space. Choose an empty folder.",
        ),
        SpaceError::Folder(error) => relocation_error(error),
        SpaceError::Store(error) => error.into(),
    }
}

/// What a Space folder check adopted, in the shape the library cards use.
#[derive(Serialize)]
struct SpaceReloaded {
    added: Vec<DocumentSummary>,
    /// Files that couldn't be adopted, already worded for the browser.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    problems: Vec<String>,
}

async fn reload_space(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<SpaceReloaded>, ApiError> {
    let reloaded = state.store.reload_space(id).await.map_err(space_error)?;
    if !reloaded.documents.is_empty() {
        state.backups.mirror_space(
            reloaded
                .documents
                .iter()
                .map(|document| document.id)
                .collect(),
        );
    }
    Ok(Json(SpaceReloaded {
        added: reloaded.documents.iter().map(summary_for).collect(),
        problems: reloaded.problems,
    }))
}

#[derive(Deserialize)]
struct WatchSpaceRequest {
    watch: bool,
}

#[derive(Serialize)]
struct SpaceWatching {
    watch: bool,
}

async fn watch_space(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(payload): Json<WatchSpaceRequest>,
) -> Result<Json<SpaceWatching>, ApiError> {
    let watch = state
        .store
        .set_space_watch(id, payload.watch)
        .await
        .map_err(space_error)?;
    Ok(Json(SpaceWatching { watch }))
}

#[derive(Deserialize)]
struct RelocateRequest {
    #[serde(default)]
    path: String,
}

async fn update_storage(
    State(state): State<AppState>,
    Json(payload): Json<RelocateRequest>,
) -> Result<Json<StorageView>, ApiError> {
    let requested = payload.path.trim();
    if requested.is_empty() {
        return Err(ApiError::bad_request(
            "Enter the folder where Grapho should keep your documents.",
        ));
    }
    if requested.contains('\0') || requested.chars().count() > 4096 {
        return Err(ApiError::bad_request("That folder path can't be used."));
    }

    // GRAPHO_DATA_DIR belongs to whoever started the server, so the browser
    // cannot overrule it.
    if state.data_dir_source == Source::Environment {
        return Err(ApiError::bad_request(
            "This folder is set by GRAPHO_DATA_DIR. Change it where Grapho starts.",
        ));
    }

    let Some(settings_file) = state.settings_file.clone() else {
        return Err(ApiError::bad_request(
            "Grapho can't remember a folder choice on this system.",
        ));
    };

    {
        // A simultaneous backup add must see the new library, or the move must
        // see the new backup, before either one starts copying documents.
        let _guard = state.settings_lock.lock().await;
        let target = PathBuf::from(requested);
        state
            .backups
            .validate_data_folder(&target)
            .await
            .map_err(backup_error)?;
        let relocated = state
            .store
            .relocate(target)
            .await
            .map_err(relocation_error)?;
        let mut saved = settings::read(&settings_file);
        saved.data_dir = Some(relocated.directory.clone());
        if let Err(error) = settings::write(&settings_file, &saved).await {
            eprintln!("could not save the data folder setting: {error}");
            return Err(ApiError::server_error(format!(
                "Grapho is using that folder now, but couldn't remember the choice for the next start: {error}"
            )));
        }
    }

    Ok(Json(storage_view(&state).await))
}

#[derive(Deserialize)]
struct AddBackupRequest {
    #[serde(default)]
    path: String,
}

/// Add a backup folder: validate it, copy the library into it, remember it.
async fn add_backup(
    State(state): State<AppState>,
    Json(payload): Json<AddBackupRequest>,
) -> Result<Json<StorageView>, ApiError> {
    let requested = payload.path.trim();
    if requested.is_empty() {
        return Err(ApiError::bad_request(
            "Enter the folder that should receive the backup.",
        ));
    }
    if requested.contains('\0') || requested.chars().count() > 4096 {
        return Err(ApiError::bad_request("That folder path can't be used."));
    }

    add_and_remember(
        &state,
        BackupTarget::Folder {
            path: PathBuf::from(requested),
        },
    )
    .await
}

#[derive(Deserialize)]
struct AddSshRequest {
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    user: String,
    #[serde(default)]
    dir: String,
    #[serde(default)]
    key: Option<String>,
}

/// Add an SSH backup: check the fields, prove the server works by copying the
/// library, and remember it.
async fn add_ssh_backup(
    State(state): State<AppState>,
    Json(payload): Json<AddSshRequest>,
) -> Result<Json<StorageView>, ApiError> {
    let key = payload
        .key
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);

    add_and_remember(
        &state,
        BackupTarget::Ssh {
            host: payload.host,
            port: payload.port.unwrap_or(22),
            user: payload.user,
            dir: payload.dir,
            key,
        },
    )
    .await
}

/// Both kinds end the same way: the mirror copies the library, then the choice
/// is written down. If the file cannot be written the connector is dropped
/// again, because a backup that is not remembered is a trap.
async fn add_and_remember(
    state: &AppState,
    target: BackupTarget,
) -> Result<Json<StorageView>, ApiError> {
    let Some(settings_file) = state.settings_file.clone() else {
        return Err(ApiError::bad_request(
            "Grapho can't remember backups on this system.",
        ));
    };

    {
        let _guard = state.settings_lock.lock().await;
        let location = state
            .backups
            .add(BackupLocation {
                id: Uuid::new_v4(),
                target,
            })
            .await
            .map_err(backup_error)?;
        let mut saved = settings::read(&settings_file);
        saved.backups = state.backups.connectors().await;
        if let Err(error) = settings::write(&settings_file, &saved).await {
            eprintln!("could not save the backup setting: {error}");
            let _ = state.backups.remove(location.id).await;
            return Err(ApiError::server_error(format!(
                "Grapho couldn't remember that backup: {error}"
            )));
        }
    }

    Ok(Json(storage_view(state).await))
}

/// Stop mirroring into a folder. The copies already there are left alone.
async fn remove_backup(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<StorageView>, ApiError> {
    let id = Uuid::parse_str(&raw_id).map_err(|_| ApiError::not_found())?;

    let Some(settings_file) = state.settings_file.clone() else {
        return Err(ApiError::bad_request(
            "Grapho can't remember backup folders on this system.",
        ));
    };

    {
        // Under the lock, the connector list read here is the same one the
        // settings file is about to describe.
        let _guard = state.settings_lock.lock().await;

        let connectors = state.backups.connectors().await;
        if !connectors.iter().any(|backup| backup.id == id) {
            return Err(ApiError::not_found());
        }

        let mut saved = settings::read(&settings_file);
        saved.backups = connectors
            .into_iter()
            .filter(|backup| backup.id != id)
            .collect();
        if let Err(error) = settings::write(&settings_file, &saved).await {
            eprintln!("could not save the backup folder setting: {error}");
            return Err(ApiError::server_error(format!(
                "Grapho couldn't remove that backup folder: {error}"
            )));
        }

        state.backups.remove(id).await;
    }

    // A connector that kept a sign-in must not leave it behind.
    let _ = state.secrets.remove(id).await;

    Ok(Json(storage_view(&state).await))
}

fn backup_error(error: BackupError) -> ApiError {
    let message = error.to_string();

    match &error {
        BackupError::NotAbsolute
        | BackupError::SameAsDataFolder
        | BackupError::InsideDataFolder
        | BackupError::ContainsDataFolder
        | BackupError::Invalid { .. } => ApiError::bad_request(message),
        BackupError::AlreadyABackup | BackupError::Occupied { .. } => ApiError::conflict(message),
        BackupError::Ssh { .. } | BackupError::Google { .. } => {
            eprintln!("{message}");
            ApiError::bad_gateway(message)
        }
        BackupError::Io { .. } => {
            eprintln!("{message}");
            ApiError::server_error(message)
        }
    }
}

#[derive(Deserialize)]
struct GoogleStartRequest {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    folder: String,
}

/// Begin the Google sign-in: remember the client and the PKCE secret, and hand
/// the browser a URL for Google's consent screen.
async fn start_google_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<GoogleStartRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.settings_file.is_none() || !state.secrets.available() {
        return Err(ApiError::bad_request(
            "Grapho can't remember a Google Drive sign-in on this system.",
        ));
    }

    let client_id = payload.client_id.trim();
    let client_secret = payload.client_secret.trim();
    let folder = payload.folder.trim();

    if client_id.is_empty() || client_secret.is_empty() {
        return Err(ApiError::bad_request(
            "Paste the OAuth client id and client secret from your Google Cloud project.",
        ));
    }

    let folder_ok = !folder.is_empty()
        && folder.chars().count() <= 100
        && !folder.chars().any(char::is_control);
    if !folder_ok {
        return Err(ApiError::bad_request(
            "Give the Drive folder a name of up to 100 characters.",
        ));
    }

    // Google only redirects back to a loopback IP literal, and the browser is on
    // this machine anyway. A host name such as `localhost` would be refused.
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let loopback = host.starts_with("127.0.0.1:") || host.starts_with("[::1]:");
    if !loopback {
        return Err(ApiError::bad_request(
            "Open Grapho at http://127.0.0.1:... to connect Google Drive; Google only redirects back to a loopback address.",
        ));
    }
    let redirect_uri = format!("http://{host}/oauth/google/callback");

    let verifier = drive::new_verifier().map_err(ApiError::server_error)?;
    let challenge = drive::challenge(&verifier);
    let pending = Pending::new(
        client_id.to_owned(),
        client_secret.to_owned(),
        folder.to_owned(),
        redirect_uri.clone(),
        verifier,
    );
    let state_value = state.oauth.begin(pending).map_err(ApiError::server_error)?;
    let auth_url =
        state
            .drive
            .authorization_url(client_id, &redirect_uri, &state_value, &challenge);

    Ok(Json(serde_json::json!({ "auth_url": auth_url })))
}

#[derive(Deserialize)]
struct GoogleCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

async fn google_callback(
    State(state): State<AppState>,
    Query(query): Query<GoogleCallbackQuery>,
) -> Response {
    match finish_google(&state, query).await {
        Ok(()) => oauth_page(
            "Google Drive connected",
            "The backup is ready. Returning to Storage…",
            Some("/storage?drive=connected"),
        ),
        Err(message) => oauth_page("Google Drive wasn't connected", &message, None),
    }
}

/// The second half of the sign-in: exchange the code, find or create the folder,
/// store the refresh token, and seed the library.
async fn finish_google(state: &AppState, query: GoogleCallbackQuery) -> Result<(), String> {
    if let Some(error) = query.error.filter(|value| !value.is_empty()) {
        return Err(format!(
            "Google returned an error instead of a code: {error}."
        ));
    }

    let state_value = query
        .state
        .ok_or("The sign-in response is missing its state.")?;
    let pending = state
        .oauth
        .take(&state_value)
        .ok_or("That sign-in link has expired or was already used. Start again from Storage.")?;
    let code = query
        .code
        .ok_or("Google did not send an authorization code.")?;

    let Some(settings_file) = state.settings_file.clone() else {
        return Err("Grapho can't remember a Google Drive sign-in on this system.".to_owned());
    };

    let drive = state.drive.clone();
    let (exchange_id, exchange_secret) = (pending.client_id.clone(), pending.client_secret.clone());
    let (redirect_uri, verifier) = (pending.redirect_uri.clone(), pending.verifier.clone());
    let tokens = tokio::task::spawn_blocking(move || {
        drive.exchange(
            &exchange_id,
            &exchange_secret,
            &code,
            &redirect_uri,
            &verifier,
        )
    })
    .await
    .map_err(|error| format!("The sign-in task stopped: {error}"))??;

    let refresh_token = tokens.refresh_token.clone().ok_or(
        "Google did not return a refresh token. Remove Grapho's access from your Google account and try again.",
    )?;

    let drive = state.drive.clone();
    let access = tokens.access_token.clone();
    let folder_name = pending.folder.clone();
    let folder = tokio::task::spawn_blocking(move || drive.ensure_folder(&access, &folder_name))
        .await
        .map_err(|error| format!("The Drive task stopped: {error}"))??;

    let id = Uuid::new_v4();
    state
        .secrets
        .set(
            id,
            Secret {
                client_secret: pending.client_secret,
                refresh_token,
            },
        )
        .await
        .map_err(|error| format!("Grapho couldn't save the Google sign-in: {error}"))?;

    // The token just obtained is still valid, so the first seed needs no refresh.
    state.drive.cache(id, &tokens);

    let location = BackupLocation {
        id,
        target: BackupTarget::GoogleDrive {
            client_id: pending.client_id,
            folder: folder.name,
            folder_id: folder.id,
        },
    };

    if let Err(error) = state.backups.add(location).await {
        let _ = state.secrets.remove(id).await;
        return Err(error.to_string());
    }

    {
        let _guard = state.settings_lock.lock().await;
        let mut saved = settings::read(&settings_file);
        saved.backups = state.backups.connectors().await;
        if let Err(error) = settings::write(&settings_file, &saved).await {
            let _ = state.backups.remove(id).await;
            let _ = state.secrets.remove(id).await;
            return Err(format!("Grapho couldn't remember the backup: {error}"));
        }
    }

    Ok(())
}

/// A small page for the end of the OAuth round trip. It uses a `<meta>` refresh
/// rather than a script because the CSP forbids inline scripts.
fn oauth_page(title: &str, message: &str, redirect: Option<&str>) -> Response {
    let refresh = redirect
        .map(|target| {
            format!(
                "<meta http-equiv=\"refresh\" content=\"1; url={}\">",
                encode_text(target)
            )
        })
        .unwrap_or_default();
    let back = if redirect.is_some() {
        String::new()
    } else {
        "<p class=\"version-update\"><a href=\"/storage\">Back to Storage</a></p>".to_owned()
    };

    let page = format!(
        concat!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<title>{title} — Grapho</title><meta name=\"theme-color\" content=\"#232126\">",
            "<link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/favicon.ico\">",
            "<script src=\"/assets/theme.js\"></script>{refresh}",
            "<link rel=\"stylesheet\" href=\"/assets/app.css\"></head>",
            "<body class=\"version-page\"><main class=\"version-main shell\">",
            "<div class=\"version-card\"><h1>{title}</h1>",
            "<p class=\"version-update\">{message}</p>{back}</div></main></body></html>"
        ),
        title = encode_text(title),
        message = encode_text(message),
        refresh = refresh,
        back = back,
    );

    with_page_cache(
        (
            [(header::CACHE_CONTROL, "no-store")],
            Html(assets::versioned_page(&page)).into_response(),
        )
            .into_response(),
    )
}

fn relocation_error(error: RelocateError) -> ApiError {
    match error {
        RelocateError::NotAbsolute => full_folder_path_error(),
        RelocateError::SameDirectory => {
            ApiError::bad_request("That is already the folder Grapho uses.")
        }
        RelocateError::SpaceDirectory => {
            ApiError::conflict("That folder is already used by Grapho. Choose a different folder.")
        }
        RelocateError::Occupied { documents } => {
            let what = if documents == 1 {
                "a document from another Grapho library".to_owned()
            } else {
                format!("{documents} documents from another Grapho library")
            };
            ApiError::conflict(format!(
                "That folder already holds {what}. Choose an empty folder."
            ))
        }
        RelocateError::Io { path, message } => {
            eprintln!("could not use {}: {message}", path.display());
            ApiError::server_error(format!("Grapho couldn't use that folder: {message}"))
        }
    }
}

fn full_folder_path_error() -> ApiError {
    #[cfg(windows)]
    let example = "C:\\Documents\\Grapho";
    #[cfg(not(windows))]
    let example = "/home/you/Documents";

    ApiError::bad_request(format!("Enter a full folder path, such as {example}."))
}

#[derive(Deserialize)]
struct LoginRequest {
    #[serde(default)]
    password: String,
}

/// Exchange the password for a session cookie.
async fn open_session(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(payload): Json<LoginRequest>,
) -> Response {
    let Some(auth) = state.auth.clone() else {
        return ApiError::bad_request("Grapho has no password set.").into_response();
    };

    // The address of the connection itself, never a forwarded header: a client
    // cannot pick a new address per guess, so its attempts share one pause.
    let peer = peer.ip();

    // `check_password` checks the pause again under the verification permit,
    // where a burst of attempts cannot race it. This first check only saves an
    // already-paused client from queueing behind those attempts.
    if let Some(retry_after) = auth.retry_after(peer) {
        return too_many_attempts(retry_after);
    }

    match auth.check_password(payload.password, peer).await {
        Ok(auth::Verdict::Accepted) => {}
        Ok(auth::Verdict::Rejected) => {
            return ApiError::unauthorized("That password is not correct.").into_response()
        }
        Ok(auth::Verdict::Paused(retry_after)) => return too_many_attempts(retry_after),
        Err(error) => {
            eprintln!("login error: {error}");
            return ApiError::server_error("Grapho couldn't check that password.").into_response();
        }
    }

    // A browser that logs in again gets a fresh token, and the old one goes away.
    if let Some(previous) = auth::session_token(&headers) {
        auth.end_session(&previous);
    }

    match auth.begin_session() {
        Ok(token) => {
            let secure = auth::request_is_secure(&headers);
            let mut response = StatusCode::NO_CONTENT.into_response();
            set_cookie(&mut response, &auth::session_cookie(&token, secure));
            response
        }
        Err(error) => {
            eprintln!("session error: {error}");
            ApiError::server_error("Grapho couldn't start a session.").into_response()
        }
    }
}

/// End the session in this browser, whether or not it is still valid.
async fn close_session(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(auth) = state.auth.as_deref() {
        if let Some(token) = auth::session_token(&headers) {
            auth.end_session(&token);
        }
    }

    let mut response = StatusCode::NO_CONTENT.into_response();
    set_cookie(
        &mut response,
        &auth::cleared_session_cookie(auth::request_is_secure(&headers)),
    );
    response
}

fn set_cookie(response: &mut Response, cookie: &str) {
    // Tokens are lowercase hex and attributes are ours, so this cannot fail.
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
}

fn too_many_attempts(retry_after: Duration) -> Response {
    let seconds = retry_after.as_secs().max(1);
    let message = if seconds >= 120 {
        format!(
            "Too many incorrect passwords. Try again in {} minutes.",
            seconds.div_ceil(60)
        )
    } else {
        format!("Too many incorrect passwords. Try again in {seconds} seconds.")
    };

    let mut response = ApiError::too_many_requests(message).into_response();
    if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn redirect_to(target: &str) -> Response {
    let location = HeaderValue::from_str(target).unwrap_or(HeaderValue::from_static("/"));
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// The commit fields come from `build.rs` and are absent when the binary was
/// built without a `.git` directory, which the page reports plainly.
async fn version_page() -> Response {
    let page = assets::VERSION_HTML
        .replace(
            "{{version}}",
            &build_fact(Some(env!("CARGO_PKG_VERSION")), "unknown"),
        )
        .replace(
            "{{tag}}",
            &build_fact(option_env!("GRAPHO_TAG"), "not a tagged build"),
        )
        .replace(
            "{{commit}}",
            &build_fact(option_env!("GRAPHO_COMMIT"), "unknown"),
        )
        .replace(
            "{{commit_date}}",
            &build_fact(option_env!("GRAPHO_COMMIT_DATE"), "unknown"),
        );

    with_page_cache(Html(assets::versioned_page(&page)).into_response())
}

/// Git values reach the page from the build, so they are escaped like any other
/// untrusted text.
fn build_fact(value: Option<&str>, fallback: &str) -> String {
    encode_text(value.unwrap_or(fallback)).into_owned()
}

fn parse_document_id(raw_id: &str) -> Option<Uuid> {
    Uuid::parse_str(raw_id).ok()
}

async fn not_found(request: Request) -> Response {
    if request.uri().path().starts_with("/api/") {
        ApiError::not_found().into_response()
    } else {
        page_not_found()
    }
}

fn page_not_found() -> Response {
    with_page_cache(
        (
            StatusCode::NOT_FOUND,
            Html(assets::versioned_page(assets::NOT_FOUND_HTML)),
        )
            .into_response(),
    )
}

fn with_page_cache(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

async fn security_headers(request: Request, next: Next) -> Response {
    let is_api = request.uri().path().starts_with("/api/");
    let allows_updates = request.uri().path() == "/version";
    let is_mutation = !matches!(request.method().as_str(), "GET" | "HEAD" | "OPTIONS");
    let blocked_cross_origin = is_api && is_mutation && !is_same_origin(&request);

    let mut response = if blocked_cross_origin {
        ApiError::forbidden("cross-origin requests are not allowed").into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();

    headers.insert(
        HeaderName::from_static("content-security-policy"),
        content_security_policy(allows_updates),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), geolocation=(), microphone=()"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );

    if is_api {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    response
}

/// Reject state-changing browser requests that come from another origin. This
/// keeps a malicious website from quietly creating or deleting documents on a
/// local Grapho instance. Non-browser clients such as curl do not send an
/// Origin header and are unaffected.
fn is_same_origin(request: &Request) -> bool {
    let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };

    let Some((_scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let origin_host = authority.trim_end_matches('/');

    let Some(host) = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };

    origin_host.eq_ignore_ascii_case(host)
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "not found".to_owned(),
        }
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: message.into(),
        }
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    fn bad_gateway(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: message.into(),
        }
    }

    fn too_many_requests(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: message.into(),
        }
    }

    fn server_error(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl fmt::Debug for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ApiError")
            .field("status", &self.status)
            .field("message", &self.message)
            .finish()
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        if matches!(error, StoreError::EmptyDraft) {
            return Self::bad_request("Add a title or some content before saving.");
        }
        if matches!(error, StoreError::WrongDocumentFormat) {
            return Self {
                status: StatusCode::CONFLICT,
                message: "This document uses a different format.".to_owned(),
            };
        }
        if let StoreError::InvalidExtension(message) = error {
            return Self::bad_request(message);
        }
        if matches!(error, StoreError::InvalidDrawing) {
            return Self::bad_request(
                "The drawing scene is invalid or uses an unsupported version.",
            );
        }
        if matches!(error, StoreError::DrawingClientTooOld) {
            return Self {
                status: StatusCode::CONFLICT,
                message: "This drawing contains tools from a newer version of Draw. Reload the page to edit it.".to_owned(),
            };
        }
        if matches!(error, StoreError::NoBoardLayout) {
            return Self::bad_request(
                "This document has no board columns yet. A board needs ## headings for columns and - items for cards.",
            );
        }
        if matches!(error, StoreError::BoardImages) {
            return Self::bad_request(
                "This document has images, and a board can't show them. Remove the images, then convert.",
            );
        }
        if matches!(error, StoreError::UnknownSpace) {
            return Self::bad_request("That Space doesn't exist.");
        }
        if matches!(error, StoreError::UnknownExtension) {
            return Self::bad_request("Grapho doesn't have that extension.");
        }
        if matches!(error, StoreError::UnavailableSpace) {
            return Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: "This Space's storage folder is unavailable. Reconnect the folder, then restart Grapho.".to_owned(),
            };
        }
        if matches!(
            error,
            StoreError::InvalidVersionName | StoreError::VersionTooLarge
        ) {
            return Self::bad_request(error.to_string());
        }
        if matches!(error, StoreError::FileChanged) {
            return Self {
                status: StatusCode::PRECONDITION_FAILED,
                message: "This document or its history changed. Reopen it before trying again."
                    .to_owned(),
            };
        }
        eprintln!("document store error: {error}");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "Grapho couldn't complete that change.".to_owned(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::password_hash::PasswordHasher;
    use argon2::{Algorithm, Argon2, Params, Version};
    use std::path::PathBuf;
    use tower::ServiceExt;

    use crate::backup::BackupMirror;
    use crate::store::Store;

    fn test_hash(password: &str) -> String {
        // Cheap parameters: these tests exercise the gate's bookkeeping, not
        // Argon2's cost, and the real defaults are covered in `auth`'s tests.
        let params = Params::new(8, 1, 1, None).expect("cheap argon2 parameters");
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password(password.as_bytes())
            .expect("test password hashes")
            .to_string()
    }

    pub(super) async fn test_app(password: Option<&str>) -> (Router, PathBuf) {
        test_app_with_drive(password, Drive::new()).await
    }

    pub(super) async fn test_app_with_drive(
        password: Option<&str>,
        drive: Drive,
    ) -> (Router, PathBuf) {
        let (app, directory, _) = test_app_with_mirror(password, drive).await;
        (app, directory)
    }

    async fn test_app_with_mirror(
        password: Option<&str>,
        drive: Drive,
    ) -> (Router, PathBuf, Arc<BackupMirror>) {
        let directory = std::env::temp_dir().join(format!("grapho-api-test-{}", Uuid::new_v4()));
        let (app, backups) = test_app_for_directory(&directory, password, drive).await;
        (app, directory, backups)
    }

    async fn test_app_with_store(
        password: Option<&str>,
        drive: Drive,
    ) -> (Router, PathBuf, Arc<Store>) {
        let directory = std::env::temp_dir().join(format!("grapho-api-test-{}", Uuid::new_v4()));
        let (app, _, store, _) = build_test_app(&directory, password, drive).await;
        (app, directory, store)
    }

    async fn test_app_for_directory(
        directory: &std::path::Path,
        password: Option<&str>,
        drive: Drive,
    ) -> (Router, Arc<BackupMirror>) {
        let (app, backups, _, _) = build_test_app(directory, password, drive).await;
        (app, backups)
    }

    async fn build_test_app(
        directory: &std::path::Path,
        password: Option<&str>,
        drive: Drive,
    ) -> (
        Router,
        Arc<BackupMirror>,
        Arc<Store>,
        tokio::sync::watch::Sender<bool>,
    ) {
        let shutdown = tokio::sync::watch::Sender::new(false);
        let store = Arc::new(
            Store::load(directory.to_owned())
                .await
                .expect("test store loads"),
        );
        let auth = password.map(|password| Arc::new(Auth::new(test_hash(password)).expect("hash")));
        let settings_file = directory.join("test-settings.json");
        let drive = Arc::new(drive);
        let secrets = Arc::new(Secrets::load(Some(directory.join("test-secrets.json"))));
        let backups = BackupMirror::start(
            store.clone(),
            Vec::new(),
            drive.clone(),
            secrets.clone(),
            None,
        );
        let app = router(
            store.clone(),
            auth,
            ServerOptions {
                shutdown: shutdown.clone(),
                data_dir_source: Source::Default,
                settings_file: Some(settings_file),
                backups: backups.clone(),
                drive,
                secrets,
            },
        );
        (app, backups, store, shutdown)
    }

    #[tokio::test]
    async fn sync_event_stream_matches_paired_listing_and_ends_on_graceful_shutdown() {
        use futures_util::StreamExt;
        use serde_json::json;
        let directory = std::env::temp_dir().join(format!("grapho-sync-events-{}", Uuid::new_v4()));
        let (app, _, _, shutdown) = build_test_app(&directory, None, Drive::new()).await;
        let events = || app.clone().oneshot(get("/api/sync/events"));
        let listing = || app.clone().oneshot(get("/api/documents"));
        let unpaired = listing().await.unwrap();
        assert_eq!(unpaired.status(), StatusCode::OK);
        assert!(!unpaired.headers().contains_key("x-grapho-sync"));
        assert!(!unpaired.headers().contains_key("x-grapho-sync-change"));
        assert_eq!(events().await.unwrap().status(), StatusCode::NO_CONTENT);
        let create = post_json("/api/storage/spaces", json!({"name":"Project"}));
        let storage = json_body(app.clone().oneshot(create).await.unwrap()).await;
        let space = &storage["spaces"][0]["id"];
        let local = |mut request: Request| {
            request.extensions_mut().insert(ConnectInfo(
                "127.0.0.1:23333".parse::<SocketAddr>().unwrap(),
            ));
            app.clone().oneshot(request)
        };
        let invite = local(post_json("/api/sync/invite", json!({"space":space})))
            .await
            .unwrap();
        let invitation = json_body(invite).await;
        let pc = Uuid::new_v4();
        let peer = |action: &str, body, token: &str| {
            let mut request = post_json(&format!("/api/peer/{action}"), body);
            let h = request.headers_mut();
            h.insert("x-grapho-protocol", HeaderValue::from_static("1"));
            h.insert(
                header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            );
            h.insert("x-grapho-instance", pc.to_string().parse().unwrap());
            for (name, field) in [("pair", "id"), ("target", "instance"), ("space", "space")] {
                let key = format!("x-grapho-{name}").parse::<HeaderName>().unwrap();
                h.insert(key, invitation[field].as_str().unwrap().parse().unwrap());
            }
            local(request)
        };
        let preview = peer(
            "hello",
            json!([pc, space, "PC"]),
            invitation["code"].as_str().unwrap(),
        )
        .await
        .unwrap();
        let grant = json_body(preview).await;
        assert_eq!(events().await.unwrap().status(), StatusCode::NO_CONTENT);
        let activation = peer("activate", space.clone(), grant[2].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(activation.status(), StatusCode::OK);
        let paired = listing().await.unwrap();
        assert_eq!(paired.headers()["x-grapho-sync"], "1");
        let change = paired.headers()["x-grapho-sync-change"].to_str().unwrap();
        let mut stream = events().await.unwrap().into_body().into_data_stream();
        let first = stream.next().await.unwrap().unwrap();
        let data = std::str::from_utf8(&first)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .unwrap();
        let status: serde_json::Value = serde_json::from_str(data).unwrap();
        assert_eq!(status["change"], change);
        assert_eq!(status["refresh"], false);
        shutdown.send_replace(true);
        assert!(tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .is_none());
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    pub(super) fn get(uri: &str) -> Request {
        Request::builder()
            .uri(uri)
            .header(header::HOST, "127.0.0.1:25265")
            .body(Body::empty())
            .expect("valid test request")
    }

    /// The address the test requests claim to come from. Login is throttled per
    /// address, so every request to `/api/session` carries one.
    fn test_peer() -> SocketAddr {
        SocketAddr::from(([203, 0, 113, 9], 51515))
    }

    fn login_request(password: &str) -> Request {
        login_request_from(password, test_peer())
    }

    fn login_request_from(password: &str, peer: SocketAddr) -> Request {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/session")
            .header(header::HOST, "127.0.0.1:25265")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({ "password": password }).to_string(),
            ))
            .expect("valid test request");
        request.extensions_mut().insert(ConnectInfo(peer));
        request
    }

    fn logout_request(cookie: &str) -> Request {
        let mut request = Request::builder()
            .method("DELETE")
            .uri("/api/session")
            .header(header::HOST, "127.0.0.1:25265")
            .body(Body::empty())
            .expect("valid test request");
        with_cookie(&mut request, cookie);
        request
    }

    fn with_cookie(request: &mut Request, cookie: &str) {
        request.headers_mut().insert(
            header::COOKIE,
            HeaderValue::from_str(cookie).expect("cookie value"),
        );
    }

    fn session_cookie_of(response: &Response) -> String {
        response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .expect("a session cookie")
            .split(';')
            .next()
            .expect("the cookie pair")
            .to_owned()
    }

    #[tokio::test]
    async fn spelling_words_are_stored_per_space_and_follow_the_library() {
        use serde_json::json;

        const WORDS: &str = "/api/spelling/words";
        let (app, directory) = test_app(None).await;
        let request = |request| {
            let app = app.clone();
            async move { json_body(app.oneshot(request).await.unwrap()).await }
        };

        assert_eq!(request(get(WORDS)).await, json!([]));
        let storage = request(post_json("/api/storage/spaces", json!({ "name": "Work" }))).await;
        let space = storage["spaces"][0]["id"].as_str().unwrap().to_owned();
        let space_words = format!("{WORDS}?space={space}");
        assert_eq!(request(get(&space_words)).await, json!([]));

        assert_eq!(
            request(post_json(WORDS, json!({ "word": "Grapho" }))).await,
            json!(["grapho"])
        );
        assert_eq!(
            request(post_json(&space_words, json!({ "word": "Neuraspace" }))).await,
            json!(["neuraspace"])
        );

        // Each Space keeps its own list, and adding is case-insensitive.
        assert_eq!(request(get(WORDS)).await, json!(["grapho"]));
        assert_eq!(
            request(get(&format!("{WORDS}?space=general"))).await,
            json!(["grapho"])
        );
        assert_eq!(request(get(&space_words)).await, json!(["neuraspace"]));
        assert_eq!(
            request(post_json(WORDS, json!({ "word": "GRAPHO" }))).await,
            json!(["grapho"])
        );
        assert_eq!(request(get(&space_words)).await, json!(["neuraspace"]));

        let invalid = app
            .clone()
            .oneshot(post_json(WORDS, json!({ "word": "two words" })))
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        let unknown = app
            .clone()
            .oneshot(get(&format!("{WORDS}?space={}", Uuid::new_v4())))
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(unknown).await["error"]
            .as_str()
            .unwrap()
            .contains("Space doesn't exist"));

        let reopened = Store::load(directory.clone()).await.unwrap();
        let target = directory.join("moved");
        reopened.relocate(target.clone()).await.unwrap();
        let moved = Store::load(target).await.unwrap();
        assert_eq!(
            serde_json::to_value(moved.spelling_words(None).await.unwrap()).unwrap(),
            json!(["grapho"])
        );
        assert_eq!(
            serde_json::to_value(
                moved
                    .spelling_words(Some(space.parse().unwrap()))
                    .await
                    .unwrap()
            )
            .unwrap(),
            json!(["neuraspace"])
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn a_library_wide_dictionary_becomes_the_general_list() {
        use serde_json::json;

        let directory =
            std::env::temp_dir().join(format!("grapho-spelling-test-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("spelling-words.json"),
            r#"["grapho","neuraspace"]"#,
        )
        .await
        .unwrap();
        let (app, _) = test_app_for_directory(&directory, None, Drive::new()).await;

        assert_eq!(
            json_body(
                app.clone()
                    .oneshot(get("/api/spelling/words"))
                    .await
                    .unwrap()
            )
            .await,
            json!(["grapho", "neuraspace"])
        );
        let storage = json_body(
            app.clone()
                .oneshot(post_json("/api/storage/spaces", json!({ "name": "Work" })))
                .await
                .unwrap(),
        )
        .await;
        let space = storage["spaces"][0]["id"].as_str().unwrap().to_owned();
        assert_eq!(
            json_body(
                app.oneshot(post_json(
                    &format!("/api/spelling/words?space={space}"),
                    json!({ "word": "Teh" }),
                ))
                .await
                .unwrap()
            )
            .await,
            json!(["teh"])
        );

        // The rewrite kept the old library-wide list as General's.
        let reopened = Store::load(directory.clone()).await.unwrap();
        assert_eq!(
            serde_json::to_value(reopened.spelling_words(None).await.unwrap()).unwrap(),
            json!(["grapho", "neuraspace"])
        );
        assert_eq!(
            serde_json::to_value(
                reopened
                    .spelling_words(Some(space.parse().unwrap()))
                    .await
                    .unwrap()
            )
            .unwrap(),
            json!(["teh"])
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn extension_manifest_routes_and_native_dialogue_lifecycle() {
        use serde_json::json;
        let (app, directory) = test_app(None).await;
        let request = |request: Request| {
            let router = app.clone();
            async move { router.oneshot(request).await.unwrap() }
        };
        let manifest = json_body(request(get("/api/extensions/manifest")).await).await;
        let switches = json_body(request(get("/api/extensions")).await).await;
        assert_eq!(
            manifest.as_array().unwrap().len(),
            switches.as_object().unwrap().len()
        );
        for entry in manifest.as_array().unwrap() {
            assert_eq!(entry["api_version"], 1);
            assert_eq!(switches[entry["id"].as_str().unwrap()], false);
            let url = entry["new_url"].as_str().unwrap();
            let response = request(get(&format!("{url}?space=general"))).await;
            let location = response.headers()[header::LOCATION].to_str().unwrap();
            assert!(
                location.starts_with(&format!("{url}/")) && location.ends_with("?space=general")
            );
            assert_eq!(request(get(location)).await.status(), StatusCode::OK);
        }
        let id = Uuid::new_v4();
        let base = format!("/api/documents/{id}");
        let url = format!("{base}/extension/dialogue");
        let body = json!({"version":1,"filename":"first_night.json","draft":false,
          "profile":{"version":1,"name":"Adventure","id":"adventure","catalog":{"traits":["Unused trait"]}},
          "data":{"version":2,"entity":"Iris","start":"hello","nodes":[{"id":"hello","text":"<em>Night</em> sky","choices":[{"id":"answer","text":"Orion","next":null}]}]}});
        let update = json!({"title":"Stargazing","body":body});
        assert_eq!(
            request(put_json(&format!("{base}/extension/board"), update.clone()))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        let first = json_body(request(put_json(&url, update.clone())).await).await;
        assert_eq!(first["body"], body);
        let path = directory.join("Stargazing.dialogue.json");
        assert!(path.is_file());
        assert_eq!(
            request(put_json(&url, update)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            request(put_json(&base, json!({"content":"lost"})))
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            request(post_json(&format!("{base}/board"), json!({})))
                .await
                .status(),
            StatusCode::CONFLICT
        );
        for (term, count) in [("orion", 1), ("first_night", 1), ("unused", 0)] {
            let result =
                json_body(request(get(&format!("/api/documents/search?q={term}"))).await).await;
            assert_eq!(result["matches"].as_array().unwrap().len(), count);
            if count != 0 {
                assert_eq!(result["matches"][0]["extension"], "dialogue");
                assert!(!result["matches"][0]["preview"]
                    .as_str()
                    .unwrap()
                    .contains("<em>Night</em>"));
            }
        }
        let mut edited = first.clone();
        edited["body"]["data"]["nodes"][0]["text"] = json!("Another night");
        let next = json_body(request(put_json(&url, edited)).await).await;
        assert_ne!(first["file_revision"], next["file_revision"]);
        assert_eq!(
            request(put_json(&url, first)).await.status(),
            StatusCode::CONFLICT
        );
        let mut outside = next["body"].clone();
        outside["data"]["nodes"][0]["text"] = json!("On disk");
        tokio::fs::write(&path, outside.to_string()).await.unwrap();
        assert_eq!(
            request(put_json(&url, next)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&url)).await).await["body"], outside);
        let renamed = request(put_json(&base, json!({"title":"Telescope"}))).await;
        assert!(renamed.status().is_success());
        assert!(!path.exists());
        assert!(directory.join("Telescope.dialogue.json").is_file());
        let copy =
            json_body(request(post_json(&format!("{base}/duplicate"), json!({}))).await).await;
        assert_eq!(copy["extension"], "dialogue");
        let copy_id = copy["id"].as_str().unwrap();
        let copied =
            json_body(request(get(&format!("/api/documents/{copy_id}/extension/dialogue"))).await)
                .await;
        assert_eq!(copied["body"]["filename"], "first_night-2.json");
        assert_eq!(copied["body"]["data"], outside["data"]);
        assert_eq!(
            request(delete_request(&base)).await.status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(request(get(&url)).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            request(post_json(&format!("{base}/restore"), json!({})))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(json_body(request(get(&url)).await).await["body"], outside);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn dialogue_appearance_is_validated_and_persists_per_space() {
        use serde_json::json;
        let (app, directory) = test_app(None).await;
        let request = |request: Request| {
            let router = app.clone();
            async move { router.oneshot(request).await.unwrap() }
        };
        let library =
            json_body(request(post_json("/api/storage/spaces", json!({"name":"Story"}))).await)
                .await;
        let id = library["spaces"][0]["id"].as_str().unwrap();
        let base = "/api/extensions/dialogue/appearance";
        let url = format!("{base}?space={id}");
        let settings =
            json!({"theme":"forest","background":"grid","color":"#202422","pattern":null});
        assert_eq!(
            json_body(request(put_json(&url, settings.clone())).await).await,
            settings
        );
        for (field, invalid) in [
            ("theme", "unknown"),
            ("background", "url"),
            ("color", "#fff"),
            ("pattern", "#xxxxxx"),
        ] {
            let mut bad = settings.clone();
            bad[field] = json!(invalid);
            assert_eq!(
                request(put_json(&url, bad)).await.status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(json_body(request(get(&url)).await).await, settings);
        assert_eq!(
            json_body(request(get(&format!("{base}?space=general"))).await).await["background"],
            "dots"
        );
        assert_eq!(
            request(put_json(
                &format!("{base}?space={}", Uuid::new_v4()),
                settings.clone()
            ))
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        let reopened = Store::load(directory.clone()).await.unwrap();
        assert_eq!(
            reopened
                .extension_settings("dialogue", Some(id.parse().unwrap()))
                .await
                .unwrap(),
            Some(settings)
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn malformed_dialogue_cannot_replace_the_last_readable_graph() {
        use serde_json::json;
        let (app, directory) = test_app(None).await;
        let id = Uuid::new_v4();
        let url = format!("/api/documents/{id}/extension/dialogue");
        let body = json!({"version":1,"filename":"scene.json","draft":true,"profile":"generic",
            "data":{"version":1,"entity":"","start":"first","nodes":[{"id":"first","text":"","choices":[]}]}
        });
        let saved = json_body(
            app.clone()
                .oneshot(put_json(&url, json!({"title":"First","body":body})))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(saved["body"], body);
        for (key, bad) in [
            ("/version", json!(2)),
            ("/filename", json!("../other.json")),
            ("/filename", json!("NUL.json")),
            ("/profile", json!("arbitrary")),
            ("/data/nodes/0/id", json!("illegal id")),
            ("/data/nodes/0/choices", json!([{"text":"Answer"}])),
            ("/data/nodes", json!([])),
        ] {
            let mut change = saved.clone();
            *change["body"].pointer_mut(key).unwrap() = bad;
            let response = app.clone().oneshot(put_json(&url, change)).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{key}");
        }
        assert_eq!(
            json_body(app.oneshot(get(&url)).await.unwrap()).await,
            saved
        );
        let file = directory.join("First.dialogue.json");
        tokio::fs::write(&file, b"{").await.unwrap();
        let store = Store::load(directory.clone()).await.unwrap();
        assert!(store.list().await.is_empty());
        assert!(store.backup_snapshot(None).await.is_err());
        assert!(store.open(id).await.is_err());
        tokio::fs::write(file, body.to_string()).await.unwrap();
        assert_eq!(store.list().await[0].extension.as_deref(), Some("dialogue"));
        assert!(store.open(id).await.unwrap().unwrap().extension.is_some());
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn extension_switches_are_shared_by_the_server_and_survive_a_restart() {
        use serde_json::json;

        const EXTENSIONS: &str = "/api/extensions";
        let (app, directory) = test_app(None).await;
        let request = |request: Request| {
            let app = app.clone();
            async move { json_body(app.oneshot(request).await.unwrap()).await }
        };
        let status = |request: Request| {
            let app = app.clone();
            async move { app.oneshot(request).await.unwrap().status() }
        };

        assert_eq!(
            request(get(EXTENSIONS)).await,
            json!({ "boards": false, "draw": false, "dialogue": false })
        );
        assert_eq!(
            request(put_json(EXTENSIONS, json!({ "boards": true }))).await,
            json!({ "boards": true, "draw": false, "dialogue": false })
        );
        assert_eq!(
            request(put_json(EXTENSIONS, json!({ "draw": true }))).await,
            json!({ "boards": true, "draw": true, "dialogue": false })
        );
        assert_eq!(
            request(get(EXTENSIONS)).await,
            json!({ "boards": true, "draw": true, "dialogue": false })
        );
        assert_eq!(
            request(put_json(EXTENSIONS, json!({ "boards": false }))).await,
            json!({ "boards": false, "draw": true, "dialogue": false })
        );

        // A name this build does not have is refused and changes nothing.
        assert_eq!(
            status(put_json(EXTENSIONS, json!({ "pencil": true }))).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(put_json(EXTENSIONS, json!({}))).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(get(EXTENSIONS)).await,
            json!({ "boards": false, "draw": true, "dialogue": false })
        );

        // A restart reads the same switches from the folder, and moving the
        // folder carries them along.
        let reopened = Store::load(directory.clone()).await.unwrap();
        assert_eq!(
            serde_json::to_value(reopened.extensions().await).unwrap(),
            json!(["draw"])
        );
        let moved = directory.join("moved");
        reopened.relocate(moved.clone()).await.unwrap();
        let after_move = Store::load(moved).await.unwrap();
        assert_eq!(
            serde_json::to_value(after_move.extensions().await).unwrap(),
            json!(["draw"])
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn extension_switches_ignore_names_this_build_does_not_know() {
        use serde_json::json;

        let directory = std::env::temp_dir().join(format!("grapho-extension-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.unwrap();
        // A file written by a newer Grapho can name a feature this build lacks.
        tokio::fs::write(directory.join("extensions.json"), br#"["boards","pencil"]"#)
            .await
            .unwrap();
        let (app, _) = test_app_for_directory(&directory, None, Drive::new()).await;

        assert_eq!(
            json_body(app.clone().oneshot(get("/api/extensions")).await.unwrap()).await,
            json!({ "boards": true, "draw": false, "dialogue": false })
        );
        json_body(
            app.oneshot(put_json("/api/extensions", json!({ "draw": true })))
                .await
                .unwrap(),
        )
        .await;
        let written = tokio::fs::read_to_string(directory.join("extensions.json"))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&written).unwrap(),
            ["boards", "draw"],
            "an unknown name is dropped the next time the switches are written"
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    pub(super) async fn json_body(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("response body");
        serde_json::from_slice(&bytes).expect("json body")
    }

    #[tokio::test]
    async fn opening_a_draft_writes_a_file_only_on_its_first_meaningful_save() {
        let (app, directory) = test_app(Some("a password long enough")).await;
        let mut request = get("/doc/new");
        let response = app.clone().oneshot(get("/doc/new")).await.unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/login?next=%2Fdoc%2Fnew"
        );

        let response = app
            .clone()
            .oneshot(login_request("a password long enough"))
            .await
            .unwrap();
        let cookie = session_cookie_of(&response);
        with_cookie(&mut request, &cookie);
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let draft = response.headers()[header::LOCATION].to_str().unwrap();
        let id = draft.strip_prefix("/doc/new/").unwrap();

        let mut request = get(draft);
        with_cookie(&mut request, &cookie);
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let file = directory.join("Title only.md");
        let endpoint = format!("/api/documents/{id}/draft");
        let mut request = put_json(&endpoint, serde_json::json!({}));
        with_cookie(&mut request, &cookie);
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!file.exists());

        let mut request = put_json(&endpoint, serde_json::json!({ "title": "Title only" }));
        with_cookie(&mut request, &cookie);
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let document = json_body(response).await;
        assert_eq!(document["id"], id);
        assert_eq!(document["title"], "Title only");
        assert_eq!(document["content"], "");
        assert!(file.is_file());

        let mut request = get(draft);
        with_cookie(&mut request, &cookie);
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], format!("/doc/{id}"));
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn boards_keep_their_markdown_through_saves_and_reopening() {
        use serde_json::json;
        use tokio::fs;

        let (app, directory) = test_app(None).await;
        let draft = app.clone().oneshot(get("/board/new")).await.unwrap();
        let draft_path = draft.headers()[header::LOCATION].to_str().unwrap();
        let id: Uuid = draft_path
            .strip_prefix("/board/new/")
            .unwrap()
            .parse()
            .unwrap();
        let document_path = format!("/doc/{id}");
        let api_path = format!("/api/documents/{id}");
        let board_path = format!("{api_path}/board");
        let create_path = format!("{board_path}?draft=true");
        let source = "# **Release board**\r\n\r\nPrepare the release.\r\n\r\n## To do\r\n    - Review:\r\n    ```\r\n        Find the release checklist.\r\n    ```\r\n\r\n## Done\r\n";
        let file = directory.join("Release board.md");
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };

        assert_eq!(request(get(draft_path)).await.status(), StatusCode::OK);
        assert!(!file.exists());
        assert_eq!(
            request(put_json(&board_path, json!({ "markdown": source })))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        for _ in 0..2 {
            let saved = request(put_json(&create_path, json!({ "markdown": source }))).await;
            assert_eq!(saved.status(), StatusCode::OK);
            assert_eq!(
                json_body(saved).await,
                json!({ "title": "Release board", "markdown": source })
            );
        }
        assert_eq!(fs::read_to_string(&file).await.unwrap(), source);
        let document = request(get(&document_path)).await;
        let html = axum::body::to_bytes(document.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&html).contains("id=\"boardSource\""));
        assert_eq!(
            request(get(draft_path)).await.headers()[header::LOCATION],
            document_path
        );
        assert_eq!(
            request(put_json(
                &api_path,
                json!({ "content": "<p>Other editor</p>" })
            ))
            .await
            .status(),
            StatusCode::CONFLICT
        );

        let reopened = Store::load(directory.clone()).await.unwrap();
        assert_eq!(
            reopened.get(id).await.unwrap().board_markdown.as_deref(),
            Some(source)
        );
        assert_eq!(reopened.search("release checklist", None).await.len(), 1);
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"][0]["board"], true);
        let results =
            json_body(request(get("/api/documents/search?q=release%20checklist")).await).await;
        assert_eq!(results["matches"][0]["board"], true);
        let renamed = request(put_json(&api_path, json!({ "title": "Next release" }))).await;
        assert_eq!(renamed.status(), StatusCode::OK);
        let current = json_body(request(get(&board_path)).await).await;
        let renamed_source = source.replacen("# **Release board**", "# Next release", 1);
        assert_eq!(current["markdown"], renamed_source);
        assert_eq!(
            fs::read_to_string(directory.join("Next release.md"))
                .await
                .unwrap(),
            renamed_source
        );
        let copy =
            json_body(request(post_json(&format!("{api_path}/duplicate"), json!({}))).await).await;
        assert_eq!(copy["board"], true);
        let copy_id = copy["id"].as_str().unwrap();
        let copy = json_body(request(get(&format!("/api/documents/{copy_id}/board"))).await).await;
        assert_eq!(
            copy["markdown"],
            renamed_source.replacen("# Next release", "# Next release (copy)", 1)
        );
        fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn a_library_document_converts_to_a_board_when_its_markdown_has_columns() {
        use serde_json::json;
        use tokio::fs;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let document = json_body(request(post_json("/api/documents", json!({}))).await).await;
        let id = document["id"].as_str().unwrap().to_owned();
        let api_path = format!("/api/documents/{id}");
        let convert_path = format!("{api_path}/board");
        let written = request(put_json(
            &api_path,
            json!({
                "title": "Release plan",
                "content": "<h2>To do</h2><ul><li>Review</li></ul><h2>Done</h2>",
            }),
        ))
        .await;
        assert_eq!(written.status(), StatusCode::OK);
        let file = directory.join("Release plan.md");
        let markdown = fs::read_to_string(&file).await.unwrap();
        assert!(markdown.contains("## To do"), "{markdown}");

        let converted = request(post_json(&convert_path, json!({}))).await;
        assert_eq!(converted.status(), StatusCode::OK);
        let summary = json_body(converted).await;
        assert_eq!(summary["id"], id.as_str());
        assert_eq!(summary["title"], "Release plan");
        assert_eq!(summary["board"], true);

        // The document's own Markdown became the board source, with its title
        // heading synchronized, and the file on disk agrees.
        let board = json_body(request(get(&convert_path)).await).await;
        let source = board["markdown"].as_str().unwrap();
        assert!(source.starts_with("# Release plan\n\n## To do"), "{source}");
        assert_eq!(fs::read_to_string(&file).await.unwrap(), source);
        assert_eq!(board["title"], "Release plan");

        // The document URL now serves the board page, and the rich editor route
        // keeps refusing the body, as it does for every board.
        let page = request(get(&format!("/doc/{id}"))).await;
        let html = axum::body::to_bytes(page.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&html).contains("id=\"boardSource\""));
        assert_eq!(
            request(put_json(
                &api_path,
                json!({ "content": "<p>Other editor</p>" })
            ))
            .await
            .status(),
            StatusCode::CONFLICT
        );

        // The index keeps the board, its writing stays searchable, and the flag
        // survives a restart.
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"][0]["board"], true);
        let found = json_body(request(get("/api/documents/search?q=review")).await).await;
        assert_eq!(found["matches"][0]["id"], id.as_str());
        let reopened = Store::load(directory.clone()).await.unwrap();
        assert_eq!(
            reopened
                .get(id.parse().unwrap())
                .await
                .unwrap()
                .board_markdown
                .as_deref(),
            Some(source)
        );

        // Converting a board again leaves it alone.
        assert_eq!(
            request(post_json(&convert_path, json!({}))).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            json_body(request(get(&convert_path)).await).await["markdown"],
            source
        );
        fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn a_document_that_cannot_be_read_as_a_board_says_why() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let image = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/1i9fWwAAAABJRU5ErkJggg==";
        let cases = [
            ("Prose", "<p>Just a paragraph.</p>".to_owned(), "no board columns"),
            (
                "Illustrated",
                format!("<h2>To do</h2><ul><li>Review</li></ul><p><img src=\"{image}\" alt=\"shot\"></p>"),
                "images",
            ),
        ];

        for (title, content, expected) in cases {
            let document = json_body(request(post_json("/api/documents", json!({}))).await).await;
            let id = document["id"].as_str().unwrap().to_owned();
            let api_path = format!("/api/documents/{id}");
            assert_eq!(
                request(put_json(
                    &api_path,
                    json!({ "title": title, "content": content }),
                ))
                .await
                .status(),
                StatusCode::OK
            );

            let refused = request(post_json(&format!("{api_path}/board"), json!({}))).await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{title}");
            let error = json_body(refused).await;
            assert!(
                error["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(expected),
                "{title}: {error}"
            );

            // The document is still a regular document, with its body intact,
            // and its page still opens in the editor.
            let current = json_body(request(get(&api_path)).await).await;
            assert_eq!(current["title"], title);
            assert_eq!(current["content"], content);
            let page = request(get(&format!("/doc/{id}"))).await;
            let html = axum::body::to_bytes(page.into_body(), 1 << 20)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&html).contains("id=\"boardSource\""));
            assert_eq!(
                request(delete_request(&api_path)).await.status(),
                StatusCode::NO_CONTENT
            );
        }
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn an_imported_markdown_board_converts_back_into_a_board() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let folder = root.join("imported");
        let source = "# Release board\r\n\r\nPrepare it.\r\n\r\n## To do\r\n    - Review:\r\n    ```\r\n        The checklist.\r\n    ```\r\n\r\n## Done\r\n";
        fs::create_dir_all(&folder).await.unwrap();
        fs::write(folder.join("Release board.md"), source)
            .await
            .unwrap();

        let created = request(post_json(
            "/api/storage/spaces",
            json!({ "name": "Imported", "folder": folder, "import_markdown": true }),
        ))
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let storage = json_body(created).await;
        let space = storage["spaces"][0]["id"].as_str().unwrap();
        assert_eq!(storage["imported_documents"], 1);
        let listing = json_body(request(get("/api/documents")).await).await;
        let imported = listing["documents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|document| document["title"] == "Release board")
            .expect("the imported Markdown is a document");
        assert_eq!(imported["board"], json!(null), "import made a document");
        let id = imported["id"].as_str().unwrap().to_owned();

        let convert_path = format!("/api/documents/{id}/board");
        let converted = request(post_json(&convert_path, json!({}))).await;
        assert_eq!(converted.status(), StatusCode::OK);
        assert_eq!(json_body(converted).await["board"], true);

        // The file was already board source, so adopting it changes nothing.
        assert_eq!(
            fs::read_to_string(folder.join("Release board.md"))
                .await
                .unwrap(),
            source
        );
        let board = json_body(request(get(&convert_path)).await).await;
        assert_eq!(board["title"], "Release board");
        assert_eq!(board["markdown"], source);
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"][0]["space_id"], space);
        assert_eq!(listing["documents"][0]["board"], true);

        let file = folder.join("Release board.md");
        let external = source.replace("The checklist.", "Updated from disk.");
        fs::write(&file, &external).await.unwrap();
        let stale = request(put_json(
            &convert_path,
            json!({
                "markdown": source.replace("Prepare it.", "An edit in Grapho."),
                "file_revision": board["file_revision"],
            }),
        ))
        .await;
        assert_eq!(stale.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(fs::read_to_string(file).await.unwrap(), external);
        let current = json_body(request(get(&convert_path)).await).await;
        assert_eq!(current["markdown"], external);
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn drawings_round_trip_as_library_documents() {
        use serde_json::json;
        use tokio::fs;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let draft = request(get("/draw/new?space=general")).await;
        let draft_path = draft.headers()[header::LOCATION].to_str().unwrap();
        let id: Uuid = draft_path
            .strip_prefix("/draw/new/")
            .unwrap()
            .strip_suffix("?space=general")
            .unwrap()
            .parse()
            .unwrap();
        let api_path = format!("/api/documents/{id}");
        let drawing_path = format!("{api_path}/drawing");
        let scene_path = format!("{drawing_path}?scene=true");
        let create_path = format!("{drawing_path}?draft=true");
        let scene = json!({ "version": 1, "elements": [
            { "id": Uuid::new_v4(), "type": "pencil", "points": [[0, 22], [1000, 50]] },
            { "id": Uuid::new_v4(), "type": "pencil", "points": [[28, 42]] }
        ] });
        let mut drawing = scene.clone();
        drawing["title"] = json!("Pencil sketch");
        let mut unsupported = drawing.clone();
        unsupported["version"] = json!(u32::MAX);
        let mut duplicate_id = drawing.clone();
        duplicate_id["elements"][1]["id"] = drawing["elements"][0]["id"].clone();

        assert_eq!(request(get(draft_path)).await.status(), StatusCode::OK);
        for invalid in [
            json!({ "title": "Untitled drawing", "strokes": [] }),
            json!({ "title": "Pencil sketch", "strokes": [[[1001, 0]]] }),
            json!({ "title": "Pencil sketch", "strokes": [[]] }),
            unsupported,
            duplicate_id,
        ] {
            assert_eq!(
                request(put_json(&create_path, invalid)).await.status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            request(get(&drawing_path)).await.status(),
            StatusCode::NOT_FOUND
        );
        for _ in 0..2 {
            assert_eq!(
                json_body(request(put_json(&create_path, drawing.clone())).await).await,
                drawing["title"]
            );
        }
        let response = request(get(&format!("/doc/{id}"))).await;
        let html = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&html).contains("id=\"drawingCanvas\""));
        assert_eq!(json_body(request(get(&scene_path)).await).await, drawing);
        let legacy =
            json!({ "title": "Pencil sketch", "strokes": [[[0, 22], [1000, 50]], [[28, 42]]] });
        assert_eq!(json_body(request(get(&drawing_path)).await).await, legacy);
        assert_eq!(
            request(put_json(&drawing_path, legacy)).await.status(),
            StatusCode::OK
        );
        assert_eq!(json_body(request(get(&scene_path)).await).await, drawing);
        assert!(directory.join("Pencil sketch.drawing.json").is_file());
        assert_eq!(
            request(put_json(
                &api_path,
                json!({ "content": "<p>Other editor</p>" })
            ))
            .await
            .status(),
            StatusCode::CONFLICT
        );

        let renamed = request(put_json(&api_path, json!({ "title": "In the library" }))).await;
        assert_eq!(renamed.status(), StatusCode::OK);
        assert!(!directory.join("Pencil sketch.drawing.json").exists());
        let listing =
            json_body(request(get("/api/documents/search?q=in%20the%20library")).await).await;
        assert_eq!(listing["matches"][0]["drawing"], true);
        assert_eq!(listing["matches"][0]["word_count"], 0);
        let copy =
            json_body(request(post_json(&format!("{api_path}/duplicate"), json!({}))).await).await;
        assert_eq!(copy["drawing"], true);
        let copy_id = copy["id"].as_str().unwrap();
        let copy =
            json_body(request(get(&format!("/api/documents/{copy_id}/drawing?scene=true"))).await)
                .await;
        assert_eq!(copy["title"], "In the library (copy)");
        assert_eq!(copy["elements"], drawing["elements"]);
        assert_eq!(
            request(delete_request(&api_path)).await.status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            request(get(&drawing_path)).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(post_json(&format!("{api_path}/restore"), json!({})))
                .await
                .status(),
            StatusCode::OK
        );

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        assert_eq!(restored.title, "In the library");
        let restored_data =
            serde_json::to_value(restored.drawing_data(Some(1)).unwrap().unwrap()).unwrap();
        assert_eq!(restored_data, scene);
        let source = fs::read(directory.join("In the library.drawing.json"))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&source).unwrap(),
            scene
        );
        let mirror = reopened.backup_snapshot(None).await.unwrap();
        assert_eq!(mirror.files[&format!("{id}.drawing.json")], source);
        fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_tools_round_trip_and_reject_lossy_pencil_saves() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let editor_path = format!("{path}?scene=true&version=2");
        let pencil = json!({ "id": Uuid::new_v4(), "type": "pencil", "points": [[1, 2]] });
        let old = json!({ "title": "Diagram", "version": 1, "elements": [pencil] });
        let mut drawing = old.clone();
        drawing["version"] = json!(2);
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), old.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(json_body(request(get(&editor_path)).await).await, drawing);
        let elements = drawing["elements"].as_array_mut().unwrap();
        for kind in ["rectangle", "diamond", "ellipse", "arrow", "line"] {
            elements.push(json!({
                "id": Uuid::new_v4(), "type": kind, "start": [1000, 0], "end": [0, 812]
            }));
        }
        elements.push(json!({
            "id": Uuid::new_v4(), "type": "text", "at": [0, 1000], "text": "<hello>\nworld"
        }));
        let mut invalid = drawing.clone();
        invalid["version"] = json!(1);
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let mut invalid = drawing.clone();
        invalid["elements"][1]["end"] = json!([0, 1001]);
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let mut invalid = drawing.clone();
        invalid["elements"][6]["text"] = json!("");
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(put_json(&path, drawing.clone())).await.status(),
            StatusCode::OK
        );

        let v1_path = format!("{path}?scene=true");
        for (endpoint, stale) in [
            (&v1_path, old),
            (&path, json!({ "title": "Stale title", "strokes": [] })),
        ] {
            assert_eq!(request(get(endpoint)).await.status(), StatusCode::CONFLICT);
            assert_eq!(
                request(put_json(&path, stale)).await.status(),
                StatusCode::CONFLICT
            );
        }
        assert_eq!(json_body(request(get(&editor_path)).await).await, drawing);
        let reopened = Store::load(directory.clone()).await.unwrap();
        let stored = reopened.get(id).await.unwrap();
        assert_eq!(stored.title, drawing["title"].as_str().unwrap());
        let scene = serde_json::to_value(stored.drawing_data(Some(2)).unwrap().unwrap()).unwrap();
        assert_eq!(scene["version"], 2);
        assert_eq!(scene["elements"], drawing["elements"]);

        let v3_path = format!("{path}?scene=true&version=3");
        let mut expanded = drawing.clone();
        expanded["version"] = json!(3);
        // Opening the square drawing with the new editor keeps its coordinates.
        assert_eq!(json_body(request(get(&v3_path)).await).await, expanded);
        expanded["elements"][1]["end"] = json!([1600, 1400]);
        assert_eq!(
            request(put_json(&path, expanded.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            request(get(&editor_path)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            request(put_json(&path, drawing)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v3_path)).await).await, expanded);
        let v4_path = format!("{path}?scene=true&version=4");
        assert_eq!(
            request(put_json(&path, {
                let mut invalid = expanded.clone();
                invalid["version"] = json!(4);
                invalid["elements"][3]["style"] = json!({ "edges": "rounded" });
                invalid
            }))
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        let mut styled = expanded.clone();
        styled["version"] = json!(4);
        styled["elements"][1]["style"] = json!({
            "stroke": "#123456", "fill": "#fedcba", "width": 3, "pattern": "dotted",
            "roughness": 1, "edges": "rounded", "opacity": 45
        });
        let mut invalid_color = styled.clone();
        invalid_color["elements"][1]["style"]["stroke"] = json!("url(#paint)");
        assert_eq!(
            request(put_json(&path, invalid_color)).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(put_json(&path, styled.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v3_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, expanded)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v4_path)).await).await, styled);

        let v5_path = format!("{path}?scene=true&version=5");
        let mut arrows = styled.clone();
        arrows["version"] = json!(5);
        arrows["elements"][4]["style"] = json!({
            "route": "elbow", "start_head": "triangle", "end_head": "bar", "stroke": "#d94b58"
        });
        let mut invalid = arrows.clone();
        invalid["elements"][4]["style"]["fill"] = json!("#ffffff");
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(put_json(&path, arrows.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v4_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, styled)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v5_path)).await).await, arrows);

        let v6_path = format!("{path}?scene=true&version=6");
        let mut lines = arrows.clone();
        lines["version"] = json!(6);
        lines["elements"][5]["vertices"] = json!([[420, 280]]);
        lines["elements"][5]["closed"] = json!(true);
        lines["elements"][5]["style"] = json!({ "fill": "#f0c879", "edges": "rounded" });
        let mut invalid = lines.clone();
        invalid["elements"][5]["vertices"] = json!([]);
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(put_json(&path, lines.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v5_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, arrows)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v6_path)).await).await, lines);

        let v7_path = format!("{path}?scene=true&version=7");
        let mut pencil_style = lines.clone();
        pencil_style["version"] = json!(7);
        pencil_style["elements"][0]["style"] = json!({ "stroke": "#d94b58", "fill": "#f0c879", "width": 3, "pressure": "variable", "opacity": 65 });
        pencil_style["elements"][0]["pressures"] = json!([125]);
        let mut invalid = pencil_style.clone();
        invalid["elements"][0]["pressures"] = json!([125, 230]);
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(put_json(&path, pencil_style.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v6_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, lines)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v7_path)).await).await, pencil_style);

        let v8_path = format!("{path}?scene=true&version=8");
        let mut text_style = pencil_style.clone();
        text_style["version"] = json!(8);
        text_style["elements"][6]["style"] = json!({
            "stroke": "#307bd2", "font_family": "hand_drawn", "font_size": "xl", "text_align": "right", "opacity": 60
        });
        let mut invalid = text_style.clone();
        invalid["elements"][6]["style"]["font_family"] = json!("custom");
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            request(put_json(&path, text_style.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v7_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, pencil_style)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v8_path)).await).await, text_style);

        let v9_path = format!("{path}?scene=true&version=9");
        let mut picture_scene = text_style.clone();
        picture_scene["version"] = json!(9);
        picture_scene["elements"].as_array_mut().unwrap().push(json!({
            "id": Uuid::new_v4(), "type": "image", "start": [480, 250], "end": [720, 370], "alt": "Photo",
            "src": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/1i9fWwAAAABJRU5ErkJggg=="
        }));
        for invalid_src in [
            "https://example.com/photo.png",
            "data:image/svg+xml;base64,PHN2Zz4=",
            "data:image/png;base64,broken?",
        ] {
            let mut invalid = picture_scene.clone();
            invalid["elements"][7]["src"] = json!(invalid_src);
            assert_eq!(
                request(put_json(&path, invalid)).await.status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            request(put_json(&path, picture_scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v8_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, text_style)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&v9_path)).await).await, picture_scene);

        let v10_path = format!("{path}?scene=true&version=10");
        let mut panned_scene = picture_scene.clone();
        panned_scene["version"] = json!(10);
        panned_scene["elements"][7]["start"] = json!([-150, -220]);
        panned_scene["elements"][7]["end"] = json!([90, -100]);
        // GIF comment extensions make a valid bitmap exceed Draw's old per-image limit.
        let mut gif = STANDARD
            .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
            .unwrap();
        let trailer = gif.pop().unwrap();
        let mut comment = vec![0x21, 0xfe, 255];
        comment.extend([b'x'; 255]);
        comment.push(0);
        gif.extend(comment.repeat(5_000));
        gif.push(trailer);
        panned_scene["elements"][7]["src"] =
            json!(format!("data:image/gif;base64,{}", STANDARD.encode(gif)));
        assert_eq!(
            request(put_json(&path, panned_scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&v9_path)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, picture_scene)).await.status(),
            StatusCode::CONFLICT
        );
        let response = request(get(&v10_path)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), BODY_LIMIT_BYTES)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            panned_scene
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_background_can_save_a_blank_canvas_and_blocks_older_clients() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let current = format!("{path}?scene=true&version=11");
        let previous = format!("{path}?scene=true&version=10");
        let scene = json!({
            "title": "Untitled drawing", "version": 11, "elements": [], "background": "ruled"
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let stale = json!({ "title": "Stale title", "version": 10, "elements": [] });
        assert_eq!(
            request(put_json(&path, stale)).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(json_body(request(get(&current)).await).await, scene);

        let mut upgraded = scene.clone();
        upgraded["version"] = json!(12);
        assert_eq!(
            json_body(request(get(&format!("{path}?scene=true&version=12"))).await).await,
            upgraded
        );

        let mut reset = scene;
        reset["background"] = json!("dots");
        assert_eq!(
            request(put_json(&path, reset)).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            json_body(request(get(&previous)).await).await,
            json!({ "title": "Untitled drawing", "version": 10, "elements": [] })
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_background_colors_round_trip_and_reject_invalid_or_lossy_saves() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let scene = json!({
            "title": "Untitled drawing", "version": 12, "elements": [],
            "background_color": "#254263", "pattern_color": "#7cbfe8"
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let stale = json!({ "title": "Untitled drawing", "version": 11, "elements": [] });
        assert_eq!(
            request(put_json(&path, stale)).await.status(),
            StatusCode::CONFLICT
        );
        let mut invalid = scene.clone();
        invalid["pattern_color"] = json!("transparent");
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let reopened = request(get(&format!("{path}?scene=true&version=12"))).await;
        assert_eq!(json_body(reopened).await, scene);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn invalid_drawing_edits_preserve_the_saved_layers_and_filename_after_restart() {
        use serde_json::json;
        use tokio::fs;

        let (app, directory) = test_app(None).await;
        let path = format!("/api/documents/{}/drawing", Uuid::new_v4());
        let scene = json!({
            "title": "Map", "version": 12, "background": "grid", "pattern_color": "#334455",
            "elements": [
                {"id": Uuid::new_v4(), "type": "text", "at": [-30, 60], "text": "Gate"},
                {"id": Uuid::new_v4(), "type": "pencil", "points": [[-10, 5], [8, 9]],
                 "pressures": [20, 80], "style": {"pressure": "variable"}}
            ]
        });
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let file = directory.join("Map.drawing.json");
        let before = fs::read(&file).await.unwrap();
        // Each request also renames the drawing and edits the first, valid layer.
        // Rejecting the later layer must discard the entire edit.
        for (field, value) in [
            ("pressures", json!([20])),
            ("points", json!([[-10, 5], [65536, 9]])),
            ("id", scene["elements"][0]["id"].clone()),
        ] {
            let mut edit = scene.clone();
            edit["title"] = json!("Partial edit");
            edit["elements"][0]["text"] = json!("Changed gate");
            edit["elements"][1][field] = value;
            assert_eq!(
                request(put_json(&path, edit)).await.status(),
                StatusCode::BAD_REQUEST,
                "invalid stroke {field}"
            );
            assert_eq!(fs::read(&file).await.unwrap(), before);
            assert!(!directory.join("Partial edit.drawing.json").exists());
        }
        let (restarted, _) = test_app_for_directory(&directory, None, Drive::new()).await;
        let response = restarted
            .oneshot(get(&format!("{path}?scene=true&version=12")))
            .await
            .unwrap();
        assert_eq!(json_body(response).await, scene);
        fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_image_options_require_version_13_and_validate_before_saving() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let path = format!("/api/documents/{}/drawing", Uuid::new_v4());
        let previous = format!("{path}?scene=true&version=12");
        let current = format!("{path}?scene=true&version=13");
        let mut scene = json!({
            "title": "Image options", "version": 12,
            "elements": [{
                "id": Uuid::new_v4(), "type": "image", "start": [0, 0], "end": [120, 60],
                "src": "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7"
            }]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let old = scene.clone();
        scene["version"] = json!(13);
        assert_eq!(json_body(request(get(&current)).await).await, scene);
        scene["elements"][0]["style"] = json!({ "edges": "rounded", "opacity": 65 });
        scene["elements"][0]["link"] = json!("https://example.com/map");
        scene["elements"][0]["crop"] = json!({ "size": [1, 1], "insets": [0, 0, 0, 0] });
        assert_eq!(
            request(put_json(&path, scene.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            request(put_json(&path, old)).await.status(),
            StatusCode::CONFLICT
        );

        for (field, value) in [
            ("style", json!({ "opacity": 101 })),
            ("link", json!("javascript:alert(1)")),
            ("crop", json!({ "size": [1, 1], "insets": [0, 0, 1, 0] })),
        ] {
            let mut invalid = scene.clone();
            invalid["elements"][0][field] = value;
            assert_eq!(
                request(put_json(&path, invalid)).await.status(),
                StatusCode::BAD_REQUEST,
                "invalid {field}"
            );
        }
        assert_eq!(json_body(request(get(&current)).await).await, scene);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_rotation_requires_version_14_and_round_trips_angles() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let previous = format!("{path}?scene=true&version=13");
        let current = format!("{path}?scene=true&version=14");
        let image_src =
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
        let scene = json!({
            "title": "Rotation", "version": 13,
            "elements": [
                { "id": Uuid::new_v4(), "type": "rectangle", "start": [0, 0], "end": [200, 100] },
                { "id": Uuid::new_v4(), "type": "pencil", "points": [[10, 20], [40, 50]] },
                { "id": Uuid::new_v4(), "type": "text", "at": [30, 40], "text": "Turned" },
                {
                    "id": Uuid::new_v4(), "type": "image", "start": [300, 200], "end": [420, 260],
                    "src": image_src
                }
            ]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let mut upgraded = scene.clone();
        upgraded["version"] = json!(14);
        assert_eq!(json_body(request(get(&current)).await).await, upgraded);

        let mut rotated = upgraded.clone();
        rotated["elements"][0]["angle"] = json!(std::f64::consts::FRAC_PI_4);
        rotated["elements"][1]["angle"] = json!(-1.5);
        rotated["elements"][2]["angle"] = json!(std::f64::consts::PI);
        rotated["elements"][3]["angle"] = json!(0.0);

        for angle in [4.0, -4.0] {
            let mut invalid = rotated.clone();
            invalid["elements"][0]["angle"] = json!(angle);
            assert_eq!(
                request(put_json(&path, invalid)).await.status(),
                StatusCode::BAD_REQUEST,
                "angle {angle} is outside the half turn"
            );
        }
        for kind in ["arrow", "line"] {
            let mut invalid = rotated.clone();
            invalid["elements"][0]["type"] = json!(kind);
            assert_eq!(
                request(put_json(&path, invalid)).await.status(),
                StatusCode::BAD_REQUEST,
                "an {kind} is defined by its endpoints and cannot rotate"
            );
        }
        let mut older = rotated.clone();
        older["version"] = json!(13);
        assert_eq!(
            request(put_json(&path, older)).await.status(),
            StatusCode::BAD_REQUEST
        );
        // Until something rotates, a version 13 client can still read the scene.
        assert_eq!(json_body(request(get(&previous)).await).await, scene);
        assert_eq!(
            request(put_json(&path, rotated.clone())).await.status(),
            StatusCode::OK
        );

        assert_eq!(json_body(request(get(&current)).await).await, rotated);
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let mut stale = rotated.clone();
        stale["version"] = json!(13);
        for older_client in [scene.clone(), stale] {
            assert_eq!(
                request(put_json(&path, older_client)).await.status(),
                StatusCode::CONFLICT
            );
        }

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        let stored =
            serde_json::to_value(restored.drawing_data(Some(14)).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], json!(14));
        assert_eq!(stored["elements"], rotated["elements"]);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_text_scale_requires_version_15_and_round_trips_the_scale() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let previous = format!("{path}?scene=true&version=14");
        let current = format!("{path}?scene=true&version=15");
        let scene = json!({
            "title": "Scaled label", "version": 14,
            "elements": [
                { "id": Uuid::new_v4(), "type": "text", "at": [30, 40], "text": "Label" }
            ]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let mut upgraded = scene.clone();
        upgraded["version"] = json!(15);
        assert_eq!(json_body(request(get(&current)).await).await, upgraded);

        let mut scaled = upgraded.clone();
        scaled["elements"][0]["scale"] = json!(2.5);
        for invalid in [json!(0), json!(0.1), json!(16.5), json!(-2)] {
            let mut bad = scaled.clone();
            bad["elements"][0]["scale"] = invalid.clone();
            assert_eq!(
                request(put_json(&path, bad)).await.status(),
                StatusCode::BAD_REQUEST,
                "scale {invalid} is outside the label's range"
            );
        }
        // A version 14 client does not understand a scale.
        let mut older = scaled.clone();
        older["version"] = json!(14);
        assert_eq!(
            request(put_json(&path, older)).await.status(),
            StatusCode::BAD_REQUEST
        );

        // Until something is scaled, a version 14 client can still read the scene.
        assert_eq!(json_body(request(get(&previous)).await).await, scene);
        assert_eq!(
            request(put_json(&path, scaled.clone())).await.status(),
            StatusCode::OK
        );

        assert_eq!(json_body(request(get(&current)).await).await, scaled);
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let mut stale = scaled.clone();
        stale["version"] = json!(14);
        for older_client in [scene.clone(), stale] {
            assert_eq!(
                request(put_json(&path, older_client)).await.status(),
                StatusCode::CONFLICT
            );
        }

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        let stored =
            serde_json::to_value(restored.drawing_data(Some(15)).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], json!(15));
        assert_eq!(stored["elements"], scaled["elements"]);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_text_background_requires_version_16_and_round_trips_the_fill() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let previous = format!("{path}?scene=true&version=15");
        let current = format!("{path}?scene=true&version=16");
        let scene = json!({
            "title": "Backed label", "version": 15,
            "elements": [
                { "id": Uuid::new_v4(), "type": "text", "at": [30, 40], "text": "Label" }
            ]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let mut upgraded = scene.clone();
        upgraded["version"] = json!(16);
        assert_eq!(json_body(request(get(&current)).await).await, upgraded);

        let mut filled = upgraded.clone();
        filled["elements"][0]["style"] = json!({ "fill": "#f0c879" });
        for invalid in [json!("red"), json!("#12345"), json!("transparent")] {
            let mut bad = filled.clone();
            bad["elements"][0]["style"]["fill"] = invalid.clone();
            assert_eq!(
                request(put_json(&path, bad)).await.status(),
                StatusCode::BAD_REQUEST,
                "fill {invalid} is not a hex color"
            );
        }
        // A version 15 client does not understand a label background.
        let mut older = filled.clone();
        older["version"] = json!(15);
        assert_eq!(
            request(put_json(&path, older)).await.status(),
            StatusCode::BAD_REQUEST
        );

        // Until a label has a background, a version 15 client can still read it.
        assert_eq!(json_body(request(get(&previous)).await).await, scene);
        assert_eq!(
            request(put_json(&path, filled.clone())).await.status(),
            StatusCode::OK
        );

        assert_eq!(json_body(request(get(&current)).await).await, filled);
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let mut stale = filled.clone();
        stale["version"] = json!(15);
        for older_client in [scene.clone(), stale] {
            assert_eq!(
                request(put_json(&path, older_client)).await.status(),
                StatusCode::CONFLICT
            );
        }

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        let stored =
            serde_json::to_value(restored.drawing_data(Some(16)).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], json!(16));
        assert_eq!(stored["elements"], filled["elements"]);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_line_bend_requires_version_17_and_round_trips_the_curve() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let previous = format!("{path}?scene=true&version=16");
        let current = format!("{path}?scene=true&version=17");
        let scene = json!({
            "title": "Curved shapes", "version": 16,
            "elements": [
                { "id": Uuid::new_v4(), "type": "arrow", "start": [40, 40], "end": [240, 40] }
            ]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let mut upgraded = scene.clone();
        upgraded["version"] = json!(17);
        // Until a shaft has a bend, a version 16 client can still read it.
        assert_eq!(json_body(request(get(&current)).await).await, upgraded);
        assert_eq!(json_body(request(get(&previous)).await).await, scene);

        let mut bent = upgraded.clone();
        bent["elements"] = json!([
            {
                "id": Uuid::new_v4(), "type": "arrow", "start": [40, 40], "end": [240, 40],
                "bend": [140, 10], "style": { "route": "curved" }
            },
            {
                "id": Uuid::new_v4(), "type": "line", "start": [40, 340], "end": [240, 340],
                "bend": [140, 300]
            }
        ]);
        assert_eq!(
            request(put_json(&path, bent.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(json_body(request(get(&current)).await).await, bent);

        // A bend is not a shape property, it never combines with intermediate
        // points, and an elbow arrow's right angles are not a curve.
        let mut shaped = bent.clone();
        shaped["elements"][0]["type"] = json!("rectangle");
        shaped["elements"][0]
            .as_object_mut()
            .unwrap()
            .remove("style");
        assert_eq!(
            request(put_json(&path, shaped)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let mut vertexed = bent.clone();
        vertexed["elements"][1]["vertices"] = json!([[140, 320]]);
        assert_eq!(
            request(put_json(&path, vertexed)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let mut elbow = bent.clone();
        elbow["elements"][0]["style"] = json!({ "route": "elbow" });
        assert_eq!(
            request(put_json(&path, elbow)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let mut off_canvas = bent.clone();
        off_canvas["elements"][0]["bend"] = json!([0, 70_000]);
        assert_eq!(
            request(put_json(&path, off_canvas)).await.status(),
            StatusCode::BAD_REQUEST
        );

        // A version 16 client cannot open the curve, and its next save of the
        // version it saw before the curve is stale.
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let mut older_with_bend = bent.clone();
        older_with_bend["version"] = json!(16);
        assert_eq!(
            request(put_json(&path, older_with_bend)).await.status(),
            StatusCode::CONFLICT
        );
        let mut stale = scene.clone();
        stale["version"] = json!(16);
        assert_eq!(
            request(put_json(&path, stale)).await.status(),
            StatusCode::CONFLICT
        );

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        let stored =
            serde_json::to_value(restored.drawing_data(Some(17)).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], json!(17));
        assert_eq!(stored["elements"], bent["elements"]);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_text_border_requires_version_18_and_round_trips_the_border() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let previous = format!("{path}?scene=true&version=17");
        let current = format!("{path}?scene=true&version=18");
        let scene = json!({
            "title": "Outlined label", "version": 17,
            "elements": [
                { "id": Uuid::new_v4(), "type": "text", "at": [30, 40], "text": "Label" }
            ]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        let mut upgraded = scene.clone();
        upgraded["version"] = json!(18);
        assert_eq!(json_body(request(get(&current)).await).await, upgraded);

        let mut outlined = upgraded.clone();
        outlined["elements"][0]["style"] = json!({ "border": "#307bd2" });
        for invalid in [json!("#12345"), json!("red"), json!("transparent")] {
            let mut bad = outlined.clone();
            bad["elements"][0]["style"]["border"] = invalid.clone();
            assert_eq!(
                request(put_json(&path, bad)).await.status(),
                StatusCode::BAD_REQUEST,
                "border {invalid} is not a hex color"
            );
        }
        // A version 17 client does not understand a label border.
        let mut older = outlined.clone();
        older["version"] = json!(17);
        assert_eq!(
            request(put_json(&path, older)).await.status(),
            StatusCode::BAD_REQUEST
        );

        // Until a label has a border, a version 17 client can still read it.
        assert_eq!(json_body(request(get(&previous)).await).await, scene);
        assert_eq!(
            request(put_json(&path, outlined.clone())).await.status(),
            StatusCode::OK
        );

        assert_eq!(json_body(request(get(&current)).await).await, outlined);
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let mut stale = outlined.clone();
        stale["version"] = json!(17);
        for older_client in [scene.clone(), stale] {
            assert_eq!(
                request(put_json(&path, older_client)).await.status(),
                StatusCode::CONFLICT
            );
        }

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        let stored =
            serde_json::to_value(restored.drawing_data(Some(18)).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], json!(18));
        assert_eq!(stored["elements"], outlined["elements"]);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn drawing_flags_require_version_19_and_round_trip_locked_and_flipped_objects() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let id = Uuid::new_v4();
        let path = format!("/api/documents/{id}/drawing");
        let previous = format!("{path}?scene=true&version=18");
        let current = format!("{path}?scene=true&version=19");
        let scene = json!({
            "title": "Locked sketch", "version": 19,
            "elements": [
                { "id": Uuid::new_v4(), "type": "rectangle", "start": [20, 30], "end": [180, 120],
                  "locked": true },
                { "id": Uuid::new_v4(), "type": "pencil", "points": [[10, 10], [40, 50]],
                  "flip_x": true, "flip_y": true }
            ]
        });
        assert_eq!(
            request(put_json(&format!("{path}?draft=true"), scene.clone()))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(json_body(request(get(&current)).await).await, scene);

        // Version 18 has no flags, so it can neither open nor overwrite a scene
        // that uses them.
        assert_eq!(request(get(&previous)).await.status(), StatusCode::CONFLICT);
        let mut older = scene.clone();
        older["version"] = json!(18);
        assert_eq!(
            request(put_json(&path, older)).await.status(),
            StatusCode::CONFLICT
        );
        let mut invalid = scene.clone();
        invalid["elements"][0]["locked"] = json!("yes");
        assert_eq!(
            request(put_json(&path, invalid)).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let mut stale = scene.clone();
        stale["version"] = json!(18);
        stale["elements"] =
            json!([{ "id": Uuid::new_v4(), "type": "text", "at": [0, 0], "text": "Hi" }]);
        assert_eq!(
            request(put_json(&path, stale)).await.status(),
            StatusCode::CONFLICT
        );

        // Flags are optional, so a version 19 scene without any is as valid as
        // it was before, and saves over the flagged one.
        let mut plain = scene.clone();
        plain["elements"] =
            json!([{ "id": Uuid::new_v4(), "type": "text", "at": [5, 5], "text": "Plain" }]);
        assert_eq!(
            request(put_json(&path, plain.clone())).await.status(),
            StatusCode::OK
        );
        assert_eq!(json_body(request(get(&current)).await).await, plain);

        let reopened = Store::load(directory.clone()).await.unwrap();
        let restored = reopened.get(id).await.unwrap();
        let stored =
            serde_json::to_value(restored.drawing_data(Some(19)).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], json!(19));
        assert_eq!(stored["elements"], plain["elements"]);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn private_routes_ask_for_a_password() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        for path in [
            "/api/documents",
            "/api/documents/search?q=notes",
            "/api/documents/deleted",
            "/api/extensions",
            "/api/extensions/manifest",
            "/api/extensions/dialogue/documents",
            "/api/extensions/dialogue/appearance",
            "/api/documents/3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000/extension/dialogue",
            "/api/documents/3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000/title",
            "/api/documents/3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000/board",
            "/api/documents/3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000/drawing",
        ] {
            let response = app.clone().oneshot(get(path)).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        }

        let response = app
            .clone()
            .oneshot(get("/doc/3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/login?next=%2Fdoc%2F3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000"
        );

        let response = app.clone().oneshot(get("/storage")).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/login?next=%2Fstorage"
        );

        let response = app.clone().oneshot(get("/shortcuts")).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/login?next=%2Fshortcuts"
        );

        let response = app.clone().oneshot(get("/api/storage")).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/spaces",
                serde_json::json!({ "name": "Work" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let duplicate = Request::builder()
            .method("POST")
            .uri("/api/documents/3f0b3b0a-0c5a-4b8f-9a55-0d1f3b8a0000/duplicate")
            .header(header::HOST, "127.0.0.1:25265")
            .body(Body::empty())
            .expect("valid test request");
        let response = app.clone().oneshot(duplicate).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn the_login_page_is_served_only_when_there_is_a_password() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        let response = app.clone().oneshot(get("/login")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let _ = tokio::fs::remove_dir_all(directory).await;

        let (app, directory) = test_app(None).await;
        let response = app.clone().oneshot(get("/login")).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers().get(header::LOCATION).unwrap(), "/");

        let response = app.oneshot(get("/api/documents")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await["auth_required"], false);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn the_version_page_is_public_and_reports_the_build() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        let response = app.oneshot(get("/version")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );

        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("response body");
        let body = String::from_utf8(bytes.to_vec()).expect("utf-8 page");
        assert!(body.contains(env!("CARGO_PKG_VERSION")));
        assert!(!body.contains("{{"), "every placeholder is replaced");

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn bundled_assets_use_one_build_namespace() {
        let (app, directory) = test_app(None).await;
        let prefix = format!("/assets/{}", assets::VERSION_PREFIX);
        for page in ["/", "/storage", "/shortcuts", "/version"] {
            let response = app.clone().oneshot(get(page)).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let html = std::str::from_utf8(&bytes).unwrap();
            assert!(html.contains(&format!("{prefix}app.css")));
            assert!(!html.replace(&prefix, "").contains("\"/assets/"));
        }
        for name in [
            "app.css",
            "home.js",
            "extensions.js",
            "extension-host.js",
            "doc/model.js",
            "fonts/inter-latin.woff2",
        ] {
            let response = app
                .clone()
                .oneshot(get(&format!("{prefix}{name}")))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable"
            );
            let body = axum::body::to_bytes(response.into_body(), 16 << 20)
                .await
                .unwrap();
            assert_eq!(body.as_ref(), assets::find(name).unwrap().bytes);
        }
        let response = app
            .clone()
            .oneshot(get("/assets/v-obsolete/home.js"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app.oneshot(get("/assets/home.js")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn only_the_version_page_may_reach_github() {
        let (app, directory) = test_app(None).await;

        let response = app.clone().oneshot(get("/version")).await.unwrap();
        let policy = response
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(policy.contains("connect-src 'self' https://api.github.com;"));

        let response = app.oneshot(get("/assets/app.css")).await.unwrap();
        let policy = response
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(policy.contains("connect-src 'self';"));
        assert!(!policy.contains("api.github.com"));

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn the_right_password_opens_the_library_and_sign_out_closes_it() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        let response = app
            .clone()
            .oneshot(login_request("a password long enough"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        assert!(!set_cookie.contains("Secure"), "plain HTTP test request");
        let cookie = session_cookie_of(&response);

        let mut request = get("/api/documents");
        with_cookie(&mut request, &cookie);
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::VARY).unwrap(),
            "Cookie",
            "a cached copy must not be served to another browser"
        );
        assert_eq!(json_body(response).await["auth_required"], true);

        let response = app.clone().oneshot(logout_request(&cookie)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response.headers().get(header::SET_COOKIE).unwrap(),
            "grapho_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"
        );

        let mut request = get("/api/documents");
        with_cookie(&mut request, &cookie);
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn a_wrong_password_is_refused_without_a_cookie() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        let response = app
            .clone()
            .oneshot(login_request("not the password"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(
            json_body(response).await["error"],
            "That password is not correct."
        );

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn repeated_wrong_passwords_pause_logins() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        for attempt in 0..auth::MAX_FAILED_LOGINS {
            let response = app
                .clone()
                .oneshot(login_request("not the password"))
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt}"
            );
        }

        let response = app
            .clone()
            .oneshot(login_request("not the password"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry_after: u64 = response
            .headers()
            .get(header::RETRY_AFTER)
            .expect("a Retry-After header")
            .to_str()
            .unwrap()
            .parse()
            .expect("whole seconds");
        assert!((1..=auth::LOGIN_WINDOW.as_secs()).contains(&retry_after));

        // The pause covers the right password too: nothing is verified while it
        // lasts, so no session starts.
        let response = app
            .oneshot(login_request("a password long enough"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get(header::SET_COOKIE).is_none());

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn one_address_cannot_pause_another() {
        let (app, directory) = test_app(Some("a password long enough")).await;
        let attacker = SocketAddr::from(([203, 0, 113, 9], 40000));
        let owner = SocketAddr::from(([203, 0, 113, 10], 40001));

        for _ in 0..auth::MAX_FAILED_LOGINS {
            let response = app
                .clone()
                .oneshot(login_request_from("not the password", attacker))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        // Guessing pauses only the address it came from, so the owner signing in
        // from somewhere else still works.
        let response = app
            .clone()
            .oneshot(login_request_from("not the password", attacker))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        let response = app
            .clone()
            .oneshot(login_request_from("a password long enough", owner))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(response.headers().get(header::SET_COOKIE).is_some());

        // The pause still covers the attacker's own correct password.
        let response = app
            .oneshot(login_request_from("a password long enough", attacker))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get(header::SET_COOKIE).is_none());

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn a_cross_site_login_attempt_is_refused() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        let mut request = login_request("a password long enough");
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn a_login_body_cannot_be_large() {
        let (app, directory) = test_app(Some("a password long enough")).await;

        let mut request = Request::builder()
            .method("POST")
            .uri("/api/session")
            .header(header::HOST, "127.0.0.1:25265")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(format!(
                "{{\"password\":\"{}\"}}",
                "a".repeat(LOGIN_BODY_LIMIT_BYTES * 2)
            )))
            .expect("valid test request");
        request.extensions_mut().insert(ConnectInfo(test_peer()));

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    fn mutation_with_origin(origin: Option<&str>) -> Request {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/documents")
            .header(header::HOST, "127.0.0.1:25265");
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        builder.body(Body::empty()).expect("valid test request")
    }

    #[test]
    fn a_login_redirect_keeps_the_destination_in_one_value() {
        let request = Request::builder()
            .uri("/doc/abc?tab=notes&sort=title")
            .body(Body::empty())
            .expect("valid test request");
        assert_eq!(
            login_location(&request),
            "/login?next=%2Fdoc%2Fabc%3Ftab%3Dnotes%26sort%3Dtitle"
        );

        let root = Request::builder()
            .uri("/")
            .body(Body::empty())
            .expect("valid test request");
        assert_eq!(login_location(&root), "/login");
    }

    #[test]
    fn same_origin_mutations_are_allowed() {
        assert!(is_same_origin(&mutation_with_origin(None)));
        assert!(is_same_origin(&mutation_with_origin(Some(
            "http://127.0.0.1:25265"
        ))));
    }

    #[test]
    fn cross_origin_mutations_are_refused() {
        assert!(!is_same_origin(&mutation_with_origin(Some(
            "https://evil.example"
        ))));
        assert!(!is_same_origin(&mutation_with_origin(Some("null"))));
        assert!(!is_same_origin(&mutation_with_origin(Some(
            "http://127.0.0.1:9999"
        ))));
    }

    #[tokio::test]
    async fn an_unreachable_space_is_reported_without_blocking_the_library() {
        use serde_json::json;

        let (app, root) = test_app(None).await;
        let desktop = root.join("desktop");
        let reachable = root.join("reachable");
        for (name, folder) in [("Desktop", &desktop), ("Reachable", &reachable)] {
            let response = app
                .clone()
                .oneshot(post_json(
                    "/api/storage/spaces",
                    json!({ "name": name, "folder": folder }),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
        }

        let storage = json_body(app.clone().oneshot(get("/api/storage")).await.unwrap()).await;
        let desktop_id = storage["spaces"][0]["id"].as_str().unwrap();
        let reachable_id = storage["spaces"][1]["id"].as_str().unwrap();
        let offline_id = Uuid::new_v4();
        let reachable_doc = Uuid::new_v4();
        for (space, doc) in [(desktop_id, offline_id), (reachable_id, reachable_doc)] {
            let response = app
                .clone()
                .oneshot(put_json(
                    &format!("/api/documents/{doc}/draft?space={space}"),
                    json!({ "title": "Project notes", "content": "<p>Original body</p>" }),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }
        drop(app);

        let disconnected = root.join("disconnected");
        tokio::fs::rename(&desktop, &disconnected).await.unwrap();
        let (app, _) = test_app_for_directory(&root, None, Drive::new()).await;
        let listing = json_body(app.clone().oneshot(get("/api/documents")).await.unwrap()).await;
        assert_eq!(listing["spaces"][0]["available"], false);
        assert_eq!(listing["spaces"][1]["available"], true);
        assert_eq!(listing["documents"].as_array().unwrap().len(), 1);
        assert_eq!(listing["documents"][0]["id"], reachable_doc.to_string());

        let storage = json_body(app.clone().oneshot(get("/api/storage")).await.unwrap()).await;
        assert_eq!(storage["spaces"][0]["available"], false);

        let doc_path = format!("/api/documents/{offline_id}");
        let response = app
            .clone()
            .oneshot(get(&format!("/doc/{offline_id}")))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the editor can display the error"
        );
        for request in [
            get(&doc_path),
            get(&format!("/api/documents/search?q=notes&space={desktop_id}")),
            post_json(&format!("/api/documents?space={desktop_id}"), json!({})),
            put_json(
                &format!("{doc_path}/draft"),
                json!({ "title": "An old tab's edit" }),
            ),
            put_json(
                &format!("/api/storage/spaces/{desktop_id}"),
                json!({ "name": "Desktop", "folder": desktop }),
            ),
            put_json(
                &format!("/api/documents/{reachable_doc}/space"),
                json!({ "space_id": desktop_id }),
            ),
        ] {
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert!(json_body(response).await["error"]
                .as_str()
                .unwrap()
                .contains("storage folder is unavailable"));
        }
        let response = app
            .oneshot(post_json("/api/documents", json!({})))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::CREATED,
            "General is still writable"
        );
        assert!(
            !desktop.exists(),
            "a save must not recreate the missing folder"
        );

        // An unmounted share can also leave an empty mount point behind.
        tokio::fs::create_dir(&desktop).await.unwrap();
        let (app, _) = test_app_for_directory(&root, None, Drive::new()).await;
        let response = app.oneshot(get(&doc_path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        tokio::fs::remove_dir(&desktop).await.unwrap();
        tokio::fs::rename(&disconnected, &desktop).await.unwrap();

        let (app, _) = test_app_for_directory(&root, None, Drive::new()).await;
        let document = json_body(app.oneshot(get(&doc_path)).await.unwrap()).await;
        assert_eq!(document["space_id"], desktop_id);
        assert_eq!(document["content"], "<p>Original body</p>");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn space_folders_keep_documents_searchable_and_mirrored() {
        use serde_json::json;

        let (app, root, mirror) = test_app_with_mirror(None, Drive::new()).await;
        let folder = root.with_extension("work");
        let new_folder = root.join("project");
        let backup = std::env::temp_dir().join(format!("grapho-space-backup-{}", Uuid::new_v4()));
        let request =
            |request| async { json_body(app.clone().oneshot(request).await.unwrap()).await };

        let document = request(post_json("/api/documents", json!({}))).await;
        let id = document["id"].as_str().unwrap();
        let doc_path = format!("/api/documents/{id}");
        let body = "Project brief.md";
        let image = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/1i9fWwAAAABJRU5ErkJggg==";
        let document = request(put_json(
            &doc_path,
            json!({ "title": "Project brief", "content": format!("<p>shared phrase</p><p><img src=\"{image}\" alt=\"diagram\"></p>") }),
        )).await;
        assert!(document["space_id"].is_null());
        assert!(root.join(body).is_file());

        let storage = request(post_json("/api/storage/spaces", json!({ "name": "Work" }))).await;
        let space = storage["spaces"][0]["id"].as_str().unwrap();
        let space_path = format!("/api/storage/spaces/{space}");
        let move_path = format!("{doc_path}/space");
        let moved = request(put_json(&move_path, json!({ "space_id": space }))).await;
        assert_eq!(moved["id"], id);
        assert_eq!(moved["space_id"], space);
        assert_eq!(moved["updated_at"], document["updated_at"]);
        assert!(root.join(body).is_file());

        let storage = request(put_json(
            &space_path,
            json!({ "name": "Work", "folder": folder }),
        ))
        .await;
        assert_eq!(storage["spaces"][0]["folder"], json!(folder));
        assert!(!root.join(body).exists());
        let source = std::fs::read_to_string(folder.join(body)).unwrap();
        assert!(source.contains("shared phrase") && !source.contains("data:image"));
        let general = request(get("/api/documents/search?q=shared+phrase&space=general")).await;
        assert_eq!(general["matches"], json!([]));
        let work = request(get(&format!(
            "/api/documents/search?q=shared+phrase&space={space}"
        )))
        .await;
        assert_eq!(work["matches"][0]["id"], id);

        let draft_id = Uuid::new_v4();
        let draft = request(put_json(
            &format!("/api/documents/{draft_id}/draft?space={space}"),
            json!({ "title": "Work notes" }),
        ))
        .await;
        assert_eq!(draft["space_id"], space);
        assert!(folder.join("Work notes.md").is_file());

        let copy = request(post_json(&format!("{doc_path}/duplicate"), json!({}))).await;
        let copy_id = copy["id"].as_str().unwrap();
        let copy_file = "Project brief (copy).md";
        assert_eq!(copy["space_id"], space);
        assert!(folder.join(copy_file).is_file());
        let deleted = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/documents/{copy_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

        let conflict = app
            .clone()
            .oneshot(post_json("/api/storage/backups", json!({ "path": folder })))
            .await
            .unwrap();
        assert!(!conflict.status().is_success());
        let storage = request(post_json("/api/storage/backups", json!({ "path": backup }))).await;
        assert_eq!(storage["backups"].as_array().unwrap().len(), 1);

        let changed = request(put_json(
            &space_path,
            json!({ "name": "Project", "folder": new_folder }),
        ))
        .await;
        assert_eq!(changed["spaces"][0]["name"], "Project");
        assert!(new_folder.join(copy_file).is_file());
        assert!(
            folder.join(body).is_file(),
            "the previous custom folder keeps its copy"
        );
        let reopened = Store::load(root.clone()).await.unwrap();
        let reopened_doc = reopened.get(id.parse().unwrap()).await.unwrap();
        assert_eq!(reopened_doc.space_id, Some(space.parse().unwrap()));
        assert!(reopened_doc.content.contains(image));
        assert_eq!(reopened.list_deleted().await.len(), 1);

        assert!(mirror.flush(Duration::from_secs(3)).await);
        let recovered = Store::load(backup.clone()).await.unwrap();
        let recovered_doc = recovered.get(id.parse().unwrap()).await.unwrap();
        assert_eq!(recovered_doc.space_id, reopened_doc.space_id);
        assert_eq!(recovered_doc.content, reopened_doc.content);
        let spaces = recovered.spaces().await;
        assert_eq!(spaces[0].1.name, "Project");
        assert_eq!(spaces[0].1.folder, None);
        assert!(!backup.join(copy_file).exists());

        let moved_back = request(put_json(&move_path, json!({ "space_id": null }))).await;
        assert_eq!(moved_back["id"], id);
        assert!(moved_back["space_id"].is_null());
        assert!(root.join(body).is_file());
        assert!(!new_folder.join(body).exists());
        assert!(mirror.flush(Duration::from_secs(3)).await);
        let _ = tokio::fs::remove_dir_all(root).await;
        let _ = tokio::fs::remove_dir_all(folder).await;
        let _ = tokio::fs::remove_dir_all(backup).await;
    }

    #[tokio::test]
    async fn creating_a_space_imports_markdown_in_place_and_mirrors_the_batch() {
        use serde_json::json;
        use tokio::fs;

        let (app, root, mirror) = test_app_with_mirror(None, Drive::new()).await;
        let folder = root.join("notes");
        let backup = root.with_extension("backup");
        let source = "# Draft\r\n\r\nWork with **Grapho**.\r\n";
        fs::create_dir_all(folder.join("subfolder")).await.unwrap();
        fs::write(folder.join("Project notes.md"), source)
            .await
            .unwrap();
        fs::write(folder.join("Ideas.MD"), "Another idea.")
            .await
            .unwrap();
        fs::write(folder.join("subfolder").join("Nested.md"), "Nested")
            .await
            .unwrap();
        fs::write(folder.join("Readme.txt"), "Other file")
            .await
            .unwrap();
        let response = app
            .clone()
            .oneshot(post_json("/api/storage/backups", json!({ "path": backup })))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder, "import_markdown": true }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let storage = json_body(response).await;
        assert_eq!(storage["imported_documents"], 2);
        assert_eq!(storage["documents"], 2);
        let space = storage["spaces"][0]["id"].as_str().unwrap();
        let results = json_body(
            app.oneshot(get(&format!(
                "/api/documents/search?q=Work+with+Grapho&space={space}"
            )))
            .await
            .unwrap(),
        )
        .await;
        let matches = results["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["title"], "Project notes");
        let id: Uuid = matches[0]["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            fs::read_to_string(folder.join("Project notes.md"))
                .await
                .unwrap(),
            source
        );

        let reopened = Store::load(root.clone()).await.unwrap();
        let document = reopened.get(id).await.unwrap();
        assert_eq!(document.space_id, Some(space.parse().unwrap()));
        assert_eq!(
            document.content,
            "<h1>Draft</h1><p>Work with <b>Grapho</b>.</p>"
        );
        assert_eq!(reopened.list().await.len(), 2);

        assert!(mirror.flush(Duration::from_secs(3)).await);
        let mirrored = Store::load(backup.clone()).await.unwrap();
        assert_eq!(mirrored.list().await.len(), 2);
        assert_eq!(mirrored.get(id).await.unwrap().space_id, document.space_id);

        let updated = reopened
            .update(id, None, Some("<p>Updated in Grapho.</p>".to_owned()), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.title, "Project notes");
        assert_eq!(
            fs::read_to_string(folder.join("Project notes.md"))
                .await
                .unwrap(),
            "Updated in Grapho.\n"
        );
        fs::remove_dir_all(root).await.unwrap();
        fs::remove_dir_all(backup).await.unwrap();
    }

    #[tokio::test]
    async fn folder_markdown_opens_and_searches_disk_edits_and_rejects_stale_saves() {
        use serde_json::json;
        use std::time::UNIX_EPOCH;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let folder = root.join("project-docs");
        fs::create_dir(&folder).await.unwrap();
        let spell_list = folder.join("focus-mode-spell-list.md");
        let other = folder.join("npcs.md");
        let older = 1_700_000_000;
        let set_modified = |path: &std::path::Path, seconds| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        };
        fs::write(&spell_list, "Original spell list.\n")
            .await
            .unwrap();
        fs::write(&other, "NPCs.\n").await.unwrap();
        set_modified(&spell_list, older);
        set_modified(&other, older + 10);
        let request = |request| app.clone().oneshot(request);
        let response = request(post_json(
            "/api/storage/spaces",
            json!({"name": "Malbork", "folder": folder, "import_markdown": true}),
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let listing = json_body(request(get("/api/documents")).await.unwrap()).await;
        assert_eq!(listing["documents"][0]["title"], "npcs");
        let id = listing["documents"][1]["id"].as_str().unwrap();
        let endpoint = format!("/api/documents/{id}");
        let original = json_body(request(get(&endpoint)).await.unwrap()).await;

        let external = "# Dream Glimpse\n\nRead a sleeping character's dream.\n";
        fs::write(&spell_list, external).await.unwrap();
        set_modified(&spell_list, older + 20);
        let listing = json_body(request(get("/api/documents")).await.unwrap()).await;
        assert_eq!(listing["documents"][0]["id"], id);
        assert_eq!(listing["documents"][0]["updated_at"], (older + 20) * 1000);
        let results = json_body(
            request(get("/api/documents/search?q=Dream+Glimpse"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(results["matches"][0]["id"], id);
        let current = json_body(request(get(&endpoint)).await.unwrap()).await;
        assert!(current["content"]
            .as_str()
            .unwrap()
            .contains("Dream Glimpse"));
        assert_ne!(current["file_revision"], original["file_revision"]);

        let edits = "<h1>Dream Insight</h1><p>My browser edits.</p>";
        let save = |revision: &serde_json::Value| {
            put_json(
                &endpoint,
                json!({"content": edits, "file_revision": revision}),
            )
        };
        let stale = request(save(&original["file_revision"])).await.unwrap();
        assert_eq!(stale.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(fs::read_to_string(&spell_list).await.unwrap(), external);

        // Detect byte changes even when a writer preserves the date and size.
        let same_stamp = external.replace("Glimpse", "Insight");
        fs::write(&spell_list, &same_stamp).await.unwrap();
        set_modified(&spell_list, older + 20);
        let stale = request(save(&current["file_revision"])).await.unwrap();
        assert_eq!(stale.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(fs::read_to_string(&spell_list).await.unwrap(), same_stamp);

        let current = json_body(request(get(&endpoint)).await.unwrap()).await;
        let saved = request(save(&current["file_revision"])).await.unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        let saved = json_body(saved).await;
        let on_disk = fs::read_to_string(&spell_list).await.unwrap();
        assert!(on_disk.contains("My browser edits."));
        assert_ne!(saved["file_revision"], current["file_revision"]);
        let reopened = json_body(request(get(&endpoint)).await.unwrap()).await;
        assert_eq!(reopened["file_revision"], saved["file_revision"]);
        assert_eq!(reopened["updated_at"], saved["updated_at"]);
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn competing_space_saves_with_one_revision_commit_exactly_one_body() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let (endpoint, file) = import_space_note(&app, &root).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let original = json_body(request(get(&endpoint)).await).await;
        let revision = original["file_revision"].as_str().unwrap();
        let save = |content: &str| {
            request(put_json(
                &endpoint,
                json!({
                    "content": content, "file_revision": revision
                }),
            ))
        };
        let (left, right) = tokio::join!(save("<p>Left</p>"), save("<p>Right</p>"));
        let (winner, loser, text) = if left.status() == StatusCode::OK {
            (left, right, "Left")
        } else {
            (right, left, "Right")
        };
        assert_eq!(winner.status(), StatusCode::OK);
        assert_eq!(loser.status(), StatusCode::PRECONDITION_FAILED);
        let saved = json_body(winner).await;
        assert_ne!(saved["file_revision"], revision);
        assert_eq!(saved["content"], format!("<p>{text}</p>"));
        let current = json_body(request(get(&endpoint)).await).await;
        assert_eq!(current["file_revision"], saved["file_revision"]);
        assert_eq!(fs::read_to_string(file).await.unwrap(), format!("{text}\n"));
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn a_missing_space_file_stays_missing_until_it_returns_at_the_same_path() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let (endpoint, file) = import_space_note(&app, &root).await;
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let original = json_body(request(get(&endpoint)).await).await;
        fs::remove_file(&file).await.unwrap();
        assert_eq!(
            request(get(&endpoint)).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            json_body(request(get("/api/documents")).await).await["documents"],
            json!([])
        );
        assert_eq!(
            json_body(request(get("/api/documents/search?q=Original")).await).await["matches"],
            json!([])
        );
        let stale = put_json(
            &endpoint,
            json!({
                "content": "<p>Pending edit</p>", "file_revision": original["file_revision"]
            }),
        );
        assert_eq!(
            request(stale).await.status(),
            StatusCode::PRECONDITION_FAILED
        );
        assert!(!file.exists());

        fs::write(&file, "Restored outside Grapho.\n")
            .await
            .unwrap();
        let current = json_body(request(get(&endpoint)).await).await;
        assert_eq!(current["id"], original["id"]);
        assert_eq!(current["content"], "<p>Restored outside Grapho.</p>");
        assert_ne!(current["file_revision"], original["file_revision"]);
        let matches = json_body(request(get("/api/documents/search?q=Restored")).await).await;
        assert_eq!(matches["matches"][0]["id"], original["id"]);
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn a_conflicted_board_can_reopen_the_disk_version_and_save_with_its_new_revision() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let (endpoint, file) = import_space_note(&app, &root).await;
        let board = format!("{endpoint}/board");
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        // The imported note becomes a board *after* its file is edited outside Grapho.
        let initial = "# Field notes\r\n\r\n## To do\r\n- Review\r\n";
        fs::write(&file, initial).await.unwrap();
        assert_eq!(
            request(post_json(&board, json!({}))).await.status(),
            StatusCode::OK
        );
        let opened = json_body(request(get(&board)).await).await;
        assert_eq!(opened["markdown"], initial);
        let stale_revision = opened["file_revision"].as_str().unwrap();
        let external = initial.replace("- Review", "- Reviewed on disk");
        fs::write(&file, &external).await.unwrap();
        let stale = request(put_json(&board, json!({
            "markdown": initial.replace("Field notes", "Stale title"), "file_revision": stale_revision
        }))).await;
        assert_eq!(stale.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(fs::read_to_string(&file).await.unwrap(), external);
        assert!(!file.with_file_name("Stale title.md").exists());

        let current = json_body(request(get(&board)).await).await;
        assert_eq!(current["markdown"], external);
        let current_revision = current["file_revision"].as_str().unwrap();
        assert_ne!(current_revision, stale_revision);
        let merged = external + "- Local follow-up\r\n";
        let save = put_json(
            &board,
            json!({"markdown": merged, "file_revision": current_revision}),
        );
        assert_eq!(request(save).await.status(), StatusCode::OK);
        assert_eq!(fs::read_to_string(file).await.unwrap(), merged);
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn a_library_rename_preserves_externally_edited_markdown_byte_for_byte() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let (endpoint, file) = import_space_note(&app, &root).await;
        let external = "# Field notes\r\n\r\n*   **Keep** this spelling.\r\n";
        fs::write(&file, external).await.unwrap();
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let unversioned = put_json(&endpoint, json!({"content":"<p>Old tab</p>"}));
        assert_eq!(
            request(unversioned).await.status(),
            StatusCode::PRECONDITION_FAILED
        );
        let renamed = request(put_json(&endpoint, json!({"title": "Revised notes"}))).await;
        assert_eq!(renamed.status(), StatusCode::OK);
        assert!(!file.exists());
        assert_eq!(
            fs::read_to_string(file.with_file_name("Revised notes.md"))
                .await
                .unwrap(),
            external
        );
        let (restarted, _) = test_app_for_directory(&root, None, Drive::new()).await;
        let reopened = json_body(restarted.oneshot(get(&endpoint)).await.unwrap()).await;
        assert_eq!(reopened["title"], "Revised notes");
        assert_eq!(
            reopened["file_revision"],
            json_body(renamed).await["file_revision"]
        );
        fs::remove_dir_all(root).await.unwrap();
    }

    async fn import_space_note(app: &Router, root: &std::path::Path) -> (String, PathBuf) {
        use serde_json::json;
        use tokio::fs;

        let folder = root.join("notes");
        let file = folder.join("Field notes.md");
        fs::create_dir(&folder).await.unwrap();
        fs::write(&file, "Original notes.\n").await.unwrap();
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let response = request(post_json(
            "/api/storage/spaces",
            json!({
                "name": "Notes", "folder": folder, "import_markdown": true
            }),
        ))
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let listing = json_body(request(get("/api/documents")).await).await;
        let id = listing["documents"][0]["id"].as_str().unwrap();
        (format!("/api/documents/{id}"), file)
    }

    #[tokio::test]
    async fn import_is_optional_and_an_unreadable_markdown_file_leaves_no_partial_space() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let folder = root.join("notes");
        fs::create_dir(&folder).await.unwrap();
        fs::write(folder.join("Notes.md"), "Existing text")
            .await
            .unwrap();
        fs::write(folder.join("Invalid.md"), [0xff]).await.unwrap();

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder, "import_markdown": true }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response).await["error"]
            .as_str()
            .unwrap()
            .contains("Invalid.md"));
        assert!(!root.join(crate::store::INDEX_FILE).exists());
        assert_eq!(
            fs::read_to_string(folder.join("Notes.md")).await.unwrap(),
            "Existing text"
        );

        let response = app
            .oneshot(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let storage = json_body(response).await;
        assert_eq!(storage["documents"], 0);
        assert_eq!(storage["spaces"].as_array().unwrap().len(), 1);
        assert!(storage.get("imported_documents").is_none());
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn reloading_a_space_adds_markdown_written_outside_grapho() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let folder = root.join("notes");
        fs::create_dir(&folder).await.unwrap();
        fs::write(folder.join("Existing.md"), "Existing note.\n")
            .await
            .unwrap();
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let created = json_body(
            request(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder, "import_markdown": true }),
            ))
            .await,
        )
        .await;
        let space = created["spaces"][0]["id"].as_str().unwrap().to_owned();
        let reload = format!("/api/storage/spaces/{space}/reload");

        fs::write(folder.join("Later.md"), "# Later\n\nAdded by hand.\n")
            .await
            .unwrap();
        fs::write(folder.join("Readme.txt"), "Not Markdown.")
            .await
            .unwrap();
        fs::write(folder.join("Invalid.md"), [0xff]).await.unwrap();
        let answer = json_body(request(post_json(&reload, json!({}))).await).await;
        let added = answer["added"].as_array().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["title"], "Later");
        assert_eq!(added[0]["space_id"], json!(space));
        assert!(added[0]["preview"].as_str().unwrap().contains("Later"));
        let problems = answer["problems"].as_array().unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].as_str().unwrap().contains("Invalid.md"));

        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"].as_array().unwrap().len(), 2);

        // An indexed file is that document's body, not a new document.
        let again = json_body(request(post_json(&reload, json!({}))).await).await;
        assert_eq!(again["added"], json!([]));

        // Only a Space with its own folder can be reloaded or watched.
        let main =
            json_body(request(post_json("/api/storage/spaces", json!({ "name": "Main" }))).await)
                .await;
        let main_id = main["spaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|space| space["name"] == "Main")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let response = request(post_json(
            &format!("/api/storage/spaces/{main_id}/reload"),
            json!({}),
        ))
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response).await["error"]
            .as_str()
            .unwrap()
            .contains("main data folder"));
        let response = request(put_json(
            &format!("/api/storage/spaces/{main_id}/watch"),
            json!({ "watch": true }),
        ))
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn a_watched_space_checks_for_new_markdown_on_library_loads() {
        use serde_json::json;
        use tokio::fs;

        let (app, root, store) = test_app_with_store(None, Drive::new()).await;
        let folder = root.join("notes");
        fs::create_dir(&folder).await.unwrap();
        fs::write(folder.join("Existing.md"), "Existing note.\n")
            .await
            .unwrap();
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let created = json_body(
            request(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder, "import_markdown": true }),
            ))
            .await,
        )
        .await;
        let space = created["spaces"][0]["id"].as_str().unwrap().to_owned();
        let id: Uuid = space.parse().unwrap();
        let storage = json_body(request(get("/api/storage")).await).await;
        assert_eq!(storage["spaces"][0]["watch"], json!(false));
        assert_eq!(
            storage["spaces"][0]["folder"],
            json!(folder.display().to_string())
        );

        let watching = format!("/api/storage/spaces/{space}/watch");
        let answer = json_body(request(put_json(&watching, json!({ "watch": true }))).await).await;
        assert_eq!(answer["watch"], json!(true));

        // The next library load checks the folder, without a second request.
        fs::write(folder.join("Later.md"), "Written outside Grapho.\n")
            .await
            .unwrap();
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"].as_array().unwrap().len(), 2);
        let storage = json_body(request(get("/api/storage")).await).await;
        assert_eq!(storage["spaces"][0]["watch"], json!(true));

        // Page loads inside the interval do not read the folder again.
        fs::write(folder.join("Too soon.md"), "Too soon.\n")
            .await
            .unwrap();
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"].as_array().unwrap().len(), 2);

        // Once the interval has passed, the next load checks again.
        store.forget_watch_clock(id).await;
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"].as_array().unwrap().len(), 3);

        // The switch and the adopted documents survive a restart.
        let (restarted, _) = test_app_for_directory(&root, None, Drive::new()).await;
        let request = |request| async { restarted.clone().oneshot(request).await.unwrap() };
        let listing = json_body(request(get("/api/documents")).await).await;
        assert_eq!(listing["documents"].as_array().unwrap().len(), 3);
        let storage = json_body(request(get("/api/storage")).await).await;
        assert_eq!(storage["spaces"][0]["watch"], json!(true));

        // Editing the Space keeps the folder check.
        let edited = json_body(
            request(put_json(
                &format!("/api/storage/spaces/{space}"),
                json!({ "name": "Journal", "folder": folder }),
            ))
            .await,
        )
        .await;
        assert_eq!(edited["spaces"][0]["name"], "Journal");
        assert_eq!(edited["spaces"][0]["watch"], json!(true));

        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn moving_a_document_never_reuses_a_deleted_document_filename() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let folder = root.join("notes");
        fs::create_dir(&folder).await.unwrap();
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let storage = json_body(
            request(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder }),
            ))
            .await,
        )
        .await;
        let space = storage["spaces"][0]["id"].as_str().unwrap().to_owned();

        // A deleted document with no body left on disk still owns its name.
        let doomed = json_body(
            request(post_json(
                &format!("/api/documents?space={space}"),
                json!({}),
            ))
            .await,
        )
        .await;
        let doomed_id = doomed["id"].as_str().unwrap().to_owned();
        assert_eq!(
            request(put_json(
                &format!("/api/documents/{doomed_id}"),
                json!({ "title": "Plot" }),
            ))
            .await
            .status(),
            StatusCode::OK
        );
        assert!(folder.join("Plot.md").is_file());
        assert_eq!(
            request(delete_request(&format!("/api/documents/{doomed_id}")))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        fs::remove_file(folder.join("Plot.md")).await.unwrap();

        // A General document with the same name, case aside, moves into the
        // Space and must take a fresh filename.
        let moved = json_body(request(post_json("/api/documents", json!({}))).await).await;
        let moved_id = moved["id"].as_str().unwrap().to_owned();
        assert_eq!(
            request(put_json(
                &format!("/api/documents/{moved_id}"),
                json!({ "title": "plot" }),
            ))
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(
            request(put_json(
                &format!("/api/documents/{moved_id}/space"),
                json!({ "space_id": space }),
            ))
            .await
            .status(),
            StatusCode::OK
        );

        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(crate::store::INDEX_FILE)).await.unwrap())
                .unwrap();
        assert_eq!(
            index["documents"][moved_id.as_str()]["filename"],
            json!("plot (2).md")
        );
        assert_eq!(
            index["documents"][doomed_id.as_str()]["filename"],
            json!("Plot.md")
        );
        assert!(folder.join("plot (2).md").is_file());

        // The index written by the move passes the validation startup uses.
        let reopened = Store::load(root.clone()).await.unwrap();
        assert_eq!(reopened.list().await.len(), 1);
        assert_eq!(reopened.list_deleted().await.len(), 1);

        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn renaming_a_document_never_reuses_a_deleted_document_filename() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let folder = root.join("notes");
        fs::create_dir(&folder).await.unwrap();
        let request = |request| async { app.clone().oneshot(request).await.unwrap() };
        let storage = json_body(
            request(post_json(
                "/api/storage/spaces",
                json!({ "name": "Notes", "folder": folder }),
            ))
            .await,
        )
        .await;
        let space = storage["spaces"][0]["id"].as_str().unwrap().to_owned();

        let doomed = json_body(
            request(post_json(
                &format!("/api/documents?space={space}"),
                json!({}),
            ))
            .await,
        )
        .await;
        let doomed_id = doomed["id"].as_str().unwrap().to_owned();
        assert_eq!(
            request(put_json(
                &format!("/api/documents/{doomed_id}"),
                json!({ "title": "Draft" }),
            ))
            .await
            .status(),
            StatusCode::OK
        );
        assert!(folder.join("Draft.md").is_file());
        assert_eq!(
            request(delete_request(&format!("/api/documents/{doomed_id}")))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        fs::remove_file(folder.join("Draft.md")).await.unwrap();

        let renamed = json_body(
            request(post_json(
                &format!("/api/documents?space={space}"),
                json!({}),
            ))
            .await,
        )
        .await;
        let renamed_id = renamed["id"].as_str().unwrap().to_owned();
        assert_eq!(
            request(put_json(
                &format!("/api/documents/{renamed_id}"),
                json!({ "title": "draft" }),
            ))
            .await
            .status(),
            StatusCode::OK
        );

        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(crate::store::INDEX_FILE)).await.unwrap())
                .unwrap();
        assert_eq!(
            index["documents"][renamed_id.as_str()]["filename"],
            json!("draft (2).md")
        );
        assert!(folder.join("draft (2).md").is_file());
        assert!(Store::load(root.clone()).await.is_ok());

        fs::remove_dir_all(root).await.unwrap();
    }

    fn put_json(uri: &str, body: serde_json::Value) -> Request {
        Request::builder()
            .method("PUT")
            .uri(uri)
            .header(header::HOST, "127.0.0.1:25265")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("valid test request")
    }

    pub(super) fn post_json(uri: &str, body: serde_json::Value) -> Request {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::HOST, "127.0.0.1:25265")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("valid test request")
    }

    fn delete_request(uri: &str) -> Request {
        Request::builder()
            .method("DELETE")
            .uri(uri)
            .header(header::HOST, "127.0.0.1:25265")
            .body(Body::empty())
            .expect("valid test request")
    }

    pub(super) fn create_document_request() -> Request {
        Request::builder()
            .method("POST")
            .uri("/api/documents")
            .header(header::HOST, "127.0.0.1:25265")
            .body(Body::empty())
            .expect("valid test request")
    }

    fn duplicate_request(id: &str) -> Request {
        Request::builder()
            .method("POST")
            .uri(format!("/api/documents/{id}/duplicate"))
            .header(header::HOST, "127.0.0.1:25265")
            .body(Body::empty())
            .expect("valid test request")
    }

    /// The mirror runs in the background, so the test waits for the effect
    /// instead of assuming it already happened.
    async fn wait_for_file(path: &std::path::Path, wanted: &str) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Ok(text) = tokio::fs::read_to_string(path).await {
                if text.contains(wanted) {
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} never contained {wanted:?}",
                path.display()
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    async fn wait_for_removal(path: &std::path::Path) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while path.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} was never removed",
                path.display()
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn regression_deleted_document_survives_moving_into_a_backup() {
        let (app, original, mirror) = test_app_with_mirror(None, Drive::new()).await;
        let backup_root =
            std::env::temp_dir().join(format!("grapho-move-backup-{}", Uuid::new_v4()));
        let backup = backup_root.join("copies");
        let folder = serde_json::json!({ "path": backup });
        let added = app
            .clone()
            .oneshot(post_json("/api/storage/backups", folder))
            .await
            .unwrap();
        assert_eq!(added.status(), StatusCode::OK);
        for target in [
            backup.clone(),
            backup.join("new-child"),
            backup_root.clone(),
        ] {
            let moved = app
                .clone()
                .oneshot(put_json(
                    "/api/storage",
                    serde_json::json!({ "path": target }),
                ))
                .await
                .unwrap();
            assert_eq!(moved.status(), StatusCode::BAD_REQUEST);
        }

        let storage = json_body(app.clone().oneshot(get("/api/storage")).await.unwrap()).await;
        let current = PathBuf::from(storage["path"].as_str().unwrap());
        assert_eq!(current, original);
        let id = Uuid::new_v4();
        let doc = format!("/api/documents/{id}");
        let created = app
            .clone()
            .oneshot(put_json(
                &format!("{doc}/draft"),
                serde_json::json!({
                    "title": "After moving", "content": "<p>Keep this writing.</p>"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        assert!(mirror.flush(std::time::Duration::from_secs(5)).await);
        let deleted = app.oneshot(delete_request(&doc)).await.unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        assert!(mirror.flush(std::time::Duration::from_secs(5)).await);

        let reopened = Store::load(current).await.unwrap();
        let restored = reopened.restore(id).await.unwrap();
        tokio::fs::remove_dir_all(original).await.unwrap();
        tokio::fs::remove_dir_all(backup_root).await.unwrap();
        assert_eq!(
            restored.as_ref().map(|doc| doc.content.as_str()),
            Some("<p>Keep this writing.</p>"),
            "Recently deleted must survive reopening the active data folder"
        );
    }

    #[tokio::test]
    async fn adding_a_backup_and_moving_into_it_cannot_both_succeed() {
        let (app, directory) = test_app(None).await;
        let target =
            std::env::temp_dir().join(format!("grapho-concurrent-move-{}", Uuid::new_v4()));
        let folder = serde_json::json!({ "path": target });
        let (adding, moving) = tokio::join!(
            app.clone()
                .oneshot(post_json("/api/storage/backups", folder.clone())),
            app.oneshot(put_json("/api/storage", folder))
        );
        let statuses = [adding.unwrap().status(), moving.unwrap().status()];
        assert!(
            statuses.contains(&StatusCode::OK) && statuses.contains(&StatusCode::BAD_REQUEST),
            "{statuses:?}"
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
        tokio::fs::remove_dir_all(target).await.unwrap();
    }

    #[tokio::test]
    async fn the_storage_page_reports_where_documents_live() {
        let (app, directory) = test_app(None).await;

        let response = app.clone().oneshot(get("/storage")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );

        let response = app.clone().oneshot(get("/api/storage")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let body = json_body(response).await;
        assert_eq!(body["path"], directory.display().to_string());
        assert_eq!(body["source"], "default");
        assert_eq!(body["editable"], true);
        assert_eq!(body["documents"], 0);
        assert_eq!(body["bytes"], 0);
        assert_eq!(body["drawing_limit_mib"], serde_json::Value::Null);
        assert_eq!(body["drawing_limit_editable"], true);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn drawing_saves_follow_the_optional_storage_limit() {
        use serde_json::json;

        let (app, directory) = test_app(None).await;
        let path = format!("/api/documents/{}/drawing", Uuid::new_v4());
        let draft_path = format!("{path}?draft=true");
        let limit_path = "/api/storage/drawing-limit";
        let mut scene = json!({
            "title": "Large drawing", "version": 19, "elements": [{
                "id": Uuid::new_v4(), "type": "image", "start": [0, 0], "end": [1, 1],
                "src": format!("data:image/png;base64,{}", "A".repeat(BODY_LIMIT_BYTES))
            }]
        });
        let send = async |request| app.clone().oneshot(request).await.unwrap();
        assert_eq!(
            send(put_json(&draft_path, scene.clone())).await.status(),
            StatusCode::OK
        );

        for invalid in [json!({}), json!({"limit_mib": 0})] {
            assert!(send(put_json(limit_path, invalid))
                .await
                .status()
                .is_client_error());
        }
        assert_eq!(
            send(put_json(limit_path, json!({"limit_mib": 1})))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        let storage = json_body(send(get("/api/storage")).await).await;
        assert_eq!(storage["drawing_limit_mib"], 1);
        scene["title"] = json!("Updated drawing");
        let rejected = send(put_json(&path, scene.clone())).await;
        assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(json_body(rejected).await["error"]
            .as_str()
            .unwrap()
            .contains("1 MiB"));
        let title_path = path.replace("/drawing", "/title");
        assert_eq!(
            json_body(send(get(&title_path)).await).await,
            "Large drawing"
        );

        let (restarted, _) = test_app_for_directory(&directory, None, Drive::new()).await;
        let send = async |request| restarted.clone().oneshot(request).await.unwrap();
        assert_eq!(
            send(put_json(&path, scene.clone())).await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            send(put_json(limit_path, json!({"limit_mib": null})))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(send(put_json(&path, scene)).await.status(), StatusCode::OK);
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    #[tokio::test]
    async fn the_shortcuts_page_lists_the_editor_and_the_rest() {
        let (app, directory) = test_app(None).await;

        let response = app.clone().oneshot(get("/shortcuts")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );

        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("response body");
        let body = String::from_utf8(bytes.to_vec()).expect("utf-8 page");
        assert!(body.contains("id=\"editorShortcutsTitle\""));
        assert!(body.contains("id=\"otherShortcutsTitle\""));
        assert!(body.contains("<kbd>Ctrl+S</kbd>"));
        // The library and editor menus link to the page in their own markup.
        assert!(assets::INDEX_HTML.contains("href=\"/shortcuts\""));
        assert!(assets::EDITOR_HTML.contains("href=\"/shortcuts\""));

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn a_storage_change_copies_the_documents_and_is_remembered() {
        let (app, directory) = test_app(None).await;
        let target = std::env::temp_dir().join(format!("grapho-api-move-{}", Uuid::new_v4()));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/documents")
                    .header(header::HOST, "127.0.0.1:25265")
                    .body(Body::empty())
                    .expect("valid test request"),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = app
            .clone()
            .oneshot(put_json(
                "/api/storage",
                serde_json::json!({ "path": target.display().to_string() }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = json_body(response).await;
        assert_eq!(body["path"], target.display().to_string());
        assert_eq!(
            body["source"], "settings",
            "the page reports the choice it just saved"
        );
        assert_eq!(body["documents"], 1);
        assert!(target.join("Untitled document.md").exists());
        assert!(
            directory.join("Untitled document.md").exists(),
            "the old folder keeps its copy"
        );

        // The new folder is the one the next start will use.
        let saved = tokio::fs::read_to_string(directory.join("test-settings.json"))
            .await
            .expect("the choice is written down");
        let saved: serde_json::Value = serde_json::from_str(&saved).expect("settings json");
        assert_eq!(saved["data_dir"], target.display().to_string());

        // New documents land there too.
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/documents")
                    .header(header::HOST, "127.0.0.1:25265")
                    .body(Body::empty())
                    .expect("valid test request"),
            )
            .await
            .unwrap();
        let body = json_body(app.oneshot(get("/api/storage")).await.unwrap()).await;
        assert_eq!(body["documents"], 2);

        let _ = tokio::fs::remove_dir_all(directory).await;
        let _ = tokio::fs::remove_dir_all(target).await;
    }

    #[tokio::test]
    async fn a_storage_change_needs_a_usable_folder() {
        let (app, directory) = test_app(None).await;

        let response = app
            .clone()
            .oneshot(put_json(
                "/api/storage",
                serde_json::json!({ "path": "relative-folder" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let message = json_body(response).await["error"]
            .as_str()
            .expect("an error message")
            .to_owned();
        assert!(
            message.contains("full folder path"),
            "a relative path is explained: {message}"
        );

        let occupied = std::env::temp_dir().join(format!("grapho-api-full-{}", Uuid::new_v4()));
        Store::load(occupied.clone())
            .await
            .unwrap()
            .create()
            .await
            .unwrap();

        let response = app
            .clone()
            .oneshot(put_json(
                "/api/storage",
                serde_json::json!({ "path": occupied.display().to_string() }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(response).await["error"],
            "That folder already holds a document from another Grapho library. Choose an empty folder."
        );

        // Neither refusal moved the library.
        let body = json_body(app.oneshot(get("/api/storage")).await.unwrap()).await;
        assert_eq!(body["path"], directory.display().to_string());

        let _ = tokio::fs::remove_dir_all(directory).await;
        let _ = tokio::fs::remove_dir_all(occupied).await;
    }

    #[tokio::test]
    async fn the_environment_folder_cannot_be_changed_from_the_page() {
        let directory = std::env::temp_dir().join(format!("grapho-api-env-{}", Uuid::new_v4()));
        let store = Arc::new(
            Store::load(directory.clone())
                .await
                .expect("test store loads"),
        );
        let settings_file = directory.join("test-settings.json");
        let drive = Arc::new(Drive::new());
        let secrets = Arc::new(Secrets::load(Some(directory.join("test-secrets.json"))));
        let backups = BackupMirror::start(
            store.clone(),
            Vec::new(),
            drive.clone(),
            secrets.clone(),
            None,
        );
        let app = router(
            store,
            None,
            ServerOptions {
                shutdown: tokio::sync::watch::Sender::new(false),
                data_dir_source: Source::Environment,
                settings_file: Some(settings_file),
                backups,
                drive,
                secrets,
            },
        );

        let body = json_body(app.clone().oneshot(get("/api/storage")).await.unwrap()).await;
        assert_eq!(body["source"], "environment");
        assert_eq!(body["editable"], false);

        let target = std::env::temp_dir().join(format!("grapho-api-env-move-{}", Uuid::new_v4()));
        let response = app
            .oneshot(put_json(
                "/api/storage",
                serde_json::json!({ "path": target.display().to_string() }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!target.exists(), "nothing was created");

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn a_backup_folder_copies_the_library_and_is_remembered() {
        let (app, directory) = test_app(None).await;
        let target = std::env::temp_dir().join(format!("grapho-api-backup-{}", Uuid::new_v4()));

        let response = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        let created = json_body(response).await;
        let id = created["id"].as_str().expect("a document id").to_owned();

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/backups",
                serde_json::json!({ "path": target.display().to_string() }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = json_body(response).await;
        let backups = body["backups"].as_array().expect("a backup list");
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0]["path"], target.display().to_string());
        assert!(backups[0]["error"].is_null(), "the first copy worked");
        assert_eq!(body["backups_editable"], true);
        assert!(
            target.join(format!("{id}.md")).exists(),
            "the existing library was copied in"
        );

        let saved = tokio::fs::read_to_string(directory.join("test-settings.json"))
            .await
            .expect("the backup is written down");
        let saved: serde_json::Value = serde_json::from_str(&saved).expect("settings json");
        assert_eq!(saved["backups"].as_array().expect("backups").len(), 1);
        assert_eq!(saved["backups"][0]["path"], target.display().to_string());
        assert!(
            saved.get("data_dir").is_none(),
            "adding a backup does not pin the data folder"
        );

        let _ = tokio::fs::remove_dir_all(directory).await;
        let _ = tokio::fs::remove_dir_all(target).await;
    }

    #[tokio::test]
    async fn a_backup_folder_is_validated() {
        let (app, directory) = test_app(None).await;

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/backups",
                serde_json::json!({ "path": "relative" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response).await["error"]
            .as_str()
            .expect("a message")
            .contains("full folder path"));

        let inside = directory.join("inside-the-library");
        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/backups",
                serde_json::json!({ "path": inside.display().to_string() }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(response).await["error"],
            "Choose a folder outside the data folder."
        );

        let target = std::env::temp_dir().join(format!("grapho-api-backup-dup-{}", Uuid::new_v4()));
        let request = || {
            post_json(
                "/api/storage/backups",
                serde_json::json!({ "path": target.display().to_string() }),
            )
        };
        let response = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(response).await["error"],
            "That backup already exists."
        );

        let _ = tokio::fs::remove_dir_all(directory).await;
        let _ = tokio::fs::remove_dir_all(target).await;
    }

    #[tokio::test]
    async fn removing_a_backup_keeps_the_copies_and_forgets_the_folder() {
        let (app, directory) = test_app(None).await;
        let target = std::env::temp_dir().join(format!("grapho-api-backup-rm-{}", Uuid::new_v4()));

        let response = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        let id = json_body(response).await["id"]
            .as_str()
            .expect("a document id")
            .to_owned();

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/backups",
                serde_json::json!({ "path": target.display().to_string() }),
            ))
            .await
            .unwrap();
        let body = json_body(response).await;
        let backup_id = body["backups"][0]["id"]
            .as_str()
            .expect("a backup id")
            .to_owned();

        let response = app
            .clone()
            .oneshot(delete_request(&format!("/api/storage/backups/{backup_id}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(json_body(response).await["backups"]
            .as_array()
            .expect("backups")
            .is_empty());

        assert!(
            target.join(format!("{id}.md")).exists(),
            "removing a backup never deletes the copies"
        );
        let saved = tokio::fs::read_to_string(directory.join("test-settings.json"))
            .await
            .expect("the settings file");
        let saved: serde_json::Value = serde_json::from_str(&saved).expect("settings json");
        assert!(
            saved["backups"]
                .as_array()
                .is_none_or(|backups| backups.is_empty()),
            "the folder is forgotten"
        );

        let response = app
            .clone()
            .oneshot(delete_request(&format!("/api/storage/backups/{backup_id}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let _ = tokio::fs::remove_dir_all(directory).await;
        let _ = tokio::fs::remove_dir_all(target).await;
    }

    #[tokio::test]
    async fn saves_deletes_and_restores_reach_the_backup_folder() {
        let (app, directory) = test_app(None).await;
        let target =
            std::env::temp_dir().join(format!("grapho-api-backup-live-{}", Uuid::new_v4()));

        let response = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        let id = json_body(response).await["id"]
            .as_str()
            .expect("a document id")
            .to_owned();

        app.clone()
            .oneshot(post_json(
                "/api/storage/backups",
                serde_json::json!({ "path": target.display().to_string() }),
            ))
            .await
            .unwrap();

        let copied = target.join(format!("{id}.md"));
        let index = target.join(crate::store::INDEX_FILE);
        let response = app
            .clone()
            .oneshot(put_json(
                &format!("/api/documents/{id}"),
                serde_json::json!({ "title": "Mirrored", "content": "<p>Writing</p>" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        wait_for_file(&copied, "Writing").await;
        wait_for_file(&index, "Mirrored").await;

        let response = app
            .clone()
            .oneshot(delete_request(&format!("/api/documents/{id}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        wait_for_removal(&copied).await;

        let response = app
            .clone()
            .oneshot(get(&format!("/api/documents/{id}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = json_body(
            app.clone()
                .oneshot(get("/api/documents/deleted"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["documents"][0]["id"], id);
        assert_eq!(body["documents"][0]["title"], "Mirrored");

        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/api/documents/{id}/restore"),
                serde_json::json!({}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await["id"], id);
        wait_for_file(&copied, "Writing").await;
        wait_for_file(&index, "Mirrored").await;
        let history_path = format!("/api/documents/{id}/history");
        let body = json_body(app.clone().oneshot(get(&history_path)).await.unwrap()).await;
        let version = &body["entries"][0]["id"];
        app.clone()
            .oneshot(put_json(
                &format!("/api/documents/{id}"),
                serde_json::json!({"content":"<p>Newer</p>"}),
            ))
            .await
            .unwrap();
        wait_for_file(&copied, "Newer").await;
        let history = json_body(app.clone().oneshot(get(&history_path)).await.unwrap()).await;
        let response=app.clone().oneshot(post_json(&history_path,serde_json::json!({
            "action":"restore","token":history["token"],"version":version,"filename":"Mirrored.md","collision":false
        }))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        wait_for_file(&copied, "Writing").await;
        assert!(!target.join(".grapho").exists());
        assert!(!tokio::fs::read_to_string(&index)
            .await
            .unwrap()
            .contains("timeline"));

        let body = json_body(app.oneshot(get("/api/documents/deleted")).await.unwrap()).await;
        assert_eq!(body["documents"], serde_json::json!([]));

        let _ = tokio::fs::remove_dir_all(directory).await;
        let _ = tokio::fs::remove_dir_all(target).await;
    }

    #[tokio::test]
    async fn a_duplicate_is_a_new_document_with_the_same_writing() {
        let (app, directory) = test_app(None).await;

        let response = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let id = json_body(response).await["id"]
            .as_str()
            .expect("a document id")
            .to_owned();

        let response = app
            .clone()
            .oneshot(put_json(
                &format!("/api/documents/{id}"),
                serde_json::json!({
                    "title": "Field notes",
                    "content": "<p>One <b>two</b>.</p>",
                    "paper_width": 1180,
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app.clone().oneshot(duplicate_request(&id)).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let copy = json_body(response).await;
        let copy_id = copy["id"].as_str().expect("a copy id").to_owned();
        assert_ne!(copy_id, id, "the copy is its own document");
        assert_eq!(copy["title"], "Field notes (copy)");
        // The answer is the shape the library listing uses, so the new card can
        // be drawn without asking for the listing again.
        assert_eq!(copy["excerpt"], "One two.");
        assert_eq!(copy["preview"], "<p>One <b>two</b>.</p>");
        assert_eq!(copy["word_count"], 2);

        let stored = json_body(
            app.clone()
                .oneshot(get(&format!("/api/documents/{copy_id}")))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(stored["content"], "<p>One <b>two</b>.</p>");
        assert_eq!(stored["paper_width"], 1180);

        // The source keeps its own name, and the library lists both documents.
        let source = json_body(
            app.clone()
                .oneshot(get(&format!("/api/documents/{id}")))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(source["title"], "Field notes");
        let listing = json_body(app.clone().oneshot(get("/api/documents")).await.unwrap()).await;
        assert_eq!(
            listing["documents"]
                .as_array()
                .expect("a document list")
                .len(),
            2
        );

        // The copy is a file on disk like any other document.
        assert!(directory.join("Field notes (copy).md").exists());

        // An unknown document has nothing to copy.
        let response = app
            .oneshot(duplicate_request(&Uuid::new_v4().to_string()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn link_destinations_show_the_current_title_of_an_active_document() {
        let (app, directory) = test_app(None).await;
        let created = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        let path = format!(
            "/api/documents/{}",
            json_body(created).await["id"].as_str().unwrap()
        );
        let title = format!("{path}/title");
        let renamed = app
            .clone()
            .oneshot(put_json(
                &path,
                serde_json::json!({ "title": "Release checklist" }),
            ))
            .await
            .unwrap();
        assert_eq!(renamed.status(), StatusCode::OK);
        let response = app.clone().oneshot(get(&title)).await.unwrap();
        assert_eq!(json_body(response).await, "Release checklist");
        let response = app.clone().oneshot(delete_request(&path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            app.oneshot(get(&title)).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn links_that_name_an_unambiguous_markdown_file_open_that_document() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let folder = root.join("space-docs");
        fs::create_dir(&folder).await.unwrap();
        fs::write(folder.join("game-vision.md"), "# Game vision\n")
            .await
            .unwrap();
        let imported = app
            .clone()
            .oneshot(post_json(
                "/api/storage/spaces",
                json!({ "name": "Malbork", "folder": folder, "import_markdown": true }),
            ))
            .await
            .unwrap();
        assert_eq!(imported.status(), StatusCode::CREATED);
        let listing = json_body(app.clone().oneshot(get("/api/documents")).await.unwrap()).await;
        assert_eq!(listing["documents"][0]["title"], "game-vision");
        let id = listing["documents"][0]["id"].as_str().unwrap().to_owned();

        // A link written outside Grapho may name the Markdown file. The server
        // resolves it to the canonical document address.
        let response = app
            .clone()
            .oneshot(get("/doc/game-vision.md"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(location, format!("/doc/{id}"));
        assert_eq!(
            app.clone().oneshot(get(&location)).await.unwrap().status(),
            StatusCode::OK
        );
        // The file name is matched the way the filesystem treats it.
        assert_eq!(
            app.clone()
                .oneshot(get("/doc/Game-Vision.MD"))
                .await
                .unwrap()
                .status(),
            StatusCode::SEE_OTHER
        );

        // A name stops answering for a deleted document, and an unknown file
        // is still not found.
        let deleted = app
            .clone()
            .oneshot(delete_request(&format!("/api/documents/{id}")))
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        for uri in ["/doc/game-vision.md", "/doc/missing.md"] {
            assert_eq!(
                app.clone().oneshot(get(uri)).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_filename_link_that_names_two_documents_is_not_guessed() {
        use serde_json::json;
        use tokio::fs;

        let (app, root) = test_app(None).await;
        let created = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        let id = json_body(created).await["id"].as_str().unwrap().to_owned();
        let saved = app
            .clone()
            .oneshot(put_json(
                &format!("/api/documents/{id}"),
                json!({ "title": "Notes" }),
            ))
            .await
            .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        assert!(root.join("Notes.md").is_file());

        let folder = root.join("other-space");
        fs::create_dir(&folder).await.unwrap();
        fs::write(folder.join("Notes.md"), "Another Notes.\n")
            .await
            .unwrap();
        let imported = app
            .clone()
            .oneshot(post_json(
                "/api/storage/spaces",
                json!({ "name": "Other", "folder": folder, "import_markdown": true }),
            ))
            .await
            .unwrap();
        assert_eq!(imported.status(), StatusCode::CREATED);

        // The name belongs to documents in two folders, so it cannot identify
        // one of them. The canonical UUID links still work.
        assert_eq!(
            app.clone()
                .oneshot(get("/doc/Notes.md"))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            app.clone()
                .oneshot(get(&format!("/doc/{id}")))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn library_search_reads_full_text_and_returns_the_matching_passage() {
        let (app, directory) = test_app(None).await;
        let created = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        let id = json_body(created).await["id"].as_str().unwrap().to_owned();
        let path = format!("/api/documents/{id}");
        let content = format!(
            "<p>{}</p><p>Then we found <b>İZ</b>&nbsp;R&amp;D in the archive.</p>",
            "Opening words. ".repeat(200)
        );
        let saved = app
            .clone()
            .oneshot(put_json(
                &path,
                serde_json::json!({ "title": "Meeting notes", "content": content }),
            ))
            .await
            .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);

        let search = |query: &str| {
            app.clone().oneshot(get(&format!(
                "/api/documents/search?q={}",
                encode_query_value(query)
            )))
        };
        let body = json_body(search("i\u{0307}z   r&d").await.unwrap()).await;
        let hits = body["matches"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["id"], id);
        assert_eq!(hits[0]["body_match"]["matched"], "İZ R&D");
        assert_eq!(hits[0]["body_match"]["after"], " in the archive.");
        assert!(!hits[0]["preview"].as_str().unwrap().contains("archive"));
        assert!(hits[0].get("title_match").is_none());

        let body = json_body(search("NOTES").await.unwrap()).await;
        assert_eq!(body["matches"][0]["title_match"]["matched"], "notes");
        assert!(body["matches"][0].get("body_match").is_none());

        let deleted = app.clone().oneshot(delete_request(&path)).await.unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        let body = json_body(search("archive").await.unwrap()).await;
        assert_eq!(body["matches"], serde_json::json!([]));

        let _ = tokio::fs::remove_dir_all(directory).await;
    }
}

#[cfg(test)]
mod google_tests {
    use super::tests::{
        create_document_request, get as get_request, json_body, post_json, test_app,
        test_app_with_drive,
    };
    use super::*;
    use axum::extract::State as AxumState;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tower::ServiceExt;

    #[derive(Clone)]
    struct MockState {
        base: String,
        uploads: Arc<AtomicUsize>,
    }

    async fn mock_token() -> Json<serde_json::Value> {
        Json(serde_json::json!({
            "access_token": "access-1",
            "refresh_token": "refresh-1",
            "expires_in": 3600,
            "token_type": "Bearer"
        }))
    }

    async fn mock_files() -> Json<serde_json::Value> {
        Json(serde_json::json!({ "files": [] }))
    }

    async fn mock_create_folder() -> Json<serde_json::Value> {
        Json(serde_json::json!({ "id": "folder-1", "name": "Grapho" }))
    }

    async fn mock_start_upload(AxumState(state): AxumState<MockState>) -> Response {
        (
            StatusCode::OK,
            [(header::LOCATION, format!("{}/upload/session/1", state.base))],
        )
            .into_response()
    }

    async fn mock_upload(AxumState(state): AxumState<MockState>) -> Json<serde_json::Value> {
        state.uploads.fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({ "id": "file-1", "name": "document.json" }))
    }

    async fn mock_delete() -> StatusCode {
        StatusCode::NO_CONTENT
    }

    async fn callback_page(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("a body");
        String::from_utf8(bytes.to_vec()).expect("utf-8 page")
    }

    #[tokio::test]
    async fn a_google_sign_in_completes_against_a_mock_google() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let mock_state = MockState {
            base: base.clone(),
            uploads: Arc::new(AtomicUsize::new(0)),
        };

        let mock = Router::new()
            .route("/token", post(mock_token))
            .route("/drive/v3/files", get(mock_files).post(mock_create_folder))
            .route("/upload/drive/v3/files", post(mock_start_upload))
            .route("/upload/session/1", axum::routing::put(mock_upload))
            .route("/drive/v3/files/{id}", axum::routing::delete(mock_delete))
            .with_state(mock_state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let drive = Drive::with_endpoints(
            &format!("{base}/auth"),
            &format!("{base}/token"),
            &format!("{base}/drive/v3"),
            &format!("{base}/upload/drive/v3"),
        );
        let (app, directory) = test_app_with_drive(None, drive).await;

        let response = app
            .clone()
            .oneshot(create_document_request())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        let response = app
            .clone()
            .oneshot(post_json(
                "/api/storage/backups/google",
                serde_json::json!({
                    "client_id": "client-id.apps.googleusercontent.com",
                    "client_secret": "client-secret",
                    "folder": "Grapho"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = json_body(response).await;
        let auth_url = body["auth_url"].as_str().expect("an auth url").to_owned();
        assert!(auth_url.starts_with(&format!("{base}/auth?")));
        assert!(auth_url.contains("code_challenge_method=S256"));
        assert!(auth_url.contains("access_type=offline"));

        let state = auth_url
            .split("state=")
            .nth(1)
            .expect("a state")
            .split('&')
            .next()
            .expect("a value")
            .to_owned();

        let response = app
            .clone()
            .oneshot(get_request(&format!(
                "/oauth/google/callback?state={state}&code=the-code"
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page = callback_page(response).await;
        assert!(page.contains("Google Drive connected"), "page: {page}");

        let body = json_body(
            app.clone()
                .oneshot(get_request("/api/storage"))
                .await
                .unwrap(),
        )
        .await;
        let backups = body["backups"].as_array().expect("backups");
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0]["kind"], "googledrive");
        assert_eq!(backups[0]["folder"], "Grapho");
        assert_eq!(body["backups_editable"], true);

        let saved: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(directory.join("test-settings.json"))
                .await
                .expect("settings"),
        )
        .expect("settings json");
        assert_eq!(saved["backups"][0]["kind"], "googledrive");

        let secrets: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(directory.join("test-secrets.json"))
                .await
                .expect("secrets"),
        )
        .expect("secrets json");
        let entries = secrets.as_object().expect("secret entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.values().next().unwrap()["refresh_token"],
            "refresh-1"
        );

        assert_eq!(
            mock_state.uploads.load(Ordering::SeqCst),
            2,
            "the Markdown document and index were seeded over the Drive API"
        );

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn the_google_sign_in_must_start_from_loopback() {
        let (app, directory) = test_app(None).await;

        let request = Request::builder()
            .method("POST")
            .uri("/api/storage/backups/google")
            .header(header::HOST, "example.com:25265")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({
                    "client_id": "cid",
                    "client_secret": "secret",
                    "folder": "Grapho"
                })
                .to_string(),
            ))
            .expect("valid test request");

        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response).await["error"]
            .as_str()
            .expect("a message")
            .contains("loopback"));

        let _ = tokio::fs::remove_dir_all(directory).await;
    }

    #[tokio::test]
    async fn the_google_callback_needs_a_live_sign_in() {
        let (app, directory) = test_app(None).await;

        let response = app
            .clone()
            .oneshot(get_request(
                "/oauth/google/callback?state=unknown&code=code",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page = callback_page(response).await;
        assert!(page.contains("expired"), "page: {page}");
        assert!(page.contains("Back to Storage"));

        let _ = tokio::fs::remove_dir_all(directory).await;
    }
}
