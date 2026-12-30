use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::{Modify, OpenApi, ToSchema};

use copywraith_core::api_types::*;
use copywraith_core::models::{ClipboardFlavors, ContentType};

use crate::crypto;
use crate::AppState;

type AppRouter = Router<Arc<AppState>>;

pub fn router() -> AppRouter {
    let max_body_bytes = std::env::var("COPYWRAITH_MAX_BODY_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(64 * 1024 * 1024);

    Router::new()
        // Auth endpoints (no password required)
        .route("/auth/status", get(auth_status))
        .route("/auth/setup", post(auth_setup))
        .route("/auth/unlock", post(auth_unlock))
        // Auth endpoints (password required)
        .route("/auth/change-password", post(auth_change_password))
        .route("/auth/lock", post(auth_lock))
        // Data endpoints
        .route("/health", get(health))
        .route("/entries", post(create_entry))
        .route("/entries", get(list_entries))
        .route("/entries/{id}", get(get_entry))
        .route("/entries/{id}", patch(update_entry))
        .route("/entries/{id}", delete(delete_entry))
        .route("/entries/{id}/blob", get(get_blob))
        // Clipboard entries can include large base64 payloads (images/files).
        // Axum's default request body limit is too low for these sync uploads.
        .layer(DefaultBodyLimit::max(max_body_bytes))
}

#[derive(OpenApi)]
#[openapi(
    paths(
        auth_status,
        auth_setup,
        auth_unlock,
        auth_change_password,
        auth_lock,
        health,
        create_entry,
        list_entries,
        get_entry,
        update_entry,
        delete_entry,
        get_blob
    ),
    components(
        schemas(
            AuthStatusResponse,
            SetupRequest,
            UnlockRequest,
            ChangePasswordRequest,
            ErrorResponse,
            HealthResponse,
            CreateEntryRequest,
            UpdateEntryRequest,
            ListEntriesParams,
            EntryResponse,
            ListEntriesResponse,
            CreateEntryResponse,
            copywraith_core::models::ClipboardEntry,
            copywraith_core::models::ContentType
        )
    ),
    tags(
        (name = "auth", description = "Password setup, unlock, and lock endpoints"),
        (name = "entries", description = "Clipboard entry CRUD and blob download endpoints"),
        (name = "system", description = "Health and status endpoints")
    ),
    modifiers(&ApiServerAddon)
)]
pub struct ApiDoc;

struct ApiServerAddon;

impl Modify for ApiServerAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi.servers = Some(vec![utoipa::openapi::Server::new("/")]);

        let components = openapi
            .components
            .get_or_insert_with(utoipa::openapi::Components::new);
        components.add_security_scheme(
            "bearer_auth",
            utoipa::openapi::security::SecurityScheme::Http(
                utoipa::openapi::security::HttpBuilder::new()
                    .scheme(utoipa::openapi::security::HttpAuthScheme::Bearer)
                    .bearer_format("Password")
                    .build(),
            ),
        );
    }
}

pub fn openapi() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}

// ---------------------------------------------------------------------------
// Auth endpoints
// ---------------------------------------------------------------------------

#[derive(Serialize, ToSchema)]
struct AuthStatusResponse {
    initialized: bool,
    unlocked: bool,
}

#[derive(Deserialize, ToSchema)]
struct SetupRequest {
    password: String,
}

#[derive(Deserialize, ToSchema)]
struct UnlockRequest {
    password: String,
}

#[derive(Deserialize, ToSchema)]
struct ChangePasswordRequest {
    old_password: String,
    new_password: String,
}

#[utoipa::path(
    get,
    path = "/api/auth/status",
    tag = "auth",
    responses(
        (status = 200, description = "Returns auth initialization and unlock status", body = AuthStatusResponse)
    )
)]
async fn auth_status(State(state): State<Arc<AppState>>) -> Json<AuthStatusResponse> {
    let crypto = state.crypto.lock().unwrap();
    Json(AuthStatusResponse {
        initialized: crypto.is_initialized(),
        unlocked: crypto.is_unlocked(),
    })
}

#[utoipa::path(
    post,
    path = "/api/auth/setup",
    tag = "auth",
    request_body = SetupRequest,
    responses(
        (status = 200, description = "Initializes password protection and encrypts existing data"),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn auth_setup(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SetupRequest>,
) -> Result<StatusCode, AppError> {
    if req.password.len() < 8 {
        return Err(AppError::BadRequest(
            "Password must be at least 8 characters".to_string(),
        ));
    }
    if let Some(problem) = bearer_password_problem(&req.password) {
        return Err(AppError::BadRequest(problem.to_string()));
    }

    let mut crypto = state.crypto.lock().unwrap();
    if crypto.is_initialized() {
        return Err(AppError::BadRequest(
            "Password already configured".to_string(),
        ));
    }

    crypto.setup_password(&req.password)?;

    // Encrypt any existing unencrypted entries
    let dek = crypto
        .get_dek()
        .ok_or_else(|| anyhow::anyhow!("DEK not available after setup"))?;
    drop(crypto); // release crypto lock before touching storage

    migrate_existing_data(&state, &dek)?;

    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/api/auth/unlock",
    tag = "auth",
    request_body = UnlockRequest,
    responses(
        (status = 200, description = "Unlocks encrypted data for this process"),
        (status = 400, description = "No password configured", body = ErrorResponse),
        (status = 401, description = "Wrong password", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn auth_unlock(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UnlockRequest>,
) -> Result<StatusCode, AppError> {
    let mut crypto = state.crypto.lock().unwrap();
    if !crypto.is_initialized() {
        return Err(AppError::BadRequest("No password configured".to_string()));
    }

    let ok = crypto.verify_and_unlock(&req.password)?;
    if ok {
        Ok(StatusCode::OK)
    } else {
        Err(AppError::Unauthorized)
    }
}

#[utoipa::path(
    post,
    path = "/api/auth/change-password",
    tag = "auth",
    security(
        ("bearer_auth" = [])
    ),
    request_body = ChangePasswordRequest,
    responses(
        (status = 200, description = "Changes password while keeping encrypted data intact"),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn auth_change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<StatusCode, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;

    if req.new_password.len() < 8 {
        return Err(AppError::BadRequest(
            "New password must be at least 8 characters".to_string(),
        ));
    }
    if let Some(problem) = bearer_password_problem(&req.new_password) {
        return Err(AppError::BadRequest(problem.to_string()));
    }

    let mut crypto = state.crypto.lock().unwrap();
    crypto.change_password(&req.old_password, &req.new_password)?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/api/auth/lock",
    tag = "auth",
    security(
        ("bearer_auth" = [])
    ),
    responses(
        (status = 200, description = "Locks encrypted data in memory"),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn auth_lock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;
    let mut crypto = state.crypto.lock().unwrap();
    crypto.lock();
    Ok(StatusCode::OK)
}

// ---------------------------------------------------------------------------
// Data endpoints
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/api/health",
    tag = "system",
    responses(
        (status = 200, description = "Server health and version. Includes entry count only when authorized.", body = HealthResponse)
    )
)]
async fn health(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<HealthResponse> {
    // Only include entry count when the caller is authenticated
    let entries_count = if is_authorized(state.as_ref(), &headers) {
        Some(state.storage.count_entries().unwrap_or(0))
    } else {
        None
    };
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        entries_count,
    })
}

#[utoipa::path(
    post,
    path = "/api/entries",
    tag = "entries",
    security(
        ("bearer_auth" = [])
    ),
    request_body = CreateEntryRequest,
    responses(
        (status = 201, description = "Created a new entry", body = CreateEntryResponse),
        (status = 200, description = "Entry already existed (deduplicated by hash)", body = CreateEntryResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn create_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateEntryRequest>,
) -> Result<(StatusCode, Json<CreateEntryResponse>), AppError> {
    ensure_authorized(state.as_ref(), &headers)?;

    // Cap individual text fields. The global body limit
    // (COPYWRAITH_MAX_BODY_BYTES) bounds the whole request, but without a
    // per-field cap a single entry could still be tens of MiB of text that then
    // gets encrypted and full-text indexed.
    check_text_field_len("text_content", req.text_content.as_deref())?;
    if let Some(flavors) = req.flavors.as_ref() {
        check_text_field_len("text_plain", flavors.text_plain.as_deref())?;
        check_text_field_len("text_html", flavors.text_html.as_deref())?;
        check_text_field_len("text_rtf", flavors.text_rtf.as_deref())?;
    }

    let dek = get_dek(&state);
    let flavors = req
        .flavors
        .clone()
        .unwrap_or_else(ClipboardFlavors::default)
        .merge_legacy(req.content_type, req.text_content.as_deref());

    let (entry, created) = state.storage.create_entry(
        req.content_type,
        &flavors,
        req.blob_base64.as_deref(),
        req.source_app.as_deref(),
        req.starred,
        &req.content_hash,
        dek.as_ref(),
    )?;

    let blob_url = entry
        .blob_hash
        .as_ref()
        .map(|_| format!("/api/entries/{}/blob", entry.id));

    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };

    Ok((
        status,
        Json(CreateEntryResponse {
            entry: EntryResponse {
                blob_url,
                entry: mask_sensitive_entry(entry),
            },
            created,
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/api/entries",
    tag = "entries",
    security(
        ("bearer_auth" = [])
    ),
    params(ListEntriesParams),
    responses(
        (status = 200, description = "List entries with pagination and filtering", body = ListEntriesResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn list_entries(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<ListEntriesParams>,
) -> Result<Json<ListEntriesResponse>, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;

    if params.before_id.is_some() && params.before_updated_at.is_none() {
        return Err(AppError::BadRequest(
            "before_id requires before_updated_at".to_string(),
        ));
    }

    let dek = get_dek(&state);
    let limit = copywraith_core::api_types::clamp_limit(params.limit);
    let before_updated_at = params.before_updated_at.as_deref();
    let before_id = params.before_id.as_deref();
    let effective_offset = if before_updated_at.is_some() {
        0
    } else {
        params.offset
    };

    let (entries, total) = state.storage.list_entries(
        limit,
        effective_offset,
        before_updated_at,
        before_id,
        params.content_type,
        params.starred_only,
        params.search.as_deref(),
        dek.as_ref(),
    )?;

    let has_more = (effective_offset + limit) < total as u32;
    let entries = entries
        .into_iter()
        .map(|e| {
            let blob_url = e
                .blob_hash
                .as_ref()
                .map(|_| format!("/api/entries/{}/blob", e.id));
            EntryResponse {
                blob_url,
                entry: project_list_entry(e, params.include_sensitive),
            }
        })
        .collect();

    Ok(Json(ListEntriesResponse {
        entries,
        total,
        has_more,
    }))
}

#[utoipa::path(
    get,
    path = "/api/entries/{id}",
    tag = "entries",
    security(
        ("bearer_auth" = [])
    ),
    params(
        ("id" = String, Path, description = "Entry ID")
    ),
    responses(
        (status = 200, description = "Returns one entry", body = EntryResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 404, description = "Entry not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn get_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<EntryResponse>, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;
    validate_entry_id(&id)?;

    let dek = get_dek(&state);
    let entry = state
        .storage
        .get_entry(&id, dek.as_ref())?
        .ok_or(AppError::NotFound)?;

    let blob_url = entry
        .blob_hash
        .as_ref()
        .map(|_| format!("/api/entries/{}/blob", entry.id));

    Ok(Json(EntryResponse {
        blob_url,
        entry: mask_sensitive_entry(entry),
    }))
}

#[utoipa::path(
    patch,
    path = "/api/entries/{id}",
    tag = "entries",
    security(
        ("bearer_auth" = [])
    ),
    params(
        ("id" = String, Path, description = "Entry ID")
    ),
    request_body = UpdateEntryRequest,
    responses(
        (status = 200, description = "Updated entry", body = EntryResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 404, description = "Entry not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn update_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateEntryRequest>,
) -> Result<Json<EntryResponse>, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;
    validate_entry_id(&id)?;

    if let Some(starred) = req.starred {
        state.storage.update_entry_starred(&id, starred)?;
    }

    let dek = get_dek(&state);
    let entry = state
        .storage
        .get_entry(&id, dek.as_ref())?
        .ok_or(AppError::NotFound)?;

    let blob_url = entry
        .blob_hash
        .as_ref()
        .map(|_| format!("/api/entries/{}/blob", entry.id));

    Ok(Json(EntryResponse {
        blob_url,
        entry: mask_sensitive_entry(entry),
    }))
}

#[utoipa::path(
    delete,
    path = "/api/entries/{id}",
    tag = "entries",
    security(
        ("bearer_auth" = [])
    ),
    params(
        ("id" = String, Path, description = "Entry ID")
    ),
    responses(
        (status = 204, description = "Entry deleted"),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 404, description = "Entry not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn delete_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;
    validate_entry_id(&id)?;

    let deleted = state.storage.delete_entry(&id)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound)
    }
}

#[utoipa::path(
    get,
    path = "/api/entries/{id}/blob",
    tag = "entries",
    security(
        ("bearer_auth" = [])
    ),
    params(
        ("id" = String, Path, description = "Entry ID")
    ),
    responses(
        (status = 200, description = "Raw blob bytes"),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Password setup required", body = ErrorResponse),
        (status = 404, description = "Entry/blob not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
async fn get_blob(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    ensure_authorized(state.as_ref(), &headers)?;
    validate_entry_id(&id)?;

    let dek = get_dek(&state);
    let entry = state
        .storage
        .get_entry(&id, dek.as_ref())?
        .ok_or(AppError::NotFound)?;

    let hash = entry.blob_hash.ok_or(AppError::NotFound)?;
    let raw_data = state.storage.get_blob(&hash)?.ok_or(AppError::NotFound)?;

    // Decrypt blob if encryption is active
    let data = if let Some(ref dek) = dek {
        crypto::decrypt_blob(dek, &raw_data)?
    } else {
        raw_data
    };

    let (content_type, inline_extension) = match entry.content_type {
        ContentType::Image => {
            let format = copywraith_core::content::detect_image_format(&data);
            match format {
                Some("png") => ("image/png", Some("png")),
                Some("jpeg") => ("image/jpeg", Some("jpg")),
                Some("gif") => ("image/gif", Some("gif")),
                Some("webp") => ("image/webp", Some("webp")),
                _ => ("application/octet-stream", None),
            }
        }
        _ => ("application/octet-stream", None),
    };
    let disposition = match inline_extension {
        Some(extension) => format!("inline; filename=\"entry-{id}.{extension}\""),
        None => format!("attachment; filename=\"entry-{id}.bin\""),
    };

    let mut response = (StatusCode::OK, data).into_response();
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(content_type),
    );
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_str(&disposition)
            .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid Content-Disposition")))?,
    );
    Ok(response)
}

// ---------------------------------------------------------------------------
// Error handling
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum AppError {
    Unauthorized,
    NotFound,
    BadRequest(String),
    SetupRequired,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        AppError::Internal(err)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "Unauthorized".to_string()),
            AppError::NotFound => (StatusCode::NOT_FOUND, "Not found".to_string()),
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
            AppError::SetupRequired => (
                StatusCode::FORBIDDEN,
                "Password not configured. Set up a password first.".to_string(),
            ),
            AppError::Internal(err) => {
                tracing::error!("Internal error: {:?}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            }
        };

        (status, Json(ErrorResponse { error: message })).into_response()
    }
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Maximum size of a single text flavor on a created entry (10 MiB).
const MAX_TEXT_FIELD_BYTES: usize = 10 * 1024 * 1024;

/// Reject an oversized text field before it is encrypted and indexed.
fn check_text_field_len(field: &str, value: Option<&str>) -> Result<(), AppError> {
    if let Some(value) = value {
        if value.len() > MAX_TEXT_FIELD_BYTES {
            return Err(AppError::BadRequest(format!(
                "{} exceeds the maximum size of {} bytes",
                field, MAX_TEXT_FIELD_BYTES
            )));
        }
    }
    Ok(())
}

/// Reject path ids that are not well-formed ULIDs.
fn validate_entry_id(id: &str) -> Result<(), AppError> {
    ulid::Ulid::from_string(id)
        .map(|_| ())
        .map_err(|_| AppError::BadRequest("Invalid entry id".to_string()))
}

// ---------------------------------------------------------------------------
// Auth helpers
// ---------------------------------------------------------------------------

/// Extract password from Bearer token and verify.
/// Password must be configured; if not, returns 403 (setup required).
fn ensure_authorized(state: &AppState, headers: &HeaderMap) -> Result<(), AppError> {
    let mut crypto = state.crypto.lock().unwrap();

    if !crypto.is_initialized() {
        return Err(AppError::SetupRequired);
    }

    let password = extract_bearer(headers).ok_or(AppError::Unauthorized)?;

    let ok = crypto
        .verify_and_unlock(password)
        .map_err(AppError::Internal)?;
    if !ok {
        return Err(AppError::Unauthorized);
    }

    Ok(())
}

/// Non-failing auth check: returns true only when password is configured,
/// a valid Bearer token is present, and the password verifies.
fn is_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let mut crypto = state.crypto.lock().unwrap();
    if !crypto.is_initialized() {
        return false;
    }
    let password = match extract_bearer(headers) {
        Some(p) => p,
        None => return false,
    };
    crypto.verify_and_unlock(password).unwrap_or(false)
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| {
            h.strip_prefix("Bearer ")
                .or_else(|| h.strip_prefix("bearer "))
        })
}

/// Get the DEK. Returns `Some` after `ensure_authorized` has succeeded.
fn get_dek(state: &AppState) -> Option<[u8; 32]> {
    let crypto = state.crypto.lock().unwrap();
    crypto.get_dek()
}

/// Mask text payloads on sensitive entries so the server never sends
/// the full secret over the wire. Shows the first and last four characters
/// with one mask character per hidden character.
fn mask_sensitive_entry(
    mut entry: copywraith_core::models::ClipboardEntry,
) -> copywraith_core::models::ClipboardEntry {
    if entry.sensitive {
        if let Some(plain) = entry.best_plain_text() {
            let masked = copywraith_core::content::mask_sensitive(&plain, 60);
            entry.text_content = Some(masked.clone());
            entry.flavors.text_plain = Some(masked);
        } else {
            entry.text_content = None;
            entry.flavors.text_plain = None;
        }

        entry.flavors.text_html = None;
        entry.flavors.text_rtf = None;
        entry.flavors.file_list = None;
    }
    entry
}

fn project_list_entry(
    entry: copywraith_core::models::ClipboardEntry,
    include_sensitive: bool,
) -> copywraith_core::models::ClipboardEntry {
    if include_sensitive {
        entry
    } else {
        mask_sensitive_entry(entry)
    }
}

/// Encrypt all existing unencrypted entries and blobs in place.
fn migrate_existing_data(state: &AppState, dek: &[u8; 32]) -> anyhow::Result<()> {
    state.storage.encrypt_all_entries(dek)?;
    state.storage.encrypt_all_blobs(dek)?;
    tracing::info!("Migrated existing data to encrypted storage");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::project_list_entry;
    use copywraith_core::models::ClipboardEntry;

    mod password_rules {
        use std::sync::{Arc, Mutex};

        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use tower::ServiceExt;

        use crate::crypto::CryptoState;
        use crate::storage::Storage;
        use crate::AppState;

        fn app() -> (tempfile::TempDir, axum::Router) {
            let dir = tempfile::tempdir().unwrap();
            let state = Arc::new(AppState {
                storage: Storage::new(dir.path()).unwrap(),
                crypto: Mutex::new(CryptoState::load(dir.path()).unwrap()),
            });
            (dir, super::super::router().with_state(state))
        }

        async fn post(
            app: &axum::Router,
            path: &str,
            bearer: Option<&str>,
            body: serde_json::Value,
        ) -> StatusCode {
            let mut request = Request::post(path).header(header::CONTENT_TYPE, "application/json");
            if let Some(password) = bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {password}"));
            }
            app.clone()
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap()
                .status()
        }

        #[tokio::test]
        async fn setup_rejects_passwords_that_cannot_travel_in_a_header() {
            let (_dir, app) = app();

            for password in ["Grüezi-2026", "password123 "] {
                let status = post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": password }),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{password:?}");
            }

            let status = post(
                &app,
                "/auth/setup",
                None,
                serde_json::json!({ "password": "correct horse" }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }

        #[tokio::test]
        async fn change_password_rejects_a_new_password_that_cannot_travel_in_a_header() {
            let (_dir, app) = app();
            let current = "correct horse";
            post(
                &app,
                "/auth/setup",
                None,
                serde_json::json!({ "password": current }),
            )
            .await;

            let status = post(
                &app,
                "/auth/change-password",
                Some(current),
                serde_json::json!({ "old_password": current, "new_password": "Grüezi-2026" }),
            )
            .await;

            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn blob_responses_only_inline_detected_images() {
        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use copywraith_core::models::{ClipboardFlavors, ContentType};
        use std::sync::Arc;
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::new(dir.path()).unwrap();
        let png_bytes = b"\x89PNG\r\n\x1a\nfixture image pixels".to_vec();
        let (image, _) = storage
            .create_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(&copywraith_core::content::bytes_to_base64(&png_bytes)),
                None,
                None,
                "blob-disposition-image",
                None,
            )
            .unwrap();
        let html_bytes = b"<html><script>alert(1)</script></html>".to_vec();
        let (file, _) = storage
            .create_entry(
                ContentType::File,
                &ClipboardFlavors::default(),
                Some(&copywraith_core::content::bytes_to_base64(&html_bytes)),
                None,
                None,
                "blob-disposition-file",
                None,
            )
            .unwrap();

        let mut crypto = crate::crypto::CryptoState::load(dir.path()).unwrap();
        crypto.setup_password("fixture-password").unwrap();
        let state = Arc::new(crate::AppState {
            storage,
            crypto: std::sync::Mutex::new(crypto),
        });
        let app = super::router().with_state(state);

        let get = |id: &str| {
            Request::get(format!("/entries/{id}/blob"))
                .header(header::AUTHORIZATION, "Bearer fixture-password")
                .body(Body::empty())
                .unwrap()
        };
        let response = app.clone().oneshot(get(&image.id)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(disposition.starts_with("inline;"), "{disposition}");
        assert!(disposition.contains(&image.id));

        let response = app.oneshot(get(&file.id)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/octet-stream")
        );
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(disposition.starts_with("attachment;"), "{disposition}");
        assert!(disposition.contains(&file.id));
    }

    #[test]
    fn list_projection_masks_sensitive_entries_unless_explicitly_requested() {
        let secret = "sk-example-sensitive-value".to_string();
        let mut entry = ClipboardEntry::new_text(secret.clone());
        entry.sensitive = true;

        let masked = project_list_entry(entry.clone(), false);
        // 26 characters: first four + 18 hidden + last four.
        assert_eq!(
            masked.text_content.as_deref(),
            Some("sk-e******************alue")
        );
        assert_eq!(
            masked.flavors.text_plain.as_deref(),
            Some("sk-e******************alue")
        );

        let full = project_list_entry(entry, true);
        assert_eq!(full.text_content.as_deref(), Some(secret.as_str()));
        assert_eq!(full.flavors.text_plain.as_deref(), Some(secret.as_str()));
    }
}
