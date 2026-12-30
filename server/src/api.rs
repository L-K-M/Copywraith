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

    let dek = crypto
        .get_dek()
        .ok_or_else(|| anyhow::anyhow!("DEK not available after setup"))?;
    drop(crypto); // release crypto lock before touching storage

    // Setup waits for the maintenance so a successful answer means existing
    // rows and blobs have been processed (unless a failure was logged).
    let _ = state.storage.claim_encryption_migration();
    if let Err(error) = state.storage.run_encryption_migration(&dek) {
        tracing::warn!(
            "Encryption migration hit an error; it will retry after the next start: {}",
            error
        );
    }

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
    let dek = {
        let mut crypto = state.crypto.lock().unwrap();
        if !crypto.is_initialized() {
            return Err(AppError::BadRequest("No password configured".to_string()));
        }

        let ok = crypto.verify_and_unlock(&req.password)?;
        if !ok {
            return Err(AppError::Unauthorized);
        }
        crypto.get_dek()
    };

    if let Some(dek) = dek {
        start_encryption_migration(&state, dek);
    }

    Ok(StatusCode::OK)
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
    ensure_authorized(&state, &headers)?;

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
    ensure_authorized(&state, &headers)?;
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
    ensure_authorized(&state, &headers)?;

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
                unreadable: false,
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
    ensure_authorized(&state, &headers)?;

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

    let (entries, total) = state.storage.list_entries_checked(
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
        .map(|listed| {
            let blob_url = listed
                .entry
                .blob_hash
                .as_ref()
                .map(|_| format!("/api/entries/{}/blob", listed.entry.id));
            EntryResponse {
                blob_url,
                entry: project_list_entry(listed.entry, params.include_sensitive),
                unreadable: listed.unreadable,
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
    ensure_authorized(&state, &headers)?;
    validate_entry_id(&id)?;

    let dek = get_dek(&state);
    let listed = state
        .storage
        .get_entry_checked(&id, dek.as_ref())?
        .ok_or(AppError::NotFound)?;

    let blob_url = listed
        .entry
        .blob_hash
        .as_ref()
        .map(|_| format!("/api/entries/{}/blob", listed.entry.id));

    Ok(Json(EntryResponse {
        blob_url,
        entry: mask_sensitive_entry(listed.entry),
        unreadable: listed.unreadable,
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
    ensure_authorized(&state, &headers)?;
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
        unreadable: false,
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
    ensure_authorized(&state, &headers)?;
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
    ensure_authorized(&state, &headers)?;
    validate_entry_id(&id)?;

    let dek = get_dek(&state);
    let entry = state
        .storage
        .get_entry(&id, dek.as_ref())?
        .ok_or(AppError::NotFound)?;

    let hash = entry.blob_hash.ok_or(AppError::NotFound)?;
    let raw_data = state.storage.get_blob(&hash)?.ok_or(AppError::NotFound)?;

    // Decrypt blob if encryption is active. A plaintext blob written before
    // the envelope-magic check existed can start with the same `ENCB` bytes;
    // its stored content hash matches the raw bytes, while a corrupted or
    // tampered ciphertext does not.
    let data = if let Some(ref dek) = dek {
        match crypto::decrypt_blob(dek, &raw_data) {
            Ok(data) => data,
            Err(_) if copywraith_core::content::hash_bytes(&raw_data) == hash => raw_data,
            Err(error) => return Err(error.into()),
        }
    } else {
        raw_data
    };

    let content_type = match entry.content_type {
        ContentType::Image => {
            let format = copywraith_core::content::detect_image_format(&data);
            match format {
                Some("png") => "image/png",
                Some("jpeg") => "image/jpeg",
                Some("gif") => "image/gif",
                Some("webp") => "image/webp",
                _ => "application/octet-stream",
            }
        }
        _ => "application/octet-stream",
    };

    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, content_type)],
        data,
    )
        .into_response())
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

/// Start the one automatic encryption-maintenance run for this process on its
/// own thread. Requests continue while rows are migrated in batches and blobs
/// are scanned; only database lock contention can delay them.
fn start_encryption_migration(state: &Arc<AppState>, dek: [u8; 32]) {
    if !state.storage.claim_encryption_migration() {
        return;
    }
    let state_for_thread = state.clone();
    std::thread::spawn(move || {
        if let Err(error) = state_for_thread.storage.run_encryption_migration(&dek) {
            tracing::warn!(
                "Encryption migration hit an error; it will retry after the next start: {}",
                error
            );
        }
    });
}

/// Extract password from Bearer token and verify.
/// Password must be configured; if not, returns 403 (setup required).
fn ensure_authorized(state: &Arc<AppState>, headers: &HeaderMap) -> Result<(), AppError> {
    let dek = {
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

        crypto
            .get_dek()
            .ok_or_else(|| anyhow::anyhow!("DEK unavailable after authorization"))?
    };

    // Existing servers without done markers get their plaintext remnants
    // cleaned up in a background thread; this request keeps serving and only
    // waits for one database batch or the VACUUM if they contend for the lock.
    start_encryption_migration(state, dek);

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
        async fn setup_encrypts_existing_plaintext_rows_and_blobs() {
            use copywraith_core::content::bytes_to_base64;
            use copywraith_core::models::{ClipboardFlavors, ContentType};

            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::new(dir.path()).unwrap();
            let text = "plain legacy clipboard text";
            let flavors = ClipboardFlavors {
                text_plain: Some(text.to_string()),
                ..Default::default()
            };
            let (entry, _) = storage
                .create_entry(
                    ContentType::Text,
                    &flavors,
                    None,
                    None,
                    None,
                    "plain-text-hash",
                    None,
                )
                .unwrap();
            let blob_bytes = b"plain legacy blob";
            storage
                .create_entry(
                    ContentType::Image,
                    &ClipboardFlavors::default(),
                    Some(&bytes_to_base64(blob_bytes)),
                    None,
                    None,
                    "plain-blob-hash",
                    None,
                )
                .unwrap();
            let blob_hash = storage
                .get_entry(
                    &storage
                        .list_entries(
                            10,
                            0,
                            None,
                            None,
                            Some(ContentType::Image),
                            false,
                            None,
                            None,
                        )
                        .unwrap()
                        .0[0]
                        .id,
                    None,
                )
                .unwrap()
                .unwrap()
                .blob_hash
                .unwrap();
            let state = Arc::new(AppState {
                storage,
                crypto: Mutex::new(CryptoState::load(dir.path()).unwrap()),
            });
            let app = super::super::router().with_state(state.clone());

            let status = post(
                &app,
                "/auth/setup",
                None,
                serde_json::json!({ "password": "correct horse" }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(state.storage.encryption_migration_complete());

            let conn = rusqlite::Connection::open(dir.path().join("copywraith.db")).unwrap();
            let stored_text: String = conn
                .query_row(
                    "SELECT text_content FROM entries WHERE id = ?1",
                    rusqlite::params![entry.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(stored_text.starts_with("ENC:1:"));
            assert_ne!(stored_text, text);
            let stored_blob = std::fs::read(dir.path().join("blobs").join(&blob_hash)).unwrap();
            assert!(stored_blob.starts_with(b"ENCB"));

            let dek = state.crypto.lock().unwrap().get_dek().unwrap();
            assert_eq!(
                crate::crypto::decrypt_text(&dek, &stored_text).unwrap(),
                text
            );
            assert_eq!(
                crate::crypto::decrypt_blob(&dek, &stored_blob).unwrap(),
                blob_bytes
            );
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
    async fn an_existing_encrypted_server_cleans_plaintext_after_the_first_authorized_request() {
        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use tower::ServiceExt;

        use copywraith_core::content::hash_bytes;
        use copywraith_core::models::{ClipboardFlavors, ContentType};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::new(dir.path()).unwrap();
        let mut crypto = crate::crypto::CryptoState::load(dir.path()).unwrap();
        crypto.setup_password("fixture-password").unwrap();
        let dek = crypto.get_dek().unwrap();
        let marker = "old-server-cleartext-marker-ABCDEFGHIJKLMNOPQRSTUV";
        let flavors = ClipboardFlavors {
            text_plain: Some(marker.to_string()),
            ..Default::default()
        };
        let (entry, _) = storage
            .create_entry(
                ContentType::Text,
                &flavors,
                None,
                None,
                None,
                &hash_bytes(marker.as_bytes()),
                None,
            )
            .unwrap();
        // Old server migration encrypted rows in place without VACUUM and
        // without the new version markers.
        storage.encrypt_all_entries(&dek).unwrap();
        let contains_marker = |dir: &std::path::Path| {
            ["copywraith.db", "copywraith.db-wal", "copywraith.db-shm"]
                .into_iter()
                .any(|name| {
                    std::fs::read(dir.join(name)).is_ok_and(|bytes| {
                        bytes
                            .windows(marker.len())
                            .any(|window| window == marker.as_bytes())
                    })
                })
        };
        assert!(contains_marker(dir.path()));
        assert!(storage.encryption_migration_needed());

        let state = Arc::new(crate::AppState {
            storage,
            crypto: std::sync::Mutex::new(crypto),
        });
        let app = super::router().with_state(state.clone());
        let response = app
            .oneshot(
                Request::get("/entries")
                    .header(header::AUTHORIZATION, "Bearer fixture-password")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        for _ in 0..200 {
            if state.storage.encryption_migration_complete() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(state.storage.encryption_migration_complete());
        assert!(!contains_marker(dir.path()));
        let stored = state
            .storage
            .get_entry(&entry.id, Some(&dek))
            .unwrap()
            .unwrap();
        assert_eq!(stored.text_content.as_deref(), Some(marker));
    }

    #[tokio::test]
    async fn legacy_plaintext_blob_with_envelope_magic_is_served_instead_of_failing() {
        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use tower::ServiceExt;

        use copywraith_core::models::{ClipboardFlavors, ContentType};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::new(dir.path()).unwrap();
        let blob_bytes = b"ENCB literal legacy blob bytes".to_vec();
        let (image_entry, _) = storage
            .create_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(&copywraith_core::content::bytes_to_base64(&blob_bytes)),
                None,
                None,
                "legacy-envelope-image",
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

        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/entries/{}/blob", image_entry.id))
                    .header(header::AUTHORIZATION, "Bearer fixture-password")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), blob_bytes.as_slice());
    }

    #[tokio::test]
    async fn list_marks_an_unreadable_entry_and_omits_the_field_otherwise() {
        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use tower::ServiceExt;

        use copywraith_core::models::{ClipboardFlavors, ContentType};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::new(dir.path()).unwrap();
        let mut crypto = crate::crypto::CryptoState::load(dir.path()).unwrap();
        crypto.setup_password("fixture-password").unwrap();
        let dek = crypto.get_dek().unwrap();
        let flavors = ClipboardFlavors {
            text_plain: Some("readable text".into()),
            ..Default::default()
        };
        let (good, _) = storage
            .create_entry(
                ContentType::Text,
                &flavors,
                None,
                None,
                None,
                "good-hash",
                Some(&dek),
            )
            .unwrap();
        let (bad, _) = storage
            .create_entry(
                ContentType::Text,
                &flavors,
                None,
                None,
                None,
                "bad-hash",
                Some(&dek),
            )
            .unwrap();
        let bad_ciphertext = format!(
            "ENC:1:{}",
            copywraith_core::content::bytes_to_base64(&[0u8; 64])
        );
        rusqlite::Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .execute(
                "UPDATE entries SET text_content = ?1, text_plain = ?1 WHERE id = ?2",
                rusqlite::params![bad_ciphertext, bad.id],
            )
            .unwrap();

        let state = Arc::new(crate::AppState {
            storage,
            crypto: std::sync::Mutex::new(crypto),
        });
        let app = super::router().with_state(state);
        let response = app
            .clone()
            .oneshot(
                Request::get("/entries")
                    .header(header::AUTHORIZATION, "Bearer fixture-password")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let entries = json["entries"].as_array().unwrap();
        let bad_json = entries.iter().find(|entry| entry["id"] == bad.id).unwrap();
        assert_eq!(bad_json["unreadable"], true);
        assert!(bad_json.get("text_content").is_none());
        let good_json = entries.iter().find(|entry| entry["id"] == good.id).unwrap();
        assert!(good_json.get("unreadable").is_none());

        let response = app
            .oneshot(
                Request::get(format!("/entries/{}", bad.id))
                    .header(header::AUTHORIZATION, "Bearer fixture-password")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["unreadable"], true);
        assert!(json.get("text_content").is_none());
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
