use super::*;
use crate::extensions::{self, MANIFESTS};
use crate::store::extension::MAX_BYTES;
use serde_json::value::RawValue;

pub(super) fn routes() -> Router<AppState> {
    let mut routes = Router::new()
        .route("/api/extensions/manifest", get(async || Json(MANIFESTS)))
        .route("/api/extensions/{kind}/documents", get(list))
        .route(
            "/api/extensions/dialogue/appearance",
            get(appearance)
                .put(save_appearance)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/documents/{id}/extension/{kind}",
            get(read)
                .put(save)
                .layer(DefaultBodyLimit::max(MAX_BYTES + 4096)),
        );
    for manifest in MANIFESTS {
        routes = routes
            .route(
                manifest.new_url,
                get(
                    move |Query(selection): Query<LibrarySelection>| async move {
                        selection.document_location(format!(
                            "{}/{}",
                            manifest.new_url,
                            Uuid::new_v4()
                        ))
                    },
                ),
            )
            .route(
                &format!("{}/{{id}}", manifest.new_url),
                get(
                    move |State(state): State<AppState>,
                          Path(raw): Path<String>,
                          Query(selection): Query<LibrarySelection>| async move {
                        let Some(id) = parse_document_id(&raw) else {
                            return page_not_found();
                        };
                        if state.store.contains_active(id).await {
                            return selection.document_location(format!("/doc/{id}"));
                        }
                        page(manifest)
                    },
                ),
            );
    }
    routes
}

pub(super) fn page(manifest: &extensions::Manifest) -> Response {
    with_page_cache(Html(assets::versioned_page(manifest.editor)).into_response())
}

// Preserve authoring order through save and export. Reordering every field
// would make an untouched conversation look rewritten in source control.
#[derive(Serialize)]
struct Record {
    id: Uuid,
    title: String,
    space_id: Option<Uuid>,
    file_revision: Option<String>,
    body: Box<RawValue>,
}

impl Record {
    fn new(document: Document, kind: &str) -> Result<Self, ApiError> {
        let file_revision = document.file_revision();
        let body = document
            .extension
            .filter(|body| body.kind == kind)
            .ok_or_else(ApiError::not_found)?;
        Ok(Self {
            id: document.id,
            title: document.title,
            space_id: document.space_id,
            file_revision,
            body: RawValue::from_string(body.source).map_err(|_| {
                ApiError::server_error("Could not read the saved document.".to_owned())
            })?,
        })
    }
}

async fn read(
    State(state): State<AppState>,
    Path((raw, kind)): Path<(String, String)>,
) -> Result<Json<Record>, ApiError> {
    let id = parse_document_id(&raw).ok_or_else(ApiError::not_found)?;
    let document = state
        .store
        .open(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(Record::new(document, &kind)?))
}

async fn list(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    Query(selection): Query<LibrarySelection>,
) -> Result<Json<Vec<Record>>, ApiError> {
    extensions::suffix(&kind).ok_or_else(ApiError::not_found)?;
    let documents = state
        .store
        .extension_documents(&kind, selection.scope()?.flatten())
        .await?;
    documents
        .into_iter()
        .map(|doc| Record::new(doc, &kind))
        .collect::<Result<Vec<_>, _>>()
        .map(Json)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Appearance {
    theme: String,
    background: String,
    color: Option<String>,
    pattern: Option<String>,
}

async fn appearance(
    State(state): State<AppState>,
    Query(selection): Query<LibrarySelection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let settings = state
        .store
        .extension_settings("dialogue", selection.scope()?.flatten())
        .await?;
    Ok(Json(settings.unwrap_or_else(|| {
        serde_json::json!({
            "theme": "graphite", "background": "dots", "color": null, "pattern": null
        })
    })))
}

async fn save_appearance(
    State(state): State<AppState>,
    Query(selection): Query<LibrarySelection>,
    Json(settings): Json<Appearance>,
) -> Result<Json<Appearance>, ApiError> {
    let valid_color = |s: &String| {
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
    };
    if !matches!(
        settings.theme.as_str(),
        "graphite" | "ocean" | "forest" | "amber"
    ) || !matches!(
        settings.background.as_str(),
        "dots" | "grid" | "ruled" | "plain"
    ) || !settings.color.as_ref().is_none_or(valid_color)
        || !settings.pattern.as_ref().is_none_or(valid_color)
    {
        return Err(ApiError::bad_request("Invalid dialogue appearance."));
    }
    state
        .store
        .save_extension_settings(
            "dialogue",
            selection.scope()?.flatten(),
            serde_json::json!(settings),
        )
        .await?;
    state.backups.mirror_space(Vec::new());
    Ok(Json(settings))
}

#[derive(Deserialize)]
struct Update {
    title: String,
    file_revision: Option<String>,
    body: Box<RawValue>,
}

async fn save(
    State(state): State<AppState>,
    Path((raw, kind)): Path<(String, String)>,
    Query(selection): Query<LibrarySelection>,
    Json(update): Json<Update>,
) -> Result<Json<Record>, ApiError> {
    let id = parse_document_id(&raw).ok_or_else(ApiError::not_found)?;
    extensions::suffix(&kind).ok_or_else(ApiError::not_found)?;
    if update.title.trim().is_empty() {
        return Err(ApiError::bad_request("Give the document a title."));
    }
    let saved = state
        .store
        .save_extension(
            id,
            &kind,
            &update.title,
            update.body.get().to_owned(),
            selection.scope()?,
            update.file_revision.as_deref(),
        )
        .await
        .map_err(|error| match error {
            StoreError::FileChanged => ApiError {
                status: StatusCode::CONFLICT,
                message: "This document changed. Reopen it or save a separate copy.".to_owned(),
            },
            other => other.into(),
        })?;
    state.backups.mirror_document(id);
    Ok(Json(Record::new(saved, &kind)?))
}
