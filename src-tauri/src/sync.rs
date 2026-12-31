use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use copywraith_core::api_types::{
    CreateEntryRequest, CreateEntryResponse, EntryResponse, ErrorResponse, ListEntriesResponse,
};
use copywraith_core::content::{bytes_to_base64, hash_bytes};
use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use serde::Serialize;

use crate::{
    models::Settings,
    storage::{LocalStorage, RemoteReconcile},
};

/// Run one retention sweep after a pull that brought entries, not per entry.
fn apply_retention_after_pull(storage: &LocalStorage, pulled: usize) {
    if pulled == 0 {
        return;
    }
    if let Err(error) = storage.apply_configured_retention_at(Utc::now()) {
        log::warn!(
            "Failed to apply local retention limits after sync: {}",
            error
        );
    }
}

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

/// What a push-batch request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushBatchOutcome {
    /// This call ran the push batch (entries may have been empty or failed).
    Ran,
    /// Another push batch was already running, so this call did nothing.
    AlreadyRunning,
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
    /// A descending walk that has finished some pages but not yet reached the
    /// watermark or the end of history. It is persisted so a restarted or
    /// cancelled pull continues from the last finished page.
    pending: Option<PendingWalk>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingWalk {
    /// Newest key observed when this walk began. It becomes the watermark once
    /// the walk finishes without a blocking error.
    top: (DateTime<Utc>, String),
    /// Last key of the newest page that was completely handled. The next
    /// request asks for entries older than this key.
    before: (DateTime<Utc>, String),
}

/// What handling one page of remote entries did.
struct PageIngest {
    /// The page reached the key where the walk stops (watermark or saved top).
    reached_stop: bool,
    /// A transient or local failure stopped the pass before the page was
    /// completely handled. The saved boundary stays in front of this page.
    error: Option<anyhow::Error>,
}

/// What ingesting one remote entry did.
#[derive(Debug)]
enum IngestOutcome {
    Inserted,
    AlreadyPresent,
    /// The server answered for this entry but could not deliver usable
    /// content (for example a 5xx blob, a hash mismatch or an empty blob).
    /// Remember the id and retry the clip itself later.
    Failed(String),
    /// The blob is permanently gone (404/410); skip the entry.
    Gone,
}

/// What fetching one remote blob did.
enum BlobFetch {
    Data(Vec<u8>),
    Gone,
    EntryFailure(String),
}

/// Delay before retrying one failed clip: 1 minute, 5 minutes, 30 minutes,
/// 4 hours, then once a day.
fn failed_entry_backoff(attempts: u32) -> chrono::Duration {
    let seconds = match attempts {
        0 | 1 => 60,
        2 => 5 * 60,
        3 => 30 * 60,
        4 => 4 * 60 * 60,
        _ => 24 * 60 * 60,
    };
    chrono::Duration::seconds(seconds)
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

/// How many remembered failed clips a background pull retries at most.
const BACKGROUND_RETRY_LIMIT: usize = 20;

/// Stop retrying a clip after this many failed attempts and log it.
const MAX_FAILED_ENTRY_ATTEMPTS: u32 = 10;

pub struct SyncClient {
    #[cfg(test)]
    protocol_lock: tokio::sync::Mutex<()>,
    #[cfg(test)]
    pending_protocol_changes: Mutex<usize>,
    http: reqwest::Client,
    /// Wakes the periodic sync loop early, e.g. after a local change that
    /// should reach the server without waiting for the next interval.
    wake: tokio::sync::Notify,
    pull_state: Mutex<PullState>,
    /// Serializes pulls. The periodic loop, manual sync and the mobile resume
    /// refresh can all start one; running them side by side only walks the same
    /// pages twice.
    pull_lock: tokio::sync::Mutex<()>,
    /// Keeps one push batch running at a time. A second request returns at once
    /// so the loop can keep pulling while a slow upload is in flight.
    push_lock: tokio::sync::Mutex<()>,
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
        let pending = storage.get_pending_pull().and_then(|pending| {
            let top = DateTime::parse_from_rfc3339(&pending.top_updated_at).ok()?;
            let before = DateTime::parse_from_rfc3339(&pending.before_updated_at).ok()?;
            Some(PendingWalk {
                top: (top.with_timezone(&Utc), pending.top_id),
                before: (before.with_timezone(&Utc), pending.before_id),
            })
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
                pending,
            }),
            pull_lock: tokio::sync::Mutex::new(()),
            push_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            protocol_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            pending_protocol_changes: Mutex::new(0),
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
        state.pending = None;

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

    pub async fn sync_unsynced_entries(&self, storage: &LocalStorage) -> PushBatchOutcome {
        let Ok(_push_guard) = self.push_lock.try_lock() else {
            log::debug!("A push batch is already running; skipping this request");
            return PushBatchOutcome::AlreadyRunning;
        };

        let entries = match storage.get_unsynced_entries() {
            Ok(entries) => entries,
            Err(e) => {
                log::error!("Failed to read unsynced entries: {}", e);
                return PushBatchOutcome::Ran;
            }
        };

        if entries.is_empty() {
            return PushBatchOutcome::Ran;
        }

        // Resolve the endpoint configuration once for the whole batch. Reading
        // it per entry costs a database lock and seven queries each time, which
        // is significant when a first-run push has hundreds of entries queued.
        let settings = storage.get_settings();
        let server_urls = configured_server_urls(&settings);
        if server_urls.is_empty() {
            return PushBatchOutcome::Ran; // No server configured, skip sync
        }

        for entry in entries {
            match self
                .push_entry(&entry, storage, &server_urls, &settings.api_key)
                .await
            {
                PushOutcome::Rejected(rejection) if rejection.is_credential_problem() => {
                    log::warn!("Server rejected the sync credentials; pausing this push batch");
                    return PushBatchOutcome::Ran;
                }
                PushOutcome::Unreachable => {
                    // Every remaining entry would wait out the same connect
                    // timeout on every endpoint before failing too.
                    log::debug!("No sync server reachable; pausing this push batch");
                    return PushBatchOutcome::Ran;
                }
                PushOutcome::Synced | PushOutcome::Rejected(_) | PushOutcome::Failed => {}
            }
        }
        PushBatchOutcome::Ran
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

        // Older servers check the v1 hash. Upgraded servers verify it and
        // store the typed hash. Local lookups always use the typed hash.
        let content_hash = flavors
            .legacy_rich_hash(entry.content_type, entry.blob_hash.as_deref())
            .unwrap_or_else(|| {
                flavors.payload_hash(entry.content_type, entry.blob_hash.as_deref())
            });

        let blob_base64 = if let Some(ref hash) = entry.blob_hash {
            storage
                .get_blob(hash)
                .ok()
                .flatten()
                .map(|data| bytes_to_base64(&data))
        } else {
            None
        };

        let starred = match storage.star_to_push(&entry.id) {
            Ok(starred) => starred,
            Err(e) => {
                log::error!("Failed to read the star of entry {}: {}", entry.id, e);
                return PushOutcome::Failed;
            }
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
            starred,
            content_hash,
        };

        // A queued clip can have been deleted, edited or copied again with a
        // Windows local-only marker while a previous upload was in progress.
        match storage.can_push(entry) {
            Ok(true) => {}
            Ok(false) => return PushOutcome::Failed,
            Err(error) => {
                log::warn!("Cannot verify upload eligibility: {error}");
                return PushOutcome::Failed;
            }
        }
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

    /// Persist progress through a pull walk, unless a reset happened while the
    /// page was being handled.
    fn remember_pending(&self, storage: &LocalStorage, generation: u64, walk: PendingWalk) {
        let mut state = self.pull_state.lock().unwrap();
        if state.generation != generation {
            return;
        }
        let stored = crate::storage::PendingPull {
            top_updated_at: walk.top.0.to_rfc3339(),
            top_id: walk.top.1.clone(),
            before_updated_at: walk.before.0.to_rfc3339(),
            before_id: walk.before.1.clone(),
        };
        // Persisted under the lock so a concurrent reset cannot interleave
        // with this write.
        if let Err(e) = storage.save_pending_pull(&stored) {
            log::warn!("Failed to persist pull progress: {}", e);
        }
        state.pending = Some(walk);
    }

    /// Fetch the next page for a pull walk, or the status result that ends the
    /// pull when no endpoint answered with a usable page.
    async fn fetch_next_page(
        &self,
        server_urls: &mut [ServerEndpoint],
        api_key: &str,
        page_size: u32,
        before_cursor: &Option<(String, String)>,
        pulled: usize,
    ) -> Result<FetchEntriesResult, PullSyncResult> {
        match self
            .fetch_entries_page_with_fallback(
                server_urls,
                api_key,
                page_size,
                before_cursor
                    .as_ref()
                    .map(|(updated_at, id)| (updated_at.as_str(), id.as_str())),
            )
            .await
        {
            PageFetch::Page(result) => {
                if result.endpoint_index > 0 {
                    server_urls.swap(0, result.endpoint_index);
                }
                Ok(result)
            }
            PageFetch::Rejected {
                endpoint,
                rejection,
            } => Err(PullSyncResult {
                pulled,
                endpoint_status: SyncEndpointStatus::rejected(&endpoint, rejection),
            }),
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
                Err(PullSyncResult {
                    pulled,
                    endpoint_status,
                })
            }
        }
    }

    /// Ingest every entry of one page until `stop_at`. Entry-specific failures
    /// are remembered and counted as handled so the page can finish; a network
    /// or local failure stops the page and the pass.
    #[allow(clippy::too_many_arguments)]
    async fn ingest_page_entries(
        &self,
        server_urls: &[ServerEndpoint],
        api_key: &str,
        page: &ListEntriesResponse,
        stop_at: Option<&(DateTime<Utc>, String)>,
        storage: &LocalStorage,
        generation: u64,
        pulled: &mut usize,
    ) -> PageIngest {
        let mut reached_stop = false;

        for remote in &page.entries {
            if let Some((stop_updated_at, stop_id)) = stop_at {
                let entry_key = (remote.entry.updated_at, remote.entry.id.as_str());
                if entry_key <= (*stop_updated_at, stop_id.as_str()) {
                    // Sorted by (updated_at DESC, id DESC): every remaining
                    // entry is at or below the stopping key too.
                    reached_stop = true;
                    break;
                }
            }

            match self
                .ingest_remote_entry(server_urls, api_key, remote, storage)
                .await
            {
                Ok(IngestOutcome::Inserted) => *pulled += 1,
                Ok(IngestOutcome::AlreadyPresent) | Ok(IngestOutcome::Gone) => {}
                Ok(IngestOutcome::Failed(reason)) => {
                    log::warn!(
                        "Failed to ingest remote entry {}: {}",
                        remote.entry.id,
                        reason
                    );
                    if let Err(e) = self.remember_failed_entry(storage, generation, remote, &reason)
                    {
                        return PageIngest {
                            reached_stop: false,
                            error: Some(e),
                        };
                    }
                }
                Err(e) => {
                    log::warn!("Stopping pull at entry {}: {}", remote.entry.id, e);
                    return PageIngest {
                        reached_stop: false,
                        error: Some(e),
                    };
                }
            }
        }

        PageIngest {
            reached_stop,
            error: None,
        }
    }

    fn with_generation<T>(
        &self,
        generation: u64,
        action: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        let state = self.pull_state.lock().unwrap();
        if state.generation != generation {
            return Ok(None);
        }
        action().map(Some)
    }

    fn remember_failed_entry(
        &self,
        storage: &LocalStorage,
        generation: u64,
        remote: &EntryResponse,
        reason: &str,
    ) -> anyhow::Result<()> {
        let entry_json = serde_json::to_string(remote)?;
        let now = Utc::now();
        let entry_id = remote.entry.id.clone();
        let attempts = self.with_generation(generation, || {
            let attempts = storage.record_failed_sync_entry(
                &entry_id,
                &entry_json,
                reason,
                now,
                |attempts| now + failed_entry_backoff(attempts),
            )?;
            if attempts >= MAX_FAILED_ENTRY_ATTEMPTS {
                storage.remove_failed_sync_entry(&entry_id)?;
            }
            Ok(attempts)
        })?;
        if let Some(attempts) = attempts {
            if attempts >= MAX_FAILED_ENTRY_ATTEMPTS {
                log::warn!(
                    "Giving up retrying remote entry {} after {} failed attempts: {}",
                    entry_id,
                    attempts,
                    reason
                );
            }
        }
        Ok(())
    }

    fn remove_failed_entry(
        &self,
        storage: &LocalStorage,
        generation: u64,
        entry_id: &str,
    ) -> anyhow::Result<()> {
        self.with_generation(generation, || storage.remove_failed_sync_entry(entry_id))?;
        Ok(())
    }

    /// Retry remembered failed clips that are due now (or all of them when
    /// Sync Now asks). Failures here only end the retry phase, not the pass.
    async fn retry_failed_entries(
        &self,
        server_urls: &mut [ServerEndpoint],
        api_key: &str,
        storage: &LocalStorage,
        generation: u64,
        retry_all: bool,
        pulled: &mut usize,
    ) {
        let due_by = if retry_all { None } else { Some(Utc::now()) };
        let limit = if retry_all {
            crate::storage::MAX_FAILED_SYNC_ENTRIES
        } else {
            BACKGROUND_RETRY_LIMIT
        };
        let failed = match storage.list_failed_sync_entries(due_by, limit) {
            Ok(failed) => failed,
            Err(e) => {
                log::warn!("Failed to read remembered failed sync entries: {}", e);
                return;
            }
        };
        for entry in failed {
            if self.pull_state.lock().unwrap().generation != generation {
                return;
            }
            let remote: EntryResponse = match serde_json::from_str(&entry.entry_json) {
                Ok(remote) => remote,
                Err(e) => {
                    log::warn!(
                        "Dropping unreadable remembered sync entry {}: {}",
                        entry.entry_id,
                        e
                    );
                    if let Err(e) = self.remove_failed_entry(storage, generation, &entry.entry_id) {
                        log::warn!("Failed to remove remembered sync entry: {}", e);
                        return;
                    }
                    continue;
                }
            };
            match self
                .ingest_remote_entry(server_urls, api_key, &remote, storage)
                .await
            {
                Ok(IngestOutcome::Inserted) => {
                    *pulled += 1;
                    if let Err(e) = self.remove_failed_entry(storage, generation, &entry.entry_id) {
                        log::warn!(
                            "Failed to remove retried sync entry {}: {}",
                            entry.entry_id,
                            e
                        );
                        return;
                    }
                }
                Ok(IngestOutcome::AlreadyPresent) | Ok(IngestOutcome::Gone) => {
                    if let Err(e) = self.remove_failed_entry(storage, generation, &entry.entry_id) {
                        log::warn!(
                            "Failed to remove retried sync entry {}: {}",
                            entry.entry_id,
                            e
                        );
                        return;
                    }
                }
                Ok(IngestOutcome::Failed(reason)) => {
                    log::warn!(
                        "Retry for remote entry {} failed: {}",
                        entry.entry_id,
                        reason
                    );
                    if let Err(e) =
                        self.remember_failed_entry(storage, generation, &remote, &reason)
                    {
                        log::warn!(
                            "Failed to record retry for remote entry {}: {}",
                            entry.entry_id,
                            e
                        );
                        return;
                    }
                }
                Err(e) => {
                    log::warn!(
                        "Retry for remote entry {} stopped retries: {}",
                        entry.entry_id,
                        e
                    );
                    return;
                }
            }
        }
    }

    pub async fn pull_new_entries(&self, storage: &LocalStorage) -> anyhow::Result<PullSyncResult> {
        self.pull_and_apply_retention(storage, false).await
    }

    /// Pull and retry every remembered failed clip now, regardless of backoff.
    /// Sync Now uses this; the background loop uses the due schedule.
    pub async fn pull_new_entries_retrying_all(
        &self,
        storage: &LocalStorage,
    ) -> anyhow::Result<PullSyncResult> {
        self.pull_and_apply_retention(storage, true).await
    }

    /// One sweep after the pass, however it ended.
    async fn pull_and_apply_retention(
        &self,
        storage: &LocalStorage,
        retry_all: bool,
    ) -> anyhow::Result<PullSyncResult> {
        let result = self.pull_new_entries_inner(storage, retry_all).await;
        if let Ok(result) = &result {
            apply_retention_after_pull(storage, result.pulled);
        }
        result
    }

    async fn pull_new_entries_inner(
        &self,
        storage: &LocalStorage,
        retry_all: bool,
    ) -> anyhow::Result<PullSyncResult> {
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
        let mut pulled = 0usize;
        let mut active_endpoint: Option<ServerEndpoint> = None;
        let mut server_answered = false;

        let walk_result: anyhow::Result<Option<PullSyncResult>> = 'walk: {
            let (initialized, watermark, pending) = {
                let state = self.pull_state.lock().unwrap();
                (
                    state.initialized,
                    state.watermark.clone(),
                    state.pending.clone(),
                )
            };

            let mut pending = pending;
            // Newest (updated_at, id) covered by this pass. When resuming it starts
            // at the saved top, which the head scan below may move forward.
            let mut newest_seen: Option<(DateTime<Utc>, String)> =
                pending.as_ref().map(|walk| walk.top.clone());

            // First, when a walk is pending, scan from the top of the server down to
            // the pending walk's top. That brings in clips copied since the walk
            // started without waiting for the older history to finish.
            if let Some(saved_walk) = pending.clone() {
                let saved_top = saved_walk.top.clone();
                let mut head_before: Option<(String, String)> = None;
                let mut head_page_size = PROBE_PAGE_SIZE;
                let mut head_new_top: Option<(DateTime<Utc>, String)> = None;

                loop {
                    let fetch_result = match self
                        .fetch_next_page(
                            &mut server_urls,
                            &api_key,
                            head_page_size,
                            &head_before,
                            pulled,
                        )
                        .await
                    {
                        Ok(result) => {
                            server_answered = true;
                            result
                        }
                        Err(result) => break 'walk Ok(Some(result)),
                    };
                    if active_endpoint.is_none() {
                        active_endpoint = Some(server_urls[0].clone());
                    }

                    let page = fetch_result.page;
                    let Some(first) = page.entries.first() else {
                        break;
                    };
                    if head_new_top.is_none() {
                        let first_key = (first.entry.updated_at, first.entry.id.clone());
                        if first_key <= saved_top {
                            break;
                        }
                        head_new_top = Some(first_key);
                    }

                    let outcome = self
                        .ingest_page_entries(
                            &server_urls,
                            &api_key,
                            &page,
                            Some(&saved_top),
                            storage,
                            generation,
                            &mut pulled,
                        )
                        .await;
                    if let Some(error) = outcome.error {
                        break 'walk Err(error);
                    }
                    if outcome.reached_stop || !page.has_more {
                        break;
                    }
                    let Some(last) = page.entries.last() else {
                        break;
                    };
                    head_before = Some((last.entry.updated_at.to_rfc3339(), last.entry.id.clone()));
                    head_page_size = PAGE_SIZE;
                }

                if let Some(new_top) = head_new_top {
                    if let Some(walk) = pending.as_mut() {
                        walk.top = new_top.clone();
                        newest_seen = Some(new_top);
                        self.remember_pending(storage, generation, walk.clone());
                    }
                }
            }

            // Continue the descending walk of history: from the saved boundary when
            // one exists, otherwise from the top (a one-entry probe once a
            // watermark exists).
            let mut before_cursor: Option<(String, String)> = pending
                .as_ref()
                .map(|walk| (walk.before.0.to_rfc3339(), walk.before.1.clone()));
            let mut page_size = if pending.is_some() {
                PAGE_SIZE
            } else if initialized && watermark.is_some() {
                PROBE_PAGE_SIZE
            } else {
                PAGE_SIZE
            };
            let stop_at = if initialized { watermark.clone() } else { None };

            loop {
                let fetch_result = match self
                    .fetch_next_page(
                        &mut server_urls,
                        &api_key,
                        page_size,
                        &before_cursor,
                        pulled,
                    )
                    .await
                {
                    Ok(result) => {
                        server_answered = true;
                        result
                    }
                    Err(result) => break 'walk Ok(Some(result)),
                };
                if active_endpoint.is_none() {
                    active_endpoint = Some(server_urls[0].clone());
                }

                let page = fetch_result.page;
                if page.entries.is_empty() {
                    break;
                }

                if newest_seen.is_none() {
                    let first = &page.entries[0].entry;
                    newest_seen = Some((first.updated_at, first.id.clone()));
                }

                let outcome = self
                    .ingest_page_entries(
                        &server_urls,
                        &api_key,
                        &page,
                        stop_at.as_ref(),
                        storage,
                        generation,
                        &mut pulled,
                    )
                    .await;
                if let Some(error) = outcome.error {
                    break 'walk Err(error);
                }
                if outcome.reached_stop || !page.has_more {
                    break;
                }

                let Some(last_entry) = page.entries.last() else {
                    break;
                };
                let before = (last_entry.entry.updated_at, last_entry.entry.id.clone());
                let Some(top) = newest_seen.clone() else {
                    break;
                };
                let walk = PendingWalk {
                    top,
                    before: before.clone(),
                };
                self.remember_pending(storage, generation, walk);

                before_cursor = Some((before.0.to_rfc3339(), before.1));
                // The probe found something new; fetch the rest in full pages.
                page_size = PAGE_SIZE;
            }

            // Advance the watermark to the newest entry we covered, only forward
            // (never move the watermark backwards, e.g. if the previous newest
            // entry was deleted on the server). A finished walk clears its pending
            // progress. Any transient or local failure returned above, leaving the
            // saved boundary in front of the unfinished page.
            if let Some((updated_at, id)) = newest_seen {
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
                    if state.pending.take().is_some() {
                        if let Err(e) = storage.clear_pending_pull() {
                            log::warn!("Failed to clear pull progress: {}", e);
                        }
                    }
                    state.initialized = true;
                }
            }
            Ok(None)
        };

        if server_answered {
            self.retry_failed_entries(
                &mut server_urls,
                &api_key,
                storage,
                generation,
                retry_all,
                &mut pulled,
            )
            .await;
        }

        match walk_result {
            Err(error) => return Err(error),
            Ok(Some(mut result)) => {
                result.pulled = pulled;
                return Ok(result);
            }
            Ok(None) => {}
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
                            Ok(reply) if reply.entry.entry.content_type != req.content_type => {
                                // A v1 server may have conflated markup and its
                                // plain source. Never acknowledge the wrong row.
                                rejection = Some(Rejection::UnreadableResponse.outrank(rejection));
                                every_endpoint_refused_clip = false;
                            }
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
    ) -> anyhow::Result<IngestOutcome> {
        if remote.unreadable {
            log::warn!("Skipping unreadable remote entry {}", remote.entry.id);
            return Ok(IngestOutcome::Gone);
        }

        let mut blob_data: Option<Vec<u8>> = None;
        let remote_flavors = resolved_remote_flavors(&remote.entry);
        if !remote_entry_has_content(&remote.entry, &remote_flavors) {
            log::warn!(
                "Skipping remote entry {} with no text, files or picture",
                remote.entry.id
            );
            return Ok(IngestOutcome::Gone);
        }

        let content_hash = if let Some(hash) = remote.entry.blob_hash.as_deref() {
            remote_flavors.payload_hash(remote.entry.content_type, Some(hash))
        } else if remote.entry.content_type == ContentType::Image {
            match self.fetch_blob_data(server_urls, api_key, remote).await? {
                BlobFetch::Data(data) => {
                    if data.is_empty() {
                        return Ok(IngestOutcome::Failed("blob is empty".to_string()));
                    }
                    let hash = hash_bytes(&data);
                    blob_data = Some(data);
                    remote_flavors.payload_hash(ContentType::Image, Some(&hash))
                }
                BlobFetch::Gone => {
                    log::warn!(
                        "Blob for {} is unavailable on all reachable servers; skipping entry",
                        remote.entry.id
                    );
                    return Ok(IngestOutcome::Gone);
                }
                BlobFetch::EntryFailure(reason) => return Ok(IngestOutcome::Failed(reason)),
            }
        } else {
            remote_flavors.payload_hash(remote.entry.content_type, None)
        };

        let reconciled = storage.reconcile_remote_entry_by_content_hash(
            &content_hash,
            remote.entry.updated_at,
            remote.entry.starred,
        )?;
        if !matches!(reconciled, RemoteReconcile::NotFound) {
            let expected = remote
                .entry
                .blob_hash
                .clone()
                .or_else(|| blob_data.as_deref().map(hash_bytes));
            let intact = match expected {
                Some(hash) => storage
                    .get_blob(&hash)?
                    .is_some_and(|data| hash_bytes(&data) == hash),
                None => true,
            };
            if intact {
                return Ok(if matches!(reconciled, RemoteReconcile::Revived) {
                    IngestOutcome::Inserted
                } else {
                    IngestOutcome::AlreadyPresent
                });
            }
        }

        if remote.entry.blob_hash.is_some() && blob_data.is_none() {
            match self.fetch_blob_data(server_urls, api_key, remote).await? {
                BlobFetch::Data(data) => {
                    if data.is_empty() {
                        return Ok(IngestOutcome::Failed("blob is empty".to_string()));
                    }
                    let actual_hash = hash_bytes(&data);
                    if let Some(expected_hash) = remote.entry.blob_hash.as_deref() {
                        if actual_hash != expected_hash {
                            return Ok(IngestOutcome::Failed("blob hash mismatch".to_string()));
                        }
                    } else if remote.entry.content_type == ContentType::Image
                        && actual_hash != content_hash
                    {
                        return Ok(IngestOutcome::Failed("image hash mismatch".to_string()));
                    }
                    blob_data = Some(data);
                }
                BlobFetch::Gone => {
                    log::warn!(
                        "Blob for {} is unavailable on all reachable servers; skipping entry",
                        remote.entry.id
                    );
                    return Ok(IngestOutcome::Gone);
                }
                BlobFetch::EntryFailure(reason) => return Ok(IngestOutcome::Failed(reason)),
            }
        }

        // One transaction for the row, its starred flag, and its synced flag.
        // Doing these as three separate statements costs three fsyncs per
        // entry, which is the dominant cost of a bulk pull on mobile.
        //
        // The server's id and timestamps are carried through rather than
        // regenerated, so an entry is the same entry on every device and the
        // local list stays in true chronological order.
        let inserted = storage.insert_remote_entry(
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
        )?;
        Ok(
            if inserted || matches!(reconciled, RemoteReconcile::Revived) {
                IngestOutcome::Inserted
            } else {
                IngestOutcome::AlreadyPresent
            },
        )
    }

    /// Download a remote entry's blob.
    ///
    /// A 404/410 means the blob is permanently gone. A different non-success
    /// answer (5xx, 4xx) is an entry-specific failure to retry later, and a
    /// connection/read error is a transient failure that stops the pass.
    async fn fetch_blob_data(
        &self,
        server_urls: &[ServerEndpoint],
        api_key: &str,
        remote: &EntryResponse,
    ) -> anyhow::Result<BlobFetch> {
        let mut last_error: Option<anyhow::Error> = None;
        let mut saw_gone = false;
        let mut saw_entry_failure: Option<String> = None;
        let timeout = transfer_timeout(remote.entry.blob_size.unwrap_or(MAX_BLOB_BYTES));

        let id = match ulid::Ulid::from_string(&remote.entry.id) {
            Ok(id) => id,
            Err(_) => {
                return Ok(BlobFetch::EntryFailure(
                    "invalid remote entry id".to_string(),
                ))
            }
        };

        for (index, endpoint) in server_urls.iter().enumerate() {
            // The server response is untrusted. Never send the bearer password
            // to a blob URL supplied by it, even when that URL is absolute.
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

            let status = response.status();
            if !status.is_success() {
                let reason = format!("server returned HTTP {status} for blob");
                last_error = Some(anyhow::anyhow!(
                    "Server {} returned {} when downloading blob for {}",
                    endpoint.url,
                    status,
                    remote.entry.id
                ));
                if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
                    saw_gone = true;
                } else {
                    saw_entry_failure.get_or_insert(reason);
                }
                if index + 1 < server_urls.len() {
                    log::debug!(
                        "Server {} returned {} for blob {}; trying fallback",
                        endpoint.url,
                        status,
                        remote.entry.id
                    );
                }
                continue;
            }

            match response.bytes().await {
                Ok(bytes) => return Ok(BlobFetch::Data(bytes.to_vec())),
                Err(e) => {
                    let error_message = e.to_string();
                    last_error = Some(e.into());
                    saw_entry_failure.get_or_insert("blob download interrupted".to_string());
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

        if let Some(reason) = saw_entry_failure {
            return Ok(BlobFetch::EntryFailure(reason));
        }
        if saw_gone {
            log::warn!(
                "Blob for {} is unavailable on all reachable servers; skipping entry",
                remote.entry.id
            );
            return Ok(BlobFetch::Gone);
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

/// Whether a remote entry carries anything a person could see or paste.
///
/// The server can later mark rows it cannot decrypt (`unreadable`) with no
/// text, files or picture. Never store one of those as an empty clip; the check
/// looks at the content itself, so it works whether the server sends that field
/// or not.
fn remote_entry_has_content(entry: &ClipboardEntry, flavors: &ClipboardFlavors) -> bool {
    let has_text = [
        flavors.text_plain.as_deref(),
        flavors.text_html.as_deref(),
        flavors.text_rtf.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|text| !text.is_empty());
    let has_files = flavors
        .file_list
        .as_ref()
        .is_some_and(|files| !files.is_empty());
    let has_blob = entry.blob_hash.is_some()
        || (entry.content_type == ContentType::Image && entry.blob_size.is_some());
    has_text || has_files || has_blob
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

/// Strip embedded `user:password@` from a server URL.
///
/// Such URLs have never worked with the server: reqwest turns the userinfo
/// into a Basic Authorization header while Copywraith appends its own Bearer
/// header, and the server reads the first one and answers 401. Removing the
/// credentials here means no status, log line or error message can expose them.
pub(crate) fn strip_url_credentials(raw: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(raw) {
        if parsed.username().is_empty() && parsed.password().is_none() {
            return raw.to_string();
        }
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.as_str().trim_end_matches('/').to_string();
    }

    // Unparseable addresses still must not keep credentials visible. Cut the
    // authority before the first slash, then through the last `@` in it.
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let authority_start = scheme_end + 3;
    let rest = &raw[authority_start..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return raw.to_string();
    };
    format!("{}{}", &raw[..authority_start], &rest[at + 1..])
}

/// Validate one configured server URL. Empty means "not configured".
pub fn validate_server_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "Enter a full URL, e.g. http://192.168.1.5:3742".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("URL must start with http:// or https://".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("URL is missing a host name.".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(
            "Server URLs cannot contain a username or password. Use the Server Password field instead."
                .to_string(),
        );
    }
    Ok(())
}

pub fn validate_settings_urls(settings: &Settings) -> Result<(), String> {
    validate_server_url(&settings.server_url_primary)
        .map_err(|message| format!("Local server URL: {message}"))?;
    validate_server_url(&settings.server_url_fallback)
        .map_err(|message| format!("VPN server URL: {message}"))?;
    Ok(())
}

fn configured_server_urls(settings: &Settings) -> Vec<ServerEndpoint> {
    let mut urls: Vec<ServerEndpoint> = Vec::new();

    for (raw, role) in [
        (&settings.server_url_primary, EndpointRole::Local),
        (&settings.server_url_fallback, EndpointRole::Vpn),
    ] {
        let normalized = strip_url_credentials(raw.trim().trim_end_matches('/'));
        if normalized.is_empty() {
            continue;
        }

        if urls.iter().any(|existing| existing.url == normalized) {
            continue;
        }

        urls.push(ServerEndpoint {
            role,
            url: normalized,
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
        read_request_parts(socket).await.0
    }

    /// Like `read_request`, but returns the head and the body.
    pub(super) async fn read_request_parts(socket: &mut tokio::net::TcpStream) -> (String, String) {
        let mut data = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let read = match socket.read(&mut buffer).await {
                Ok(0) | Err(_) => {
                    return (String::from_utf8_lossy(&data).into_owned(), String::new());
                }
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
            let body_start = head_end + 4;
            if data.len() >= body_start + body_len {
                let body = &data[body_start..body_start + body_len];
                return (head, String::from_utf8_lossy(body).into_owned());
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
    use super::test_support::{
        json_response, read_request, read_request_parts, storage_with_servers,
    };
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

    /// A server that accepts every entry and keeps what was sent.
    async fn recording_server() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let received = bodies.clone();

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (_, body) = read_request_parts(&mut socket).await;
                received
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).unwrap());
                let response = json_response("201 Created", CREATED_ENTRY_REPLY);
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        (url, bodies)
    }

    #[tokio::test]
    async fn legacy_wire_hash_cannot_acknowledge_a_different_flavor() {
        let (url, bodies) = recording_server().await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let source = "<i>accepted</i>";
        let kind = ContentType::Html;
        let flavors = ClipboardFlavors::from_legacy(kind, Some(source));
        storage
            .insert_entry(
                kind,
                &flavors,
                None,
                &flavors.payload_hash(kind, None),
                None,
            )
            .unwrap();
        SyncClient::new(&storage)
            .sync_unsynced_entries(&storage)
            .await;
        let bodies = bodies.lock().unwrap();
        assert_eq!(
            bodies[0]["content_hash"],
            copywraith_core::content::hash_text(source)
        );
        // This v1 fixture always answers with a plain-text entry.
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn only_a_star_changed_here_is_sent() {
        let (url, bodies) = recording_server().await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);
        let last_star = || {
            bodies
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .get("starred")
                .cloned()
        };

        // Another device may have starred the same text already. A fresh copy
        // has nothing to say about that.
        queue_text(&storage, "meeting notes");
        let id = storage.get_unsynced_entries().unwrap()[0].id.clone();
        client.sync_unsynced_entries(&storage).await;
        assert_eq!(last_star(), None);

        for starred in [true, false] {
            assert_eq!(storage.toggle_star(&id).unwrap(), starred);
            client.sync_unsynced_entries(&storage).await;
            assert_eq!(last_star(), Some(starred.into()));
        }

        assert_eq!(bodies.lock().unwrap().len(), 3);
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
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
    }

    #[tokio::test]
    async fn a_second_push_request_returns_while_a_slow_upload_is_running() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            let _ = arrived_tx.send(());
            let _ = release_rx.await;
            let response = json_response("200 OK", CREATED_ENTRY_REPLY);
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });

        let (_dir, storage) = storage_with_servers(&url, "");
        queue_text(&storage, "slow upload");
        let client = SyncClient::new(&storage);

        let first = client.sync_unsynced_entries(&storage);
        let control = async {
            tokio::time::timeout(Duration::from_secs(5), arrived_rx)
                .await
                .expect("the first push sends its request")
                .unwrap();
            let started = Instant::now();
            let outcome = client.sync_unsynced_entries(&storage).await;
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "a second push request must not wait for the first"
            );
            release_tx.send(()).unwrap();
            outcome
        };
        let (first_outcome, second_outcome) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(first, control)
        })
        .await
        .expect("the slow push finishes after release");
        assert_eq!(first_outcome, PushBatchOutcome::Ran);
        assert_eq!(second_outcome, PushBatchOutcome::AlreadyRunning);
        server.await.unwrap();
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

    #[test]
    fn retention_after_pull_runs_once_and_removes_old_rows() {
        let (_dir, storage) = storage_with_servers("http://192.0.2.10:3742", "");
        let old = Utc::now() - chrono::Duration::days(40);
        let flavors = ClipboardFlavors {
            text_plain: Some("old pulled clip".to_string()),
            ..ClipboardFlavors::default()
        };
        let hash = flavors.payload_hash(ContentType::Text, None);
        assert!(storage
            .insert_remote_entry(
                crate::storage::RemoteEntryIdentity {
                    id: "01JQZ0R0000000000000000500",
                    created_at: old,
                    updated_at: old,
                },
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false,
            )
            .unwrap());
        let mut settings = storage.get_settings();
        settings.retention_max_age_days = 30;
        storage.save_settings(&settings).unwrap();

        // A pull that brought nothing does not sweep; one that brought clips does.
        apply_retention_after_pull(&storage, 0);
        assert!(storage
            .get_entry("01JQZ0R0000000000000000500")
            .unwrap()
            .is_some());
        apply_retention_after_pull(&storage, 1);
        assert!(storage
            .get_entry("01JQZ0R0000000000000000500")
            .unwrap()
            .is_none());
    }
}

#[cfg(test)]
mod probe_tests {
    use super::test_support::{json_response, read_request, storage_with_servers};
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    /// A fake server holding `entries` (newest first) that pages them the way
    /// the real server does, and records each requested page size.
    async fn entries_server(entries: Vec<EntryResponse>) -> (String, Arc<Mutex<Vec<u32>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let limits = Arc::new(Mutex::new(Vec::new()));
        let recorded = limits.clone();
        let entries = Arc::new(entries);

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let entries = entries.clone();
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
                    let older: Vec<&EntryResponse> = entries
                        .iter()
                        .filter(|remote| match &cursor {
                            Some((updated_at, id)) => {
                                (remote.entry.updated_at, remote.entry.id.as_str())
                                    < (*updated_at, id.as_str())
                            }
                            None => true,
                        })
                        .collect();
                    let page = ListEntriesResponse {
                        entries: older
                            .iter()
                            .take(limit as usize)
                            .map(|remote| {
                                let remote = *remote;
                                EntryResponse {
                                    entry: remote.entry.clone(),
                                    blob_url: remote.blob_url.clone(),
                                    unreadable: remote.unreadable,
                                }
                            })
                            .collect(),
                        total: entries.len() as u64,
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

    async fn history_server(history: Vec<ClipboardEntry>) -> (String, Arc<Mutex<Vec<u32>>>) {
        entries_server(
            history
                .into_iter()
                .map(|entry| EntryResponse {
                    entry,
                    blob_url: None,
                    unreadable: false,
                })
                .collect(),
        )
        .await
    }

    type RecordedPulls = Arc<Mutex<Vec<(u32, Option<(String, String)>)>>>;

    /// Like `history_server`, but records each request's limit and cursor and
    /// can hold one request (`gate_at`, 1-based) or answer one with HTTP 500
    /// (`fail_at`, 1-based).
    async fn scripted_history_server(
        history: Vec<ClipboardEntry>,
        gate_at: Option<usize>,
        fail_at: Option<usize>,
    ) -> (
        String,
        RecordedPulls,
        Option<tokio::sync::oneshot::Receiver<()>>,
        Option<tokio::sync::oneshot::Sender<()>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests: RecordedPulls = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let history = Arc::new(history);
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let gate = Arc::new(Mutex::new(gate_at.map(|at| (at, arrived_tx, release_rx))));

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let history = history.clone();
                let recorded = recorded.clone();
                let count = count.clone();
                let gate = gate.clone();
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
                    let before = query("before_updated_at")
                        .map(|updated_at| (updated_at, query("before_id").unwrap_or_default()));
                    let index = count.fetch_add(1, Ordering::SeqCst) + 1;
                    recorded.lock().unwrap().push((limit, before));

                    if fail_at == Some(index) {
                        let response =
                            json_response("500 Internal Server Error", r#"{"error":"boom"}"#);
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                        return;
                    }

                    let waiting = {
                        let mut guard = gate.lock().unwrap();
                        match guard.as_ref() {
                            Some((at, _, _)) if *at == index => guard.take(),
                            _ => None,
                        }
                    };
                    if let Some((_, arrived, release)) = waiting {
                        let _ = arrived.send(());
                        let _ = release.await;
                    }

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
                                unreadable: false,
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

        let arrived = gate_at.map(|_| arrived_rx);
        let release = gate_at.map(|_| release_tx);
        (base, requests, arrived, release)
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
    async fn remote_entries_with_no_content_are_skipped_instead_of_stored_empty() {
        let mut entries = history(3);
        entries[0].flavors = ClipboardFlavors::default();
        entries[0].text_content = None;
        entries[1].content_type = ContentType::Image;
        entries[1].flavors = ClipboardFlavors::default();
        entries[1].text_content = None;
        entries[1].blob_hash = None;
        entries[1].blob_size = None;
        let good_id = entries[2].id.clone();
        let (url, _) = history_server(entries).await;
        let (_dir, storage) = storage_for(&url, None);

        let result = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();

        assert_eq!(result.pulled, 1, "only the entry with content is stored");
        let stored = storage.get_entries(100, 0, false, None).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, good_id);
        assert_eq!(
            stored[0].resolved_flavors().text_plain.as_deref(),
            Some("entry 0")
        );
    }

    #[tokio::test]
    async fn an_unreadable_entry_is_skipped_and_the_watermark_moves_on() {
        let history = history(2);
        let unreadable = history[0].clone();
        let normal = history[1].clone();
        let (url, limits) = entries_server(vec![
            EntryResponse {
                entry: unreadable.clone(),
                blob_url: None,
                unreadable: true,
            },
            EntryResponse {
                entry: normal.clone(),
                blob_url: None,
                unreadable: false,
            },
        ])
        .await;
        let (_dir, storage) = storage_for(&url, None);
        let client = SyncClient::new(&storage);

        let first = client.pull_new_entries(&storage).await.unwrap();
        assert_eq!(first.pulled, 1);
        let stored = storage.get_entries(10, 0, false, None).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, normal.id);
        assert_eq!(
            storage.get_sync_watermark(),
            Some((unreadable.updated_at.to_rfc3339(), unreadable.id.clone()))
        );

        let second = client.pull_new_entries(&storage).await.unwrap();
        assert_eq!(second.pulled, 0);
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 1);
        assert_eq!(*limits.lock().unwrap(), [PAGE_SIZE, PROBE_PAGE_SIZE]);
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

    #[tokio::test]
    async fn an_interrupted_walk_resumes_at_the_last_finished_page() {
        let entries = history(250);
        let (url, requests, arrived, release) =
            scripted_history_server(entries.clone(), Some(2), None).await;
        let arrived = arrived.unwrap();
        let release = release.unwrap();
        let (_dir, storage) = storage_for(&url, None);

        {
            let client = SyncClient::new(&storage);
            let pull = client.pull_new_entries(&storage);
            tokio::pin!(pull);
            tokio::select! {
                result = &mut pull => panic!("pull finished before the held page: {result:?}"),
                _ = arrived => {}
            }
            // Dropping the future cancels the pull while the second page is in
            // flight, like a process exit or a signalled timeout.
        }
        let _ = release.send(());

        let pending = storage
            .get_pending_pull()
            .expect("the finished page saved its boundary");
        assert_eq!(pending.top_id, entries[0].id);
        assert_eq!(pending.before_id, entries[99].id);
        assert!(storage.get_sync_watermark().is_none());

        let result = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();

        assert_eq!(result.pulled, 150, "only the remaining pages are ingested");
        assert_eq!(
            storage.get_entries(1000, 0, false, None).unwrap().len(),
            250
        );
        assert!(storage.get_pending_pull().is_none(), "progress is cleared");
        assert!(storage.get_sync_watermark().is_some());

        let seen = requests.lock().unwrap();
        assert_eq!(seen.len(), 5, "{seen:?}");
        let cursor_after_first_page = (entries[99].updated_at.to_rfc3339(), entries[99].id.clone());
        assert_eq!(seen[0], (PAGE_SIZE, None));
        assert_eq!(seen[1], (PAGE_SIZE, Some(cursor_after_first_page.clone())));
        assert_eq!(
            seen[2],
            (PROBE_PAGE_SIZE, None),
            "a resumed pull first probes the top for clips newer than the saved walk"
        );
        assert_eq!(
            seen[3],
            (PAGE_SIZE, Some(cursor_after_first_page)),
            "the resumed walk asks for the page that was interrupted, not page 1"
        );
        assert_eq!(
            seen[4],
            (
                PAGE_SIZE,
                Some((
                    entries[199].updated_at.to_rfc3339(),
                    entries[199].id.clone()
                ))
            )
        );
    }

    #[tokio::test]
    async fn a_failed_page_keeps_progress_and_is_retried_on_the_next_pull() {
        let entries = history(250);
        let (url, requests, _, _) = scripted_history_server(entries.clone(), None, Some(2)).await;
        let (_dir, storage) = storage_for(&url, None);

        let first = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();
        assert_eq!(first.pulled, 100);
        assert_eq!(first.endpoint_status.state, SyncState::Error);
        assert!(storage.get_pending_pull().is_some());
        assert!(storage.get_sync_watermark().is_none());

        let second = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();
        assert_eq!(second.pulled, 150);
        assert_eq!(second.endpoint_status.state, SyncState::Online);
        assert_eq!(
            storage.get_entries(1000, 0, false, None).unwrap().len(),
            250
        );
        assert!(storage.get_pending_pull().is_none());

        let seen = requests.lock().unwrap();
        assert_eq!(seen.len(), 5, "{seen:?}");
        let cursor_after_first_page = (entries[99].updated_at.to_rfc3339(), entries[99].id.clone());
        assert_eq!(seen[0], (PAGE_SIZE, None));
        assert_eq!(seen[1].1, Some(cursor_after_first_page.clone()));
        assert_eq!(seen[2], (PROBE_PAGE_SIZE, None));
        assert_eq!(seen[3].1, Some(cursor_after_first_page));
        assert_eq!(
            seen[4].1,
            Some((
                entries[199].updated_at.to_rfc3339(),
                entries[199].id.clone()
            ))
        );
    }

    #[tokio::test]
    async fn an_idle_probe_does_not_write_pull_progress() {
        let entries = history(150);
        let newest = entries[0].clone();
        let (url, _) = history_server(entries).await;
        let (_dir, storage) = storage_for(&url, Some(&newest));

        let result = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();

        assert_eq!(result.pulled, 0);
        assert!(storage.get_pending_pull().is_none());
    }
}

#[cfg(test)]
mod partial_failure_tests {
    use super::test_support::{json_response, read_request, storage_with_servers};
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    type RecordedPull = (u32, Option<(String, String)>);
    type Gates = Arc<Mutex<HashMap<usize, tokio::sync::oneshot::Receiver<()>>>>;

    #[derive(Default)]
    struct ServerLog {
        list: Vec<RecordedPull>,
        entry_gets: Vec<String>,
        blob_gets: Vec<String>,
        events: Vec<String>,
    }

    #[derive(Clone)]
    struct ServerFaults {
        blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        failing_blobs: Arc<Mutex<HashSet<String>>>,
        gone_blobs: Arc<Mutex<HashSet<String>>>,
        broken_blobs: Arc<Mutex<HashSet<String>>>,
    }

    /// A history server that also serves blob downloads and single-entry GETs,
    /// can fail or break selected blobs, can hold selected list requests, and
    /// can cut off one list response after its headers. Sensitive entries are
    /// masked on the single-entry GET, like the real server does.
    async fn blob_history_server(
        history: Arc<Mutex<Vec<ClipboardEntry>>>,
        faults: ServerFaults,
        gates: Gates,
        arrived: tokio::sync::mpsc::UnboundedSender<usize>,
        truncate_at: Option<usize>,
    ) -> (String, Arc<Mutex<ServerLog>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(ServerLog::default()));
        let recorded = log.clone();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let history = history.clone();
                let faults = ServerFaults {
                    blobs: faults.blobs.clone(),
                    failing_blobs: faults.failing_blobs.clone(),
                    gone_blobs: faults.gone_blobs.clone(),
                    broken_blobs: faults.broken_blobs.clone(),
                };
                let gates = gates.clone();
                let arrived = arrived.clone();
                let recorded = recorded.clone();
                let count = count.clone();
                tokio::spawn(async move {
                    let head = read_request(&mut socket).await;
                    let target = head.split_whitespace().nth(1).unwrap();
                    let url = reqwest::Url::parse(&format!("http://fake{target}")).unwrap();
                    let path = url.path();

                    if path == "/api/entries" {
                        let query = |name: &str| {
                            url.query_pairs()
                                .find(|(key, _)| key == name)
                                .map(|(_, value)| value.into_owned())
                        };
                        let limit: u32 = query("limit").unwrap().parse().unwrap();
                        let before = query("before_updated_at")
                            .map(|updated_at| (updated_at, query("before_id").unwrap_or_default()));
                        let index = count.fetch_add(1, Ordering::SeqCst) + 1;
                        {
                            let mut log = recorded.lock().unwrap();
                            log.list.push((limit, before));
                            log.events.push(format!("list:{limit}"));
                        }

                        let waiting = gates.lock().unwrap().remove(&index);
                        if let Some(release) = waiting {
                            let _ = arrived.send(index);
                            let _ = release.await;
                        }

                        let cursor = query("before_updated_at").map(|updated_at| {
                            let updated_at = DateTime::parse_from_rfc3339(&updated_at)
                                .unwrap()
                                .with_timezone(&Utc);
                            (updated_at, query("before_id").unwrap())
                        });
                        let snapshot = history.lock().unwrap().clone();
                        let older: Vec<&ClipboardEntry> = snapshot
                            .iter()
                            .filter(|entry| match &cursor {
                                Some((updated_at, id)) => {
                                    (entry.updated_at, entry.id.as_str())
                                        < (*updated_at, id.as_str())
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
                                    unreadable: false,
                                })
                                .collect(),
                            total: snapshot.len() as u64,
                            has_more: older.len() > limit as usize,
                        };
                        let body = serde_json::to_string(&page).unwrap();
                        if truncate_at == Some(index) {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                body.len() + 100
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let partial = body.as_bytes()[..body.len().min(20)].to_vec();
                            let _ = socket.write_all(&partial).await;
                            let _ = socket.shutdown().await;
                            return;
                        }
                        let response = json_response("200 OK", &body);
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                        return;
                    }

                    if let Some(rest) = path.strip_prefix("/api/entries/") {
                        if let Some(id) = rest.strip_suffix("/blob") {
                            {
                                let mut log = recorded.lock().unwrap();
                                log.blob_gets.push(id.to_string());
                                log.events.push(format!("blob:{id}"));
                            }
                            let gone = faults.gone_blobs.lock().unwrap().contains(id);
                            if gone {
                                let response =
                                    json_response("404 Not Found", r#"{"error":"not found"}"#);
                                let _ = socket.write_all(response.as_bytes()).await;
                                let _ = socket.shutdown().await;
                                return;
                            }
                            let failing = faults.failing_blobs.lock().unwrap().contains(id);
                            if failing {
                                let response = json_response(
                                    "500 Internal Server Error",
                                    r#"{"error":"blob cannot be decrypted"}"#,
                                );
                                let _ = socket.write_all(response.as_bytes()).await;
                                let _ = socket.shutdown().await;
                                return;
                            }
                            let blob = faults.blobs.lock().unwrap().get(id).cloned();
                            if let Some(bytes) = blob {
                                let broken = faults.broken_blobs.lock().unwrap().contains(id);
                                if broken {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                        bytes.len() + 100
                                    );
                                    let _ = socket.write_all(head.as_bytes()).await;
                                    let partial = bytes[..bytes.len().min(8)].to_vec();
                                    let _ = socket.write_all(&partial).await;
                                    let _ = socket.shutdown().await;
                                    return;
                                }
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                    bytes.len()
                                );
                                let mut response = head.into_bytes();
                                response.extend_from_slice(&bytes);
                                let _ = socket.write_all(&response).await;
                                let _ = socket.shutdown().await;
                                return;
                            }
                            let response =
                                json_response("404 Not Found", r#"{"error":"not found"}"#);
                            let _ = socket.write_all(response.as_bytes()).await;
                            let _ = socket.shutdown().await;
                            return;
                        }

                        let id = rest;
                        {
                            let mut log = recorded.lock().unwrap();
                            log.entry_gets.push(id.to_string());
                            log.events.push(format!("entry:{id}"));
                        }
                        let found = history
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|entry| entry.id == id)
                            .cloned()
                            .map(|mut entry| {
                                if entry.sensitive {
                                    entry.text_content = Some("masked".to_string());
                                    entry.flavors.text_plain = Some("masked".to_string());
                                    entry.flavors.text_html = None;
                                    entry.flavors.text_rtf = None;
                                    entry.flavors.file_list = None;
                                }
                                entry
                            });
                        if let Some(entry) = found {
                            let reply = EntryResponse {
                                entry,
                                blob_url: None,
                                unreadable: false,
                            };
                            let response =
                                json_response("200 OK", &serde_json::to_string(&reply).unwrap());
                            let _ = socket.write_all(response.as_bytes()).await;
                        } else {
                            let response =
                                json_response("404 Not Found", r#"{"error":"not found"}"#);
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        let _ = socket.shutdown().await;
                        return;
                    }

                    let response = json_response("404 Not Found", r#"{"error":"not found"}"#);
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        (base, log)
    }

    fn empty_faults(blobs: HashMap<String, Vec<u8>>) -> ServerFaults {
        ServerFaults {
            blobs: Arc::new(Mutex::new(blobs)),
            failing_blobs: Arc::new(Mutex::new(HashSet::new())),
            gone_blobs: Arc::new(Mutex::new(HashSet::new())),
            broken_blobs: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn history_with_blobs(
        count: usize,
        image_positions: &[usize],
    ) -> (Vec<ClipboardEntry>, HashMap<String, Vec<u8>>) {
        let base = DateTime::parse_from_rfc3339("2026-09-01T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut entries = Vec::with_capacity(count);
        let mut blobs = HashMap::new();
        for position in 0..count {
            let when = base + chrono::Duration::minutes((count - position) as i64);
            let id = format!("01JQZ0R00000000000000{position:05}");
            if image_positions.contains(&position) {
                let bytes = format!("invented image at clip {position}").into_bytes();
                let hash = hash_bytes(&bytes);
                blobs.insert(id.clone(), bytes.clone());
                entries.push(ClipboardEntry {
                    id,
                    content_type: ContentType::Image,
                    text_content: None,
                    blob_hash: Some(hash),
                    blob_size: Some(bytes.len() as u64),
                    source_app: Some("Preview".to_string()),
                    flavors: ClipboardFlavors::default(),
                    starred: false,
                    sensitive: false,
                    created_at: when,
                    updated_at: when,
                });
            } else {
                let mut entry = ClipboardEntry::new_text(format!("clip {position}"));
                entry.id = id;
                entry.source_app = Some("Notes".to_string());
                entry.created_at = when;
                entry.updated_at = when;
                entries.push(entry);
            }
        }
        (entries, blobs)
    }

    fn add_new_clip(
        history: &Arc<Mutex<Vec<ClipboardEntry>>>,
        id: &str,
        text: &str,
    ) -> ClipboardEntry {
        let mut list = history.lock().unwrap();
        let newest = list
            .first()
            .map(|entry| entry.updated_at)
            .unwrap_or_else(|| {
                DateTime::parse_from_rfc3339("2026-09-01T08:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            });
        let when = newest + chrono::Duration::minutes(1);
        let mut entry = ClipboardEntry::new_text(text.to_string());
        entry.id = id.to_string();
        entry.source_app = Some("Notes".to_string());
        entry.created_at = when;
        entry.updated_at = when;
        list.insert(0, entry.clone());
        entry
    }

    #[tokio::test]
    async fn a_blob_that_always_fails_is_retried_by_itself_without_holding_the_walk() {
        for failing_position in [120usize, 20usize] {
            let (entries, blobs) = history_with_blobs(250, &[failing_position]);
            let failing_id = entries[failing_position].id.clone();
            let history = Arc::new(Mutex::new(entries));
            let faults = empty_faults(blobs);
            faults
                .failing_blobs
                .lock()
                .unwrap()
                .insert(failing_id.clone());
            let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
            let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
            let (url, log) =
                blob_history_server(history.clone(), faults, gates, arrived_tx, None).await;
            let (_dir, storage) = storage_with_servers(&url, "");
            let client = SyncClient::new(&storage);

            let first = client.pull_new_entries(&storage).await.unwrap();
            assert_eq!(first.pulled, 249, "failing position {failing_position}");
            assert!(
                storage.get_sync_watermark().is_some(),
                "failing position {failing_position}: the walk finishes and sets the watermark"
            );
            assert!(storage.get_pending_pull().is_none());
            assert_eq!(
                storage.get_entries(1000, 0, false, None).unwrap().len(),
                249,
                "failing position {failing_position}"
            );
            assert!(storage.get_entry(&failing_id).unwrap().is_none());
            for entry in history.lock().unwrap().iter() {
                if entry.id == failing_id {
                    continue;
                }
                assert!(
                    storage.get_entry(&entry.id).unwrap().is_some(),
                    "failing position {failing_position}: missing {}",
                    entry.id
                );
            }
            let failed = storage.list_failed_sync_entries(None, 10).unwrap();
            assert_eq!(failed.len(), 1);
            assert_eq!(failed[0].entry_id, failing_id);
            assert_eq!(failed[0].attempts, 1);
            {
                let log = log.lock().unwrap();
                assert_eq!(log.list.len(), 3, "one list request per history page");
                assert!(
                    log.entry_gets.is_empty(),
                    "retry does not re-fetch masked metadata"
                );
                assert_eq!(
                    log.blob_gets.iter().filter(|id| *id == &failing_id).count(),
                    1
                );
            }

            // Sync Now tries every remembered clip now: one probe page and
            // the blob retry, with no old page requested or metadata fetch.
            let second = client
                .pull_new_entries_retrying_all(&storage)
                .await
                .unwrap();
            assert_eq!(second.pulled, 0, "failing position {failing_position}");
            {
                let log = log.lock().unwrap();
                assert_eq!(log.list.len(), 4, "{:?}", log.list);
                assert_eq!(log.list[3], (PROBE_PAGE_SIZE, None));
                assert!(log.entry_gets.is_empty());
                assert_eq!(
                    log.blob_gets.iter().filter(|id| *id == &failing_id).count(),
                    2
                );
                assert!(log.blob_gets.iter().all(|id| id == &failing_id));
            }
            let failed = storage.list_failed_sync_entries(None, 10).unwrap();
            assert_eq!(failed[0].attempts, 2);

            let new_id = "01JQZ0R0000000000000090001";
            add_new_clip(&history, new_id, "a new clip while one blob fails");
            let third = client.pull_new_entries(&storage).await.unwrap();
            assert_eq!(third.pulled, 1, "failing position {failing_position}");
            let entries_now = storage.get_entries(1000, 0, false, None).unwrap();
            assert_eq!(
                entries_now.len(),
                250,
                "failing position {failing_position}"
            );
            let new_entry = storage
                .get_entry(new_id)
                .unwrap()
                .expect("new clip arrives");
            assert_eq!(
                new_entry.resolved_flavors().text_plain.as_deref(),
                Some("a new clip while one blob fails")
            );
            assert!(storage.get_entry(&failing_id).unwrap().is_none());
            let failed = storage.list_failed_sync_entries(None, 10).unwrap();
            assert_eq!(failed[0].attempts, 2, "the failed clip is still waiting");
        }
    }

    #[tokio::test]
    async fn a_remembered_clip_is_removed_when_a_retry_succeeds_or_the_blob_is_gone() {
        let (entries, blobs) = history_with_blobs(2, &[0, 1]);
        let fixed_id = entries[0].id.clone();
        let gone_id = entries[1].id.clone();
        let history = Arc::new(Mutex::new(entries));
        let fixed_bytes = blobs.get(&fixed_id).unwrap().clone();
        let faults = empty_faults(blobs);
        faults
            .failing_blobs
            .lock()
            .unwrap()
            .insert(fixed_id.clone());
        faults.failing_blobs.lock().unwrap().insert(gone_id.clone());
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (url, log) =
            blob_history_server(history, faults.clone(), gates, arrived_tx, None).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);

        let first = client.pull_new_entries(&storage).await.unwrap();
        assert_eq!(first.pulled, 0);
        assert_eq!(storage.list_failed_sync_entries(None, 10).unwrap().len(), 2);

        faults.failing_blobs.lock().unwrap().remove(&fixed_id);
        faults.failing_blobs.lock().unwrap().remove(&gone_id);
        faults.gone_blobs.lock().unwrap().insert(gone_id);
        let retried = client
            .pull_new_entries_retrying_all(&storage)
            .await
            .unwrap();
        assert_eq!(retried.pulled, 1);
        assert!(storage
            .list_failed_sync_entries(None, 10)
            .unwrap()
            .is_empty());
        let stored = storage.get_entry(&fixed_id).unwrap().expect("retry stored");
        assert_eq!(
            stored
                .blob_hash
                .as_deref()
                .and_then(|hash| storage.get_blob(hash).unwrap())
                .as_deref(),
            Some(fixed_bytes.as_slice())
        );
        assert!(log.lock().unwrap().entry_gets.is_empty());
    }

    #[tokio::test]
    async fn a_retried_sensitive_clip_keeps_its_full_text_and_files() {
        let entries_base = DateTime::parse_from_rfc3339("2026-09-01T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let id = "01JQZ0R0000000000000090003".to_string();
        let path = "/invented/password=not-a-real-secret-123456.txt".to_string();
        let full_text = "password=not-a-real-secret-123456 in an attached file".to_string();
        let bytes = b"invented sensitive file payload".to_vec();
        let blob_hash = hash_bytes(&bytes);
        let flavors = ClipboardFlavors {
            text_plain: Some(full_text.clone()),
            file_list: Some(vec![path.clone()]),
            ..ClipboardFlavors::default()
        };
        let entry = ClipboardEntry {
            id: id.clone(),
            content_type: ContentType::File,
            text_content: Some(full_text.clone()),
            blob_hash: Some(blob_hash.clone()),
            blob_size: Some(bytes.len() as u64),
            source_app: Some("Finder".to_string()),
            flavors,
            starred: false,
            sensitive: true,
            created_at: entries_base,
            updated_at: entries_base,
        };
        let mut blob_map = HashMap::new();
        blob_map.insert(id.clone(), bytes.clone());
        let history = Arc::new(Mutex::new(vec![entry]));
        let faults = empty_faults(blob_map);
        faults.failing_blobs.lock().unwrap().insert(id.clone());
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (url, log) =
            blob_history_server(history, faults.clone(), gates, arrived_tx, None).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);

        assert_eq!(client.pull_new_entries(&storage).await.unwrap().pulled, 0);
        assert_eq!(storage.list_failed_sync_entries(None, 10).unwrap().len(), 1);
        faults.failing_blobs.lock().unwrap().remove(&id);

        let retried = client
            .pull_new_entries_retrying_all(&storage)
            .await
            .unwrap();
        assert_eq!(retried.pulled, 1);
        assert!(storage
            .list_failed_sync_entries(None, 10)
            .unwrap()
            .is_empty());
        let stored = storage.get_entry(&id).unwrap().expect("clip stored");
        let flavors = stored.resolved_flavors();
        assert_eq!(flavors.text_plain.as_deref(), Some(full_text.as_str()));
        assert_eq!(flavors.file_list, Some(vec![path]));
        assert_eq!(
            storage
                .get_blob(stored.blob_hash.as_deref().unwrap())
                .unwrap(),
            Some(bytes)
        );
        assert!(
            log.lock().unwrap().entry_gets.is_empty(),
            "the retry must not fetch the masked metadata endpoint"
        );
    }

    #[tokio::test]
    async fn a_broken_blob_download_is_remembered_not_stopping_the_page() {
        let (entries, blobs) = history_with_blobs(120, &[110]);
        let broken_id = entries[110].id.clone();
        let history = Arc::new(Mutex::new(entries));
        let faults = empty_faults(blobs);
        faults
            .broken_blobs
            .lock()
            .unwrap()
            .insert(broken_id.clone());
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (url, _log) = blob_history_server(history, faults, gates, arrived_tx, None).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);

        let first = client.pull_new_entries(&storage).await.unwrap();
        assert_eq!(first.pulled, 119);
        assert!(storage.get_sync_watermark().is_some());
        assert_eq!(
            storage.get_entries(1000, 0, false, None).unwrap().len(),
            119
        );
        let failed = storage.list_failed_sync_entries(None, 10).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].entry_id, broken_id);
        assert!(failed[0].last_error.contains("interrupted"));
    }

    #[tokio::test]
    async fn a_clip_that_keeps_failing_is_given_up_after_ten_attempts() {
        let (entries, blobs) = history_with_blobs(1, &[0]);
        let failing_id = entries[0].id.clone();
        let history = Arc::new(Mutex::new(entries));
        let faults = empty_faults(blobs);
        faults
            .failing_blobs
            .lock()
            .unwrap()
            .insert(failing_id.clone());
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (url, log) = blob_history_server(history, faults, gates, arrived_tx, None).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);

        assert_eq!(client.pull_new_entries(&storage).await.unwrap().pulled, 0);
        assert_eq!(storage.list_failed_sync_entries(None, 10).unwrap().len(), 1);
        for _ in 0..9 {
            client
                .pull_new_entries_retrying_all(&storage)
                .await
                .unwrap();
        }
        assert!(storage
            .list_failed_sync_entries(None, 10)
            .unwrap()
            .is_empty());
        assert_eq!(
            log.lock()
                .unwrap()
                .blob_gets
                .iter()
                .filter(|id| *id == &failing_id)
                .count(),
            10
        );
    }

    #[tokio::test]
    async fn a_broken_connection_in_the_middle_of_a_page_stops_the_pass_and_keeps_its_boundary() {
        let (entries, blobs) = history_with_blobs(250, &[]);
        let history = Arc::new(Mutex::new(entries));
        let first_entries = history.lock().unwrap().clone();
        let faults = empty_faults(blobs);
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let (url, log) = blob_history_server(history, faults, gates, arrived_tx, Some(2)).await;
        let (_dir, storage) = storage_with_servers(&url, "");

        let first = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();
        assert_eq!(first.pulled, 100, "page 1 completed before the cut");
        assert_eq!(
            storage.get_entries(1000, 0, false, None).unwrap().len(),
            100
        );
        assert!(storage.get_sync_watermark().is_none());
        let pending = storage
            .get_pending_pull()
            .expect("the finished page saved its boundary");
        assert_eq!(pending.before_id, first_entries[99].id);

        let second = SyncClient::new(&storage)
            .pull_new_entries(&storage)
            .await
            .unwrap();
        assert_eq!(second.pulled, 150, "the cut page and the rest arrive");
        assert_eq!(
            storage.get_entries(1000, 0, false, None).unwrap().len(),
            250
        );
        assert!(storage.get_sync_watermark().is_some());
        assert!(storage.get_pending_pull().is_none());

        let seen = log.lock().unwrap();
        assert_eq!(seen.list.len(), 5, "{:?}", seen.list);
        let page_one_cursor = (
            first_entries[99].updated_at.to_rfc3339(),
            first_entries[99].id.clone(),
        );
        assert_eq!(seen.list[0], (PAGE_SIZE, None));
        assert_eq!(seen.list[1], (PAGE_SIZE, Some(page_one_cursor.clone())));
        assert_eq!(seen.list[2], (PROBE_PAGE_SIZE, None));
        assert_eq!(
            seen.list[3],
            (PAGE_SIZE, Some(page_one_cursor)),
            "the cut page is requested again, not skipped"
        );
        assert_eq!(
            seen.list[4],
            (
                PAGE_SIZE,
                Some((
                    first_entries[199].updated_at.to_rfc3339(),
                    first_entries[199].id.clone()
                ))
            )
        );
    }

    #[tokio::test]
    async fn a_new_clip_is_stored_before_the_old_pages_are_fetched_after_an_interrupted_walk() {
        let (entries, blobs) = history_with_blobs(250, &[]);
        let history = Arc::new(Mutex::new(entries));
        let faults = empty_faults(blobs);
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (release_2_tx, release_2_rx) = tokio::sync::oneshot::channel();
        gates.lock().unwrap().insert(2, release_2_rx);
        let (release_5_tx, release_5_rx) = tokio::sync::oneshot::channel();
        gates.lock().unwrap().insert(5, release_5_rx);
        let (arrived_tx, mut arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let (url, _log) =
            blob_history_server(history.clone(), faults, gates, arrived_tx, None).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let first_entries = history.lock().unwrap().clone();

        // First pull stops at the held second page, after page 1 committed.
        {
            let client = SyncClient::new(&storage);
            let pull = client.pull_new_entries(&storage);
            tokio::pin!(pull);
            tokio::select! {
                result = &mut pull => panic!("pull finished before the held page: {result:?}"),
                gate = tokio::time::timeout(Duration::from_secs(5), arrived_rx.recv()) => {
                    assert_eq!(gate.expect("a list request arrived").expect("gate signal"), 2);
                }
            }
            // The pull future is dropped at the end of this block.
        }
        let _ = release_2_tx.send(());

        let new_id = "01JQZ0R0000000000000090002";
        add_new_clip(&history, new_id, "copied after the interruption");

        let second_client = SyncClient::new(&storage);
        let second_pull = second_client.pull_new_entries(&storage);
        tokio::pin!(second_pull);
        let gate = tokio::select! {
            result = &mut second_pull => panic!("resumed pull finished before old page: {result:?}"),
            gate = tokio::time::timeout(Duration::from_secs(5), arrived_rx.recv()) => {
                gate.expect("resumed walk requested the old page").expect("gate signal")
            }
        };
        assert_eq!(gate, 5, "old page 2 is gated after the head scan");

        // While the old page is held, the new clip is already stored and the
        // old page's clips are not.
        assert!(storage.get_entry(new_id).unwrap().is_some());
        assert!(storage.get_entry(&first_entries[150].id).unwrap().is_none());

        let _ = release_5_tx.send(());
        let result = tokio::time::timeout(Duration::from_secs(5), &mut second_pull)
            .await
            .expect("resumed pull finishes")
            .unwrap();
        assert_eq!(result.pulled, 151, "new clip plus the remaining old pages");
        assert_eq!(
            storage.get_entries(1000, 0, false, None).unwrap().len(),
            251
        );
        assert!(storage.get_entry(&first_entries[150].id).unwrap().is_some());
        assert_eq!(
            storage.get_sync_watermark().unwrap().1,
            new_id,
            "the watermark covers the new clip"
        );
    }

    #[tokio::test]
    async fn new_clips_are_pulled_before_retried_clips() {
        let (entries, blobs) = history_with_blobs(1, &[0]);
        let failing_id = entries[0].id.clone();
        let history = Arc::new(Mutex::new(entries));
        let faults = empty_faults(blobs);
        faults
            .failing_blobs
            .lock()
            .unwrap()
            .insert(failing_id.clone());
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (url, log) =
            blob_history_server(history.clone(), faults, gates, arrived_tx, None).await;
        let (_dir, storage) = storage_with_servers(&url, "");
        let client = SyncClient::new(&storage);

        assert_eq!(client.pull_new_entries(&storage).await.unwrap().pulled, 0);
        let new_id = "01JQZ0R0000000000000090004";
        add_new_clip(&history, new_id, "a new clip before the retry");
        let result = client
            .pull_new_entries_retrying_all(&storage)
            .await
            .unwrap();
        assert_eq!(result.pulled, 1);
        assert!(storage.get_entry(new_id).unwrap().is_some());
        let events = log.lock().unwrap().events.clone();
        assert_eq!(events[0], "list:100");
        assert_eq!(events[1], format!("blob:{failing_id}"));
        assert_eq!(events[2], "list:1");
        assert_eq!(events[3], "list:100");
        assert_eq!(events[4], format!("blob:{failing_id}"));
    }

    fn seed_failed_rows(dir: &std::path::Path, count: usize, now: DateTime<Utc>) {
        let mut conn = rusqlite::Connection::open(dir.join("copywraith.db")).unwrap();
        conn.execute_batch("PRAGMA busy_timeout=5000;").unwrap();
        let tx = conn.transaction().unwrap();
        for index in 0..count {
            let id = format!("01JQZ0R00000000000001{index:04}");
            tx.execute(
                "INSERT INTO sync_failed_entries
                    (entry_id, attempts, next_attempt_at, first_failed_at, entry_json, last_error)
                 VALUES (?1, 1, ?2, ?2, '{}', 'old failure')",
                rusqlite::params![id, now.to_rfc3339()],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }

    #[tokio::test]
    async fn a_full_failed_list_still_runs_retries_after_the_walk_stops_and_then_continues() {
        let (entries, blobs) = history_with_blobs(2, &[0]);
        let failing_id = entries[0].id.clone();
        let history = Arc::new(Mutex::new(entries));
        let faults = empty_faults(blobs);
        faults
            .failing_blobs
            .lock()
            .unwrap()
            .insert(failing_id.clone());
        let (arrived_tx, _arrived_rx) = tokio::sync::mpsc::unbounded_channel();
        let gates: Gates = Arc::new(Mutex::new(HashMap::new()));
        let (url, _log) =
            blob_history_server(history, faults.clone(), gates, arrived_tx, None).await;
        let (dir, storage) = storage_with_servers(&url, "");
        seed_failed_rows(
            dir.path(),
            crate::storage::MAX_FAILED_SYNC_ENTRIES,
            Utc::now(),
        );
        let client = SyncClient::new(&storage);
        let first = client.pull_new_entries_retrying_all(&storage).await;
        assert!(
            first.is_err(),
            "the full list stops the walk at the page: {first:?}"
        );
        assert!(
            storage
                .list_failed_sync_entries(None, crate::storage::MAX_FAILED_SYNC_ENTRIES)
                .unwrap()
                .is_empty(),
            "the retries ran after the walk stopped and emptied the list"
        );
        assert_eq!(storage.get_entries(100, 0, false, None).unwrap().len(), 0);

        faults.failing_blobs.lock().unwrap().remove(&failing_id);
        let second = client.pull_new_entries(&storage).await.unwrap();
        assert_eq!(second.pulled, 2);
        assert_eq!(storage.get_entries(100, 0, false, None).unwrap().len(), 2);
        assert!(storage.get_sync_watermark().is_some());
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
                    unreadable: false,
                }],
                total: 1,
                has_more: false,
            };
            let response = json_response("200 OK", &serde_json::to_string(&page).unwrap());
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        url
    }

    #[test]
    fn a_reset_drops_pending_pull_progress() {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        let client = SyncClient::new(&storage);
        let walk = PendingWalk {
            top: (
                DateTime::parse_from_rfc3339("2026-09-05T11:01:39Z")
                    .unwrap()
                    .with_timezone(&Utc),
                "01M1RKPBQ7JNSQ9DWFTYZT8QYZ".to_string(),
            ),
            before: (
                DateTime::parse_from_rfc3339("2026-09-04T09:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
                "01M1RKPBQ7JNSQ9DWFTYZT8QYY".to_string(),
            ),
        };
        client.remember_pending(&storage, 0, walk);
        assert!(storage.get_pending_pull().is_some());
        assert!(client.pull_state.lock().unwrap().pending.is_some());

        client.reset_pull_cursor(&storage);

        assert!(storage.get_pending_pull().is_none());
        assert!(client.pull_state.lock().unwrap().pending.is_none());
    }

    #[test]
    fn a_reset_drops_failed_entries_and_old_generations_do_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        let client = SyncClient::new(&storage);
        let response = EntryResponse {
            entry: ClipboardEntry::new_text("remembered failed clip".to_string()),
            blob_url: None,
            unreadable: false,
        };
        client
            .remember_failed_entry(&storage, 0, &response, "HTTP 500")
            .unwrap();
        assert_eq!(storage.list_failed_sync_entries(None, 10).unwrap().len(), 1);

        client.reset_pull_cursor(&storage);
        assert!(storage
            .list_failed_sync_entries(None, 10)
            .unwrap()
            .is_empty());

        // An in-flight pull from before the reset must not write its old ids.
        client
            .remember_failed_entry(&storage, 0, &response, "HTTP 500")
            .unwrap();
        assert!(storage
            .list_failed_sync_entries(None, 10)
            .unwrap()
            .is_empty());

        client
            .remember_failed_entry(&storage, 1, &response, "HTTP 500")
            .unwrap();
        assert_eq!(storage.list_failed_sync_entries(None, 10).unwrap().len(), 1);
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
    fn failed_entry_backoff_grows_and_caps() {
        assert_eq!(failed_entry_backoff(1), chrono::Duration::seconds(60));
        assert_eq!(failed_entry_backoff(2), chrono::Duration::seconds(5 * 60));
        assert_eq!(failed_entry_backoff(3), chrono::Duration::seconds(30 * 60));
        assert_eq!(failed_entry_backoff(4), chrono::Duration::seconds(4 * 3600));
        assert_eq!(
            failed_entry_backoff(5),
            chrono::Duration::seconds(24 * 3600)
        );
        assert_eq!(
            failed_entry_backoff(9),
            chrono::Duration::seconds(24 * 3600)
        );
    }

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

#[cfg(test)]
mod server_url_tests {
    use super::*;

    fn settings(primary: &str, fallback: &str) -> Settings {
        Settings {
            server_url_primary: primary.to_string(),
            server_url_fallback: fallback.to_string(),
            ..Settings::default()
        }
    }

    #[test]
    fn saved_urls_are_stripped_of_credentials_before_use() {
        let urls = configured_server_urls(&settings(
            "http://alice:secret@192.0.2.8:3742/",
            "https://token@copywraith.example:3742/path/",
        ));
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].url, "http://192.0.2.8:3742");
        assert_eq!(urls[1].url, "https://copywraith.example:3742/path");
        assert!(!urls.iter().any(|url| url.url.contains("secret")));
        assert!(!urls.iter().any(|url| url.url.contains("token")));
    }

    #[test]
    fn ipv6_credentials_are_stripped_and_plain_urls_are_unchanged() {
        let urls = configured_server_urls(&settings(
            "http://alice:secret@[2001:db8::1]:3742/",
            "http://192.0.2.8:3742/",
        ));
        assert_eq!(urls[0].url, "http://[2001:db8::1]:3742");
        assert_eq!(urls[1].url, "http://192.0.2.8:3742");

        // An unparseable URL still keeps its host/path shape without userinfo.
        assert_eq!(
            strip_url_credentials("http://alice:secret@bad host:3742/api"),
            "http://bad host:3742/api"
        );
        assert_eq!(
            strip_url_credentials("http://alice:secret@host:3742/a@b"),
            "http://host:3742/a@b"
        );
        assert_eq!(
            strip_url_credentials("http://192.0.2.8:3742"),
            "http://192.0.2.8:3742"
        );
    }

    #[test]
    fn server_urls_with_credentials_are_rejected_when_saving() {
        assert!(validate_server_url("http://192.0.2.8:3742").is_ok());
        assert!(validate_server_url("https://copywraith.example/path").is_ok());
        assert!(validate_server_url("").is_ok());
        for bad in [
            "http://alice:secret@192.0.2.8:3742",
            "https://token@copywraith.example",
            "not a url",
            "ftp://192.0.2.8",
        ] {
            assert!(validate_server_url(bad).is_err(), "{bad}");
        }
        let message = validate_server_url("http://alice:secret@192.0.2.8:3742").unwrap_err();
        assert!(!message.contains("secret"));
    }
}

#[cfg(test)]
mod remote_content_tests {
    use super::*;

    #[test]
    fn any_type_with_a_blob_counts_as_content_but_blob_size_only_for_images() {
        let empty = ClipboardEntry::new_text(String::new());
        assert!(!remote_entry_has_content(
            &empty,
            &ClipboardFlavors::default()
        ));

        let mut file_with_blob = ClipboardEntry::new_text("x".to_string());
        file_with_blob.content_type = ContentType::File;
        file_with_blob.flavors = ClipboardFlavors::default();
        file_with_blob.text_content = None;
        file_with_blob.blob_hash = Some("a".repeat(64));
        assert!(remote_entry_has_content(
            &file_with_blob,
            &ClipboardFlavors::default()
        ));

        let mut text_with_blob = file_with_blob.clone();
        text_with_blob.content_type = ContentType::Text;
        assert!(remote_entry_has_content(
            &text_with_blob,
            &ClipboardFlavors::default()
        ));

        let mut image_size_only = ClipboardEntry::new_text("x".to_string());
        image_size_only.content_type = ContentType::Image;
        image_size_only.flavors = ClipboardFlavors::default();
        image_size_only.text_content = None;
        image_size_only.blob_hash = None;
        image_size_only.blob_size = Some(0);
        assert!(remote_entry_has_content(
            &image_size_only,
            &ClipboardFlavors::default()
        ));

        let mut text_size_only = image_size_only.clone();
        text_size_only.content_type = ContentType::Text;
        assert!(!remote_entry_has_content(
            &text_size_only,
            &ClipboardFlavors::default()
        ));

        let files = ClipboardFlavors {
            file_list: Some(vec!["/invented/note.txt".to_string()]),
            ..ClipboardFlavors::default()
        };
        assert!(remote_entry_has_content(&empty, &files));
    }
}

// Keep the generation-aware client isolated until device recovery is verified.
#[cfg(test)]
#[allow(dead_code)]
#[path = "sync/protocol.rs"]
mod protocol;
