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
use copywraith_core::sync_protocol::*;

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
        .route("/sync", get(sync_info))
        .route("/sync/{server_id}/heads/{hash}", get(sync_head))
        .route("/sync/{server_id}/changes", get(sync_changes))
        .route("/sync/{server_id}/operations", post(sync_mutation))
        .route("/sync/{server_id}/entries/{id}/blob", get(sync_blob))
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
    validate_password(&req.password, "Password")?;

    let _auth_op = state.auth_op.lock().await;

    {
        let crypto = state.crypto.lock().unwrap();
        if crypto.is_initialized() {
            return Err(AppError::BadRequest(
                "Password already configured".to_string(),
            ));
        }
    }

    let password = req.password.clone();
    let permit = state
        .password_checks
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Password limiter closed: {e}")))?;
    let material = tokio::task::spawn_blocking(move || {
        let result = crypto::create_auth_material(&password);
        drop(permit);
        result
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!("Password derivation task failed: {e}")))??;
    let (config, dek) = material;

    {
        let mut crypto = state.crypto.lock().unwrap();
        crypto.install_setup(&req.password, config, dek)?;
    }

    // Setup waits for maintenance so a successful answer means existing rows
    // and blobs have been processed (unless a failure was logged).
    let _ = state.storage.claim_encryption_migration();
    let state_for_migration = state.clone();
    let migration = tokio::task::spawn_blocking(move || {
        state_for_migration.storage.run_encryption_migration(&dek)
    })
    .await;
    match migration {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                "Encryption migration hit an error; it will retry after the next start: {}",
                error
            )
        }
        Err(error) => tracing::warn!("Encryption migration task failed: {}", error),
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
    // Refuse oversized bodies before hashing a password; an Authorization
    // header cannot carry anything near this size anyway.
    if req.password.len() > MAX_UNLOCK_PASSWORD_BYTES {
        return Err(AppError::BadRequest("Password is too long".to_string()));
    }
    // finish_derived_verify rejects a derivation started before a concurrent
    // password change, so unlock does not need the password-change lock and
    // wrong passwords cannot queue in front of a password change.
    let dek = match check_password(&state, &req.password).await? {
        AuthOutcome::Uninitialized => {
            return Err(AppError::BadRequest("No password configured".to_string()))
        }
        AuthOutcome::WrongPassword => return Err(AppError::Unauthorized),
        AuthOutcome::Authorized(dek) => dek,
    };

    start_encryption_migration(&state, dek);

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
    let _auth_op = state.auth_op.lock().await;

    let bearer = extract_bearer(&headers)
        .ok_or(AppError::Unauthorized)?
        .to_string();
    let dek = match check_password(&state, &bearer).await? {
        AuthOutcome::Uninitialized => return Err(AppError::SetupRequired),
        AuthOutcome::WrongPassword => return Err(AppError::Unauthorized),
        AuthOutcome::Authorized(dek) => dek,
    };

    validate_password(&req.new_password, "New password")?;
    if req.old_password != bearer {
        return Err(AppError::BadRequest(
            "Old password is incorrect".to_string(),
        ));
    }

    let config_snapshot = state
        .crypto
        .lock()
        .unwrap()
        .auth_config_snapshot()
        .ok_or_else(|| anyhow::anyhow!("No password configured"))?;

    let new_password = req.new_password.clone();
    let permit = state
        .password_checks
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Password limiter closed: {e}")))?;
    let new_config = tokio::task::spawn_blocking(move || {
        let result = crypto::rewrap_auth_config(&dek, &new_password);
        drop(permit);
        result
    })
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!("Password derivation task failed: {e}")))??;

    {
        let mut crypto = state.crypto.lock().unwrap();
        if crypto.auth_config_snapshot().as_ref() != Some(&config_snapshot) {
            return Err(AppError::Unauthorized);
        }
        crypto.install_changed_password(&req.new_password, new_config, dek)?;
    }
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
    authenticate_request(&state, &headers).await?;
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
    // Only include entry count when the caller is authenticated. Password
    // verification runs on a blocking worker, never under the crypto lock.
    let entries_count = if is_authorized_async(&state, &headers).await {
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
    let dek = authorize_data(&state, &headers).await?;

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

    if !copywraith_core::content::is_valid_hash(&req.content_hash) {
        return Err(AppError::BadRequest(
            "content_hash must be a 64-character SHA-256 hex digest".to_string(),
        ));
    }
    let blob_bytes = match req.blob_base64.as_deref() {
        Some(encoded) => Some(
            copywraith_core::content::base64_to_bytes(encoded)
                .map_err(|_| AppError::BadRequest("Invalid base64 blob".to_string()))?,
        ),
        None => None,
    };
    let flavors = req
        .flavors
        .clone()
        .unwrap_or_else(ClipboardFlavors::default)
        .merge_legacy(req.content_type, req.text_content.as_deref());
    let blob_hash = blob_bytes
        .as_deref()
        .map(copywraith_core::content::hash_bytes);
    let expected_hash = flavors.payload_hash(req.content_type, blob_hash.as_deref());
    // Always index by canonical identity, even when an older device
    // supplies the v1 digest for a single HTML, RTF or file-list clip.
    let legacy = flavors.legacy_rich_hash(req.content_type, blob_hash.as_deref());
    let mut identity = &expected_hash;
    if req.content_hash != expected_hash && legacy.as_ref() != Some(&req.content_hash) {
        // A device that no longer has a picture or file can still push a star
        // change for the entry already on the server. Text payloads always
        // carry their content, so a mismatched text hash stays an error.
        let missing_blob_on_blob_type = blob_bytes.is_none()
            && matches!(req.content_type, ContentType::Image | ContentType::File);
        if !(missing_blob_on_blob_type
            && state
                .storage
                .has_blob_entry(&req.content_hash, req.content_type)?)
        {
            return Err(AppError::BadRequest(
                "content_hash does not match the uploaded payload".to_string(),
            ));
        }
        identity = &req.content_hash;
    }

    let (entry, created) = state.storage.create_entry(
        req.content_type,
        &flavors,
        req.blob_base64.as_deref(),
        req.source_app.as_deref(),
        req.starred,
        identity,
        Some(&dek),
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
    let dek = authorize_data(&state, &headers).await?;

    if params.before_id.is_some() && params.before_updated_at.is_none() {
        return Err(AppError::BadRequest(
            "before_id requires before_updated_at".to_string(),
        ));
    }
    let normalized_cursor = params
        .before_updated_at
        .as_deref()
        .map(normalize_cursor_timestamp)
        .transpose()?;
    if let Some(id) = params.before_id.as_deref() {
        ulid::Ulid::from_string(id)
            .map_err(|_| AppError::BadRequest("Invalid before_id".to_string()))?;
    }
    let search = params
        .search
        .as_deref()
        .map(str::trim)
        .filter(|term| !term.is_empty());

    let limit = copywraith_core::api_types::clamp_limit(params.limit);
    let before_updated_at = normalized_cursor.as_deref();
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
        search,
        Some(&dek),
    )?;

    let has_more = (effective_offset as u64 + limit as u64) < total;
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
    let dek = authorize_data(&state, &headers).await?;
    validate_entry_id(&id)?;

    let listed = state
        .storage
        .get_entry_checked(&id, Some(&dek))?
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
    let dek = authorize_data(&state, &headers).await?;
    validate_entry_id(&id)?;

    if let Some(starred) = req.starred {
        state.storage.update_entry_starred(&id, starred)?;
    }

    let entry = state
        .storage
        .get_entry(&id, Some(&dek))?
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
    let _dek = authorize_data(&state, &headers).await?;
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
    let dek = authorize_data(&state, &headers).await?;
    validate_entry_id(&id)?;

    let entry = state
        .storage
        .get_entry(&id, Some(&dek))?
        .ok_or(AppError::NotFound)?;

    let hash = entry.blob_hash.ok_or(AppError::NotFound)?;
    let raw_data = state.storage.get_blob(&hash)?.ok_or(AppError::NotFound)?;

    // Decrypt the blob. A plaintext blob written before the envelope-magic
    // check existed can start with the same `ENCB` bytes; its stored content
    // hash matches the raw bytes, while a corrupted or tampered ciphertext
    // does not.
    let data = match crypto::decrypt_blob(&dek, &raw_data) {
        Ok(data) => data,
        Err(_) if copywraith_core::content::hash_bytes(&raw_data) == hash => raw_data,
        Err(error) => return Err(error.into()),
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
// Native replication is separate from presentation CRUD: tombstones have no payload.
async fn sync_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<SyncInfo>, AppError> {
    let dek = authorize_data(&state, &headers).await?;
    state.storage.prepare_sync_identities(&dek)?;
    Ok(Json(state.storage.sync_info()?))
}

fn ensure_sync_server(state: &AppState, expected: &str) -> Result<(), AppError> {
    if state.storage.sync_info()?.server_id != expected {
        return Err(AppError::Protocol(SyncProtocolError::ServerMismatch));
    }
    Ok(())
}

async fn sync_head(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((server_id, hash)): Path<(String, String)>,
) -> Result<Json<SyncHead>, AppError> {
    let dek = authorize_data(&state, &headers).await?;
    state.storage.prepare_sync_identities(&dek)?;
    ensure_sync_server(&state, &server_id)?;
    if !copywraith_core::content::is_valid_hash(&hash) {
        return Err(AppError::BadRequest("Invalid content hash".into()));
    }
    Ok(Json(state.storage.sync_head(&hash)?))
}

#[derive(Deserialize)]
struct ChangesQuery {
    #[serde(default)]
    cursor: u64,
    #[serde(default = "sync_page_size")]
    limit: u32,
}

fn sync_page_size() -> u32 {
    SYNC_PAGE_SIZE
}

async fn sync_changes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Query(query): Query<ChangesQuery>,
) -> Result<Json<SyncChanges>, AppError> {
    let dek = authorize_data(&state, &headers).await?;
    state.storage.prepare_sync_identities(&dek)?;
    ensure_sync_server(&state, &server_id)?;
    Ok(Json(state.storage.sync_changes(
        &server_id,
        query.cursor,
        query.limit,
        &dek,
    )?))
}

fn validate_operation_id(id: &str) -> Result<(), AppError> {
    const MAX_OPERATION_ID_BYTES: usize = 128;
    if id.is_empty()
        || id.len() > MAX_OPERATION_ID_BYTES
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
    {
        return Err(AppError::BadRequest("Invalid operation ID".into()));
    }
    Ok(())
}

async fn sync_mutation(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(request): Json<SyncMutation>,
) -> Result<Json<SyncReceipt>, AppError> {
    let dek = authorize_data(&state, &headers).await?;
    state.storage.prepare_sync_identities(&dek)?;
    ensure_sync_server(&state, &server_id)?;
    if request.server_id != server_id {
        return Err(AppError::Protocol(SyncProtocolError::ServerMismatch));
    }
    validate_operation_id(&request.operation_id)?;
    match &request.action {
        SyncAction::Create { expected, payload } => {
            if let Some(expected) = expected {
                validate_entry_id(&expected.id)?;
            }
            check_text_field_len("text_content", payload.text_content.as_deref())?;
            let flavors = payload
                .flavors
                .clone()
                .unwrap_or_default()
                .merge_legacy(payload.content_type, payload.text_content.as_deref());
            check_text_field_len("text_plain", flavors.text_plain.as_deref())?;
            check_text_field_len("text_html", flavors.text_html.as_deref())?;
            check_text_field_len("text_rtf", flavors.text_rtf.as_deref())?;
            let blob = payload
                .blob_base64
                .as_deref()
                .map(copywraith_core::content::base64_to_bytes)
                .transpose()
                .map_err(|_| AppError::BadRequest("Invalid blob encoding".into()))?;
            let blob_hash = blob.as_deref().map(copywraith_core::content::hash_bytes);
            if flavors.payload_hash(payload.content_type, blob_hash.as_deref())
                != payload.content_hash
            {
                return Err(AppError::BadRequest(
                    "Content hash does not match its payload".into(),
                ));
            }
            if payload.content_type == ContentType::Image && blob.is_none() {
                return Err(AppError::BadRequest("Image payload is required".into()));
            }
        }
        SyncAction::Star { generation_id, .. } => validate_entry_id(generation_id)?,
        SyncAction::Delete {
            target: DeleteTarget::Generation { id },
        } => validate_entry_id(id)?,
        SyncAction::Delete {
            target: DeleteTarget::Create { operation_id },
        } => validate_operation_id(operation_id)?,
    }
    Ok(Json(state.storage.apply_sync_mutation(&request, &dek)?))
}

async fn sync_blob(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((server_id, id)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let dek = authorize_data(&state, &headers).await?;
    state.storage.prepare_sync_identities(&dek)?;
    ensure_sync_server(&state, &server_id)?;
    get_blob(State(state), headers, Path(id)).await
}

// ---------------------------------------------------------------------------
// Error handling
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum AppError {
    Unauthorized,
    NotFound,
    BadRequest(String),
    Protocol(SyncProtocolError),
    SetupRequired,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        match err.downcast::<SyncProtocolError>() {
            Ok(protocol) => AppError::Protocol(protocol),
            Err(error) => AppError::Internal(error),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            AppError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                SyncErrorCode::Unauthorized,
                "Unauthorized".to_string(),
            ),
            AppError::NotFound => (
                StatusCode::NOT_FOUND,
                SyncErrorCode::NotFound,
                "Not found".to_string(),
            ),
            AppError::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, SyncErrorCode::InvalidRequest, msg)
            }
            AppError::Protocol(error) => {
                let code = match error {
                    SyncProtocolError::ServerMismatch => SyncErrorCode::ServerMismatch,
                    SyncProtocolError::OperationReuse => SyncErrorCode::OperationReuse,
                    SyncProtocolError::WrongOperationKind => SyncErrorCode::WrongOperationKind,
                    SyncProtocolError::LegacyRecreation => SyncErrorCode::LegacyRecreation,
                    SyncProtocolError::InvalidCursor => SyncErrorCode::InvalidCursor,
                };
                let status = if code == SyncErrorCode::WrongOperationKind {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::CONFLICT
                };
                (status, code, error.to_string())
            }
            AppError::SetupRequired => (
                StatusCode::FORBIDDEN,
                SyncErrorCode::SetupRequired,
                "Password not configured. Set up a password first.".to_string(),
            ),
            AppError::Internal(err) => {
                tracing::error!("Internal error: {:?}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    SyncErrorCode::Internal,
                    "Internal server error".to_string(),
                )
            }
        };

        (
            status,
            Json(SyncErrorResponse {
                code,
                error: message,
            }),
        )
            .into_response()
    }
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Maximum size of a single text flavor on a created entry (10 MiB).
const MAX_TEXT_FIELD_BYTES: usize = 10 * 1024 * 1024;

const MIN_PASSWORD_BYTES: usize = 8;
const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_UNLOCK_PASSWORD_BYTES: usize = 8 * 1024;

/// Validate a new password before spending Argon2id memory on it.
fn validate_password(password: &str, label: &str) -> Result<(), AppError> {
    if password.len() < MIN_PASSWORD_BYTES {
        return Err(AppError::BadRequest(format!(
            "{label} must be at least {MIN_PASSWORD_BYTES} characters"
        )));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(AppError::BadRequest(format!(
            "{label} must be at most {MAX_PASSWORD_BYTES} bytes"
        )));
    }
    if let Some(problem) = bearer_password_problem(password) {
        return Err(AppError::BadRequest(problem.to_string()));
    }
    Ok(())
}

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

/// Accept any RFC 3339 cursor timestamp and normalize it to the format stored
/// in SQLite (`+00:00`), so cursors taken from JSON (`Z`) compare correctly.
fn normalize_cursor_timestamp(value: &str) -> Result<String, AppError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&chrono::Utc).to_rfc3339())
        .map_err(|_| AppError::BadRequest("Invalid before_updated_at timestamp".to_string()))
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

enum AuthOutcome {
    Uninitialized,
    WrongPassword,
    Authorized([u8; 32]),
}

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

/// Check a password against the current auth config. The expensive Argon2id
/// derivation runs on a bounded blocking worker, never on an async worker and
/// never while holding the crypto mutex.
async fn check_password(state: &Arc<AppState>, password: &str) -> Result<AuthOutcome, AppError> {
    let plan = { state.crypto.lock().unwrap().plan_verify(password) };
    let crypto::VerifyPlan::Derive { .. } = plan else {
        return Ok(match plan {
            crypto::VerifyPlan::Uninitialized => AuthOutcome::Uninitialized,
            crypto::VerifyPlan::Verified { dek } => AuthOutcome::Authorized(dek),
            crypto::VerifyPlan::Derive { .. } => unreachable!(),
        });
    };

    let permit = state
        .password_checks
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Password limiter closed: {e}")))?;

    // Another request may have filled the cache while this one waited for a
    // permit. Check again before paying for Argon2id.
    let plan = { state.crypto.lock().unwrap().plan_verify(password) };
    match plan {
        crypto::VerifyPlan::Uninitialized => Ok(AuthOutcome::Uninitialized),
        crypto::VerifyPlan::Verified { dek } => Ok(AuthOutcome::Authorized(dek)),
        crypto::VerifyPlan::Derive { config, generation } => {
            let config_for_task = config.clone();
            let password_owned = password.to_string();
            let (derived, permit) = tokio::task::spawn_blocking(move || {
                // Keep the permit inside the blocking task so cancelling the
                // request future cannot free a slot while Argon2id is still
                // running in the worker.
                let derived = crypto::verify_password(&config_for_task, &password_owned);
                (derived, permit)
            })
            .await
            .map_err(|e| {
                AppError::Internal(anyhow::anyhow!("Password verification task failed: {e}"))
            })?;

            match derived? {
                None => Ok(AuthOutcome::WrongPassword),
                Some(dek) => {
                    let accepted = {
                        state
                            .crypto
                            .lock()
                            .unwrap()
                            .finish_derived_verify(&config, generation, password, dek)
                    };
                    // Keep the permit until the cache is filled so the next
                    // waiter re-checks plan_verify after seeing the new cache.
                    drop(permit);
                    if accepted {
                        Ok(AuthOutcome::Authorized(dek))
                    } else {
                        Ok(AuthOutcome::WrongPassword)
                    }
                }
            }
        }
    }
}

/// Authenticate a bearer request and return the per-request key snapshot.
async fn authenticate_request(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<[u8; 32], AppError> {
    let password = extract_bearer(headers).ok_or(AppError::Unauthorized)?;
    match check_password(state, password).await? {
        AuthOutcome::Uninitialized => Err(AppError::SetupRequired),
        AuthOutcome::WrongPassword => Err(AppError::Unauthorized),
        AuthOutcome::Authorized(dek) => Ok(dek),
    }
}

/// Authenticate a data request, kick off the once-per-process maintenance
/// thread if needed, and return the key snapshot for this request.
async fn authorize_data(state: &Arc<AppState>, headers: &HeaderMap) -> Result<[u8; 32], AppError> {
    let dek = authenticate_request(state, headers).await?;
    start_encryption_migration(state, dek);
    Ok(dek)
}

/// Non-failing auth check for the health endpoint.
async fn is_authorized_async(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    let Some(password) = extract_bearer(headers) else {
        return false;
    };
    matches!(
        check_password(state, password).await,
        Ok(AuthOutcome::Authorized(_))
    )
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
            let state = Arc::new(AppState::new(
                Storage::new(dir.path()).unwrap(),
                Mutex::new(CryptoState::load(dir.path()).unwrap()),
            ));
            (dir, super::super::router().with_state(state))
        }

        async fn send_json(
            app: &axum::Router,
            path: &str,
            bearer: Option<&str>,
            body: serde_json::Value,
        ) -> (StatusCode, serde_json::Value) {
            let mut request = Request::post(path).header(header::CONTENT_TYPE, "application/json");
            if let Some(password) = bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {password}"));
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            )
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
            let state = Arc::new(AppState::new(
                storage,
                Mutex::new(CryptoState::load(dir.path()).unwrap()),
            ));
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

        fn app_with_state() -> (tempfile::TempDir, axum::Router, Arc<AppState>) {
            let dir = tempfile::tempdir().unwrap();
            let state = Arc::new(AppState::new(
                Storage::new(dir.path()).unwrap(),
                Mutex::new(CryptoState::load(dir.path()).unwrap()),
            ));
            let app = super::super::router().with_state(state.clone());
            (dir, app, state)
        }

        #[tokio::test]
        async fn wrong_old_password_is_a_bad_request_and_new_password_takes_effect() {
            let (_dir, app, _state) = app_with_state();
            let current = "correct horse";
            let next = "battery staple";
            assert_eq!(
                post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": current }),
                )
                .await,
                StatusCode::OK
            );

            let wrong_old = post(
                &app,
                "/auth/change-password",
                Some(current),
                serde_json::json!({ "old_password": "not the old password", "new_password": next }),
            )
            .await;
            assert_eq!(wrong_old, StatusCode::BAD_REQUEST);

            let changed = post(
                &app,
                "/auth/change-password",
                Some(current),
                serde_json::json!({ "old_password": current, "new_password": next }),
            )
            .await;
            assert_eq!(changed, StatusCode::OK);

            let with_old = app
                .clone()
                .oneshot(
                    Request::get("/entries")
                        .header(header::AUTHORIZATION, format!("Bearer {current}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status();
            assert_eq!(with_old, StatusCode::UNAUTHORIZED);

            let with_new = app
                .oneshot(
                    Request::get("/entries")
                        .header(header::AUTHORIZATION, format!("Bearer {next}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status();
            assert_eq!(with_new, StatusCode::OK);
        }

        #[tokio::test]
        async fn passwords_have_a_maximum_length() {
            let (_dir, app, _state) = app_with_state();
            let huge = "a".repeat(super::super::MAX_PASSWORD_BYTES + 1);
            let status = post(
                &app,
                "/auth/setup",
                None,
                serde_json::json!({ "password": huge }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }

        #[tokio::test]
        async fn lock_after_authorization_does_not_make_the_request_write_plaintext() {
            use copywraith_core::models::{ClipboardFlavors, ContentType};

            let (dir, app, state) = app_with_state();
            let current = "correct horse";
            assert_eq!(
                post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": current }),
                )
                .await,
                StatusCode::OK
            );

            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                header::AUTHORIZATION,
                format!("Bearer {current}").parse().unwrap(),
            );
            let dek = super::super::authorize_data(&state, &headers)
                .await
                .unwrap();

            // Simulate /auth/lock winning the race after authorization.
            {
                let mut crypto = state.crypto.lock().unwrap();
                crypto.lock();
                assert!(crypto.get_dek().is_none());
            }

            let flavors = ClipboardFlavors {
                text_plain: Some("written after lock".to_string()),
                ..Default::default()
            };
            let (entry, _) = state
                .storage
                .create_entry(
                    ContentType::Text,
                    &flavors,
                    None,
                    None,
                    None,
                    "lock-race-hash",
                    Some(&dek),
                )
                .unwrap();
            let raw: String = rusqlite::Connection::open(dir.path().join("copywraith.db"))
                .unwrap()
                .query_row(
                    "SELECT text_content FROM entries WHERE id = ?1",
                    rusqlite::params![entry.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(raw.starts_with("ENC:1:"));
            assert_eq!(
                crate::crypto::decrypt_text(&dek, &raw).unwrap(),
                "written after lock"
            );
        }

        #[tokio::test]
        async fn a_wrong_password_check_does_not_block_status_requests() {
            let (_dir, app, state) = app_with_state();
            let current = "correct horse";
            assert_eq!(
                post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": current }),
                )
                .await,
                StatusCode::OK
            );

            // Hold both derivation permits so the unlock request parks on the
            // limiter before it can touch any key or cache state.
            let permit_one = state.password_checks.clone().acquire_owned().await.unwrap();
            let permit_two = state.password_checks.clone().acquire_owned().await.unwrap();

            let wrong_app = app.clone();
            let wrong = tokio::spawn(async move {
                wrong_app
                    .oneshot(
                        Request::post("/auth/unlock")
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(
                                serde_json::json!({ "password": "wrong password" }).to_string(),
                            ))
                            .unwrap(),
                    )
                    .await
                    .unwrap()
                    .status()
            });
            tokio::task::yield_now().await;

            // No clock: status must finish while both permits are still held
            // and the unlock request is waiting.
            let status = app
                .oneshot(Request::get("/auth/status").body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status();
            assert_eq!(status, StatusCode::OK);

            drop(permit_one);
            drop(permit_two);
            assert_eq!(wrong.await.unwrap(), StatusCode::UNAUTHORIZED);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn requests_waiting_for_a_permit_recheck_the_password_cache() {
            let unique_password = "permit recheck unique 4830";
            let (_dir, app, state) = app_with_state();
            assert_eq!(
                post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": unique_password }),
                )
                .await,
                StatusCode::OK
            );
            // Drop the unlocked cache so the first request must derive.
            state.crypto.lock().unwrap().lock();

            let permit_one = state.password_checks.clone().acquire_owned().await.unwrap();
            let permit_two = state.password_checks.clone().acquire_owned().await.unwrap();

            let mut tasks = Vec::new();
            for _ in 0..5 {
                let app = app.clone();
                let bearer = unique_password.to_string();
                tasks.push(tokio::spawn(async move {
                    app.oneshot(
                        Request::get("/entries")
                            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap()
                    .status()
                }));
            }
            tokio::task::yield_now().await;

            // Release one permit. The requests then take turns on that permit;
            // only the first should derive, the rest should find the cache.
            drop(permit_one);
            for task in tasks {
                assert_eq!(task.await.unwrap(), StatusCode::OK);
            }
            let derivations = crate::crypto::verify_password_stats(unique_password).calls;
            assert_eq!(derivations, 1, "only one derivation should fill the cache");
            drop(permit_two);
        }

        #[tokio::test]
        async fn cancelled_password_checks_keep_their_permits_until_the_derivation_finishes() {
            let (_dir, app, _state) = app_with_state();
            let current = "correct horse";
            assert_eq!(
                post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": current }),
                )
                .await,
                StatusCode::OK
            );
            let wrong = "wrong concurrent password 9191";
            for _ in 0..10 {
                let request = app.clone().oneshot(
                    Request::post("/auth/unlock")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({ "password": wrong }).to_string(),
                        ))
                        .unwrap(),
                );
                let _ = tokio::time::timeout(std::time::Duration::from_millis(1), request).await;
                tokio::task::yield_now().await;
            }
            let stats = crate::crypto::verify_password_stats(wrong);
            assert!(stats.calls >= 1, "no derivation started");
            assert!(
                stats.max_active <= 2,
                "at most two derivations may run at once, saw {}",
                stats.max_active
            );
            // Let the bounded derivations finish before the test ends. A busy
            // machine needs many seconds for each of them.
            for _ in 0..6000 {
                if crate::crypto::verify_password_stats(wrong).active == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(crate::crypto::verify_password_stats(wrong).active, 0);
        }

        #[tokio::test]
        async fn unlock_refuses_an_oversized_password_before_hashing() {
            let (_dir, app, _state) = app_with_state();
            assert_eq!(
                post(
                    &app,
                    "/auth/setup",
                    None,
                    serde_json::json!({ "password": "correct horse" }),
                )
                .await,
                StatusCode::OK
            );
            let huge = "a".repeat(super::super::MAX_UNLOCK_PASSWORD_BYTES + 1);
            let (status, _) = send_json(
                &app,
                "/auth/unlock",
                None,
                serde_json::json!({ "password": huge }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(crate::crypto::verify_password_stats(&huge).calls, 0);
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
        let (config, dek) = crate::crypto::create_auth_material("fixture-password").unwrap();
        crypto
            .install_setup("fixture-password", config, dek)
            .unwrap();
        let state = Arc::new(crate::AppState::new(storage, std::sync::Mutex::new(crypto)));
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

    #[tokio::test]
    async fn file_clip_names_are_decrypted_in_list_and_detail_responses() {
        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use tower::ServiceExt;

        use copywraith_core::models::{ClipboardFlavors, ContentType};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::new(dir.path()).unwrap();
        let mut crypto = crate::crypto::CryptoState::load(dir.path()).unwrap();
        let (config, dek) = crate::crypto::create_auth_material("fixture-password").unwrap();
        crypto
            .install_setup("fixture-password", config, dek)
            .unwrap();
        let paths = vec![
            "/tmp/My Report.pdf".to_string(),
            "/tmp/Prüfung.docx".to_string(),
        ];
        let flavors = ClipboardFlavors {
            file_list: Some(paths.clone()),
            ..Default::default()
        };
        let content_hash = flavors.payload_hash(ContentType::File, None);
        let (entry, _) = storage
            .create_entry(
                ContentType::File,
                &flavors,
                None,
                None,
                None,
                &content_hash,
                Some(&dek),
            )
            .unwrap();
        let state = Arc::new(crate::AppState::new(storage, std::sync::Mutex::new(crypto)));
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
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            !text.contains("ENC:"),
            "list response leaked ciphertext: {text}"
        );
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let listed = &json["entries"][0];
        assert_eq!(
            listed["text_content"],
            "/tmp/My Report.pdf\n/tmp/Prüfung.docx"
        );
        assert_eq!(listed["flavors"]["file_list"], serde_json::json!(paths));

        let response = app
            .oneshot(
                Request::get(format!("/entries/{}", entry.id))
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
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            !text.contains("ENC:"),
            "detail response leaked ciphertext: {text}"
        );
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            json["text_content"],
            "/tmp/My Report.pdf\n/tmp/Prüfung.docx"
        );
        assert_eq!(json["flavors"]["file_list"], serde_json::json!(paths));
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
        let (config, dek) = crate::crypto::create_auth_material("fixture-password").unwrap();
        crypto
            .install_setup("fixture-password", config, dek)
            .unwrap();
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

        let state = Arc::new(crate::AppState::new(storage, std::sync::Mutex::new(crypto)));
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
        let (config, dek) = crate::crypto::create_auth_material("fixture-password").unwrap();
        crypto
            .install_setup("fixture-password", config, dek)
            .unwrap();
        let state = Arc::new(crate::AppState::new(storage, std::sync::Mutex::new(crypto)));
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
        let (config, dek) = crate::crypto::create_auth_material("fixture-password").unwrap();
        crypto
            .install_setup("fixture-password", config, dek)
            .unwrap();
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

        let state = Arc::new(crate::AppState::new(storage, std::sync::Mutex::new(crypto)));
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

    mod api_contract_tests {
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        use axum::body::Body;
        use axum::http::{header, Request, StatusCode};
        use tower::ServiceExt;

        use copywraith_core::content::{bytes_to_base64, hash_bytes, hash_text};
        use copywraith_core::models::{ClipboardFlavors, ContentType};

        use crate::crypto::CryptoState;
        use crate::storage::Storage;
        use crate::AppState;

        fn app() -> (tempfile::TempDir, axum::Router) {
            let dir = tempfile::tempdir().unwrap();
            let state = Arc::new(AppState::new(
                Storage::new(dir.path()).unwrap(),
                Mutex::new(CryptoState::load(dir.path()).unwrap()),
            ));
            (dir, super::super::router().with_state(state))
        }

        async fn send(
            app: &axum::Router,
            method: &str,
            path: &str,
            bearer: Option<&str>,
            body: Option<serde_json::Value>,
        ) -> (StatusCode, serde_json::Value) {
            let mut builder = Request::builder().method(method).uri(path);
            if let Some(password) = bearer {
                builder = builder.header(header::AUTHORIZATION, format!("Bearer {password}"));
            }
            let request = match body {
                Some(body) => builder
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
                None => builder.body(Body::empty()).unwrap(),
            };
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            (status, json)
        }

        async fn setup(app: &axum::Router) -> &'static str {
            let status = send(
                app,
                "POST",
                "/auth/setup",
                None,
                Some(serde_json::json!({ "password": "correct horse" })),
            )
            .await
            .0;
            assert_eq!(status, StatusCode::OK);
            "correct horse"
        }

        #[tokio::test]
        async fn create_validates_hashes_blobs_and_image_payloads() {
            let (_dir, app) = app();
            let bearer = Some(setup(&app).await);

            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "text",
                    "text_content": "hello",
                    "content_hash": hash_text("different text")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "text",
                    "text_content": "hello",
                    "content_hash": "not-a-sha256-hash"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "image",
                    "blob_base64": "!!!not-base64!!!",
                    "content_hash": hash_text("x")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "image",
                    "content_hash": hash_text("x")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "text",
                    "text_content": "hello",
                    "content_hash": hash_text("hello")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);

            let blob = b"invented image bytes";
            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "image",
                    "blob_base64": bytes_to_base64(blob),
                    "content_hash": hash_bytes(blob)
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }

        #[tokio::test]
        async fn create_accepts_a_known_missing_blob_and_rejects_unknown_ones() {
            let (_dir, app) = app();
            let bearer = Some(setup(&app).await);

            let image = b"known image bytes";
            let image_hash = hash_bytes(image);
            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "image",
                    "blob_base64": bytes_to_base64(image),
                    "content_hash": image_hash
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);

            // The picture is gone on the device; a star change still arrives.
            let (status, body) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "image",
                    "starred": true,
                    "content_hash": image_hash
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["entry"]["starred"], true);
            assert_eq!(body["created"], false);

            let file = b"known file bytes";
            let file_blob_hash = hash_bytes(file);
            let file_flavors = ClipboardFlavors {
                file_list: Some(vec!["report.pdf".to_string()]),
                ..Default::default()
            };
            let file_hash = file_flavors.payload_hash(ContentType::File, Some(&file_blob_hash));
            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "file",
                    "flavors": {"file_list": ["report.pdf"]},
                    "blob_base64": bytes_to_base64(file),
                    "content_hash": file_hash
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            let (status, body) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "file",
                    "flavors": {"file_list": ["report.pdf"]},
                    "starred": true,
                    "content_hash": file_hash
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["entry"]["starred"], true);

            let unknown_hash = hash_text("nothing on the server with this hash");
            for content_type in ["image", "file"] {
                let (status, _) = send(
                    &app,
                    "POST",
                    "/entries",
                    bearer,
                    Some(serde_json::json!({
                        "content_type": content_type,
                        "content_hash": unknown_hash
                    })),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{content_type}");
            }

            // A text row with a known hash but different content is still bad.
            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "text",
                    "text_content": "hello",
                    "content_hash": hash_text("hello")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            let (status, _) = send(
                &app,
                "POST",
                "/entries",
                bearer,
                Some(serde_json::json!({
                    "content_type": "text",
                    "text_content": "different text",
                    "content_hash": hash_text("hello")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }

        #[tokio::test]
        async fn list_normalizes_cursors_trims_search_and_handles_large_offsets() {
            let (_dir, app) = app();
            let bearer_string = setup(&app).await;
            let bearer = Some(bearer_string);

            // Use the API and a short pause so the second is newer.
            for (text, hash) in [
                ("first entry", hash_text("first entry")),
                ("second entry", hash_text("second entry")),
            ] {
                let (status, _) = send(
                    &app,
                    "POST",
                    "/entries",
                    bearer,
                    Some(serde_json::json!({
                        "content_type": "text",
                        "text_content": text,
                        "content_hash": hash
                    })),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }

            let (status, first_page) = send(&app, "GET", "/entries?limit=1", bearer, None).await;
            assert_eq!(status, StatusCode::OK);
            let first = &first_page["entries"][0];
            let first_id = first["id"].as_str().unwrap().to_string();
            assert_eq!(first["text_content"], "second entry");
            let cursor_ts = first["updated_at"].as_str().unwrap().replace(':', "%3A");

            let path =
                format!("/entries?limit=1&before_updated_at={cursor_ts}&before_id={first_id}");
            let (status, second_page) = send(&app, "GET", &path, bearer, None).await;
            assert_eq!(status, StatusCode::OK);
            let second_entries = second_page["entries"].as_array().unwrap();
            assert_eq!(second_entries.len(), 1);
            assert_ne!(second_entries[0]["id"].as_str().unwrap(), first_id);
            assert_eq!(second_entries[0]["text_content"], "first entry");

            let (status, _) = send(
                &app,
                "GET",
                "/entries?before_updated_at=not-a-timestamp",
                bearer,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            let (status, trimmed) = send(
                &app,
                "GET",
                "/entries?search=%20%20first%20%20",
                bearer,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(trimmed["total"], 1);
            assert_eq!(trimmed["entries"][0]["text_content"], "first entry");

            let (status, overflow) = send(
                &app,
                "GET",
                "/entries?limit=200&offset=4294967295",
                bearer,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(overflow["entries"].as_array().unwrap().len(), 0);
        }
    }
}
