use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use copywraith_core::api_types::{
    CreateEntryRequest, CreateEntryResponse, EntryResponse, ErrorResponse, ListEntriesResponse,
};
use copywraith_core::content::{bytes_to_base64, hash_bytes};
use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use serde::Serialize;

use crate::{models::Settings, storage::LocalStorage};

/// Where the most recent sync attempt ended up, as shown in the status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Checking,
    Disabled,
    Online,
    /// No configured server could be reached.
    Unreachable,
    /// A server answered but refused the configured password.
    Unauthorized,
    /// A server answered with an error status or an unreadable reply.
    Error,
}

impl SyncState {
    /// States that mean sync is not working and the loop should back off.
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Unreachable | Self::Unauthorized | Self::Error)
    }
}

/// Why a server that did answer refused or failed a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rejection {
    /// HTTP 401: the password is wrong or missing.
    Unauthorized,
    /// HTTP 403: the Copywraith server answers this until a password is set up.
    Forbidden,
    /// Any other non-success status.
    Status(reqwest::StatusCode),
    /// A success status whose body is not a Copywraith response.
    UnreadableResponse,
}

impl Rejection {
    fn from_status(status: reqwest::StatusCode) -> Self {
        match status {
            reqwest::StatusCode::UNAUTHORIZED => Self::Unauthorized,
            reqwest::StatusCode::FORBIDDEN => Self::Forbidden,
            other => Self::Status(other),
        }
    }

    /// Credential problems fail every request the same way. Retrying the rest
    /// of a batch cannot succeed, and each attempt costs the server a full
    /// Argon2id password verification.
    fn is_credential_problem(self) -> bool {
        matches!(self, Self::Unauthorized | Self::Forbidden)
    }

    /// Whether this rejection explains a failure better than `earlier`, one
    /// from another endpoint. A credential refusal does, because it is what
    /// the user must fix and what pauses a push batch; otherwise the first
    /// endpoint's answer stands.
    fn outranks(self, earlier: Self) -> bool {
        self.is_credential_problem() && !earlier.is_credential_problem()
    }

    /// The more telling of this rejection and an `earlier` one, if any.
    fn outrank(self, earlier: Option<Self>) -> Self {
        match earlier {
            Some(earlier) if !self.outranks(earlier) => earlier,
            _ => self,
        }
    }
}

/// A status this clip can be remembered as refused for.
///
/// 413 is clipped by the server or a proxy, so its body is not inspected.
/// 400 and 422 only count when the body is a Copywraith error reply (JSON with
/// a non-empty `error` string); an HTML error page may be a router, proxy or
/// captive portal. Every other status stays queued so the next pass retries.
async fn clip_refusal_description(
    status: reqwest::StatusCode,
    response: reqwest::Response,
) -> Option<String> {
    if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
        return Some(format!("HTTP {}", status.as_u16()));
    }
    if status == reqwest::StatusCode::BAD_REQUEST
        || status == reqwest::StatusCode::UNPROCESSABLE_ENTITY
    {
        return match response.json::<ErrorResponse>().await {
            Ok(error) if !error.error.trim().is_empty() => {
                Some(format!("HTTP {}", status.as_u16()))
            }
            _ => None,
        };
    }
    None
}

/// How pushing one entry ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    Synced,
    Rejected(Rejection),
    /// No configured endpoint accepted a connection.
    Unreachable,
    /// A connection was made but the request did not complete, for example
    /// because a large upload timed out. Specific to this entry.
    Failed,
}

/// How fetching one page of remote entries ended.
enum PageFetch {
    Page(FetchEntriesResult),
    Rejected {
        endpoint: ServerEndpoint,
        rejection: Rejection,
    },
    Unreachable,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncEndpointStatus {
    pub state: SyncState,
    pub role: Option<String>,
    pub url: Option<String>,
    pub message: Option<String>,
    pub checked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullSyncResult {
    pub pulled: usize,
    pub endpoint_status: SyncEndpointStatus,
}

struct FetchEntriesResult {
    page: ListEntriesResponse,
    endpoint_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointRole {
    Local,
    Vpn,
}

impl EndpointRole {
    fn as_str(self) -> &'static str {
        match self {
            EndpointRole::Local => "local",
            EndpointRole::Vpn => "vpn",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServerEndpoint {
    role: EndpointRole,
    url: String,
}

impl SyncEndpointStatus {
    fn disabled() -> Self {
        Self {
            state: SyncState::Disabled,
            role: None,
            url: None,
            message: Some("No server URL is configured in Settings.".to_string()),
            checked_at: Some(now_rfc3339()),
        }
    }

    pub fn unreachable_endpoint(endpoint: &ServerEndpoint, message: impl Into<String>) -> Self {
        Self {
            state: SyncState::Unreachable,
            role: Some(endpoint.role.as_str().to_string()),
            url: Some(endpoint.url.clone()),
            message: Some(message.into()),
            checked_at: Some(now_rfc3339()),
        }
    }

    fn rejected(endpoint: &ServerEndpoint, rejection: Rejection) -> Self {
        let (state, message) = match rejection {
            Rejection::Unauthorized => (
                SyncState::Unauthorized,
                "The server rejected the password. Check it in Settings.".to_string(),
            ),
            Rejection::Forbidden => (
                SyncState::Unauthorized,
                "The server refused access (HTTP 403). A new server needs a password set up in its admin page first.".to_string(),
            ),
            Rejection::Status(status) => (
                SyncState::Error,
                format!("The server answered with HTTP {status}."),
            ),
            Rejection::UnreadableResponse => (
                SyncState::Error,
                "The server's reply could not be read. Check that the URL points to a Copywraith server.".to_string(),
            ),
        };

        Self {
            state,
            role: Some(endpoint.role.as_str().to_string()),
            url: Some(endpoint.url.clone()),
            message: Some(message),
            checked_at: Some(now_rfc3339()),
        }
    }

    fn online(endpoint: &ServerEndpoint) -> Self {
        Self {
            state: SyncState::Online,
            role: Some(endpoint.role.as_str().to_string()),
            url: Some(endpoint.url.clone()),
            message: Some("Last sync check completed successfully.".to_string()),
            checked_at: Some(now_rfc3339()),
        }
    }
}

fn checking_status_for_endpoint(
    endpoint: Option<&ServerEndpoint>,
    message: impl Into<String>,
) -> SyncEndpointStatus {
    SyncEndpointStatus {
        state: SyncState::Checking,
        role: endpoint.map(|endpoint| endpoint.role.as_str().to_string()),
        url: endpoint.map(|endpoint| endpoint.url.clone()),
        message: Some(message.into()),
        checked_at: Some(now_rfc3339()),
    }
}

pub fn checking_status(storage: &LocalStorage, message: impl Into<String>) -> SyncEndpointStatus {
    let settings = storage.get_settings();
    let server_urls = configured_server_urls(&settings);
    checking_status_for_endpoint(server_urls.first(), message)
}

pub fn first_configured_endpoint(storage: &LocalStorage) -> Option<ServerEndpoint> {
    let settings = storage.get_settings();
    configured_server_urls(&settings).into_iter().next()
}

pub fn checking_status_for_configured_endpoint(
    endpoint: Option<&ServerEndpoint>,
    message: impl Into<String>,
) -> SyncEndpointStatus {
    checking_status_for_endpoint(endpoint, message)
}

/// How long a transfer may make no progress before it is abandoned.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Deadline for any request that does not set its own.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Deadline for fetching one page of entries. Pages carry every text flavor
/// for up to 100 rows, so a page of large rich-text copies can reach tens of
/// megabytes; ten minutes covers about 75 MB at the 1 Mbit/s floor rate. A
/// stalled page still ends after `STALL_TIMEOUT`.
const PAGE_TIMEOUT: Duration = Duration::from_secs(600);

/// Largest blob a client creates (an Android share). Used as the download size
/// when a server does not report one.
const MAX_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// Deadline for a request that moves `payload_bytes` over the network.
///
/// A fixed 30 s deadline made any blob that needs longer than that on the
/// user's link unsyncable: the push timed out and was retried every pass, and
/// a timed-out download counted as an ingest error that pinned the pull
/// watermark. The deadline now allows the payload at a deliberately slow floor
/// rate, so only a transfer far slower than any working link times out.
fn transfer_timeout(payload_bytes: u64) -> Duration {
    const BASE: Duration = Duration::from_secs(30);
    // 1 Mbit/s.
    const FLOOR_BYTES_PER_SEC: u64 = 128 * 1024;
    // Download sizes come from the server; a garbage value must not produce
    // an effectively endless deadline.
    const MAX: Duration = Duration::from_secs(3600);
    (BASE + Duration::from_secs(payload_bytes / FLOOR_BYTES_PER_SEC)).min(MAX)
}

/// Approximate request body size of a push: the base64 blob plus text.
fn push_payload_bytes(req: &CreateEntryRequest) -> u64 {
    let flavor_bytes = req.flavors.as_ref().map_or(0, |flavors| {
        [&flavors.text_plain, &flavors.text_html, &flavors.text_rtf]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>()
    });
    let bytes = req.blob_base64.as_ref().map_or(0, String::len)
        + req.text_content.as_ref().map_or(0, String::len)
        + flavor_bytes;
    bytes as u64
}

/// Lock order: `pull_state` is always taken before any storage call made
/// while holding it (watermark writes, resets). Never the other way round.
struct PullState {
    /// Bumped by every cursor reset. A pull that started before a reset must
    /// not write back a watermark from the server it was talking to.
    generation: u64,
    initialized: bool,
    /// Newest `(updated_at, id)` we have fully pulled. Entries at or below this
    /// key are considered already synced. Comparing the full key (rather than a
    /// single id) keeps the cursor stable when an entry's `updated_at` changes.
    watermark: Option<(DateTime<Utc>, String)>,
}

#[derive(Debug, Clone)]
struct EndpointHeartbeat {
    endpoint: ServerEndpoint,
    observed_at: Instant,
}

/// Page size for walking remote history.
const PAGE_SIZE: u32 = 100;

/// Page size of the first request once a watermark exists.
///
/// The sync loop polls every few seconds. Asking for a full page each time
/// transferred the newest 100 entries, every text flavor in full, even when
/// nothing had changed. One entry is enough to learn whether anything is newer
/// than the watermark; only then does the walk continue with full pages.
const PROBE_PAGE_SIZE: u32 = 1;

pub struct SyncClient {
    http: reqwest::Client,
    /// Wakes the periodic sync loop early, e.g. after a local change that
    /// should reach the server without waiting for the next interval.
    wake: tokio::sync::Notify,
    pull_state: Mutex<PullState>,
    /// Serializes pulls. The periodic loop, manual sync and the mobile resume
    /// refresh can all start one; running them side by side only walks the same
    /// pages twice.
    pull_lock: tokio::sync::Mutex<()>,
    last_responding_endpoint: Mutex<Option<EndpointHeartbeat>>,
}

impl SyncClient {
    pub fn new(storage: &LocalStorage) -> Self {
        // Restore persisted watermark so we don't re-scan the entire server on
        // restart. A missing/legacy/unparseable watermark falls back to a full
        // (re)sync, which is safe because ingestion is idempotent.
        let watermark = storage.get_sync_watermark().and_then(|(updated_at, id)| {
            DateTime::parse_from_rfc3339(&updated_at)
                .ok()
                .map(|dt| (dt.with_timezone(&Utc), id))
        });
        // The client-wide deadline is only a default: pushes, pages and blob
        // downloads each set their own, sized to what they transfer (see
        // `transfer_timeout`), and a per-request timeout replaces this one.
        // The read timeout ends any download that stops making progress.
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .read_timeout(STALL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("static HTTP client settings must be valid");
        Self {
            http,
            wake: tokio::sync::Notify::new(),
            pull_state: Mutex::new(PullState {
                generation: 0,
                initialized: watermark.is_some(),
                watermark,
            }),
            pull_lock: tokio::sync::Mutex::new(()),
            last_responding_endpoint: Mutex::new(None),
        }
    }

    /// Ask the sync loop to run a pass now instead of at its next interval.
    ///
    /// The loop pushes unsynced rows one at a time, reading each row's current
    /// state, so repeated requests can neither reorder nor duplicate pushes.
    pub fn request_sync(&self) {
        self.wake.notify_one();
    }

    /// Wait until `request_sync` is called. A request made while no one is
    /// waiting is remembered, so the next wait returns immediately.
    pub async fn sync_requested(&self) {
        self.wake.notified().await;
    }

    fn note_responding_endpoint(&self, endpoint: &ServerEndpoint) {
        let mut status = self.last_responding_endpoint.lock().unwrap();
        *status = Some(EndpointHeartbeat {
            endpoint: endpoint.clone(),
            observed_at: Instant::now(),
        });
    }

    pub fn reset_pull_cursor(&self, storage: &LocalStorage) {
        let mut state = self.pull_state.lock().unwrap();
        state.generation += 1;
        state.initialized = false;
        state.watermark = None;

        // Cleared under the lock so an in-flight pull cannot persist its
        // watermark between the in-memory reset and this delete.
        if let Err(e) = storage.clear_sync_watermark() {
            log::warn!("Failed to clear sync watermark: {}", e);
        }
    }

    fn recent_responding_status(&self) -> Option<SyncEndpointStatus> {
        const MAX_STATUS_AGE: Duration = Duration::from_secs(30);

        let status = self.last_responding_endpoint.lock().unwrap();
        let heartbeat = status.as_ref()?;
        if heartbeat.observed_at.elapsed() > MAX_STATUS_AGE {
            return None;
        }

        Some(SyncEndpointStatus::online(&heartbeat.endpoint))
    }

    pub async fn sync_unsynced_entries(&self, storage: &LocalStorage) {
        let entries = match storage.get_unsynced_entries() {
            Ok(entries) => entries,
            Err(e) => {
                log::error!("Failed to read unsynced entries: {}", e);
                return;
            }
        };

        if entries.is_empty() {
            return;
        }

        // Resolve the endpoint configuration once for the whole batch. Reading
        // it per entry costs a database lock and seven queries each time, which
        // is significant when a first-run push has hundreds of entries queued.
        let settings = storage.get_settings();
        let server_urls = configured_server_urls(&settings);
        if server_urls.is_empty() {
            return; // No server configured, skip sync
        }

        for entry in entries {
            match self
                .push_entry(&entry, storage, &server_urls, &settings.api_key)
                .await
            {
                PushOutcome::Rejected(rejection) if rejection.is_credential_problem() => {
                    log::warn!("Server rejected the sync credentials; pausing this push batch");
                    return;
                }
                PushOutcome::Unreachable => {
                    // Every remaining entry would wait out the same connect
                    // timeout on every endpoint before failing too.
                    log::debug!("No sync server reachable; pausing this push batch");
                    return;
                }
                PushOutcome::Synced | PushOutcome::Rejected(_) | PushOutcome::Failed => {}
            }
        }
    }

    pub async fn sync_entry(&self, entry: &ClipboardEntry, storage: &LocalStorage) {
        let settings = storage.get_settings();
        let server_urls = configured_server_urls(&settings);
        if server_urls.is_empty() {
            return; // No server configured, skip sync
        }

        self.push_entry(entry, storage, &server_urls, &settings.api_key)
            .await;
    }

    async fn push_entry(
        &self,
        entry: &ClipboardEntry,
        storage: &LocalStorage,
        server_urls: &[ServerEndpoint],
        api_key: &str,
    ) -> PushOutcome {
        let flavors = entry.resolved_flavors();

        let content_hash = flavors.payload_hash(entry.content_type, entry.blob_hash.as_deref());

        let blob_base64 = if let Some(ref hash) = entry.blob_hash {
            storage
                .get_blob(hash)
                .ok()
                .flatten()
                .map(|data| bytes_to_base64(&data))
        } else {
            None
        };

        let req = CreateEntryRequest {
            content_type: entry.content_type,
            text_content: flavors.to_legacy_text_content(entry.content_type),
            flavors: if flavors.is_empty() {
                None
            } else {
                Some(flavors.clone())
            },
            blob_base64,
            source_app: entry.source_app.clone(),
            starred: Some(entry.starred),
            content_hash,
        };

        let (outcome, clip_refusal) = self
            .push_entry_with_fallback(server_urls, api_key, &req, &entry.id)
            .await;

        match outcome {
            PushOutcome::Synced => {
                match storage.mark_synced_if_unchanged(&entry.id, entry.updated_at) {
                    Ok(true) => {}
                    Ok(false) => {
                        log::debug!(
                            "Entry {} changed while it was being pushed; it stays queued",
                            entry.id
                        );
                    }
                    Err(e) => log::error!("Failed to mark entry as synced: {}", e),
                }
            }
            PushOutcome::Rejected(_) => {
                if let Some(description) = clip_refusal {
                    match storage.record_push_error_if_unchanged(
                        &entry.id,
                        entry.updated_at,
                        &description,
                    ) {
                        Ok(true) => log::warn!(
                            "Server refused entry {} ({}); keeping it out of the push queue until it changes, the server changes, or Sync Now is used",
                            entry.id,
                            description
                        ),
                        Ok(false) => {}
                        Err(e) => log::error!("Failed to remember refused push: {}", e),
                    }
                }
            }
            PushOutcome::Unreachable | PushOutcome::Failed => {}
        }

        outcome
    }

    pub async fn pull_new_entries(&self, storage: &LocalStorage) -> anyhow::Result<PullSyncResult> {
        let _pull_guard = self.pull_lock.lock().await;

        // Taken before the settings are read: a reset that lands after this
        // point may already have switched servers, and must win.
        let generation = self.pull_state.lock().unwrap().generation;
        let settings = storage.get_settings();
        let mut server_urls = configured_server_urls(&settings);
        if server_urls.is_empty() {
            return Ok(PullSyncResult {
                pulled: 0,
                endpoint_status: SyncEndpointStatus::disabled(),
            });
        }

        let api_key = settings.api_key;

        let (initialized, watermark) = {
            let state = self.pull_state.lock().unwrap();
            (state.initialized, state.watermark.clone())
        };

        let mut before_cursor: Option<(String, String)> = None;
        let mut page_size = if initialized && watermark.is_some() {
            PROBE_PAGE_SIZE
        } else {
            PAGE_SIZE
        };
        let mut pulled = 0usize;
        // Newest (updated_at, id) observed this pass. Promoted to the watermark
        // once the pass finishes without a blocking ingest error.
        let mut newest_seen: Option<(DateTime<Utc>, String)> = None;
        let mut had_ingest_error = false;
        let mut active_endpoint: Option<ServerEndpoint> = None;

        loop {
            let fetch_result = match self
                .fetch_entries_page_with_fallback(
                    &server_urls,
                    &api_key,
                    page_size,
                    before_cursor
                        .as_ref()
                        .map(|(updated_at, id)| (updated_at.as_str(), id.as_str())),
                )
                .await
            {
                PageFetch::Page(result) => result,
                PageFetch::Rejected {
                    endpoint,
                    rejection,
                } => {
                    return Ok(PullSyncResult {
                        pulled,
                        endpoint_status: SyncEndpointStatus::rejected(&endpoint, rejection),
                    });
                }
                PageFetch::Unreachable => {
                    let endpoint_status = self.recent_responding_status().unwrap_or_else(|| {
                        let attempted = server_urls
                            .first()
                            .expect("server_urls is non-empty after sync config check");
                        SyncEndpointStatus::unreachable_endpoint(
                            attempted,
                            "No configured server endpoint responded while pulling entries.",
                        )
                    });

                    return Ok(PullSyncResult {
                        pulled,
                        endpoint_status,
                    });
                }
            };

            let page = fetch_result.page;
            let used_index = fetch_result.endpoint_index;

            if used_index > 0 {
                server_urls.swap(0, used_index);
            }

            if active_endpoint.is_none() {
                active_endpoint = Some(server_urls[0].clone());
            }

            if page.entries.is_empty() {
                break;
            }

            // The first entry of the first page is the newest the server has.
            if newest_seen.is_none() {
                let first = &page.entries[0].entry;
                newest_seen = Some((first.updated_at, first.id.clone()));
            }

            let mut reached_watermark = false;

            for remote in &page.entries {
                if initialized {
                    if let Some((wm_updated_at, wm_id)) = watermark.as_ref() {
                        let entry_key = (remote.entry.updated_at, remote.entry.id.as_str());
                        if entry_key <= (*wm_updated_at, wm_id.as_str()) {
                            // We've reached entries we already pulled. Because the
                            // page is sorted by (updated_at DESC, id DESC), every
                            // remaining entry is also at or below the watermark.
                            reached_watermark = true;
                            break;
                        }
                    }
                }

                match self
                    .ingest_remote_entry(&server_urls, &api_key, remote, storage)
                    .await
                {
                    Ok(true) => pulled += 1,
                    Ok(false) => {}
                    Err(e) => {
                        log::warn!("Failed to ingest remote entry {}: {}", remote.entry.id, e);
                        had_ingest_error = true;
                    }
                }
            }

            if reached_watermark || !page.has_more {
                break;
            }

            let Some(last_entry) = page.entries.last() else {
                break;
            };

            before_cursor = Some((
                last_entry.entry.updated_at.to_rfc3339(),
                last_entry.entry.id.clone(),
            ));
            // The probe found something new; fetch the rest in full pages.
            page_size = PAGE_SIZE;
        }

        // Advance the watermark to the newest entry we saw, but only when the
        // pass had no blocking ingest error (so a transient failure is retried
        // next time) and only forward (never move the watermark backwards, e.g.
        // if the previous newest entry was deleted on the server).
        if let Some((updated_at, id)) = newest_seen.filter(|_| !had_ingest_error) {
            let mut state = self.pull_state.lock().unwrap();
            // A reset during this pass (e.g. the server URL changed) wins.
            if state.generation == generation {
                let should_advance = match state.watermark.as_ref() {
                    Some((wm_updated_at, wm_id)) => {
                        (updated_at, id.as_str()) > (*wm_updated_at, wm_id.as_str())
                    }
                    None => true,
                };
                if should_advance {
                    state.watermark = Some((updated_at, id.clone()));
                    // Persisted under the lock so a concurrent reset cannot
                    // interleave with this write.
                    if let Err(e) = storage.save_sync_watermark(&updated_at.to_rfc3339(), &id) {
                        log::warn!("Failed to persist sync watermark: {}", e);
                    }
                }
                state.initialized = true;
            }
        }

        let endpoint_status = active_endpoint
            .as_ref()
            .map(SyncEndpointStatus::online)
            .or_else(|| self.recent_responding_status())
            .unwrap_or_else(|| {
                let attempted = server_urls
                    .first()
                    .expect("server_urls is non-empty after sync config check");
                SyncEndpointStatus::unreachable_endpoint(
                    attempted,
                    "No configured server endpoint responded while pulling entries.",
                )
            });

        Ok(PullSyncResult {
            pulled,
            endpoint_status,
        })
    }

    async fn push_entry_with_fallback(
        &self,
        server_urls: &[ServerEndpoint],
        api_key: &str,
        req: &CreateEntryRequest,
        entry_id: &str,
    ) -> (PushOutcome, Option<String>) {
        let timeout = transfer_timeout(push_payload_bytes(req));
        let mut rejection: Option<Rejection> = None;
        let mut connected = false;
        let mut clip_refusal: Option<String> = None;
        // A remembered refusal must not hide a working second address or a
        // temporary proxy error: only remember when every configured endpoint
        // gave a clip-specific refusal.
        let mut every_endpoint_refused_clip = true;

        for (index, endpoint) in server_urls.iter().enumerate() {
            let url = format!("{}/api/entries", endpoint.url);
            let mut request = self.http.post(&url).json(req).timeout(timeout);

            if !api_key.is_empty() {
                request = request.header("Authorization", format!("Bearer {}", api_key));
            }

            match request.send().await {
                Ok(response) => {
                    connected = true;
                    let status = response.status();
                    if status.is_success() {
                        // A success status alone is not proof that the entry
                        // reached a Copywraith server: a captive portal or an
                        // unrelated service can answer 2xx with an HTML page.
                        // Only acknowledge the row after reading a valid
                        // created-entry reply.
                        match response.json::<CreateEntryResponse>().await {
                            Ok(_) => {
                                self.note_responding_endpoint(endpoint);
                                return (PushOutcome::Synced, None);
                            }
                            Err(e) => {
                                log::warn!(
                                    "Server {} returned {status} with an unreadable reply when syncing entry {}: {}",
                                    endpoint.url,
                                    entry_id,
                                    e
                                );
                                rejection = Some(Rejection::UnreadableResponse.outrank(rejection));
                                every_endpoint_refused_clip = false;
                            }
                        }
                    } else {
                        rejection = Some(Rejection::from_status(status).outrank(rejection));
                        match clip_refusal_description(status, response).await {
                            Some(description) => {
                                clip_refusal.get_or_insert(description);
                            }
                            None => {
                                every_endpoint_refused_clip = false;
                            }
                        }
                    }

                    if index + 1 < server_urls.len() {
                        log::debug!(
                            "Server {} returned {} when syncing entry {}; trying fallback",
                            endpoint.url,
                            status,
                            entry_id
                        );
                    } else {
                        log::warn!(
                            "Server {} returned {} when syncing entry {}",
                            endpoint.url,
                            status,
                            entry_id
                        );
                    }
                }
                Err(e) => {
                    // A connect failure or a request that could not even be built
                    // never reached a server.
                    connected |= !(e.is_connect() || e.is_builder());
                    every_endpoint_refused_clip = false;
                    if index + 1 < server_urls.len() {
                        log::debug!(
                            "Failed syncing entry {} via {}: {} (trying fallback)",
                            entry_id,
                            endpoint.url,
                            e
                        );
                    } else {
                        log::debug!(
                            "Failed syncing entry {} via {} (will retry): {}",
                            entry_id,
                            endpoint.url,
                            e
                        );
                    }
                }
            }
        }

        let outcome = match rejection {
            Some(rejection) => PushOutcome::Rejected(rejection),
            None if connected => PushOutcome::Failed,
            None => PushOutcome::Unreachable,
        };
        let remembered = if every_endpoint_refused_clip {
            clip_refusal
        } else {
            None
        };
        (outcome, remembered)
    }

    async fn fetch_entries_page_with_fallback(
        &self,
        server_urls: &[ServerEndpoint],
        api_key: &str,
        page_size: u32,
        before_cursor: Option<(&str, &str)>,
    ) -> PageFetch {
        let mut first_rejection: Option<(ServerEndpoint, Rejection)> = None;

        for (index, endpoint) in server_urls.iter().enumerate() {
            let mut url = match reqwest::Url::parse(&format!("{}/api/entries", endpoint.url)) {
                Ok(url) => url,
                Err(e) => {
                    log::warn!("Invalid server URL {}: {}", endpoint.url, e);
                    continue;
                }
            };

            {
                let mut query = url.query_pairs_mut();
                query.append_pair("limit", &page_size.to_string());
                query.append_pair("offset", "0");
                // Native sync needs the original payload. The server masks
                // sensitive entries by default for presentation clients.
                query.append_pair("include_sensitive", "true");
                if let Some((before_updated_at, before_id)) = before_cursor {
                    query.append_pair("before_updated_at", before_updated_at);
                    query.append_pair("before_id", before_id);
                }
            }

            let mut request = self.http.get(url).timeout(PAGE_TIMEOUT);
            if !api_key.is_empty() {
                request = request.header("Authorization", format!("Bearer {}", api_key));
            }

            let response = match request.send().await {
                Ok(response) => response,
                Err(e) => {
                    if index + 1 < server_urls.len() {
                        log::debug!(
                            "Failed to fetch entries from {}: {} (trying fallback)",
                            endpoint.url,
                            e
                        );
                    } else {
                        log::debug!("Failed to fetch entries from {}: {}", endpoint.url, e);
                    }
                    continue;
                }
            };

            if !response.status().is_success() {
                let rejection = Rejection::from_status(response.status());
                if first_rejection
                    .as_ref()
                    .is_none_or(|(_, earlier)| rejection.outranks(*earlier))
                {
                    first_rejection = Some((endpoint.clone(), rejection));
                }
                if index + 1 < server_urls.len() {
                    log::debug!(
                        "Server {} returned {} when pulling entries; trying fallback",
                        endpoint.url,
                        response.status()
                    );
                } else {
                    log::warn!(
                        "Server {} returned {} when pulling entries",
                        endpoint.url,
                        response.status()
                    );
                }
                continue;
            }

            match response.json::<ListEntriesResponse>().await {
                Ok(page) => {
                    // Only a usable answer counts as the server responding;
                    // a 401 or an HTML error page must not read as "online".
                    self.note_responding_endpoint(endpoint);
                    return PageFetch::Page(FetchEntriesResult {
                        page,
                        endpoint_index: index,
                    });
                }
                Err(e) => {
                    log::warn!(
                        "Failed to parse entries response from {}: {}",
                        endpoint.url,
                        e
                    );
                    first_rejection
                        .get_or_insert_with(|| (endpoint.clone(), Rejection::UnreadableResponse));
                }
            }
        }

        match first_rejection {
            Some((endpoint, rejection)) => PageFetch::Rejected {
                endpoint,
                rejection,
            },
            None => PageFetch::Unreachable,
        }
    }

    async fn ingest_remote_entry(
        &self,
        server_urls: &[ServerEndpoint],
        api_key: &str,
        remote: &EntryResponse,
        storage: &LocalStorage,
    ) -> anyhow::Result<bool> {
        let mut blob_data: Option<Vec<u8>> = None;
        let remote_flavors = resolved_remote_flavors(&remote.entry);

        let content_hash = if let Some(hash) = remote.entry.blob_hash.as_deref() {
            remote_flavors.payload_hash(remote.entry.content_type, Some(hash))
        } else if remote.entry.content_type == ContentType::Image {
            let Some(data) = self.fetch_blob_data(server_urls, api_key, remote).await? else {
                return Ok(false);
            };
            if data.is_empty() {
                return Ok(false);
            }
            let hash = hash_bytes(&data);
            blob_data = Some(data);
            remote_flavors.payload_hash(ContentType::Image, Some(&hash))
        } else {
            remote_flavors.payload_hash(remote.entry.content_type, None)
        };

        if storage.has_content_hash(&content_hash)? {
            return storage
                .apply_remote_star_state_by_content_hash(&content_hash, remote.entry.starred);
        }

        if remote.entry.blob_hash.is_some() && blob_data.is_none() {
            let Some(data) = self.fetch_blob_data(server_urls, api_key, remote).await? else {
                return Ok(false);
            };
            if data.is_empty() {
                return Ok(false);
            }

            let actual_hash = hash_bytes(&data);
            if let Some(expected_hash) = remote.entry.blob_hash.as_deref() {
                if actual_hash != expected_hash {
                    log::warn!(
                        "Skipping remote blob entry {} due to hash mismatch",
                        remote.entry.id
                    );
                    return Ok(false);
                }
            } else if remote.entry.content_type == ContentType::Image && actual_hash != content_hash
            {
                log::warn!(
                    "Skipping remote image {} due to hash mismatch",
                    remote.entry.id
                );
                return Ok(false);
            }

            blob_data = Some(data);
        }

        // One transaction for the row, its starred flag, and its synced flag.
        // Doing these as three separate statements costs three fsyncs per
        // entry, which is the dominant cost of a bulk pull on mobile.
        //
        // The server's id and timestamps are carried through rather than
        // regenerated, so an entry is the same entry on every device and the
        // local list stays in true chronological order.
        storage.insert_remote_entry(
            crate::storage::RemoteEntryIdentity {
                id: &remote.entry.id,
                created_at: remote.entry.created_at,
                updated_at: remote.entry.updated_at,
            },
            remote.entry.content_type,
            &remote_flavors,
            blob_data.as_deref(),
            &content_hash,
            remote.entry.source_app.as_deref(),
            remote.entry.starred,
        )
    }

    /// Download a remote entry's blob.
    ///
    /// Returns `Ok(Some(bytes))` on success, `Ok(None)` when the blob is
    /// definitively unavailable (a reachable server answered with a non-success
    /// status, e.g. the blob was deleted) so the caller can skip the entry
    /// without blocking the sync watermark, and `Err` only for transient
    /// failures (no server reachable / read error) that are worth retrying.
    async fn fetch_blob_data(
        &self,
        server_urls: &[ServerEndpoint],
        api_key: &str,
        remote: &EntryResponse,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let mut last_error: Option<anyhow::Error> = None;
        let mut saw_definitive_unavailable = false;
        let timeout = transfer_timeout(remote.entry.blob_size.unwrap_or(MAX_BLOB_BYTES));

        for (index, endpoint) in server_urls.iter().enumerate() {
            // The server response is untrusted. Never send the bearer password
            // to a blob URL supplied by it, even when that URL is absolute.
            let id = ulid::Ulid::from_string(&remote.entry.id)
                .map_err(|_| anyhow::anyhow!("Invalid remote entry id"))?;
            let blob_url = format!("{}/api/entries/{id}/blob", endpoint.url);

            let mut request = self.http.get(&blob_url).timeout(timeout);
            if !api_key.is_empty() {
                request = request.header("Authorization", format!("Bearer {}", api_key));
            }

            let response = match request.send().await {
                Ok(response) => response,
                Err(e) => {
                    last_error = Some(anyhow::anyhow!(
                        "Failed to download blob for {} from {}: {}",
                        remote.entry.id,
                        endpoint.url,
                        e
                    ));

                    if index + 1 < server_urls.len() {
                        log::debug!(
                            "Failed to download blob for {} via {}: {} (trying fallback)",
                            remote.entry.id,
                            endpoint.url,
                            e
                        );
                    }
                    continue;
                }
            };

            if !response.status().is_success() {
                // A reachable server answered but the blob is not available.
                // Treat this as a definitive (non-retryable) miss.
                saw_definitive_unavailable = true;
                last_error = Some(anyhow::anyhow!(
                    "Server {} returned {} when downloading blob for {}",
                    endpoint.url,
                    response.status(),
                    remote.entry.id
                ));

                if index + 1 < server_urls.len() {
                    log::debug!(
                        "Server {} returned {} for blob {}; trying fallback",
                        endpoint.url,
                        response.status(),
                        remote.entry.id
                    );
                }
                continue;
            }

            match response.bytes().await {
                Ok(bytes) => return Ok(Some(bytes.to_vec())),
                Err(e) => {
                    let error_message = e.to_string();
                    last_error = Some(e.into());
                    if index + 1 < server_urls.len() {
                        log::debug!(
                            "Failed reading blob bytes for {} from {}: {} (trying fallback)",
                            remote.entry.id,
                            endpoint.url,
                            error_message
                        );
                    }
                }
            }
        }

        // Every reachable server returned a non-success status: the blob is gone.
        // Skip the entry instead of pinning the watermark forever.
        if saw_definitive_unavailable {
            log::warn!(
                "Blob for {} is unavailable on all reachable servers; skipping entry",
                remote.entry.id
            );
            return Ok(None);
        }

        Err(last_error
            .unwrap_or_else(|| anyhow::anyhow!("Failed to download blob for {}", remote.entry.id)))
    }
}

fn now_rfc3339() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0));
    chrono::DateTime::<chrono::Utc>::from(UNIX_EPOCH + duration).to_rfc3339()
}

fn resolved_remote_flavors(entry: &ClipboardEntry) -> ClipboardFlavors {
    entry
        .flavors
        .clone()
        .merge_legacy(entry.content_type, entry.text_content.as_deref())
}

/// Whether two settings point at different sets of servers.
///
/// The pull watermark is a position in one server's history, so it must not
/// survive a switch to another server. Swapping the local and VPN URLs, or
/// editing whitespace and trailing slashes, keeps the same servers.
///
/// The password is not compared: a server is single-user with one history,
/// so a new password for the same server does not move the history.
pub fn server_endpoints_changed(before: &Settings, after: &Settings) -> bool {
    let urls = |settings: &Settings| {
        let mut urls: Vec<String> = configured_server_urls(settings)
            .into_iter()
            .map(|endpoint| endpoint.url)
            .collect();
        urls.sort();
        urls
    };
    urls(before) != urls(after)
}

fn configured_server_urls(settings: &Settings) -> Vec<ServerEndpoint> {
    let mut urls: Vec<ServerEndpoint> = Vec::new();

    for (raw, role) in [
        (&settings.server_url_primary, EndpointRole::Local),
        (&settings.server_url_fallback, EndpointRole::Vpn),
    ] {
        let normalized = raw.trim().trim_end_matches('/');
        if normalized.is_empty() {
            continue;
        }

        if urls.iter().any(|existing| existing.url == normalized) {
            continue;
        }

        urls.push(ServerEndpoint {
            role,
            url: normalized.to_string(),
        });
    }

    urls
}

/// Helpers for the tests below that run a fake server on a real socket, so
/// they exercise reqwest's actual request and response handling.
#[cfg(test)]
mod test_support {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// Read one request, head and body, and return its head. Stops early if
    /// the client closes the connection.
    pub(super) async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut data = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let read = match socket.read(&mut buffer).await {
                Ok(0) | Err(_) => return String::from_utf8_lossy(&data).into_owned(),
                Ok(read) => read,
            };
            data.extend_from_slice(&buffer[..read]);

            let Some(head_end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
            let body_len = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0);
            if data.len() >= head_end + 4 + body_len {
                return head;
            }
        }
    }

    /// A complete JSON response that closes the connection.
    pub(super) fn json_response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// Temporary storage whose settings point at `primary` and `fallback`.
    pub(super) fn storage_with_servers(
        primary: &str,
        fallback: &str,
    ) -> (tempfile::TempDir, LocalStorage) {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        storage
            .save_settings(&Settings {
                server_url_primary: primary.to_string(),
                server_url_fallback: fallback.to_string(),
                api_key: "configured password".to_string(),
                ..Settings::default()
            })
            .unwrap();
        (dir, storage)
    }
}

#[cfg(test)]
mod compression_tests {
    use super::test_support::{read_request, storage_with_servers};
    use super::*;
    use tokio::io::AsyncWriteExt;

    /// `{"entries":[],"total":0,"has_more":false}`, gzip-compressed.
    const GZIPPED_EMPTY_PAGE: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 171, 86, 74, 205, 43, 41, 202, 76, 45, 86, 178, 138, 142,
        213, 81, 42, 201, 47, 73, 204, 81, 178, 50, 208, 81, 202, 72, 44, 142, 207, 205, 47, 74,
        85, 178, 74, 75, 204, 41, 78, 173, 5, 0, 227, 50, 241, 134, 41, 0, 0, 0,
    ];

    #[tokio::test]
    async fn the_client_asks_for_and_decodes_gzip_responses() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = read_request(&mut socket).await;
            let mut response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                GZIPPED_EMPTY_PAGE.len()
            )
            .into_bytes();
            response.extend_from_slice(GZIPPED_EMPTY_PAGE);
            socket.write_all(&response).await.unwrap();
            head.to_ascii_lowercase()
        });

        let (_dir, storage) = storage_with_servers(&url, "");

        // The fake server answers one request; a second would hang, not fail.
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            SyncClient::new(&storage).pull_new_entries(&storage),
        )
        .await
        .expect("the pull finishes after one request")
        .unwrap();

        let request_head = server.await.unwrap();
        assert!(
            request_head
                .lines()
                .any(|line| line.starts_with("accept-encoding:") && line.contains("gzip")),
            "request did not offer gzip:\n{request_head}"
        );
        // Only a successfully decoded and parsed page reports online.
        assert_eq!(result.endpoint_status.state, SyncState::Online);
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{json_response, read_request, storage_with_servers};
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    const EMPTY_PAGE: &str = r#"{"entries":[],"total":0,"has_more":false}"#;

    /// A minimal HTTP/1.1 server that answers every request with one fixed
    /// response and counts the requests it received.
    async fn fake_server(status: &'static str, body: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let counter = counter.clone();
                tokio::spawn(async move {
                    read_request(&mut socket).await;
                    counter.fetch_add(1, Ordering::SeqCst);
                    let response = json_response(status, body);
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        (url, requests)
    }

    /// A URL on which nothing is listening.
    async fn closed_port_url() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        url
    }

    fn queue_text(storage: &LocalStorage, text: &str) {
        let flavors = ClipboardFlavors {
            text_plain: Some(text.to_string()),
            ..ClipboardFlavors::default()
        };
        let hash = flavors.payload_hash(ContentType::Text, None);
        storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .expect("a new entry is queued");
    }

    async fn pull_state(primary: &str, fallback: &str) -> SyncEndpointStatus {
        let (_dir, storage) = storage_with_servers(primary, fallback);
        let client = SyncClient::new(&storage);
        client
            .pull_new_entries(&storage)
            .await
            .unwrap()
            .endpoint_status
    }

    #[tokio::test]
    async fn a_rejected_password_is_reported_instead_of_online() {
        let (url, _) = fake_server("401 Unauthorized", r#"{"error":"Unauthorized"}"#).await;

        let status = pull_state(&url, "").await;

        assert_eq!(status.state, SyncState::Unauthorized);
        assert!(status.message.unwrap().contains("password"));
    }

    #[tokio::test]
    async fn an_unconfigured_server_is_reported_as_needing_setup() {
        let (url, _) = fake_server("403 Forbidden", r#"{"error":"Password not configured"}"#).await;

        let status = pull_state(&url, "").await;

        assert_eq!(status.state, SyncState::Unauthorized);
        assert!(status.message.unwrap().contains("admin page"));
    }

    #[tokio::test]
    async fn a_credential_rejection_outranks_another_endpoints_error() {
        let (failing, _) = fake_server("500 Internal Server Error", "{}").await;
        let (refusing, _) = fake_server("401 Unauthorized", "{}").await;

        for (primary, fallback) in [(&failing, &refusing), (&refusing, &failing)] {
            let status = pull_state(primary, fallback).await;
            assert_eq!(status.state, SyncState::Unauthorized);
            assert_eq!(status.url.as_deref(), Some(refusing.as_str()));
        }
    }

    #[tokio::test]
    async fn a_push_batch_pauses_when_any_endpoint_refuses_the_password() {
        let (failing, failing_requests) = fake_server("500 Internal Server Error", "{}").await;
        let (refusing, refusing_requests) = fake_server("401 Unauthorized", "{}").await;
        let (_dir, storage) = storage_with_servers(&failing, &refusing);
        for text in ["first", "second", "third"] {
            queue_text(&storage, text);
        }

        SyncClient::new(&storage)
            .sync_unsynced_entries(&storage)
            .await;

        assert_eq!(failing_requests.load(Ordering::SeqCst), 1);
        assert_eq!(refusing_requests.load(Ordering::SeqCst), 1);
        // Pausing leaves the whole queue for the next successful sync.
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 3);
    }

    #[test]
    fn sync_states_serialize_to_the_strings_the_frontend_knows() {
        // Must match KNOWN_STATES in src/lib/util/syncStatusStore.ts, which
        // folds anything else into "unreachable".
        for (state, expected) in [
            (SyncState::Checking, "checking"),
            (SyncState::Disabled, "disabled"),
            (SyncState::Online, "online"),
            (SyncState::Unreachable, "unreachable"),
            (SyncState::Unauthorized, "unauthorized"),
            (SyncState::Error, "error"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn a_server_error_is_reported_with_its_status() {
        let (url, _) = fake_server("500 Internal Server Error", r#"{"error":"boom"}"#).await;

        let status = pull_state(&url, "").await;

        assert_eq!(status.state, SyncState::Error);
        assert!(status.message.unwrap().contains("500"));
    }

    #[tokio::test]
    async fn a_reply_that_is_not_a_copywraith_response_is_an_error() {
        let (url, _) = fake_server("200 OK", "<html>captive portal</html>").await;

        let status = pull_state(&url, "").await;

        assert_eq!(status.state, SyncState::Error);
    }

    #[tokio::test]
    async fn a_usable_page_is_online() {
        let (url, _) = fake_server("200 OK", EMPTY_PAGE).await;

        let status = pull_state(&url, "").await;

        assert_eq!(status.state, SyncState::Online);
    }

    #[tokio::test]
    async fn a_rejection_outranks_an_unreachable_fallback() {
        let (url, _) = fake_server("401 Unauthorized", "{}").await;
        let closed = closed_port_url().await;

        // The server that answered says why sync fails; the dead endpoint
        // cannot, whichever order they are configured in.
        assert_eq!(
            pull_state(&closed, &url).await.state,
            SyncState::Unauthorized
        );
        assert_eq!(
            pull_state(&url, &closed).await.state,
            SyncState::Unauthorized
        );
    }

    #[tokio::test]
    async fn nothing_listening_is_unreachable() {
        let closed = closed_port_url().await;

        assert_eq!(pull_state(&closed, "").await.state, SyncState::Unreachable);
    }

    #[tokio::test]
    async fn a_push_batch_stops_at_the_first_credential_rejection() {
        let (url, requests) = fake_server("401 Unauthorized", "{}").await;
        let (_dir, storage) = storage_with_servers(&url, "");
        for text in ["first", "second", "third"] {
            queue_text(&storage, text);
        }

        SyncClient::new(&storage)
            .sync_unsynced_entries(&storage)
            .await;

        // Every further request would cost the server an Argon2id run and
        // could not succeed with the same password.
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_push_batch_continues_past_entry_specific_rejections() {
        let (url, requests) = fake_server("413 Payload Too Large", "{}").await;
        let (_dir, storage) = storage_with_servers(&url, "");
        for text in ["first", "second", "third"] {
            queue_text(&storage, text);
        }

        let client = SyncClient::new(&storage);
        client.sync_unsynced_entries(&storage).await;

        assert_eq!(requests.load(Ordering::SeqCst), 3);
        assert!(
            storage.get_unsynced_entries().unwrap().is_empty(),
            "refused entries are remembered and skipped on later passes"
        );

        // The next periodic pass sends nothing again.
        client.sync_unsynced_entries(&storage).await;
        assert_eq!(requests.load(Ordering::SeqCst), 3);

        // Sync Now (clear_push_errors) retries them.
        storage.clear_push_errors().unwrap();
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn copywraith_400_and_422_are_remembered_but_html_400_is_not() {
        for status in ["400 Bad Request", "422 Unprocessable Entity"] {
            let (url, _) = fake_server(status, r#"{"error":"clip is invalid"}"#).await;
            let (_dir, storage) = storage_with_servers(&url, "");
            queue_text(&storage, &format!("copywraith error {status}"));

            SyncClient::new(&storage)
                .sync_unsynced_entries(&storage)
                .await;
            assert!(
                storage.get_unsynced_entries().unwrap().is_empty(),
                "a Copywraith JSON error for {status} is remembered"
            );
        }

        for body in ["<html>bad request</html>", r#"{"error":""}"#, "{}"] {
            let (url, _) = fake_server("400 Bad Request", body).await;
            let (_dir, storage) = storage_with_servers(&url, "");
            queue_text(&storage, "not a copywraith error page");

            SyncClient::new(&storage)
                .sync_unsynced_entries(&storage)
                .await;
            assert_eq!(
                storage.get_unsynced_entries().unwrap().len(),
                1,
                "400 without a Copywraith error text stays queued: {body}"
            );
        }
    }

    #[tokio::test]
    async fn transient_http_errors_stay_queued_and_the_next_pass_retries() {
        for (status, body) in [
            ("502 Bad Gateway", "bad gateway"),
            ("503 Service Unavailable", "restarting"),
            ("404 Not Found", "<html>router page</html>"),
            ("429 Too Many Requests", r#"{"error":"slow down"}"#),
        ] {
            let (url, requests) = fake_server(status, body).await;
            let (_dir, storage) = storage_with_servers(&url, "");
            queue_text(&storage, "waiting clip");

            let client = SyncClient::new(&storage);
            client.sync_unsynced_entries(&storage).await;
            assert_eq!(
                storage.get_unsynced_entries().unwrap().len(),
                1,
                "{status} must leave the clip queued"
            );

            client.sync_unsynced_entries(&storage).await;
            assert_eq!(
                requests.load(Ordering::SeqCst),
                2,
                "{status} must be retried on the next pass"
            );
        }
    }

    #[tokio::test]
    async fn a_refusal_on_one_endpoint_is_not_remembered_while_the_other_is_unreachable() {
        let (primary, requests) = fake_server("413 Payload Too Large", "{}").await;
        let fallback = closed_port_url().await;
        let (_dir, storage) = storage_with_servers(&primary, &fallback);
        queue_text(&storage, "too big for one address");

        let client = SyncClient::new(&storage);
        client.sync_unsynced_entries(&storage).await;
        assert_eq!(
            storage.get_unsynced_entries().unwrap().len(),
            1,
            "the second address may accept it later, so it stays queued"
        );

        client.sync_unsynced_entries(&storage).await;
        assert_eq!(
            requests.load(Ordering::SeqCst),
            2,
            "the next pass tries the first address again"
        );
    }

    #[tokio::test]
    async fn a_refused_first_clip_does_not_keep_the_next_clip_from_syncing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let counter = counter.clone();
                tokio::spawn(async move {
                    read_request(&mut socket).await;
                    let index = counter.fetch_add(1, Ordering::SeqCst);
                    let response = if index == 0 {
                        json_response("413 Payload Too Large", "{}")
                    } else {
                        json_response("201 Created", CREATED_ENTRY_REPLY)
                    };
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        let (_dir, storage) = storage_with_servers(&url, "");
        queue_text(&storage, "too large for this server");
        queue_text(&storage, "small clip behind it");

        let client = SyncClient::new(&storage);
        client.sync_unsynced_entries(&storage).await;

        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 2);
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
        assert_eq!(storage.clear_push_errors().unwrap(), 1);
        let retried = storage.get_unsynced_entries().unwrap();
        assert_eq!(retried.len(), 1);
        assert_eq!(
            retried[0].best_plain_text().as_deref(),
            Some("too large for this server"),
            "the refused clip stays queued for Sync Now, the later clip synced"
        );
    }

    const CREATED_ENTRY_REPLY: &str = r#"{
        "entry": {
            "id": "01JQZ0R0000000000000000001",
            "content_type": "text",
            "text_content": "accepted",
            "starred": false,
            "created_at": "2026-09-01T00:00:00Z",
            "updated_at": "2026-09-01T00:00:00Z"
        },
        "created": true
    }"#;

    #[tokio::test]
    async fn a_successful_push_marks_the_entry_synced() {
        let (url, requests) = fake_server("201 Created", CREATED_ENTRY_REPLY).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        queue_text(&storage, "accepted");

        SyncClient::new(&storage)
            .sync_unsynced_entries(&storage)
            .await;

        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_push_answer_that_is_not_a_copywraith_reply_keeps_the_entry_queued() {
        let (url, requests) = fake_server("200 OK", "<html>captive portal</html>").await;
        let (_dir, storage) = storage_with_servers(&url, "");
        queue_text(&storage, "still waiting to sync");

        SyncClient::new(&storage)
            .sync_unsynced_entries(&storage)
            .await;

        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let unsynced = storage.get_unsynced_entries().unwrap();
        assert_eq!(
            unsynced.len(),
            1,
            "an unreadable 2xx must not acknowledge the push"
        );
    }

    #[tokio::test]
    async fn an_unreadable_push_reply_tries_the_fallback_endpoint() {
        let (primary, primary_requests) =
            fake_server("200 OK", "<html>captive portal</html>").await;
        let (fallback, fallback_requests) = fake_server("201 Created", CREATED_ENTRY_REPLY).await;
        let (_dir, storage) = storage_with_servers(&primary, &fallback);
        queue_text(&storage, "accepted by fallback");

        SyncClient::new(&storage)
            .sync_unsynced_entries(&storage)
            .await;

        assert_eq!(primary_requests.load(Ordering::SeqCst), 1);
        assert_eq!(fallback_requests.load(Ordering::SeqCst), 1);
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
    }

    #[tokio::test]
    async fn pushing_with_no_server_listening_is_unreachable() {
        let closed = closed_port_url().await;
        let (_dir, storage) = storage_with_servers(&closed, "");
        queue_text(&storage, "stranded");
        let entry = storage.get_unsynced_entries().unwrap().remove(0);
        let client = SyncClient::new(&storage);
        let endpoints = configured_server_urls(&storage.get_settings());

        let outcome = client.push_entry(&entry, &storage, &endpoints, "pw").await;

        assert_eq!(outcome, PushOutcome::Unreachable);
    }

    #[test]
    fn only_failure_states_back_off() {
        assert!(SyncState::Unreachable.is_failure());
        assert!(SyncState::Unauthorized.is_failure());
        assert!(SyncState::Error.is_failure());
        assert!(!SyncState::Online.is_failure());
        assert!(!SyncState::Disabled.is_failure());
        assert!(!SyncState::Checking.is_failure());
    }
}

#[cfg(test)]
mod probe_tests {
    use super::test_support::{json_response, read_request, storage_with_servers};
    use super::*;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    /// A fake server holding `history` (newest first) that pages it the way
    /// the real server does, and records each requested page size.
    async fn history_server(history: Vec<ClipboardEntry>) -> (String, Arc<Mutex<Vec<u32>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let limits = Arc::new(Mutex::new(Vec::new()));
        let recorded = limits.clone();
        let history = Arc::new(history);

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let history = history.clone();
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let head = read_request(&mut socket).await;
                    let target = head.split_whitespace().nth(1).unwrap();
                    let url = reqwest::Url::parse(&format!("http://fake{target}")).unwrap();
                    let query = |name: &str| {
                        url.query_pairs()
                            .find(|(key, _)| key == name)
                            .map(|(_, value)| value.into_owned())
                    };
                    let limit: u32 = query("limit").unwrap().parse().unwrap();
                    recorded.lock().unwrap().push(limit);

                    let cursor = query("before_updated_at").map(|updated_at| {
                        let updated_at = DateTime::parse_from_rfc3339(&updated_at)
                            .unwrap()
                            .with_timezone(&Utc);
                        (updated_at, query("before_id").unwrap())
                    });
                    let older: Vec<&ClipboardEntry> = history
                        .iter()
                        .filter(|entry| match &cursor {
                            Some((updated_at, id)) => {
                                (entry.updated_at, entry.id.as_str()) < (*updated_at, id.as_str())
                            }
                            None => true,
                        })
                        .collect();
                    let page = ListEntriesResponse {
                        entries: older
                            .iter()
                            .take(limit as usize)
                            .map(|entry| EntryResponse {
                                entry: (*entry).clone(),
                                blob_url: None,
                            })
                            .collect(),
                        total: history.len() as u64,
                        has_more: older.len() > limit as usize,
                    };
                    let response = json_response("200 OK", &serde_json::to_string(&page).unwrap());
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        (base, limits)
    }

    /// `count` text entries, newest first, one minute apart.
    fn history(count: usize) -> Vec<ClipboardEntry> {
        let oldest = DateTime::parse_from_rfc3339("2026-09-01T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        (0..count)
            .rev()
            .map(|index| {
                let mut entry = ClipboardEntry::new_text(format!("entry {index}"));
                entry.id = format!("01JQZ0R00000000000000{index:05}");
                entry.created_at = oldest + chrono::Duration::minutes(index as i64);
                entry.updated_at = entry.created_at;
                entry
            })
            .collect()
    }

    fn storage_for(
        url: &str,
        watermark: Option<&ClipboardEntry>,
    ) -> (tempfile::TempDir, LocalStorage) {
        let (dir, storage) = storage_with_servers(url, "");
        if let Some(entry) = watermark {
            storage
                .save_sync_watermark(&entry.updated_at.to_rfc3339(), &entry.id)
                .unwrap();
        }
        (dir, storage)
    }

    #[tokio::test]
    async fn an_unchanged_server_costs_one_single_entry_request() {
        let history = history(150);
        let newest = history[0].clone();
        let (url, limits) = history_server(history).await;
        let (_dir, storage) = storage_for(&url, Some(&newest));

        let result = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();

        assert_eq!(result.pulled, 0);
        assert_eq!(*limits.lock().unwrap(), [PROBE_PAGE_SIZE]);
    }

    #[tokio::test]
    async fn new_entries_found_by_the_probe_are_fetched_in_full_pages() {
        let history = history(150);
        // Three entries (indexes 0-2) are newer than the watermark.
        let watermark = history[3].clone();
        let (url, limits) = history_server(history).await;
        let (_dir, storage) = storage_for(&url, Some(&watermark));

        let result = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();

        assert_eq!(result.pulled, 3);
        assert_eq!(*limits.lock().unwrap(), [PROBE_PAGE_SIZE, PAGE_SIZE]);
    }

    #[tokio::test]
    async fn a_first_pull_walks_full_pages_and_the_next_pass_only_probes() {
        let (url, limits) = history_server(history(150)).await;
        let (_dir, storage) = storage_for(&url, None);
        let client = SyncClient::new(&storage);

        assert_eq!(client.pull_new_entries(&storage).await.unwrap().pulled, 150);
        assert_eq!(client.pull_new_entries(&storage).await.unwrap().pulled, 0);

        assert_eq!(
            *limits.lock().unwrap(),
            [PAGE_SIZE, PAGE_SIZE, PROBE_PAGE_SIZE]
        );
    }

    #[tokio::test]
    async fn concurrent_pulls_run_one_after_the_other() {
        let (url, limits) = history_server(history(150)).await;
        let (_dir, storage) = storage_for(&url, None);
        let client = SyncClient::new(&storage);

        let (first, second) = tokio::join!(
            client.pull_new_entries(&storage),
            client.pull_new_entries(&storage)
        );

        // The second pull starts from the watermark the first one left, so the
        // history is walked once rather than twice.
        assert_eq!(first.unwrap().pulled + second.unwrap().pulled, 150);
        assert_eq!(
            *limits.lock().unwrap(),
            [PAGE_SIZE, PAGE_SIZE, PROBE_PAGE_SIZE]
        );
    }
}

#[cfg(test)]
mod wake_tests {
    use super::*;

    #[tokio::test]
    async fn a_sync_request_made_before_the_loop_waits_is_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        let client = SyncClient::new(&storage);

        // The loop may be mid-pass when a star is toggled; the request must
        // still cut its next sleep short.
        client.request_sync();

        tokio::time::timeout(Duration::from_secs(1), client.sync_requested())
            .await
            .expect("a pending sync request wakes the loop immediately");
    }
}

#[cfg(test)]
mod cursor_reset_tests {
    use super::test_support::{json_response, read_request, storage_with_servers};
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn settings(primary: &str, fallback: &str) -> Settings {
        Settings {
            server_url_primary: primary.to_string(),
            server_url_fallback: fallback.to_string(),
            ..Settings::default()
        }
    }

    #[test]
    fn a_different_server_counts_as_a_change() {
        let before = settings("http://192.168.1.5:3742", "http://100.64.0.10:3742");

        for after in [
            settings("http://192.168.1.9:3742", "http://100.64.0.10:3742"),
            settings("http://192.168.1.5:3742", ""),
            settings("", ""),
        ] {
            assert!(server_endpoints_changed(&before, &after), "{after:?}");
        }
    }

    #[test]
    fn the_same_servers_written_differently_are_not_a_change() {
        let before = settings("http://192.168.1.5:3742", "http://100.64.0.10:3742");

        for after in [
            settings("http://192.168.1.5:3742/", " http://100.64.0.10:3742 "),
            settings("http://100.64.0.10:3742", "http://192.168.1.5:3742"),
        ] {
            assert!(!server_endpoints_changed(&before, &after), "{after:?}");
        }

        // A fallback that repeats the primary is the same single server.
        assert!(!server_endpoints_changed(
            &settings("http://192.168.1.5:3742", ""),
            &settings("http://192.168.1.5:3742", "http://192.168.1.5:3742/"),
        ));
    }

    /// One page holding a single entry. Signals `received` once the request
    /// has arrived and answers only after `release` fires.
    async fn held_page_server(
        received: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            received.send(()).unwrap();
            release.await.unwrap();

            let page = ListEntriesResponse {
                entries: vec![EntryResponse {
                    entry: ClipboardEntry::new_text("from the old server".to_string()),
                    blob_url: None,
                }],
                total: 1,
                has_more: false,
            };
            let response = json_response("200 OK", &serde_json::to_string(&page).unwrap());
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        url
    }

    #[tokio::test]
    async fn a_pull_in_flight_during_a_reset_does_not_restore_the_old_watermark() {
        let (received, request_arrived) = tokio::sync::oneshot::channel();
        let (release, held) = tokio::sync::oneshot::channel();
        let url = held_page_server(received, held).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);

        let pull = client.pull_new_entries(&storage);
        let reset_mid_pull = async {
            // Switch servers while the pull's request is in flight.
            tokio::time::timeout(Duration::from_secs(5), request_arrived)
                .await
                .expect("the pull never sent its request")
                .unwrap();
            client.reset_pull_cursor(&storage);
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(pull, reset_mid_pull);

        assert_eq!(result.unwrap().pulled, 1);
        assert_eq!(storage.get_sync_watermark(), None);
        assert!(client.pull_state.lock().unwrap().watermark.is_none());
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn small_requests_keep_the_base_deadline() {
        assert_eq!(transfer_timeout(0), Duration::from_secs(30));
        assert_eq!(transfer_timeout(100 * 1024), Duration::from_secs(30));
    }

    #[test]
    fn large_transfers_get_time_for_their_size() {
        // The largest Android share: 64 MiB, which is ~85 MiB as base64.
        let base64_len = (64 * 1024 * 1024) / 3 * 4;
        let deadline = transfer_timeout(base64_len);

        // At 5 Mbit/s the upload needs about 140 s; the old 30 s deadline
        // could never be met.
        assert!(deadline > Duration::from_secs(600), "{deadline:?}");
    }

    #[test]
    fn server_supplied_sizes_cannot_make_deadlines_endless() {
        assert_eq!(transfer_timeout(u64::MAX), Duration::from_secs(3600));
        assert!(transfer_timeout(MAX_BLOB_BYTES) < Duration::from_secs(3600));
    }

    #[test]
    fn push_size_counts_the_blob_and_every_text_field() {
        let req = CreateEntryRequest {
            content_type: ContentType::Html,
            text_content: Some("a".repeat(10)),
            flavors: Some(ClipboardFlavors {
                text_plain: Some("b".repeat(20)),
                text_html: Some("c".repeat(30)),
                text_rtf: Some("d".repeat(40)),
                file_list: None,
            }),
            blob_base64: Some("e".repeat(50)),
            source_app: None,
            starred: Some(false),
            content_hash: "hash".to_string(),
        };

        assert_eq!(push_payload_bytes(&req), 150);
    }
}
