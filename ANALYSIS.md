# Copywraith Analysis And Roadmap

Backlog last rebuilt 2026-09-25 against `a4dc499` (0.3.1). This is the
maintained backlog — the single document to start from when picking up work.

> **Currency note.** The sixteen PRs (#147–#162) implementing the 2026-09-25
> review are **merged to `main` through the integration PR #164**, and the six
> Dependabot updates of that week through #163. Their outcomes are in the
> Outcome ledger under *Integrated — #164*. Deferred follow-ups from their
> review rounds are backlog items below.
>
> **Line numbers.** References in entries citing `tmp.md` are as of
> `a4dc499`. References carried over from `opus.md` (`9ca8179`) or `sol.md`
> (`f314806`) are marked with their commit and have drifted; search for the
> named function rather than trusting the number.

Sources, in order of currency:

- `tmp.md` — full code-first review of `a4dc499` (2026-09-25), including
  dedicated admin-UI, Android and Linux/CI passes. **Most current evidence
  record.** Its finding IDs (SEC-N*, SYNC-N*, SRV-N*, CAP-N*, UX-N*, ADM-N*,
  AND-N*, OPS-N*, TOOL-01, DOC-N1) are quoted in parentheses below so the
  evidence can be traced. It lives on branch `claude/pensive-carson-cobgp9`;
  this document stands without it.
- `opus.md` — full independent review of `9ca8179` (2026-07-25). Evidence record
  for SYNC-A*, SEC-0*, BUG-*, PERF-*, UX-0*, OPS-0* and FEAT-* IDs.
- `sol.md` — earlier independent review of `f314806`. Still the detailed record
  for findings that predate `opus.md` and remain open (SYNC-, SERVER-, MAC-,
  ANDROID-, UI-, ADMIN-, OPS- IDs).
- `awesome.md` — the first review, of `977745c`. Largely superseded; retained
  for its product/design rationale (sections 5 and 6).

Anything shipped is removed from the backlog and recorded in **Shipped** at the
bottom, so it is neither lost nor accidentally reimplemented. The **Outcome
ledger** above it records what merged, what is open, what was rejected, and
where rejected work is tracked.

### How to use a backlog entry

Each entry gives **Where** (files, functions), **Problem** (mechanism),
**Fix**, and **Verify** (the test to write or the command to run). The section
is the priority. Standard checks, run for every change:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run check && npm run build && npm run test:frontend   # popup
cd server/ui && npm run build && npx vitest run           # admin UI
python3 -m unittest discover -s scripts -p 'test_*.py'    # tooling
```

Desktop-backend tests that need a real server or clipboard live in
`server/tests/` (`native_clipboard.rs`, `desktop_storage.rs`); the native
clipboard suite runs on Linux (under xvfb), macOS and Windows CI.

---

## Current release position

Copywraith has a sound local-first shape and a distinctive interface. As of
2026-09-25 the highest-value remaining work is:

1. **Sync convergence.** #114 fixed SYNC-A1/A2 and part of A5; #149 (one-entry
   probe, immediate first pass), #150 (gzip), #157 (size-aware timeouts), #148
   (honest error states) and #154 (cursor reset on server change), merged in
   #164, remove most steady-state waste and several silent failure modes.
   **SYNC-A3 is still the one that matters**: a timed-out `sync_now` discards
   all pull-watermark progress, so a large history may never converge. No PR
   addresses it; it needs a resumable cursor.
2. **Test coverage of the sync protocol.** Still the single highest-leverage
   missing engineering work. The 2026-09-25 PRs added unit and mock-socket
   tests for their own paths, but nothing exercises client and server end to
   end.
3. **Delete propagation.** #95 was rejected; there are still no tombstones
   anywhere, so a local delete can be undone by a cursor reset (which #154 now
   triggers on server change) or a later server update. Tracked in **#113**.

No PR from the 2026-09-25 review is pending; see the Outcome ledger.

### Verification baseline

On `a4dc499` (2026-09-25, from `tmp.md`):

| Check | Result |
|---|---|
| `npm run build` (popup) | Pass |
| `cargo test --workspace` | Pass (50 core, 15 server-side desktop, 11 server, 39 tauri, others) |
| `npm run test:frontend` | Pass, **except 1 failure when run by an AI agent** (TOOL-01, fixed by #160) |
| Android, macOS, Plasma runtime | Not run (no devices in the review environment) |

On the #164 integration head (2026-09-25), locally:

| Check | Result |
|---|---|
| `cargo fmt`, `cargo clippy -D warnings` | Pass |
| `cargo test --workspace` | Pass: 53 core, 21 server, 16 desktop storage, 81 tauri, 7 native clipboard plus 4 X11 tests under `xvfb-run` |
| Popup `npm run check`, `check:ts6`, `build` | Pass, 0 errors, 0 warnings |
| `npm run test:frontend` | 63/63, including under an AI agent |
| Admin UI svelte-check (TS7, TS6), vitest, build | Pass, 39/39 |
| Python tooling tests | Pass |
| #151 Kotlin share-plugin functions | Compile against the `android-35` platform jar (extracted into a harness; the full plugin was not built) |
| Docker build context (#162) | Exported with BuildKit: 1.7 MB, no data, `.env`, `node_modules`, `dist`, `target` or tests; the server checks with `--locked` from exactly the files the Dockerfile copies |
| Android, macOS, Plasma runtime | Not run |

Historical baseline on `9ca8179`, before and after the 2026-07-25 PRs:

| Check | Result |
|---|---|
| `npm run build` (popup) | Pass |
| `npm run check` (popup) | Pass, 0 errors, 0 warnings |
| `cd server/ui && npm run build` | Pass |
| `cargo fmt --all --check` | Pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | Pass |
| `cargo test --workspace` | Pass — 59 baseline, 79 after the PRs |
| Android device build | Not run (no NDK in the review environment) |
| Docker build | Not run (no Docker in the review environment) |

Two stale claims from older revisions of this file, both corrected:

- **GitHub Actions runners work.** The earlier note that Actions "creates jobs
  with zero steps and no assigned runner for every new PR" no longer holds. PRs
  #88–#92 received runners immediately and ran green. Red badges are real
  results again.
- **The old PR ledger is gone.** Every implementation PR it tracked (#32–#36,
  #41–#49) has been merged or closed, and so has every PR of the 2026-07-25
  review. The Outcome ledger is the only current record.

---

## Android sync latency

The headline performance complaint, with a root cause that turned out to be
eight compounding problems (SYNC-A1 … SYNC-A8) rather than one. Detail and
measurements in `opus.md` §1; steady-state cost in `tmp.md` SYNC-N1.

### Fixed in #114

- **SYNC-A1** — remote insert/star/sync writes now commit together rather than
  in two transactions (three when starred). `has_content_hash` remains a read.
  **The gain is batching, not weaker durability.**
  #88 also proposed `synchronous=NORMAL`; that was **rejected** and both
  databases are explicitly `synchronous=FULL`, with `busy_timeout=5000` added.
- **SYNC-A2** — sequential push re-reading settings (7 queries) per entry;
  endpoint config is now resolved once per push batch.
- Partial **SYNC-A5** — the duplicated text parsing and unbounded `full_text` in
  the list projection (PERF-01/02) also cut Android list-load cost.

### Fixed by the 2026-09-25 PRs (merged in #164)

- **SYNC-N1** steady-state polling (newest 100 full entries every 5 s per
  client, ~400 AES-GCM decrypts per poll) — #149 probes with `limit=1` first.
- **SYNC-A7** first-pass sleep — #149 runs the first pass at startup. The
  blocking-storage half of A7 remains open (below).
- **SYNC-A5** compression half — #150 (server `CompressionLayer`, reqwest
  `gzip`). The metadata-only projection remains open (below).
- **SYNC-N3** 30 s whole-request timeout — #157. The Sync Now outer 35 s
  timeout remains open (folded into SYNC-A3).

### Still open

#### SYNC-A3 — a timed-out `sync_now` throws away all pull progress

- **Where:** `src-tauri/src/commands.rs` `sync_now` (35 s timeout around
  `pull_new_entries`, `:698` at `9ca8179`); `src-tauri/src/sync.rs`
  `pull_new_entries` (watermark promoted only after the whole walk, `:376` at
  `9ca8179`; `:278-395` at `a4dc499`).
- **Problem:** cancellation discards the watermark. Ingested rows survive, but
  the next pass re-walks from the top of the server list. **If every rescan
  exceeds 35 s, sync cannot finish** — each attempt repeats the scan and reports
  `pulled: 0`. #157 scales per-request deadlines up to 600 s per page,
  but the Sync Now path still wraps everything in the fixed 35 s, so a
  legitimately slow, size-scaled download is still cancelled. Since #149
  serializes pulls, the 35 s also covers waiting for a pull the sync loop has
  already started, so a manual sync during a long loop pull reports a timeout
  while the loop is still making progress.
- **Fix:** (1) make progress durable per page: add an ascending
  `updated_after=(ts,id)` cursor to `GET /api/entries` so the walk runs forward
  and every committed page advances the watermark (`tmp.md` SYNC-N1 "later
  protocol step"); with the current descending walk, at minimum persist the
  pending top watermark plus the lowest handled boundary and resume there.
  (2) Report a partial pass as progress ("pulled N, more pending"), not failure.
  (3) Replace the 35 s outer timeout with no-progress cancellation (abort only
  when no page or blob completes within the 30 s stall window #157 uses), and
  start it only once the manual pull holds `pull_lock`.
- **Verify:** mock-server test with 5 pages and an artificial per-page delay so
  the total exceeds the outer deadline: the first call persists a watermark past
  the initial one, the second call completes without re-fetching page 1.
Draft #281: saves the walk boundary after each page, resumes from the last finished page, retries failing clips with backoff and removes the fixed 35 second pull deadline on Sync Now.

#### Push timeout blocks pull (AND-N10)

- **Where:** `src-tauri/src/commands.rs:755-776` (`sync_now` returns without
  pulling when push times out); `src-tauri/src/lib.rs:876` (loop always pushes
  first).
- **Problem:** one stuck upload also stops all downloads.
- **Fix:** run pull regardless of the push outcome, each with its own deadline,
  and report both results; or pull first.
- **Verify:** mock server whose POST hangs and whose GET serves one new entry:
  after one pass the entry is ingested and the push is reported as timed out.
Draft #310: runs push and pull side by side on Sync Now and detaches background push behind a lock so a slow upload no longer blocks pulls.

#### SYNC-A4 — the first pull is unbounded

- **Where:** `src-tauri/src/sync.rs` `pull_new_entries`, `ingest_remote_entry`,
  `fetch_blob_data`.
- **Problem:** no bootstrap limit. The client pages the entire server history
  and downloads each blob in its own sequential request inside the ingest loop.
- **Fix:** bound the initial pull (recent N / last M days, setting), backfill
  older pages in the background, and fetch blobs lazily (on view/paste or by a
  bounded background worker) instead of inline.
- **Verify:** mock server with 1,000 entries and 200 images: the first pass
  ingests ≤ N rows and fetches no blobs; a later backfill reaches all rows.

#### SYNC-A5 — the list response ships every text flavour in full

- **Where:** `server/src/api.rs` list handler (`:402`); response DTO in the same
  file; client ingest in `src-tauri/src/sync.rs`.
- **Problem:** `text_content`, `text_plain`, `text_html` *and* `text_rtf` for
  all 100 rows. One rich-text copy is routinely 50–500 KB. Gzip (#150) shrinks
  it ~5–10× but the server still decrypts and ships it.
- **Fix:** add a metadata-only projection (`?view=sync`: id, hashes,
  content_type, timestamps, starred, sensitive, sizes, `blob_url`). The client
  fetches full text via `GET /api/entries/{id}` only for hashes it does not
  have. Old servers ignore the parameter; detect by presence of the text fields.
- **Verify:** server test that `view=sync` omits the text fields; client test
  that a known hash triggers no detail request and an unknown one triggers one.

#### SYNC-A6 — `COUNT(*)` on every page; encrypted search scans everything

- **Where:** `server/src/storage.rs` `list_entries` (`:541` region at
  `a4dc499`; count at `:656` and full scan at `:610` at `9ca8179`).
- **Problem:** a full count with the same WHERE clause runs before every page
  only to derive `has_more`. With encryption (mandatory now) *and* a search
  term, the whole table is loaded, decrypted and filtered per request.
- **Fix:** fetch `limit + 1` rows for `has_more`; make `total` opt-in
  (`?count=true`, used only by the admin UI). Encrypted search: see *Decide the
  fate of FTS5 and encrypted search* below.
- **Verify:** storage tests for `has_more` at exactly `limit`, `limit+1` and a
  multiple of `limit` rows; assert no `COUNT` when `count` is absent.
Draft #315: streams encrypted search, collects only the page ids, caches the unfiltered entry count and uses one composite timestamp and id index; list responses still ship full text flavours.

#### SYNC-A7 (remainder) — blocking storage calls on async threads

- **Where:** client storage (`src-tauri/src/storage.rs`, `rusqlite` behind a
  mutex, `std::fs`) called directly from async commands and the sync loop in
  `commands.rs`, `sync.rs`, `lib.rs`. Server counterpart under *Server
  scalability*.
- **Fix:** wrap storage calls in `tokio::task::spawn_blocking` (or a dedicated
  storage thread with a channel).
- **Verify:** a `current_thread` tokio test in which a 50-entry ingest runs
  while a 10 ms interval timer keeps firing on schedule.
Draft #287: moves Argon2id derivation off Tokio workers and outside the crypto lock; server storage calls on async workers remain open.

#### SYNC-A8 — focus-driven refresh storm

- **Where:** `src/routes/+page.svelte` (`:123-128` at `a4dc499`).
- **Problem:** a full capture → import → sync → reload runs on every Android
  focus event (keyboard, dialogs, permission prompts). `mobileRefreshInFlight`
  guards concurrency but there is no cooldown, and each refresh calls
  `loadEntries()` up to four times.
- **Fix:** drive refresh from Activity lifecycle resume events (plugin event)
  instead of focus; add a cooldown (e.g. 30 s) after completion; call
  `loadEntries()` once per refresh. When the staged-clipboard event is wired
  (AND-N3), debounce an import+push rather than a full refresh.
- **Verify:** unit test of the extracted refresh scheduler
  (`scripts/tests/*.test.mjs`): 10 focus events in 1 s → one refresh, one
  `loadEntries`.

---
Draft #328: adds a 5 second cooldown for focus-triggered full syncs and keeps local checks and captures without sync; Activity lifecycle events and a single loadEntries per refresh remain open.

## Priority 0: data integrity and security

### Make sync one revision-safe pipeline (incl. SYNC-N5, SYNC-N6)

Refs: `sol.md` SYNC-02/05/06/07/10; `tmp.md` SYNC-N5, SYNC-N6.

- **Where:** `src-tauri/src/storage.rs` `insert_entry` early return
  (`:248-255`), `toggle_star` (`:500-514`),
  `apply_remote_star_state_by_content_hash` (`:541-545`);
  `src-tauri/src/clipboard.rs:172-181`; `src-tauri/src/sync.rs`
  `ingest_remote_entry` (`:622-625`); `src-tauri/src/lib.rs:861-911` (loop);
  `server/src/storage.rs` `toggle_star` (`:705-713`) and list ordering
  (`:619,674`).
- **Problem:** periodic sync, manual sync, capture-triggered push and
  star-triggered push can overlap; a stale request can mark a newer row synced,
  and dedup requests can erase starred state. `updated_at` does two jobs —
  "last used" (sort order) and "last modified" (sync version) — so:
  - **recency does not sync** (SYNC-N5): a duplicate capture bumps local
    `updated_at` but leaves `synced = 1` and only emits `clipboard-reordered`;
    on pull, a known hash applies only the star state. Copy "foo" Monday and
    again Wednesday on the Mac: the server and phone still show Monday.
  - **starring reorders history everywhere**: `toggle_star` sets
    `updated_at = now` on client and server.
  - a remote star apply stamps local `now()` into `updated_at` (SYNC-N6), so
    the same entry carries different timestamps on different devices.
- **Already merged (#164):** #153 applies a push acknowledgement only if the row
  is unchanged (`mark_synced_if_unchanged`, one transaction) — the revision
  check for one path; #148 pauses a push batch on 401/403.
- **Fix:**
  1. Route all sync through one coordinator/actor (a tokio task owning push and
     pull; commands send it requests).
  2. Add a monotonic local row `revision`; mark synced only when the sent
     revision still matches (generalise #153).
  3. Split the timestamps: `modified_at`/revision is the sync cursor;
     `last_used_at` (or `updated_at`) is ordering only. A recopy bumps both and
     sets `synced = 0`; a star bumps only the revision. The server's star PATCH
     must not change the ordering column. Keep `updated_at` in the wire format
     for old clients.
  4. Separate create/recopy from star mutation; preserve server starred state
     during ordinary dedup. **Star reconciliation stays keyed on
     `content_hash`** (see *Review corrections*).
  5. Track per-entry permanent and retryable failures durably (attempts, last
     error, class, `next_attempt_at` with exponential backoff) so one bad row
     cannot monopolise the loop (`tmp.md` SYNC-N3 fix). Push metadata-only
     changes such as stars ahead of blob uploads: since #153 a star waits for
     the loop's oldest-first batch, and under #157's size-scaled deadlines one
     large pending blob can hold that batch for minutes.
  6. Advance the pull watermark only over a successfully handled contiguous
     range (also the fix for SYNC-A3).
- **Verify:** tests for (a) recopy on device A appears at the top on the server;
  (b) starring an old entry leaves server order unchanged; (c) a remote star
  apply leaves `updated_at` equal to the server value; (d) a stale push ack
  after a local edit leaves `synced = 0`; (e) a row failing with 413 is marked
  permanent and the next rows still push.
Draft #281: adds durable per-entry failures with backoff and a resumable page boundary.
Draft #298: parses create replies so an unreadable 2xx stays queued.
Draft #296: remembers clip-specific refusals and clears them on change.
Draft #310: makes a slow push upload stop blocking pulls.
Draft #299: skips remote entries with no content instead of storing empty clips.

### Add end-to-end sync tests before protocol growth

Refs: `sol.md` OPS-04.

**Still the highest-leverage missing work in the repo.** Client storage and
list projection have unit tests and the 2026-09-25 PRs added mock-socket tests, but no
test runs the real client against the real server; everything in *Android sync
latency* and BUG-01 would have been caught by one.

- **Where:** new `server/tests/sync_e2e.rs` (the crate already hosts
  desktop-backend tests). Since #150, the server router is built by
  `build_app`, so the test can serve it on an ephemeral port over a temp data
  dir and point a `SyncClient` at it.
- **Cover:**
  - Cursor item moved, deleted, and tied on timestamp.
  - Empty, missing, corrupt, and hash-mismatched blobs.
  - Sensitive full/masked response identity.
  - Initial pull chronology and preserved timestamps.
  - Concurrent star/capture/manual/periodic updates.
  - Wrong password (401), setup-required (403), 413, 500 and transport failure
    status/retry classes, including the new `unauthorized`/`error` states.
  - Primary/fallback aliases and accidentally distinct servers; URL change
    resets the cursor.
  - Process restart halfway through metadata and blob sync.
  - Probe short-circuit when nothing changed; gzip-encoded pages.
  - Large blob on a throttled link completes (size-aware deadline).
  - Absolute cross-origin `blob_url` is refused (SEC-N4).
- **Verify:** `cargo test --workspace --test sync_e2e` in CI.
Draft #275: adds server/tests/sync_e2e.rs with a real server on a private port and temporary data directories covering text and image exchange, star propagation, cursor restart and two-device rounds.

### Bound and stream large payloads (incl. CAP-N4)

Refs: `sol.md` ANDROID-01/05/12, SYNC-12, MAC-11, ADMIN-08/09; `tmp.md` CAP-N4,
SYNC-N3.

- **Where:** push encoding `src-tauri/src/sync.rs:243-251` (inline base64);
  capture caps `src-tauri/src/clipboard.rs:193` (32 MiB for file images) and
  Android shares (64 MiB); server body limit in `server/src/main.rs`.
- **Problem:** Android accepts a 64 MiB raw file, then base64/JSON expansion
  (~×1.33) exceeds the server's 64 MiB body limit. `ClipboardPayload::Image` has
  **no cap at all**; a large-display screenshot re-encoded to PNG can exceed it
  too (CAP-N4). The failed row retries every 5 s, re-reading and re-encoding the
  blob, and can allocate several copies. #157 removed the
  whole-request timeout that made large blobs fail on slow links; size limits
  remain.
- **Fix:**
  - Replace base64 JSON blobs with streaming multipart or a separate blob API.
  - Enforce compatible decoded per-entry and cumulative batch limits, including
    a cap on clipboard images at capture.
  - Classify 413/invalid payload as permanent and user-action-required.
  - Add available-space checks, progress, cancellation and bounded workers.
  - Generate thumbnails; avoid full blob transfer through WebView IPC.
- **Verify:** test that an entry above the limit is never pushed and is shown as
  needing action; server returns 413 for an oversize body and the client
  classifies it permanent; memory high-water test for a 60 MiB push.
Draft #296: reverts the capture size cap and records clip-specific server refusals (413 and Copywraith 400 or 422) so refused clips stop filling the push batch.
Draft #314: checks Android share size before copying and records rejected shares; base64 JSON, streaming multipart and a capture-side cap remain open.

### Secure first-run server ownership and transport

Refs: `opus.md` SEC-01/02/03, BUG-09; `sol.md` SERVER-01/02/16; `tmp.md` ADM-N1
(later half), AND-N4 (CA half).

- **Where:** `server/src/api.rs` setup (`:168` at `9ca8179`; length check
  `:172`), `ensure_authorized` (`:723-740`), `extract_bearer` (`:756-764`);
  `server/src/main.rs` `CorsLayer::allow_origin(Any)` (`:89` at `9ca8179`);
  `docker-compose.yml`.
- **Problem:** unauthenticated setup plus permissive CORS plus a LAN-bound Docker
  service lets any reachable client claim an uninitialised server. The master
  encryption password doubles as the bearer token and is commonly sent over
  plain HTTP. `ensure_authorized` holds the global `Mutex<CryptoState>` across
  `verify_and_unlock`; the correct-password fast path is a SHA-256 compare, but
  a **cache miss runs Argon2id (64 MiB, t=3, p=4) on a Tokio worker while
  holding the lock**, so any client with a stale password stalls every request,
  repeatedly (BUG-09).
- **Fix:**
  - Require a one-time local bootstrap token, loopback setup, or CLI setup.
  - Restrict CORS to configured admin origins.
  - Require HTTPS for non-loopback URLs by default; document a tested TLS
    reverse-proxy or encrypted-VPN deployment. Trust the platform/user CA store
    so private-CA LAN servers work (see AND-N4).
  - Replace master-password API auth with revocable per-device tokens/scopes.
    When changing the auth header, version it and send
    `base64url(utf8(secret))`, keeping the legacy form (ADM-N1 later half; #152
    only rejects header-unsafe passwords).
  - Run Argon2 in `spawn_blocking` outside the lock; bound unlock/setup
    attempts.
- **Verify:** tests: setup from a non-loopback peer without a token → 403;
  CORS preflight from an unlisted origin rejected; 20 concurrent wrong-password
  requests do not delay a correct-password request beyond one Argon2 round.
Draft #287: runs Argon2id off Tokio workers outside the crypto lock with at most two permits, caps passwords at 1024 bytes and returns 400 for a wrong old password; setup token, CORS, HTTPS and per-device tokens remain open.
Draft #291: strips credentials from configured URLs and rejects URLs with embedded credentials on save.

### Refuse cross-origin blob URLs (SEC-N4)

- **Where:** `src-tauri/src/sync.rs:823` `resolve_url`; `fetch_blob_data`.
- **Problem:** absolute `http(s)://` `blob_url`s pass through, and
  `fetch_blob_data` attaches `Authorization: Bearer <master password>`. A
  malicious or misconfigured server — or anything answering on a mistyped
  fallback URL — can return `blob_url: "http://elsewhere/..."` and harvest the
  password.
- **Fix:** accept only relative blob URLs, or absolute ones whose origin equals
  the endpoint's; never send the header cross-origin.
- **Verify:** unit test on `resolve_url` with relative, same-origin and
  cross-origin inputs; the cross-origin case returns an error.

### Least-privilege CI and release workflows (OPS-N2)

- **Where:** `.github/workflows/release.yml:8-10` (`contents: write`,
  `packages: write` workflow-wide), `:130-131` (`TAURI_SIGNING_PRIVATE_KEY`),
  `:228` (keystore in workspace), `:234` (keystore password on command line);
  `.github/workflows/ci.yml` (no `permissions:`, inherits the write token when
  called from release).
- **Problem:** build jobs run npm lifecycle scripts, cargo build scripts and
  Gradle with persisted write credentials. The updater signing key is exported
  though no updater is configured.
- **Fix:** default `permissions: contents: read`; grant write per job only where
  publishing; `actions/checkout` with `persist-credentials: false`; drop the
  unused signing key; `--ks-pass env:`; keystore in `$RUNNER_TEMP`;
  `gradlew --stop` after the build.
- **Verify:** `grep -n permissions .github/workflows/*.yml`; an `actionlint`
  run; a release dry-run on a fork tag succeeds.

### Make encryption state and migration crash-safe

Refs: `opus.md` SEC-04/05; `sol.md` SERVER-03/04.

- **Where:** `server/src/crypto.rs` (`ENC:1:` prefix `:292`, `ENCB` `:334` at
  `9ca8179`); `server/src/api.rs` setup (`auth.json` published `:193`);
  `server/src/storage.rs` `encrypt_all_blobs` (`:853`).
- **Problem:** user plaintext beginning with `ENC:1:` or `ENCB` is silently
  treated as ciphertext and stored unencrypted. Setup publishes `auth.json`
  before migration completes, and blobs are rewritten in place.
- **Fix:**
  - Store encryption format/version as schema metadata, not payload prefixes.
  - Always encrypt newly received plaintext.
  - Add durable pending-migration state and startup resume.
  - Use transactions for row metadata and temp-file/atomic-rename for blobs.
  - Verify completion before publishing active auth state.
  - Address SQLite WAL/free-page plaintext retention in the threat model.
- **Verify:** tests that inject a failure at every migration phase and restart;
  a text entry `ENC:1:hello` and a blob starting `ENCB` are stored encrypted.
Draft #283: writes blobs atomically, uses done markers so existing encrypted servers clean old plaintext once with FTS rebuild, VACUUM and WAL truncation, marks unreadable rows and resumes maintenance in the background; old database backups keep old plaintext.
Draft #287: authorizes requests with a per-request DEK snapshot.

### Make blob storage crash-consistent

Refs: `opus.md` SEC-06; `sol.md` SERVER-05, OPS-18.

- **Where:** `server/src/storage.rs` blob write (`:432` at `9ca8179`);
  `src-tauri/src/storage.rs` `insert_entry` and remote blob writes.
- **Problem:** final blob paths are written directly and trusted merely because
  they exist; deletion commits DB changes before best-effort file removal. On
  the client, `insert_entry` writes the blob before the row, so an *application*
  crash leaves an orphan rather than a dangling row — but that is ordering, not
  crash consistency: a bare `std::fs::write` with no flush, temp file or rename,
  skipped entirely when the file exists, so power loss can leave a truncated
  blob trusted forever behind a committed row. #114's shared mutex prevents
  concurrent deletion during ingest, not power-loss corruption. The server side
  is unchanged.
- **Fix:** write unique temp files, `fsync`, verify plaintext hash, atomically
  rename; insert rows only after a valid final blob exists; add read-only
  reconciliation for missing, corrupt and orphan blobs, then a repair path once
  diagnostics exist.
- **Verify:** test that a pre-existing truncated file at the final path is
  detected and replaced; reconciliation reports a planted orphan and a planted
  corrupt blob.
Draft #283: server blob writes use a temporary file, fsync and rename, and verify or replace corrupt files.
Draft #285: local write_blob does the same and replaces a truncated file; read-only reconciliation of orphan and corrupt blobs remains open.

### Make the server authoritative for payload identity

Refs: `opus.md` SEC-07; `sol.md` SERVER-06/19; `tmp.md` SYNC-N7.

- **Where:** `server/src/api.rs` create handler (client `content_hash` trusted,
  `:359` at `9ca8179`); `src-tauri/src/sync.rs:606-620` (legacy rows).
- **Problem:** the server trusts the client-provided `content_hash` and accepts
  inconsistent content-type/payload combinations, allowing silent dedup or
  broken rows. Legacy image rows without `blob_hash` force clients to download
  the blob just to compute the hash, even when the entry is already local.
- **Fix:** decode and validate content-specific invariants; compute canonical
  flavour/blob hashes server-side; reject mismatched advisory hashes; document or
  remove externally required hash construction; backfill `blob_hash` for legacy
  rows once (metadata-versioned, like #156) — or at least comment the client
  path.
- **Verify:** API tests: mismatched hash → 400; image without blob → 400; after
  backfill every image row has `blob_hash`.
Draft #317: validates content_hash as a 64-hex SHA-256 digest, decodes blob base64 once, recomputes the canonical payload hash and rejects mismatches, while known missing image or file blobs still allow star updates.

### Remove authorization/DEK race

Refs: `sol.md` SERVER-07; `opus.md` BUG-08 (overstated).

- **Where:** `server/src/api.rs` handlers (authorize, release lock, later fetch
  DEK); admin Lock button `server/ui/src/App.svelte:139` (at `9ca8179`);
  `server/src/crypto.rs` `verify_and_unlock` (`:144`).
- **Problem:** a global Lock can land between authorization and DEK fetch and
  produce plaintext writes or ciphertext responses — and a plaintext path then
  reaches the latent FTS `MATCH` 500 (SRV-N2). Lock clears the process-wide
  DEK, which is global rather than session-scoped. It does **not** leave
  clients broken: `verify_and_unlock` re-derives on its slow path, so the cost
  is a latency spike and one Argon2id round, not an outage.
- **Fix:** return a DEK snapshot atomically from successful authorization; make
  a missing DEK an error whenever auth is configured; decide whether Lock is a
  global server operation or an admin-session action.
- **Verify:** concurrent lock/create/get/blob test: no plaintext row is ever
  written and no ciphertext is ever returned.

---
Draft #287: returns the DEK snapshot from the same authorization check and serializes password setup and change.

## Priority 1: reliability, performance, and UX trust

### Sync correctness and status

#### Key the pull watermark to a server identity (#154 follow-up)

- **Where:** `server/src/api.rs` `/api/health`; `metadata` table in
  `server/src/storage.rs`; watermark storage in `src-tauri/src/sync.rs`.
- **Problem:** #154 resets the cursor when a URL changes, but a server
  wiped, restored or replaced behind an unchanged URL keeps the old
  `(updated_at, id)` watermark, so its older entries are never pulled.
- **Fix:** generate a random per-database `server_id` at first start, return it
  from `/api/health`, store it with the watermark, and reset when it differs.
- **Verify:** e2e test: wipe server data dir, restart on the same port, sync →
  all entries pulled.

#### Validate push responses (found in the #164 review)

- **Where:** `src-tauri/src/sync.rs` `push_entry_with_fallback`.
- **Problem:** any 2xx answer marks the entry synced without reading the body.
  A captive portal or a non-Copywraith server that answers `POST
  /api/entries` with `200` and an HTML page makes entries look synced that
  never reached the server, and they are never pushed again. The pull path
  already reports an unreadable 2xx as `error` (#148). Pre-existing; not
  introduced by the 2026-09-25 PRs.
- **Fix:** parse the created-entry JSON; on failure return
  `Rejection::UnreadableResponse` and keep the entry queued.
- **Verify:** a fake server answering `200` with HTML leaves the entry
  unsynced and reports `error`.
Draft #298: parses CreateEntryResponse on 2xx and keeps the entry queued as Rejection::UnreadableResponse on malformed replies, trying the fallback endpoint.

#### Honest sync-status follow-ups (after #148)

- **Where:** `src-tauri/src/sync.rs` status classification;
  `src/lib/util/syncStatusStore.ts`; `StatusBar.svelte`; Sync Details.
- **Problem:** #148 adds `unauthorized` and `error`; `tmp.md` also proposed a
  distinct `needs_setup` for 403 "setup required", which #148 does not add, and
  #148's review deferred tests for legacy `checking`/`disabled` states and the
  `error` summary branch.
- **Fix:** add `needs_setup` if the maintainer wants it distinguished; add the
  deferred tests.
- **Verify:** `scripts/tests/sync-status.test.mjs` cases for each state.
Draft #296: adds refused push counts in Sync Details; needs_setup and the deferred status tests remain open.

### Deletion, retention, backup, and storage visibility

Refs: `sol.md` SERVER-14/20; Product roadmap (Graveyard, midnight ritual).

#### Synchronized tombstones (#113)

- **Where:** both schemas, server API, all three clients.
- **Problem:** **entirely unbuilt.** Nothing deletes across devices; a cursor
  reset (now also triggered by #154 on server change) or a later server update
  restores a local deletion.
- **Fix:** design first. #95 was rejected for: index created before the column
  migration (existing DBs cannot start), local and server ids conflated,
  recopying a deleted entry suppressed, and a POST in flight during a delete
  acknowledged after it. The design must also define tombstone expiry and
  conflict-safe eventual purge.
- **Verify:** e2e: delete on A, sync A and B, reset B's cursor, sync → still
  deleted; recopy on A after delete → entry returns everywhere.
Draft #293: adds a local 24-hour graveyard, keeps a deleted row hidden against older remote copies and revives it only for a remote copy more than two minutes newer; it adds no tombstones or cross-device delete.

#### Undo / Graveyard before permanent deletion

- **Where:** `src-tauri/src/commands.rs` delete command; `EntryRow.svelte`.
- **Problem:** client delete is immediate with no confirmation or undo (the admin
  UI confirms, the client does not).
- **Fix:** soft-delete to a 24 h Graveyard with restore, then purge; confirm
  only for starred/sensitive/bulk.
- **Verify:** storage test: deleted row hidden from list, restorable within the
  window, purged after it.
Draft #293: soft-deletes into a 24-hour graveyard with undo strip, restore, Delete now, Empty Graveyard and expiry checks.

#### Retention limits

- **Problem:** **nothing bounds growth** — DB and blob directory grow forever on
  every device; sensitive entries (and, before #147, copied passwords) are kept
  forever.
- **Fix:** configurable age/count/byte retention with starred exclusion and an
  exact preview; optional shorter expiry for sensitive/OTP entries (see
  *Vanishing spirits*). Needs tombstones to propagate.
- **Verify:** storage test with a clock: entries past the limit are removed,
  starred ones kept; preview count equals removed count.
Draft #312: adds optional age, count and byte limits (all off by default), spares starred clips and unsynced clips while a server is configured, previews and confirms cleanup, and sweeps once after a pull that brought clips; it does not propagate deletion to other devices.

#### Storage visibility, export/import, recovery warning

- **Problem:** no client shows any storage figure; the server exposes
  `entries_count` on `/api/health` only when authorised and the admin UI does
  not display it. There is no export, and losing `auth.json`/password makes data
  unrecoverable without warning.
- **Fix:** show DB/blob/staging usage with a cleanup preview; add encrypted
  versioned export/import with integrity verification; warn at setup and
  password change that losing `auth.json`/password loses the data.
- **Verify:** export → wipe → import round-trip test with hash verification.
Draft #322: adds storage_usage and a Settings block with clip count, disk, text and picture bytes, and missing, damaged or leftover file warnings.
Draft #327: adds streaming JSON-lines export and import with checksum, sliced upload, sensitive clips optional, missing pictures reported and graveyard rows skipped; the setup and password-change warning about losing auth.json remains open.

### Portable file semantics (incl. AND-N7 residual, AND-N8)

Refs: `opus.md` UX-07; `sol.md` SYNC-08, SERVER-17, ANDROID-03; `tmp.md` AND-N7,
AND-N8.

- **Where:** `src-tauri/src/commands.rs:190-196` (at `9ca8179`, Android hard
  errors for image/file actions) and `:685-689` (MIME trust);
  `src-tauri/src/native_clipboard.rs` `write_files`.
- **Problem:** macOS syncs absolute source-machine paths; Android retains bytes
  no client can open, share or save — entries sync down, occupy storage, render
  thumbnails, then refuse every action. Desktop paste writes `file://{name}` for
  Android file entries, so a normal share pastes an invalid `file://report.pdf`
  (#151 now reduces the name to a sanitised basename, but the desktop consumer
  was not changed). Android trusts the sender's `image/*` MIME, so HEIC, AVIF and
  SVG become Image entries no client decodes.
- **Fix:** decide whether path-only entries are local-only; store managed bytes
  with safe filename, MIME and size; never treat Android file entries as desktop
  paths — materialise temp files on macOS/Linux for paste and Quick Look; add
  Android FileProvider content-URI Open/Save/Share/Copy; stream server files with
  content-disposition and optional ranges; classify images by magic bytes, fall
  back to File.
- **Verify:** test that pasting a remote Android file entry on desktop writes a
  real temp file URI; HEIC bytes shared as `image/heic` are stored as File.
Draft #320: materialises Android shared files under app data for desktop paste with Windows-safe names, foreign path errors and cleanup with their blob.
Draft #329: decrypts file clip names on the server before rebuilding file list and sensitivity.
Draft #314: records rejected Android shares by name and checks declared size before copying; Android ContentProvider export and open, and path-only semantics, remain open.

### Local privacy and secret handling

#### Add a CSP and stop exposing the master password to WebViews (SEC-N2, ADM-N8)

- **Where:** `src-tauri/tauri.conf.json` (`"security": {}`);
  `commands::get_settings` (returns `api_key`, shown in
  `SettingsDialog.svelte:41`); admin `server/ui/src/lib/api.ts:4,59-69`
  (password in `sessionStorage`); `server/src/main.rs:105` (`ServeDir`, no
  security headers).
- **Problem:** the popup renders untrusted clipboard content. Svelte escapes it
  today (no known XSS; admin `{@html}` only in the library's `BalloonHelp` with
  static strings, images via `blob:` URLs). But the first unsandboxed rich
  preview would give any copied page script access to Tauri IPC — paste
  simulation and the password that decrypts the whole server. The admin UI's
  `sessionStorage` copy survives tab duplication.
- **Fix:** strict CSP in `tauri.conf.json` (`default-src 'self'; img-src 'self'
  data: blob:; style-src 'self' 'unsafe-inline'; connect-src ipc:
  http://ipc.localhost`); `get_settings` returns `has_api_key: bool` and save
  accepts an optional new value; admin keeps the password in memory and the
  server sends `Content-Security-Policy: default-src 'self'; frame-ancestors
  'none'`; any future rich preview renders in a sandboxed `iframe srcdoc`
  without `allow-scripts`.
- **Verify:** needs a runtime check on each platform — a wrong CSP blanks the
  window. Unit test that `get_settings` output contains no password; server test
  for the header; manual smoke on macOS, Linux, Windows, Android.
Draft #282: adds a strict popup CSP, replaces get_settings api_key with has_api_key, keeps the saved password when the field is blank, removes unused capability grants and grants Android plugin listener permissions.
Draft #278: adds CSP, nosniff, frame, referrer and CORP headers on all server responses and attachment disposition for non-image blobs.
Draft #284: clears admin sessionStorage before sending Lock; memory-only admin password and real WebView CSP enforcement remain open.

#### Move credentials to the OS keystore

Refs: `sol.md` MAC-10, ANDROID-18, SERVER-10.

- **Where:** `src-tauri/src/storage.rs` settings table (`:542` at `9ca8179`).
- **Problem:** the master password is stored in plain SQLite on every client (and
  AND-N1 showed how that DB could leak); revoking one device means changing the
  password everywhere.
- **Fix:** macOS Keychain, Windows Credential Manager, Secret Service on Linux,
  Android Keystore; migrate and delete the SQLite copy. Pairs with per-device
  tokens (P0).
- **Verify:** after migration the settings table holds no password; sync still
  authenticates.

#### Encrypted local storage, backup rules, app lock

- **Fix:** encrypted local SQLite/blob/staging storage with a wrapped app data
  key; Android backup/data-extraction rules (`android:dataExtractionRules`,
  `fullBackupContent`); app lock/biometric; a sensitive Recents-screen policy
  (`FLAG_SECURE` when sensitive rows are visible); document residual raw-hash and
  metadata leakage on the server.
- **Verify:** assert the generated manifest contains the extraction rules;
  `adb backup` excludes app data.

#### Restrict local file and socket permissions (OPS-N6, OPS-N7)

- **Where:** client data dir created at `src-tauri/src/lib.rs:91` with default
  mode; `auth.json` created by `File::create` in `server/src/crypto.rs:444`
  (0644, as root in the container, inside the tracked `./copywraith-data`);
  Linux socket fallback `src-tauri/src/linux/mod.rs:94-101`
  (`/tmp/copywraith-<uid>.sock`).
- **Problem:** other local users can read history and the server auth file.
  Without `XDG_RUNTIME_DIR`, a pre-created `/tmp` listener makes every launch
  forward and exit; stale-file removal fails silently under the sticky bit,
  bind failure is only logged, and there is no peer-UID check.
- **Fix:** 0700 dirs / 0600 files on the client; `OpenOptions` with mode 0600 for
  `auth.json`; umask 077 or `user:` in compose; socket fallback in a private
  0700 dir, `lstat` ownership check, `SO_PEERCRED` peer-UID check.
- **Verify:** unit test on the created modes (`PermissionsExt`); test that a
  socket owned by another uid is refused.
Draft #304: moves the Linux fallback single-instance socket into a private 0700 directory, checks owner and type before connect or remove and sets socket mode 0600.

#### Local-only entries for "no cloud upload" markers (#147 follow-up)

- **Where:** `src-tauri/src/native_clipboard.rs` `NativeClipboard::read`
  (#147 adds the marker check); entry schema; push filter in `sync.rs`.
- **Problem:** Windows `CanUploadToCloudClipboard = 0` means "local history
  allowed, no cloud upload". #147 only skips content that forbids recording
  outright (`ExcludeClipboardContentFromMonitorProcessing`,
  `Clipboard Viewer Ignore`, `CanIncludeInClipboardHistory = 0`); skipping this
  marker would be wrong and ignoring it uploads it.
- **Fix:** add a `local_only` column; capture sets it; push never sends such
  rows; show a small local-only glyph.
- **Verify:** native clipboard test on Windows CI with the format set → entry
  stored with `local_only = 1`; sync test asserts it is never POSTed.
Draft #313: reads Windows CanUploadToCloudClipboard, adds a local_only column, refuses to push such rows and clears the flag on a normal recopy; a popup local-only glyph remains open.

#### Opt-in capture of transient/auto-generated content (SEC-N1 follow-up)

- **Problem:** #147 skips `TransientType`/`AutoGeneratedType` along with
  `ConcealedType`; some users want the former captured.
- **Fix:** a Settings toggle (default off) that exempts only those two markers.
- **Verify:** unit test of the marker predicate with the toggle on and off.

#### Honour Android `EXTRA_IS_SENSITIVE` (AND-N6)

- **Where:** Shizuku helper `ShizukuClipboardService.kt:179-182` (full
  `ClipData`, uploads directly); app-side capture in `CopywraithSharePlugin.kt`.
- **Problem:** neither path checks `ClipDescription.EXTRA_IS_SENSITIVE`
  (Android 13+), the Android counterpart of the desktop markers.
- **Fix:** skip such clips (or store them local-only, masked).
- **Verify:** device test on API 33+: copy with the extra set → nothing staged,
  nothing uploaded. Kotlin cannot be built in the review container.
Draft #306: checks the marker in the Shizuku helper and the foreground clipboard reader, uses write_secret for sensitive mobile copy and paste, and updates SENSITIVE.md.

#### Let users override sensitive detection (SEC-N5)

- **Where:** `crates/copywraith-core/src/sensitive.rs:112-121`;
  `src-tauri/src/commands.rs:146-155` (`get_entry_text` masks too).
- **Problem:** any `token|secret|password\s*[:=]\s*\S+` is flagged, so
  `let token = parse(input);` is masked in list and preview with no reveal and no
  way to clear the flag.
- **Fix:** press-and-hold "Reveal" in the preview; a "Not sensitive" action that
  clears the flag locally.
- **Verify:** command test: clearing the flag makes `get_entry_text` return the
  full text.
Draft #295: expands multilingual assignment, token and recovery phrase detection, drops ambiguous labels and adds tests plus the English BIP-39 wordlist.
Draft #330: stops ordinary file paths being flagged, keeps key-like paths sensitive and adds tests.
Draft #332: retries unanswered private-marker checks up to six times and checks markers again after reading on Linux and Windows.
Draft #335: shows a masked clip in its preview for 15 seconds after a click, and remembers "Not Sensitive" or "Sensitive" for a clip on this device only. A mark that older rules stored stays until somebody clears it.

#### Per-app capture/sync exclusion

- **Problem:** `source_app` is tracked but unused for exclusion. Pause shipped
  in #161; per-app rules and an incognito mode remain.
- **Fix:** exclusion list in Settings matched against `source_app`/bundle ID
  before storing.
- **Verify:** capture test with an excluded source → no row.

### Server scalability and integrity visibility

Refs: `opus.md` PERF-06/07; `sol.md` SERVER-11..18, MAC-12; `tmp.md` SRV-N2,
SRV-N3, SRV-N4, ADM-N5.

#### Move blocking work off async executors

- **Where:** every handler in `server/src/api.rs`; `/api/health` takes the
  crypto lock and runs `COUNT(*)` (SRV-N4).
- **Problem:** blocking SQLite, file, Argon2 and parser work runs behind one
  global mutex on Tokio worker threads; the natural liveness probe contends with
  it.
- **Fix:** `spawn_blocking` + a small connection pool; `/api/health` liveness
  without lock or count.
- **Verify:** load test: health stays under 50 ms while a large list request
  runs.
Draft #287: moves Argon2id derivation off Tokio workers and outside the crypto lock; server storage calls and health liveness remain open.

#### Decide the fate of FTS5 and encrypted search (SRV-N2, ADM-N7)

- **Where:** `server/src/storage.rs:559-563` (decrypt-and-scan path); FTS
  triggers skip `ENC:1:` rows; `ARCHITECTURE.md` FTS claims; admin search
  `server/ui/src/App.svelte:153`.
- **Problem:** encryption is mandatory (`ensure_authorized` requires a
  password, so a DEK is always present), so `entries_fts` stays empty and search
  always full-scans (SYNC-A6). If the plaintext path is ever reached (e.g. the
  DEK race), the raw term goes into `MATCH`: **verified** on SQLite 3.45 that
  `user@example.com`, `https://x`, `a-b`, `e-mail`, `AND` and a lone `"` raise
  errors → HTTP 500. Admin search is not trimmed; spaces return `total=0` with
  no hint.
- **Fix:** either drop FTS and the doc claims, or keep it for an explicit
  unencrypted mode and quote the term as an FTS5 phrase (`"..."`, doubled
  quotes). Real encrypted search needs client-side search or a blind index.
  Trim search input in the admin UI.
- **Verify:** storage test for each listed term → no error.
Draft #315: streams encrypted search, decrypts only search_text while collecting page ids, redacts damaged page rows as unreadable and caches the unfiltered count.
Draft #283: rebuilds the FTS index and truncates WAL during migration; the plaintext MATCH quoting or removal remains open.

#### Make blob responses cacheable (SRV-N3)

- **Where:** `server/src/api.rs:602-646` (only `Content-Type` today).
- **Fix:** blobs are content-addressed and immutable: add
  `Cache-Control: private, max-age=31536000, immutable` and `ETag` = hash;
  honour `If-None-Match` with 304. The admin UI then stops re-downloading
  thumbnails.
- **Verify:** server test for headers and the 304 path.

#### Normalise cursor timestamps (ADM-N5)

- **Where:** `server/src/api.rs` list handler, `before_updated_at`.
- **Problem:** **verified live:** the DB stores `…+00:00` (`to_rfc3339`) but JSON
  returns `…Z`; since `'+' < 'Z'`, a cursor built from a JSON timestamp returns
  the boundary row again. Latent today (admin uses offsets; the native client
  reformats with `to_rfc3339()`), but the ADMIN-10 cursor fix would hit it.
- **Fix:** parse `before_updated_at` as RFC 3339 and re-serialise with the
  storage format before comparing.
- **Verify:** API test paging with a `Z` cursor returns no duplicate row.
Draft #317: parses before_updated_at as RFC 3339 and reserializes UTC, validates before_id as a ULID, trims search and computes has_more in u64.

#### Parser, error and health hardening

- **Fix:** linear HTML parsing (`strip_html`/`strip_rtf` allocate a `Vec<char>`
  over the whole document); fuzz HTML/RTF/auth decoders (`cargo fuzz`);
  propagate SQLite errors instead of turning corruption into 404/healthy;
  distinguish liveness, readiness, migration and integrity health.
- **Verify:** fuzz targets run in CI for a bounded time; a corrupted DB returns
  5xx and `ready: false`.
Draft #283: redacts unreadable rows in list and detail instead of failing the page and logs unreadable blobs.
Draft #315: redacts a damaged row in an encrypted search page.
Linear HTML and RTF parsing, fuzz targets, health 5xx responses and row parse errors remain open.

### Desktop capture and paste

#### Prefer text when an image is only a rendering (CAP-N3)

- **Where:** `src-tauri/src/native_clipboard.rs:69-74`.
- **Problem:** `Image` wins whenever advertised. Office, LibreOffice Calc and
  some browsers put a rendered picture next to copied text or cells, so history
  stores a picture of the cells. **Confirm on macOS/Windows before changing.**
- **Fix:** if non-empty `text/plain` exists and the HTML is not just a lone
  `<img>`, store the text flavours (ideally keep the image as an extra flavour).
- **Verify:** native clipboard test writing text + HTML + image → text entry.
Draft #286: prefers non-blank text, HTML or RTF over an image when HTML has visible text, keeps the image for a lone img or single picture address, treats U+FFFC and zero-width characters as blank, and adds native tests.

#### Fire plaintext paste on key release (CAP-N6, OPS-N5)

- **Where:** `src-tauri/src/lib.rs:315` (`ShortcutState::Pressed`; popup
  shortcuts use `Released`); KDE `src-tauri/src/linux/kde.rs:152`; GNOME custom
  bindings; fixed 140 ms sleep in `src-tauri/src/linux/mod.rs:39`.
- **Problem:** with `Cmd/Ctrl+Shift+Alt+V` still held, the synthetic paste
  arrives with modifiers down — "Paste and Match Style" or nothing on macOS,
  Paste Special (Ctrl+Shift+V) in LibreOffice, or the shortcut itself.
- **Fix:** fire on release where the mechanism supports it; otherwise wait until
  modifiers lift (poll with a bound) before injecting.
- **Verify:** device check on macOS, X11, KDE, GNOME; unit test of the
  wait-for-release helper with a fake key-state source.
Draft #292: moves the in-process shortcut to Released, KDE plaintext dispatch to release and waits bounded for macOS modifiers; the X11 140 ms sleep stays.
Draft #319: adds Windows Ctrl+V simulation with HWND restore, held-modifier and AltGr handling and one SendInput call; GNOME bindings and an X11 key-state wait remain open.

#### Blank plain/rich fallback, preview image MIME (older follow-ups)

- **Problem:** from #117: an entry whose plain flavour is blank but rich flavour
  is not falls back inconsistently. From #114: image decode errors and the
  hardcoded PNG MIME in the preview dialog are untouched.
- **Fix:** one fallback rule in `models.rs` used by list, preview and paste;
  preview uses the stored MIME and shows a decode-error state.
- **Verify:** model tests for blank-plain + HTML; a JPEG entry previews.
Draft #289: filters a blank plain flavour before falling back to HTML or RTF while keeping whitespace of a real plain flavour.
Draft #301: preview uses image MIME sniff and shows a decode error state.

### macOS utility lifecycle and paste quality

Refs: `opus.md` UX-08; `sol.md` MAC-01..09, MAC-14; `tmp.md` CAP-N7, UX-N4.

#### Menu-bar presence and launch at login

- **Where:** `src-tauri/src/lib.rs` tray setup (`:734` at `9ca8179`) is
  `#[cfg(target_os = "linux")]`.
- **Problem:** macOS has **no menu-bar presence and no launch-at-login**; the app
  is a hotkey with no way to quit or reach Preferences without the popup.
- **Fix:** menu-bar item with History, Pause (reusing #161's pause state),
  Preferences, Quit; Dock reopen-to-show; launch at login
  (`SMAppService`/autostart plugin). Put the Pause item in the tray on every
  platform (#161 follow-up).
- **Verify:** manual macOS check; unit test that the tray menu builder includes
  the Pause item on all targets.

#### Permissions, activation and self-event suppression

- **Fix:** preflight Accessibility/Automation permissions with Settings links and
  a test; track PID/bundle ID and use native activation/keystroke APIs where
  practical; suppress only matching self-generated pasteboard events (by change
  count) instead of a 500 ms window.
- **Verify:** unit test that a foreign change inside 500 ms of a self-write is
  captured.
Draft #290: stops the osascript fallback while the popup is focused and distinguishes Copywraith, another app and an unavailable lookup; the 1 Hz poll, Accessibility prompt and PID tracking remain open.

#### Clipboard monitor health and recovery UI (#117 follow-up)

- **Problem:** a failed or stalled monitor is invisible.
- **Fix:** retry with backoff and surface monitor health in the status bar and
  the error banner (UX-N5).
- **Verify:** test with an injected monitor error → status reports it and the
  monitor restarts.

#### Source attribution by workspace notifications (CAP-N7)

- **Where:** `src-tauri/src/paste.rs:23-44`, `detect_frontmost_app_name`.
- **Problem:** polls every second forever and spawns `osascript` whenever the
  native lookup returns `None` — which it does whenever Copywraith is frontmost,
  i.e. a process spawn per second while the popup is focused.
- **Fix:** `NSWorkspaceDidActivateApplicationNotification`; drop the poll and the
  `osascript` fallback.
- **Verify:** no `osascript` child processes while the popup is open.
Draft #290: fixes one osascript spawn per second while the popup is focused; the poll stays at 1 Hz and can attach the previous app within a second, and a workspace notification observer remains open.

#### Transactional shortcut registration with a key recorder (UX-N4)

- **Where:** `src/lib/components/SettingsDialog.svelte:284-317` (free text);
  `register_shortcuts` in `src-tauri/src/lib.rs:283` (only `log::warn!`).
- **Fix:** key-recorder field; validate before save; register the new set
  transactionally and keep the last valid set on failure; report in-process
  registration failures through `shortcut_status`.
- **Verify:** unit test: an invalid accelerator leaves the old set registered
  and returns an error.
Draft #331: parses all shortcuts first, rejects bare keys and duplicates, reports per-action bindings, keeps the last working shortcut on refusal and replaces the text fields with a key recorder.

### Linux desktop integration

Refs: `tmp.md` OPS-N3, N4, N9, N10, N12; #161 follow-up.

#### Single-instance startup race (OPS-N3)

- **Where:** `src-tauri/src/lib.rs:51` (check) vs `:151` (listener bind, after
  webview, storage, shortcuts and tray); `src-tauri/src/linux/mod.rs:146`
  (deletes any existing socket).
- **Problem:** during a cold start, a second `copywraith --toggle` (GNOME Wayland
  shortcuts spawn one) starts a second full instance: two trays, monitors and
  sync loops on one DB; on KDE whichever exits first calls `setInactive`,
  killing shortcuts for the other.
- **Fix:** bind first; on "address in use" try to forward, else remove the stale
  socket and retry once (or `flock` a lockfile).
- **Verify:** integration test launching two instances concurrently → one
  survives, the other forwards.
Draft #297: binds the socket before building the app, uses a persistent lock file for ownership, waits up to 1 second for the owner to bind and forwards or exits as Unresponsive.
Draft #304: hardens the fallback socket directory ownership and modes.

#### Autostart for AppImage (OPS-N4) and flagless launch (OPS-N9)

- **Where:** `src-tauri/src/linux/mod.rs:223-230` (unquoted `Exec=` from
  `current_exe()`), `:203` (checks only file existence);
  `src-tauri/src/linux/shortcuts.rs:571-576` (`$APPIMAGE` handling);
  `src-tauri/src/lib.rs:780-795` (flagless launch ignored).
- **Problem:** in an AppImage `current_exe()` is a temporary `/tmp/.mount_…`
  path, yet the tray shows autostart checked. Launching from the app menu
  (`.deb` entry `Exec=copywraith`) shows nothing because the popup starts
  hidden.
- **Fix:** reuse `launch_command` and quote per the Desktop Entry spec; treat a
  flagless forwarded launch as "show"; add `--background` for autostart.
- **Verify:** unit tests for the generated `Exec=` with spaces and `$APPIMAGE`.
Draft #334: opens the popup on a start without a command, gives the autostart entry `--background` and repairs the `Exec=` line of an old entry at the next start.

#### Tray pause toggle (#161 follow-up)

- **Fix:** add the pause state to the Linux tray (checkable item or submenu
  5 min / 1 h / until resumed), synced with the status-bar control.
- **Verify:** unit test that toggling from the tray updates the shared pause
  state.

#### Idle wakeups and notification hygiene (OPS-N10, OPS-N12 minor)

- **Where:** `src-tauri/src/linux/kde.rs:99-103,157-160` (polls
  `GetNameOwner` every 250 ms, ~4 idle wakeups/s);
  `src-tauri/src/linux/mod.rs:57-64` (`notify-send` never waited on — a zombie
  per use).
- **Fix:** subscribe to `NameOwnerChanged` with a slow safety poll; reap the
  `notify-send` child; make the paste-failure notification name the actual
  cause (ydotool missing vs daemon vs `/dev/uinput`) instead of always "Install
  ydotool".
- **Verify:** mock-bus test that an owner change is seen without polling; no
  zombie after a notification.
Draft #308: returns typed paste failures, shows cause-specific guidance and reaps notify-send in a named thread; the KDE D-Bus polling every 250 ms remains open.

### Android lifecycle and privileged capture

Refs: `opus.md` SEC-08; `sol.md` ANDROID-06, ANDROID-08..11/15/16/20; `tmp.md`
AND-N2, AND-N3, AND-N4, AND-N5, AND-N9, SEC-N3.

#### Fix the Shizuku helper's calling package (AND-N2, High)

- **Where:** `ShizukuClipboardService.kt:36,195,237` (passes
  `ch.lkmc.copywraith` as `callingPackage` while running as uid 2000/0),
  `:297-299` (transaction codes); `CopywraithSharePlugin.kt:72-79`.
- **Problem:** AOSP `ClipboardService.clipboardAccessAllowed` runs
  `checkPackage(uid, callingPackage)` (bypassed only for root) and checks
  `READ_CLIPBOARD_IN_BACKGROUND` by package, which `com.android.shell` holds.
  API 33+ shell mode: `getPrimaryClip` throws and is swallowed (silent
  listener). API 30–32: the `SecurityException` is delivered **to whichever app
  just copied** via its `setPrimaryClip()`, and persists after Copywraith dies
  because the helper is a daemon. Root mode reads return null. The plugin then
  overwrites the helper's error with `"listening"`. Codes 3/6/7 follow the
  Android 9 layout; on 7.x/8.x (minSdk 24) 6 is **remove**Listener.
- **Fix:** pass `com.android.shell`; do a test read before `addListener` and fail
  `start()` on error; stop overwriting helper status; per-API transaction codes
  or raise minSdk for Shizuku.
- **Verify:** device matrix API 29, 31, 33, 34: copy in another app → captured,
  no exception in that app. Maintain an Android/OEM compatibility matrix for
  private Binder calls.
Draft #323: uses com.android.shell for uid 0 and 2000 in start and readCurrentText, and reports the helper's own error or unavailable status after bind; API 24-28 transaction codes and durable local-first capture remain open.

#### Make Shizuku capture durable and local-first

- **Where:** `src-tauri/src/lib.rs:154` (at `9ca8179`, hands helper URL and API
  key); `ShizukuClipboardService.kt:151` (direct upload).
- **Problem:** the helper uploads clipboard text **directly to the server over
  plain HTTP from a privileged process**, bypassing local storage; if the upload
  fails, the capture is lost. Direct capture can actively unstar server entries.
  Staging is local only while the app callback is alive.
- **Fix:** stage to app storage first with acknowledgement; encrypt before
  upload; bounded durable retry/backoff and process-death recovery; reconfigure
  the running service after URL/password changes; idempotent listener
  registration and binder-death handling.
- **Verify:** device test: server down, copy 3 items, kill app, restore server,
  reopen → all 3 synced, star state unchanged.

#### Fix plugin permissions and wire the staged-clipboard event (AND-N3, SEC-N3)

- **Where:** `src-tauri/build.rs:2-8`, `src-tauri/capabilities/mobile.json`,
  `src-tauri/capabilities/default.json`; `src/routes/+page.svelte:123-128`;
  `package.json`.
- **Problem:** `addPluginListener` needs `register_listener`/`remove_listener`,
  which are not granted, and the page hides the failure, so Shizuku captures
  appear only on next focus. Meanwhile `mobile.json` grants two unused, dangerous
  commands: `startShizukuClipboardListener` (lets a script point the privileged
  daemon at any URL/key) and `readShizukuClipboard` (raw text, bypasses masking).
  On desktop, `default.json` grants `global-shortcut:allow-register`,
  `allow-unregister`, `allow-unregister-all` and `allow-is-registered` although
  shortcuts are registered in Rust and the npm
  `@tauri-apps/plugin-global-shortcut` is unused — a compromised WebView could
  rebind system-wide shortcuts.
- **Fix:** grant the listener permissions, drop the two unused commands and the
  four global-shortcut permissions plus the npm package; wire the event to a
  debounced import+push (SYNC-A8), not the full `refreshMobileEntries`.
- **Verify:** `grep` the capability files; device test that a Shizuku capture
  appears without a focus change.
Draft #282: adds register and remove listener permissions, regenerates permission files and removes unused privileged grants; closed #305 carried the same fix and was superseded; runtime Shizuku events on a device remain unverified.

#### Staged import order and staging hygiene (AND-N5, AND-N9)

- **Where:** Kotlin writes `created_at` and sortable filenames
  (`CopywraithSharePlugin.kt:376-377`); `src-tauri/src/commands.rs:362-367`
  ignores `created_at`, imports in `read_dir` order and stamps `Utc::now()`;
  `coerceToText(null)` on URI clips (`kt:182`); `pending-shares/failed/`.
- **Problem:** staged items import shuffled with import-time timestamps; every
  image/file copy flips status to "error"; failed batches and the files they
  reference (up to 64 MiB each) are never retried or deleted.
- **Fix:** sort by filename and carry `created_at`; guard `coerceToText` for
  URI clips; retry failed batches with a cap, then delete batch and files.
- **Verify:** Rust test importing three staged files in reverse `read_dir`
  order → stored in filename order with their `created_at`.
Draft #314: checks provider SIZE before copying, consumes the share intent after one attempt, records rejected names and sorts the batch by staged filename.
Draft #325: sweeps failed batches and their referenced files older than 24 hours; created_at timestamps and worker-thread staging remain open.

#### Android HTTP client: confirm compression, trust user CAs (AND-N4)

- **Where:** `src-tauri/Cargo.toml:33` (reqwest `rustls-tls`, bundled webpki
  roots).
- **Problem:** `tmp.md` found no `gzip`/`zstd` feature, so a server
  `CompressionLayer` did nothing for Tauri clients. #150 adds `gzip` to the
  shared reqwest build, which Android compiles too; its review declined the
  claim that Android is unverified, but no device check was made. `rustls-tls`
  trusts only bundled roots, so a LAN server with a private CA (installed as a
  user CA on Android) fails, pushing users to plain HTTP.
- **Fix:** after #150, confirm on a device that requests carry
  `Accept-Encoding: gzip` (optionally add `zstd`); switch to
  `rustls-platform-verifier` or add a pinned-fingerprint setting.
- **Verify:** device capture through a logging proxy; sync against a server with
  a user-installed CA succeeds.

#### Lifecycle, progress and network policy

- **Fix:** replace focus-as-resume with lifecycle events (SYNC-A8); one
  backend-owned sync deadline/progress/cancellation model shared by loop and
  Sync Now; pull-to-refresh; byte/item progress; Wi-Fi/metered/battery policy;
  track or assert final generated Gradle/manifest security settings.
- **Verify:** script in `scripts/` asserting the generated manifest (exported
  components, backup rules, cleartext policy).
Draft #302: adds a visible labelled mobile progress strip with percent and a polite live region, and names the share progress bar.
Draft #328: adds a 5 second focus cooldown so a recent online full sync is not repeated.
Draft #318: registers the Back listener only while preview, Settings or Sync Details is open and closes the topmost dialog; lifecycle resume, battery policy and metered network controls remain open.

### Popup usability, accessibility, and responsiveness

Refs: `opus.md` UX-01/02/04/06, BUG-12/13, PERF-04; `sol.md` UI-07, UI-09..18,
MAC-13, ANDROID-13/14; `tmp.md` UX-N2 remainder, UX-N3, UX-N5, UX-N6.

#### Single-click selects, explicit action pastes (product call)

- **Problem:** clicking a row pastes and hides the popup, so you cannot browse,
  inspect or correct a mis-click (UX-01). *Deliberately not done — it changes
  established muscle memory and is the maintainer's decision.*
- **Fix (if approved):** click selects; double-click/Enter pastes.

#### Persistent sync/monitor error state (UX-N5)

- **Where:** `src/routes/+page.svelte:37` (`errorMessage` declared, `ErrorBanner`
  rendered, never set).
- **Problem:** sync failures are transient toasts; a user who looks away never
  learns sync is broken. #148 adds `unauthorized`/`error` states to the status
  bar but not a persistent banner.
- **Fix:** set `errorMessage` from persistent conditions (unauthorized, monitor
  failed, permanent push failures) with a Retry action; or remove the dead
  banner. The Séance Log idea covers history.
- **Verify:** component test: an `unauthorized` status shows the banner until a
  successful sync.
Draft #294: adds a persistent error state with Retry for failed list loads and keeps rows on a same-query background failure; errorMessage and ErrorBanner stay unused and monitor health remains open.
Draft #296: adds refused push counts in Sync Details.

#### Contextual empty states and first-run onboarding

- **Problem:** "No clipboard entries" is shown whether history is empty, the
  filter matched nothing, starred-only is on, or loading failed; first run gets
  no onboarding at all.
- **Fix:** distinct messages per cause; a first-run box (mascot slot).
- **Verify:** unit test of the empty-state selector for each cause.
Draft #294: replaces empty text with one listState block for loading, error, first run, no matches and no starred matches, with phone and paused copy and clear or show-all actions.

#### Loaded vs total count and `has_more`

- **Where:** `StatusBar.svelte` (`$entries.length`); `clipboardStore`
  (`has_more` from `result.length === PAGE_SIZE`).
- **Problem:** 5,000 entries read "100 items"; `has_more` is wrong when the
  total is a multiple of 100.
- **Fix:** return `has_more` (limit+1) and a total from the backend; show
  "100 of 5,000".
- **Verify:** store test with exactly 200 rows → `has_more` false after page 2.
Draft #294: requests PAGE_SIZE + 1 rows, keeps exact page multiples honest and adds + to partial counts in the status label; a real backend total remains open.

#### Hover distinct from selection (UX-N3)

- **Where:** `src/lib/components/EntryRow.svelte:285-293`.
- **Problem:** `:hover` and `.selected` share the black highlight; with the mouse
  over one row and keyboard selection on another, two rows look selected and
  Enter may paste the unexpected one.
- **Fix:** full inversion for selection only; System 7 dotted outline or 50 %
  grey pattern for hover.
- **Verify:** visual check on each platform.
Draft #280: makes hover a quiet grey distinct from the black selected row.

#### Remaining keyboard coverage (UX-N2 remainder)

- **Where:** `src/routes/+page.svelte:417-471`, `FilterBar.svelte:46-72`.
- **Problem:** #158 added Mod+1..9 (with the digits shown while Mod is held),
  Mod+S, Mod+Y preview, Mod+F filter focus, Mod+Backspace, Shift/Alt+Enter,
  PageUp/Down, Home/End and a status-bar hint with a full tooltip. Still
  missing: a plain `Delete` key, type-to-filter and a `?` cheat sheet. The
  window handler's Enter paste also fires while a status-bar button has focus
  (the sync status, Pause and its menu items), so Enter cannot activate them;
  list shortcuts still act while the Pause menu is open; and the menu stays
  open when the popup is shown again.
- **Fix:** extend #158's shared handler for the filter field and the list.
- **Verify:** extend #158's `scripts/tests` keyboard cases.
Draft #288: keeps Enter and Space with focused controls, adds type-to-filter and append, fresh filter on popup show, a ? shortcut dialog and pause menu keyboard and focus handling; a plain Delete key and a global pause shortcut remain open.

#### Accessible list semantics

- **Problem:** `tr role="button"` contains real `<button>` children.
- **Fix:** grid/listbox with roving tabindex.
- **Verify:** `npm run check` a11y warnings clean; screen-reader smoke test.
Draft #324: names the phone star with aria-pressed, adds a hidden long date and raises phone controls to 44 px; the table row with role button and child buttons remains open.

#### Preview timestamps (UX-N6)

- **Where:** `src/lib/components/EntryPreview.svelte:121-123` (`created_at`)
  vs row (`updated_at` relative time).
- **Fix:** show "First copied" and "Last copied".
- **Verify:** component snapshot shows both.
Draft #301: shows First copied and Last changed, hides Last changed when equal and shows Unknown date for unparseable timestamps.

#### Platform-ready initial shell

- **Problem:** `platform` starts `''`, so Android renders the desktop shell
  (title bar, "Click to paste · Opt+Click…") for the first frames of every cold
  start.
- **Fix:** resolve platform before first render (inject at boot) or render
  nothing until known.
- **Verify:** Android cold start shows no desktop chrome.
Draft #316: resolves the platform in +layout.ts load before the page mounts and removes the duplicate invoke; a real Android cold start remains unmeasured.

#### Client-side search index

- **Problem:** search is `search_text LIKE '%…%'`, an unindexed full scan per
  keystroke; the server has FTS5 (unused under encryption, SRV-N2).
- **Fix:** local FTS5 table (client DB is plaintext today) with trigram
  tokenizer; debounce input.
- **Verify:** storage test for substring and multi-word queries; timing on 50k
  rows.
Draft #309: adds a one-edit typo fallback with half-query prefilter, wildcard escaping, exact-first ordering and an approximate flag; search remains LIKE scans without a local FTS index.

### Admin usability and responsive management

Refs: `sol.md` ADMIN-02/03, ADMIN-05..17; `tmp.md` ADM-N2, N3, N4, N6, N7, N9,
N10, N11.

#### Mobile layout

- **Problem:** **not a single media query** in the admin UI; the five-column
  fixed-width table overflows on a phone with no fallback.
- **Fix:** stacked-card layout below ~640 px; viewport-safe dialogs.
- **Verify:** Playwright screenshot at 375 px width without horizontal scroll.
Draft #311: replaces the fixed table with two-line cards below 720 px, raises touch targets and fits the detail dialog on small screens and phones.
Draft #303: makes the auth dialogs fit their content and the viewport.
Draft #326: caps detail dialog width to the viewport and keeps the empty-table state usable.

#### Sorted by last use, labelled "Created" (ADM-N2)

- **Where:** `server/src/storage.rs:619,674` (`updated_at DESC`);
  `server/ui/src/App.svelte:65`, `EntryRow.svelte:113`, `App.svelte:219`.
- **Problem:** starring an entry on page 3 moves it to the top of page 1 and the
  list looks unsorted.
- **Fix:** label "Last used" (or show both); apply PATCH responses in place
  instead of reloading.
- **Verify:** vitest: starring updates the row without a list request.
Draft #311: renames the admin column and detail row to Last changed; applying PATCH responses in place instead of reloading remains open.

#### Downloads: any blob type, never the mask (ADM-N3)

- **Where:** `server/src/api.rs:497` (`get_entry` masks sensitive);
  `server/ui/src/App.svelte:289-306` (`triggerDownload`).
- **Problem:** downloading a sensitive entry saves `sk-•••…` as if it were the
  secret; non-image blobs lack filename/MIME and explicit errors.
- **Fix:** disable or label Download for masked entries (or fetch with
  `include_sensitive`); download any blob type with filename/MIME.
- **Verify:** vitest: Download is disabled for a masked entry.
Draft #326: downloads every entry type with filename and MIME, disables Download for masked sensitive text, shares one blob cache and revokes URLs on Lock.
Draft #278: sends non-image blobs as attachments.

#### Failed Lock must still lock (ADM-N4)

- **Where:** `server/ui/src/lib/api.ts:136-140`; `App.svelte:141-144`.
- **Problem:** the session is cleared only after `await fetch`; a network error
  skips it and is swallowed, so a reload goes straight back in.
- **Fix:** clear session first, unconditionally; report the server-side failure.
- **Verify:** vitest with a rejecting fetch → `sessionStorage` empty, error
  shown.
Draft #284: clears sessionStorage before awaiting the lock request.
Draft #303: enters the unlock screen immediately, clears entries and dialogs and shows a warning if the request fails.

#### Request lifecycle: errors, timeouts, double delete (ADM-N9)

- **Where:** `ConfirmDialog` window-capture Enter handler; `App.svelte:314-318`.
- **Problem:** a double Enter sends a second DELETE → 404 → "Failed to delete".
  Unauthorized transitions and API errors are handled ad hoc.
- **Fix:** guard in-flight per row; treat 404 on delete as success; centralise
  unauthorized transitions and typed errors; request timeouts/cancellation and
  per-row operation states.
- **Verify:** vitest: two confirms → one DELETE.
Draft #321: adds request deadlines, typed readable errors, generation gates against late answers, 404 as delete success, a double-confirm guard and clean session expiry.
Draft #303: adds duplicate-submit guards and inline field errors to auth forms.

#### Subpath deployment (ADM-N6)

- **Where:** `server/ui/src/lib/api.ts:97-98` (`return resp.json()` without
  `await` inside `try`).
- **Problem:** a 200 HTML catch-all at the root escapes the `try`, so the
  subpath candidate is never tried (new evidence for ADMIN-15).
- **Fix:** `await`, validate the response shape, try the most specific candidate
  first; complete reverse-proxy subpath asset support.
- **Verify:** vitest with a root that returns HTML → subpath chosen.
Draft #321: uses relative Vite assets and awaits and validates auth-status JSON so a root HTML catch-all falls through to the subpath; a live reverse-proxy deployment remains untested.

#### Accessibility (ADM-N10)

- **Where:** `App.svelte:347` (`/` focuses search even with a dialog open);
  `EntryRow.svelte:76-83` (star name is the glyph, no `aria-pressed`).
- **Fix:** ignore `/` when a dialog is open; label star with `aria-pressed`;
  label the search input; announce page range and loading state (live region).
- **Verify:** axe check in vitest/Playwright.
Draft #311: labels search, type and star controls, makes preview a real button, announces the page range and raises contrast.
Draft #303: adds aria-invalid, aria-describedby and focus on the invalid auth field.

#### Detail dialog cost (ADM-N11)

- **Where:** `server/ui/src/lib/components/EntryDetail.svelte:68`.
- **Problem:** up to 10 MiB of text in one `<pre>` (native client caps at 500k
  chars); opening an image re-downloads the blob, Download fetches it a third
  time.
- **Fix:** truncate with "Show all"; reuse the row's object URL; deduplicate
  blob loading between `EntryRow` and `EntryDetail` — **after** adding a type
  check to `server/ui`, not before.
- **Verify:** vitest: opening detail for a loaded image issues no request.
Draft #326: caps text at 50,000 characters with Show all and Show less, adds Plain, HTML and RTF source tabs, lists file metadata, shares and revokes blob URLs and reuses the row blob for downloads.

#### Remaining admin items

- Lightweight list DTOs and stable cursor pagination (ADMIN-10; needs ADM-N5
  first). Verify: paging test with concurrent inserts, no gaps or duplicates.
- Semantic password forms and a Security/password-change section.
- Plain/source/rendered rich tabs and useful file metadata.
- Accessible bulk star/delete/export **after** tombstones are correct.
- Fix auth dialog CSS specificity.

---
Draft #303: adds password change UI and semantic password forms.
Draft #326: adds Plain, HTML and RTF source tabs, file metadata and the empty-table state.
Draft #321: adds cursor parameters and AbortSignal to fetchEntries; bulk actions, usage history and a rendered HTML tab remain open.

## Priority 2: engineering and release hardening

Refs: `opus.md` OPS-01..05, FEAT-15; `sol.md` OPS-03, OPS-05..17; `tmp.md`
OPS-N8, OPS-N11, OPS-N12, DOC-N1; PR follow-ups.

### Toolchain and dependencies

- **Keep `typescript: ~6.0.3`** for Kit's compiler API. #117 resolved #111 with
  TypeScript 7.0.2 under the `@typescript/native` alias and `svelte-check`
  4.7.6's `--tsgo` mode; both compilers run in CI. The direct replacement
  proposed by #63 remains incompatible; do not remove TS6.
- **Triage npm advisories** by reachability; record temporary exceptions in the
  repo. Verify: `npm audit --omit=dev` output matches the recorded list.
- **Supported Node/npm in CI and Docker**; verify the claimed package
  release-age policy. Where: `.github/workflows/*.yml`, `Dockerfile`.
- **Pin `tauri-nspanel` by SHA** — a git dependency on a *branch* in
  `src-tauri/Cargo.toml`, which can move under the build at any time. Pin GitHub
  Actions by SHA and Docker images by digest; add Dependabot for Docker base
  images (OPS-N12). Verify: `grep -n 'branch =' src-tauri/Cargo.toml` is empty.
- **Locked builds and provenance:** `cargo build --locked`/`--frozen`; publish
  checksums, SBOM and provenance.
- **Centralize Rust workspace package metadata** and mark private crates
  (`publish = false`).

### Release gating and signing

- **Release gate runs every suite (OPS-N8).** `release.yml:16-18` calls only
  `ci.yml`; `kde.yml` and `clipboard.yml` lack `workflow_call`; nothing checks
  the tag is on `main`. Fix: add `workflow_call` to both and call them; add a
  `git merge-base --is-ancestor "$GITHUB_SHA" origin/main` step. Add
  `timeout-minutes` to CI and release jobs (OPS-N12).
- **Signed Android production APKs**, verified with `apksigner verify`.
- **macOS notarization and Windows signing** required for stable releases.
- **Version synchronization** exhaustive and nonzero on drift (script test in
  `scripts/test_*.py`).

### Server container and deployment

- **Non-root container** with `HEALTHCHECK`, `no-new-privileges`, dropped
  capabilities and amd64/arm64 output; it runs as root with no `USER` today.
  Set umask 077 or `user:` in compose (OPS-N6). Verify: `docker run --rm
  <image> id -u` is not 0.
- **Narrow the Docker build context further.** #162 re-excludes data,
  env, dist, target and tests; `tmp.md` OPS-N1 also recommends allow-listing
  files and narrowing `COPY server/ server/` (`Dockerfile:20`). Verify with
  `moby/patternmatcher` or `docker build --no-cache` plus a context listing.
- **Vendor the Swagger UI assets.** `server/src/main.rs:38,42` (at `9ca8179`)
  loads them from `unpkg.com` at runtime — an external CDN in an app documented
  as VPN-only.
- **Redeploy** builds before stopping, fails on health mismatch, supports
  rollback and real port variables.

### Small follow-ups from the 2026-09-25 PRs

- **IMMEDIATE transaction for `mark_synced_if_unchanged` (#153).** Where:
  `src-tauri/src/storage.rs`. Under a second instance the deferred transaction
  can hit a noisy busy/upgrade error; it self-heals. Fix:
  `TransactionBehavior::Immediate`. Verify: two-connection test, no busy error.
- **One `MIN_PASSWORD_LENGTH` constant (#152).** The length rule now lives in
  server, admin UI and Settings; share it (one Rust const, one TS const, or
  expose it from the API). Verify: `grep -rn MIN_PASSWORD_LENGTH` finds one
  definition per language.
- **Positive-control gzip test (#150).** Declined in review as covered through
  `build_app`; if wanted, add a server test that a large JSON list *is* gzipped
  when requested (the existing test covers the octet-stream negative case).

### Scripts and docs

- **`android-env-persist.sh` can break shell setup (OPS-N11).** Creating
  `~/.bash_profile` (`:47-48,57`) makes bash login shells stop reading
  `~/.profile`; `mv` over the rc file (`:89`) replaces symlinked dotfiles. Fix:
  append to the existing login file; edit in place preserving symlinks. Verify:
  run in a temp `HOME` with a symlinked `.bashrc`.
- **README repeats the LLM disclosure (DOC-N1).** It appears at the top and
  again after the component list (pointing to `memory/AGENTS.md`). Keep one.
- **Fresh-clone docs:** correct command order, target paths, SDK 36
  requirements, and the missing `PASTE_PROBLEM.md` reference.
- **Remove iOS capability claims** until a real dependency/init/build path
  exists.
- **Add `SECURITY.md`**, contribution/release instructions, a changelog, and
  private vulnerability reporting.
- **FTS claims in `ARCHITECTURE.md`** — see *Decide the fate of FTS5*.

---

## Product roadmap

### Aesthetics

**Maintainer position (2026-07-25, respected by the 2026-09-25 review): the
small, varied type sizes, the mixed accent colours, and the absence of dark mode
are how System 7 worked, not defects.** An earlier revision of this document
framed them as a consistency problem; that framing was wrong and has been
removed. Copywraith is a System 7 pastiche and the retro idiom takes precedence
over modern design-system conventions.

**Decided.** #90 and #91 each proposed a type-scale change that contradicts the
position above. #114 integrated their functional fixes and **dropped both
typography changes**: the popup preview stays 24px desktop / 16px touch, the
badges, mixed accents and admin typography are unchanged,
`server/ui/src/App.svelte` was not touched, and there is still no dark mode.
Only the popup's action column widened, to fit the new preview button. Do not
reopen this as a defect.

Defects on their own terms:

- **`filter: hue-rotate()` for the sync progress tone**
  (`StatusBar.svelte:313` at `9ca8179`) cannot hit a specified colour and forces
  a compositing layer. Whatever colours are wanted, name them directly.
- **The status bar has no graceful narrow layout.** Below 920 px the hint is
  `display: none`, leaving an empty grid column, and the endpoint label
  ellipsizes to uselessness rather than degrading to an icon plus colour.
- **No mobile layout for the admin UI at all** — see *Admin usability*.
- **First-run has no empty state or onboarding** — see *Popup usability*.
- **Hover and selection look identical** — see UX-N3 under *Popup usability*.

Ideas that fit the idiom (no dark mode, no type-scale change):

- **Pixel type icons.** Replace the `TXT/HTML/IMG` badges with 16×16 1-bit
  System 7 icons (document, globe, picture, folder), label in the tooltip.
  Reads faster and looks more authentic.
- **Colour swatches.** A small bordered swatch before text entries that are a
  colour (`#ff8800`, `rgb()`, `hsl()`).
- **URL rows.** For a single-URL entry, host in bold and path dimmed; "Open" in
  the preview. No network fetch.
- **Admin, System 7 style:** a "Welcome to Copywraith" startup box instead of
  bare "Loading…"; wristwatch cursor plus the library's barber-pole
  `ProgressBar`; Finder-style inverted selection for the focused row; a 1-bit
  hatched redaction bar with padlock for masked entries (makes ADM-N3 obvious);
  the classic zoom-rectangle animation from row to detail dialog, disabled under
  `prefers-reduced-motion`.
Draft #300: changes phone row previews below 520 px to two 16 px lines in the same 44.5 px row; main had a 24 px phone line, so the earlier claim that touch already used 16 px did not hold.

### Power-user features

- **Transform before paste** — trim, to-plaintext, case, JSON pretty/minify,
  URL/base64, shell-quote, line dedupe, Markdown link. Cheap to build, and the
  feature that makes a clipboard manager sticky.
- **Pinned snippets with aliases.** Starred entries are already first-class;
  naming them turns the app into a text expander for free.
- **Quick-paste by number** — shipped in #158 as Mod+1..9, with the numerals
  shown in the first nine rows while Mod is held.
- **Type and source filters** in the client, with **search operators** parsed
  from the filter text: `is:starred`, `type:image`, `app:Safari`,
  `before:2026-09-01`. The admin UI has a content-type dropdown; the client,
  where it matters most, has only starred-only. The backend already has the
  columns; no new UI needed.
- **Rich preview tabs.** `EntryPreview` shows only plain text, discarding the
  HTML/RTF the app goes to real trouble to preserve. Render HTML only in a
  sandboxed `iframe srcdoc` without `allow-scripts`, and only after the CSP
  lands (SEC-N2).
- Fuzzy/FTS search with type, source app, device, date, sensitivity, size.
- **Type-to-filter:** a printable key with the list focused goes to the filter.
- **Drag out** an entry into another app as text, image or file.
- **Paste stack**, starting with **join on paste**: multi-select rows, paste
  joined by newline.
- **Ectoplasm diff:** select two text entries and show a diff; useful for config
  and code snippets.
- OCR/image text; native Quick Look; tags/groups; workspaces.
- Native updater and clear release channel/version information.

### Distinctive delight

The spooky identity is under-exploited. These are cheap and give the app a
personality no competitor has:

- **The ghost sleeps (pause capture)** — shipped in #161: pause
  for 5 min / 1 h / until resumed, "zzz Paused 4m" in the status bar; pairs with
  SEC-N1. Tray items remain (see *Tray pause toggle*, *Menu-bar presence*).
- **Séance Log** — a sync history where each event has a playful name
  ("Summoned 14 spirits from the local plane", "The VPN plane is silent"), with
  the plain diagnostic under every line. Real observability in a costume; it
  also solves the missing persistent sync-error state.
- **Bound spirits** — starred entries never fade and carry a chain glyph;
  unstarred entries desaturate subtly with age, so recency reads at a glance.
- **The Graveyard** — deleted entries rest in a drawer for 24 h with a headstone
  row and one-tap resurrect, then purge. Solves Undo with charm, not a modal.
- **The Ouija board** — a connection diagnostic that spells its answer out
  letter by letter as it walks DNS → TCP → TLS → auth → metadata → blob. Every
  step is a real assertion; the presentation is the joke.
- **Possession badges** — `source_app` is captured but never shown in the popup.
  "Possessed by Safari" is real information and on-theme.
- **The midnight ritual** — retention cleanup with an exact preview: "At
  midnight, 412 spirits older than 30 days will be released. 18 bound spirits
  will remain." Makes a destructive feature feel safe.
- **Ectoplasm tabs** — Plain / Rich / Source / Image / File, named for the
  flavours they reveal (sandboxed, see *Rich preview tabs*).
- **OTP sense** — `sensitive.rs` already detects secret shapes. Detect 6–8 digit
  one-time codes, offer a digits-only copy, auto-expire after 5 minutes.
  Genuinely useful, and thematically perfect for something that vanishes.
- **Vanishing spirits** — sensitive and OTP entries auto-expire locally after a
  configurable time; the row fades as it ages. Extends OTP sense.
- **Haunting statistics** — an "About this haunting" panel: entries captured,
  most-haunted app, busiest hour, bytes held. Uses data already stored.
- **The mascot** — one small dithered ghost, shown *only* on true first run,
  paused, offline, and empty history. Reserved appearances read as craft;
  ubiquity reads as cheap.
- **Ghost trail** — recent-search chips that fade as they age out.
- **Android:** "Bind to Copywraith" in the text-selection menu
  (`ACTION_PROCESS_TEXT`, also enables in-place transforms); a "Summon" Quick
  Settings tile that opens a transparent activity and reads the clipboard while
  focused (one-swipe capture without Shizuku); a transparent share receiver with
  Direct Share targets ("Send to MacBook", "Bind as starred") and a toast
  "1 spirit bound"; "A spirit arrives from MacBook" notifications via
  UnifiedPush/ntfy with a Copy action; a home-screen widget of recent/starred
  entries with sensitive ones blurred.
- Gate all of it on `prefers-reduced-motion` from day one.

Full rationale in `sol.md` sections H and I, `awesome.md` sections 5 and 6, and
`tmp.md` sections 6b, 6c and 8.

---

## Review corrections that must survive consolidation

- The mutable-ID cursor bug affected macOS and Android (fixed; watermark is now
  `(updated_at, id)`).
- Deleting the cursor causes a full scan; repeated scans need another condition
  preventing cursor persistence.
- Blob hash mismatch returns false and can be skipped permanently; it is not an
  ingest error in the reviewed code.
- Shizuku stages locally only while the app callback is alive; detached service
  failure remains lossy, and direct capture can actively unstar server entries.
- The keyed popup list makes wrong-row image reuse unlikely, but eager
  uncancelled image work was a real problem (now fixed).
- Sensitive presentation masking is good; masking the *native sync contract*
  corrupts functionality.
- Prefix-based plaintext/ciphertext passthrough is unsafe for arbitrary bytes.
- `awesome.md` section 9 described planned work, not changes on `main`.
- **(2026-07-25)** the admin RTF stripper was **not** a ReDoS. That claim was
  made and then disproved by measurement — the pattern stays near-linear because
  its greedy `[^}]*` stops at the first `}`. That same property was the real
  bug: it truncated header stripping and corrupted previews.
- **(2026-07-25)** star reconciliation is keyed on `content_hash`, not on the
  server id, and that is deliberate. Two devices copying the same text mint
  different ids, so an id-keyed lookup would miss the locally-captured row.
  Content identity is the right key; do not "fix" it to use the id.
- **(2026-07-25)** entries pulled before #114 keep their pull-time id and
  timestamps. This is an accepted rollout limitation; no automatic expiry
  exists. A destructive backfill was rejected for this rollout: matching local
  rows to server rows by hash and rewriting primary keys is destructive on the
  one table the user cannot re-derive, and ids will key whatever delete
  propagation #113 lands on.
- **(2026-07-25)** do not use `TextDecoder('windows-1252')` for CP1252. It
  depends on the host's ICU data; a Node build without full ICU decodes
  `0x80`-`0x9F` as Latin-1 and produces invisible C1 control characters. This
  passes locally and fails on CI. Use the explicit table in
  `server/ui/src/lib/text.ts`, which mirrors `cp1252_byte_to_char` in
  `crates/copywraith-core/src/content.rs`.
- **(2026-07-25)** `synchronous=FULL` stays on both databases. A local capture
  can be the only copy and a synced row is excluded from later pushes, so
  re-sync cannot be assumed to repair an acknowledged write.
- **(2026-07-25)** the admin Lock button does not leave clients permanently
  broken; `opus.md` BUG-08 overstates it (see *Remove authorization/DEK race*).
- **(2026-09-25)** single-click-to-paste is a product decision, not a defect.
- **(2026-09-25)** svelte-check switches to machine-readable output when it
  detects an AI agent (`AI_AGENT`/`CLAUDECODE`), so any test that parses its
  human summary must pass `--output human` (TOOL-01, #160).
- **(2026-09-25)** the ignored native clipboard tests *do* run in CI (under xvfb
  on Linux). A review claim that they did not was refuted on #147.
- **(2026-09-25)** Android sync runs the same Rust `SyncClient` and reqwest
  build as desktop, so client-side HTTP features (gzip, timeouts) apply to both
  (#150 review). The Kotlin Shizuku helper is the exception — it has its own
  HTTP path.
- **(2026-09-25)** a reqwest connect timeout is classified `is_connect() = true`
  (measured on #148), so it reports as unreachable, not as an HTTP error.
- **(2026-09-25)** `blob_size = Some(0)` is a real empty blob that downloads
  instantly; it must not be treated as "unknown size" (#157).
- **(2026-09-25)** Windows `CanUploadToCloudClipboard = 0` does not forbid
  recording; it forbids upload. Skipping it would be wrong (#147).
- **(2026-09-25)** with encryption active, text fields are independent
  ciphertexts, so equality checks against a recomputed plaintext form always
  differ. That is why the server flavour backfill rewrote every new row on each
  start (SRV-N1); never use "value differs" as a backfill trigger on encrypted
  columns.
- **(2026-09-25)** server timestamps are stored as `…+00:00` but serialised as
  `…Z`; string comparison of the two is wrong (ADM-N5).

---

## Architectural strengths to preserve

- Shared core/server/Tauri/Android separation, and the right shared crate.
- The multi-flavour clipboard model with legacy-compatible hashing
  (`models.rs:149`), including deliberate preservation of single-flavour legacy
  hashes for migration stability.
- `strip_rtf` (`content.rs:191`) — unusually complete for a hand-rolled parser:
  `\uc` fallback skipping, surrogate-pair recombination, CP1252 hex escapes, and
  saturating depth against unbalanced braces, with tests for each.
- `sensitive.rs` — `LazyLock`-compiled patterns, Luhn validation, SSN range
  exclusions.
- Argon2id → HKDF domain separation → random DEK → rewrap on password change,
  including the deliberate choice to make wrong passwords pay the Argon2 cost
  even when unlocked (`crypto.rs:150-160`).
- The macOS NSPanel work (`lib.rs:623`) — main-thread dispatch, `catch_unwind`,
  collection-behaviour verification, retry on failure. The most carefully
  defensive code in the repository.
- Parameterized SQL and hash-validated blob paths; `is_valid_hash` before every
  path join.
- Request-ID guards against out-of-order list responses in both frontends.
- Coherent server keyset ordering.
- The client's explicit rule against loading and rewriting the whole history
  table on launch (`src-tauri/src/storage.rs:123-126`).
- Android storage-permission restraint, filename sanitization, and the optional
  Shizuku fallback model.
- Linux layer, checked and fine on 2026-09-25: ydotool runs without a shell and
  refuses unknown versions; GNOME keybinding quoting is correct; KDE signals are
  sender-checked; `window_activity.rs`; the socket in `XDG_RUNTIME_DIR` accepts
  only three commands from the same user.
- The System 7 / spooky visual identity.

---

## Outcome ledger

Disposition of every PR from the 2026-07-25 and 2026-09-25 reviews. This
supersedes any status claim earlier in this document, in `opus.md`, or in
`tmp.md`.

### Integrated — #164 (2026-09-25 review)

All sixteen PRs merged to `main` through #164, each as its own merge commit so
its history and review record stay attached. A cross-PR review found no
duplicates: each fixes a different finding, and they overlap only in the files
they touch. None was rejected. Each was reviewed in rounds; the columns record
what survived review and what was declined, deferred or refuted, with reasons.
Deferred follow-ups are backlog items.

| PR | Fixes | Kept after review | Declined / deferred / refuted, and why |
|---|---|---|---|
| #147 | SEC-N1 (password-manager copies captured and synced) | Skip content marked concealed/transient/auto-generated (macOS nspasteboard + legacy types; Windows `ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer Ignore`, `CanIncludeInClipboardHistory`=0; Linux `x-kde-passwordManagerHint`) in `NativeClipboard::read`; documented in `SENSITIVE.md`; cfg-aligned test marker, log text. | **Deferred:** Android `EXTRA_IS_SENSITIVE` (AND-N6); Windows `CanUploadToCloudClipboard`=0 needs a local-only flag (capture, never sync), not a skip; opt-in toggle for transient/auto-generated. **Refuted:** a Wayland claim; "ignored tests not in CI" (they run under xvfb). |
| #148 | SYNC-N2 (401/500/locked shown as green "online") | `unauthorized` and `error` states in backend, store, status bar and Sync Details; push batch pauses on 401/403; queue survives the pause (test). | **Declined:** MSRV concern for `Option::is_none_or` (toolchain pinned to 1.98); connect-timeout claim (measured `is_connect()=true`); stale "online" is bounded by 30 s; extra tests for legacy checking/disabled and the `error` summary branch (nice-to-have). |
| #149 | SYNC-N1, SYNC-A7 (first-pass sleep) | One-entry probe page before a full pull; first pass immediately at startup. | Both reviewer findings **refuted** (no `continue` in the loop; the client has timeouts). |
| #150 | SYNC-A5 compression half (the `CompressionLayer` item) | Server `CompressionLayer` (router moved into testable `build_app`); reqwest `gzip`; `application/octet-stream` blobs and tiny bodies not compressed; negotiation tests both ways; client gzip test. | **Declined:** positive-control test (covered through `build_app`). **Refuted:** an Android doc claim ("Android not verified to send `Accept-Encoding`" — same reqwest build). Device confirmation tracked under AND-N4. |
| #151 | AND-N1 (own DB importable via `file://` share), AND-N7 (display name as desktop path) | Refuse `file://` and own-package/own-provider authorities, fail-closed if provider lookup fails; display name reduced to a final component, control chars and bidi overrides rejected. | **Declined:** set-only authority check (prefix check kept intentionally, fail-closed); a desktop consumer audit (residual tracked in *Portable file semantics*). **Refuted:** a final-round claim that returning `false` on lookup failure is fail-open (the only caller drops the share on `false`; the suggested `true` would import it). Kotlin cannot be built in the container — **needs a device test** before merge. |
| #152 | ADM-N1 (header-unsafe passwords lock clients out) | Server, admin UI and Settings reject non-ASCII and whitespace-edged passwords; recovery (delete `auth.json`) documented. | **Declined:** wording nit. **Deferred:** one `MIN_PASSWORD_LENGTH` constant; versioned base64url header (P0 transport item). |
| #153 | UX-N1 (starring waits on the network) | Optimistic star; push ack applied only if the row is unchanged (`mark_synced_if_unchanged`, one transaction). | **Deferred:** IMMEDIATE transaction (only a noisy error path under a second instance; self-heals). **Declined:** startup `request_sync` (covered by #149). |
| #154 | SYNC-N4 (server change keeps old watermark) | Pull watermark reset, with a generation guard, when endpoints change. | **Declined:** resetting on API-key change; dedup (already handled). **Future:** `server_id` in the watermark. |
| #155 | CAP-N1 (multi-file copy collapses to one image), CAP-N2 (`file://` not percent-decoded; the #117 "URI escaping" follow-up) | Multi-file copies stay file lists; file URIs percent-decoded/encoded; remote `file://` URIs preserved; legacy encoded rows handled. | **Refuted:** a CI claim; write-back of remote URIs (early guard passes `file://` through). |
| #156 | SRV-N1 (startup reads and rewrites the whole table) | Flavour backfill runs once, committed atomically with a version marker in `metadata`; newer markers treated as done. | **Declined:** `debug_assert` autocommit (single caller at open); IMMEDIATE (single-writer server); downgrade-marker test (nice-to-have). |
| #157 | SYNC-N3 (30 s whole-request timeout) | Size-scaled per-request deadlines; 30 s stall (read) timeout; default client deadline kept; page 600 s; unknown blob size budgets for 64 MiB. | **Declined:** builder fallback; treating `Some(0)` blob size as unknown (a real empty blob downloads instantly). **Deferred:** Sync Now's 35 s outer timeout (in SYNC-A3). |
| #158 | UX-N2 (most of it) | Mod+1..9 quick paste, Mod+S star, Mod+Backspace delete, Shift/Alt+Enter plaintext paste, PageUp/Down; auto-repeat ignored for one-shot actions, and a held Enter pastes once from a row, the filter or the popup body. | **Refuted:** Function-constructor "blocker" (it is the test harness). Remainder in *Remaining keyboard coverage*. |
| #159 | CAP-N5 (plaintext paste trims) | Plaintext paste no longer trims (prefers untrimmed text). | Nits declined. |
| #160 | TOOL-01 (tooling test fails under an AI agent) | `--output human` pinned for svelte-check. | Env-scrub hardening declined (the flag suffices). |
| #161 | Idea "The ghost sleeps" | Pause capture 5 min / 1 h / until resumed; status-bar "zzz Paused 4m"; Escape closes only the menu (caught on the window in the capture phase, since WebKit does not focus clicked buttons); unparsable end time shows plain "zzz Paused". | **Deferred:** Linux tray pause toggle; tray/menu-bar item on all platforms. |
| #162 | OPS-N1 (`.dockerignore` re-includes live data, `auth.json`, `node_modules`) | Re-exclude data, env, dist, target and tests after the re-includes. In #164, also `server/data` (the server's default `./data` when run from `server/`) and `auth.json` and `copywraith.db*` by name, after a context export showed a server run from `server/` still leaked both. | **Declined:** `.env.example` exception (root not re-included; Dockerfile never reads it); anchoring `dist` (UI is built in the image). |

**How they were combined.** Merged in the order #160, #162, #147, #152, #151,
#156, #150, #158, #161, then #148, #149, #153, #154, #157, then #155 and #159.
Every conflict was two PRs editing the same spot, and each resolution keeps
both changes:

- #148, #149, #153, #154 and #157 each appended a test module to
  `src-tauri/src/sync.rs`; all are kept.
- #149 moved the loop's sleep after the pass and #153 made it wakeable; the
  wakeable sleep now sits after the pass, so the first sync still starts at
  launch and a star toggle still cuts the wait short.
- #148's `PushOutcome` check wraps #153's `mark_synced_if_unchanged`, and
  #157's size-scaled push deadline joins #148's rejection tracking in
  `push_entry_with_fallback`.
- #147's privacy-marker helpers and #155's file-URI helpers were added at the
  same place in `native_clipboard.rs`; both are kept.
- #150 and #152 both add `tower` as a server dev-dependency; one entry remains.

One semantic fix: #150's gzip test compared the endpoint state with the string
`"online"`, which stops compiling once #148 makes the state a `SyncState` enum.
It now compares against `SyncState::Online`. The four sync test modules that
ran a fake server each had their own request reader, response writer and
temp-storage setup; one shared `test_support` module now serves all of them.

**Not addressed by any PR** (still in the backlog): SEC-N2, SEC-N3, SEC-N4,
SEC-N5, SYNC-N5, SYNC-N6, SYNC-N7, SRV-N2, SRV-N3, SRV-N4, CAP-N3, CAP-N4,
CAP-N6, CAP-N7, UX-N3..N6, ADM-N2..N11, AND-N2..N6, AND-N8..N10, OPS-N2..N12,
DOC-N1, and the resumable pull (SYNC-A3).

### Integrated — #163 (dependencies)

The six Dependabot PRs of 2026-09-13/20, each as its own merge commit:
actions/setup-java 6.0.1 (#140), argon2 0.6.0 (#142), vite 8.3.0 in
`server/ui` (#143) and the popup (#144), vitest 5.0.1 (#145) and @types/node
26.6.1 (#146). #143 and #145 conflicted in `server/ui`; the lockfile was
regenerated with npm to hold exactly the versions both chose. The legacy
`auth.json` fixture still unlocks under argon2 0.6, so existing server
passwords keep working. #144's lockfile drops `esbuild`, an optional vite peer
that nothing installs. vitest 5 requires Node 22.12 or later, so CI, the
release workflow and the Docker UI stage moved from Node 20 (end of life since
April 2026) to Node 22, and `server/ui`'s `engines` now matches vitest's range.

### Integrated — #114 (features)

Six PRs were reviewed, corrected and consolidated into one integration PR rather
than merged individually. The original branches are superseded; do not merge
them.

| PR | What was kept | What was changed or dropped |
|---|---|---|
| [#88](https://github.com/L-K-M/Copywraith/pull/88) | Single-transaction remote ingest, endpoint config resolved once per push batch, `busy_timeout=5000`. | `synchronous=NORMAL` **rejected** — both databases are explicitly `synchronous=FULL`, because a local capture can be the only copy and a synced row is excluded from later pushes, so re-sync cannot be assumed to repair an acknowledged write. The 0.2.1 version bump was dropped; the tree stays **0.3.1**. Remote blob writes moved under the DB mutex, after the duplicate lookup, so a concurrent delete cannot leave a row pointing at a removed file. |
| [#89](https://github.com/L-K-M/Copywraith/pull/89) | Plain text projected once per row, list text bounded, on-demand `get_entry_text` for the preview dialog. | — |
| [#90](https://github.com/L-K-M/Copywraith/pull/90) | Viewport-gated image loading with stale-response guards, single paste per double-click, shared relative-time clock, correct row data-URL MIME, explicit preview action, keyboard-reachable row actions, `viewport-fit=cover`. | **Type scale dropped** (see *Aesthetics*). Two local fixes were required: the preview button's Enter bubbled to row paste, and the image effect refetched on metadata refresh. |
| [#91](https://github.com/L-K-M/Copywraith/pull/91) | RTF stripper rewritten as a linear brace-tracking pass; text helpers extracted to `lib/text.ts`; admin images no longer re-downloaded on every list refresh. | **Admin type scale dropped.** One local fix: numeric ampersand references were decoded twice. |
| [#92](https://github.com/L-K-M/Copywraith/pull/92) | Sync Details read-only again; explicit Sync Now with an in-flight guard. | Sync summaries corrected — a manual sync no longer reports success when the endpoint is unreachable, disabled, or still checking. |
| [#94](https://github.com/L-K-M/Copywraith/pull/94) | Pulled entries keep the server's id and timestamps, fixing reversed history on a fresh install and "paste most recent" picking the oldest item. | Star reconciliation stays keyed on `content_hash`, not id — two devices copying the same text mint independent ULIDs, so an id-keyed lookup would miss the locally-captured row. **No destructive backfill of existing rows.** |

**Regression coverage added, and wired into CI:** 13 popup/sync cases
(`node --test scripts/tests/*.test.mjs`), 30 admin text cases
(`server/ui` vitest), and 5 Python cases
(`python3 -m unittest discover -s scripts -p 'test_*.py'`, of which the new one
asserts both schemas still start at `synchronous=FULL`).

**Honest limitations of what shipped:**

- Blob writes remain non-atomic across crashes. The shared mutex prevents
  concurrent deletion during ingestion, not power-loss corruption. Existing
  files are trusted without re-hashing; see *Make blob storage crash-consistent*.
- On-demand text is capped at 500,000 characters plus an ellipsis. It is bounded,
  not literally complete.
- Lazy image loading still transfers the full blob once a row is encountered.
  This is not thumbnail generation and not an eviction cache.
- The batch settings snapshot can retain a batch's configuration until its
  at-most-50 entries finish. Intentional and bounded.
- Rows pulled before #114 keep their pull-time ids and timestamps.
- Image decode errors and the hardcoded PNG MIME in the preview dialog are
  pre-existing and untouched (backlog: *Blank plain/rich fallback, preview image
  MIME*).
- CI exercises the installed Ubuntu client. No manual Android, macOS, or
  Plasma runtime validation was performed.

### Integrated — #110 (dependencies)

15 compatible dependency PRs consolidated. Eight more were **closed** as not
compatible in isolation — #17, #54, #60, #62, #63, #67, #83, #86 — because each
needs a coordinated migration rather than a version bump. **#117** supplies
those replacements for **#111**. Rust 1.100.0 from #54 remained unpublished
at verification on 2026-09-05; the replacement uses published Rust 1.98.0.

### Integrated — #117 (dependency migrations)

- Rust 1.98.0, rusqlite 0.40.2, aes-gcm 0.11.1, rand 0.10.2 and ULID 3.0.0.
  Legacy ciphertext, authentication, database and identifier fixtures remain
  readable; both databases retain `synchronous=FULL` and existing local keys.
- One private native clipboard adapter owns clipboard-rs 0.3.5 and its watcher.
  Unreadable advertised formats fall back independently. Decoder features,
  rich flavors, Android's separate clipboard plugin and startup logging remain.
- Vite 8.2.2/plugin 7.3.0 with TS7 checking and Kit's TS6 compiler API retained.
  Explicit targets preserve the prior WebView baseline. System7 and 0.3.1 stay.
- CI covers both compiler checks, 15 popup/tooling tests, 30 admin tests,
  workspace checks, installed Ubuntu 22.04/24.04 clients and isolated native
  clipboard tests on Linux/macOS/Windows. Native tests are not full macOS or
  Windows application validation; Wayland and Android runtime remain untested.

Pre-existing URI escaping (now CAP-N2, #155), blank-plain/rich fallback and
monitor recovery UI remain follow-ups (backlog items exist for each). Reentrant
callback lifecycle changes were declined: the private contract assigns
lifecycle calls to the owning app thread. No public storage test layer,
destructive ID backfill or compiler-peer override was added.

### Integrated — #118 (native KDE shortcuts)

The replacement for **#112** uses the existing Linux shortcut dispatcher,
not #97's parallel startup path. Native actions preserve KDE's saved or disabled
assignments, authenticate signal owners and recover after daemon replacement.
Settings reports connection failures and offers command fallbacks without
pretending app-managed accelerators configure KDE. Native paste guidance leaves
the target focused.

Isolated Plasma 5/6 CI exercises real keys, assignments, restart and notification
focus. Mock-bus tests cover hostile signals, partial registration, repeated keys
and cleanup failures. Worker panics report unavailable status and retry;
spawn failure asks for restart. Shutdown wakes retries and bounds individual
cleanup calls. This is not a universal
one-second exit guarantee or physical Wayland-session validation.

Declined speculative callback replacement, extra polling sleeps and notification
threads: dispatch resolves current windows, polling already blocks, and paste
notifications already run off the main thread. dbus-rs invokes its message filters
in Rust, not across the claimed C callback boundary.

### Rejected

| PR | Reason | Tracked in |
|---|---|---|
| [#95](https://github.com/L-K-M/Copywraith/pull/95) Tombstones | An existing server database cannot start on the new schema (the index is created before the column migration), local and server ids are conflated, recopying a deleted entry is suppressed, and a POST in flight during a delete can be acknowledged after it. Protocol change across three clients — needs a design, not a patch. | **#113** |
| [#97](https://github.com/L-K-M/Copywraith/pull/97) Native KDE shortcuts | Registration is incomplete: it calls `doRegister` only, which creates the action but never runs `setShortcutKeys`, so the advertised shortcuts are never initialised and stay excluded from enumeration. It also adds a startup path outside `main`'s existing shortcut-status model and does not filter D-Bus senders. | **#112** |

**Neither original implementation shipped.** #118 supplies the independent KDE
replacement. Delete propagation remains unshipped and tracked in **#113**.

---

## Shipped

Work completed and merged to `main`. Listed so it is not reimplemented. Scope,
corrections and limitations are in the Outcome ledger.

### After 2026-07-25 (0.3.x)

Ubuntu/Linux paste and global-shortcut support, popup operations kept on the
main thread, popup hiding distinguished from client termination, private desktop
portal mounts cleaned up, macOS bundles shipped unsigned, and releases gated on
installed-client checks. PRs #104, #105, #106, #109; releases 0.3.0 and 0.3.1.
These postdate `opus.md`.

Then the integration PRs: **#110** (15 compatible dependency updates),
**#114** (the six reviewed feature PRs), **#117** (coordinated dependency
migrations) and **#118** (native KDE shortcuts). All kept the tree at 0.3.1.

Then the 2026-09-25 review: **#163** (six Dependabot updates) and **#164**
(the sixteen PRs #147–#162: private-marker skipping, honest sync status, the
one-entry probe, gzip, Android share hardening, header-safe passwords,
optimistic starring, cursor reset on server change, multi-file copies and
decoded file URIs, a one-time server backfill, size-aware deadlines, popup
keyboard shortcuts, whitespace-preserving plain paste, the agent-safe tooling
test, pause capture and a trimmed Docker context). Still 0.3.1.

### Earlier (merged before 2026-07-25)

`(updated_at, id)` sync watermark; RTF underflow and CP1252 decoding; settings
URL validation and load/retry/single-flight save state; server field limits and
entry-ID validation; architecture/implementation/encryption/sensitive docs;
honest Android image/file copy errors; Android staging cleanup with atomic JSON
writes; popup filter/selection/preview/Escape consistency; admin request
ordering and last-page clamping; git/Docker runtime-data hygiene; release gating
on CI and matching manifests; sensitive payloads preserved in explicit native
sync while masked by default; full clippy restoration.

## Review of 30 December 2026

### Drafts of this review

These drafts came into `main` together, through the branch
`review/all-drafts-2026-12`. With them came #274, #276 and #277. The text below
describes them as they were during the review.

| `#N` | what somebody using the app notices | best merged after |
|---|---|---|
| `#275` | No visible change; end-to-end tests run the real desktop client against the real server. | none |
| `#278` | Admin and API responses carry security headers; non-image downloads always save as attachments. | none |
| `#280` | Search matches are highlighted, hover differs from selection, emoji rows keep normal height. | none |
| `#281` | Long pulls resume from the last page and failing clips retry without holding the rest. | none |
| `#282` | Popup WebView gets a strict policy; saved server password never reaches the page; Android listener permission works. | none |
| `#283` | Server blobs are written atomically; old encrypted servers clean plaintext once after upgrade; unreadable rows are marked. | none |
| `#284` | Admin Lock clears the saved session even when the request fails. | none |
| `#285` | Damaged local pictures and files are replaced on the next write instead of kept. | none |
| `#286` | Copied spreadsheet cells or text with a rendering stay searchable text, not a picture. | none |
| `#287` | A lock during a request cannot write plaintext; password checks no longer stall other requests; wrong old password is a clear 400. | `#283` |
| `#288` | Enter and Space work on focused controls; typing filters; ? opens shortcuts; pause menu works from keyboard. | none |
| `#289` | Rich clips with a blank plain flavour still paste their text into plain-text targets. | none |
| `#290` | The popup no longer spawns osascript every second while focused. | none |
| `#291` | Server URLs with embedded credentials are stripped for use and rejected on save. | none |
| `#292` | Plaintext paste waits for the shortcut keys and macOS modifiers to lift. | none |
| `#293` | Deleted clips rest in a 24-hour graveyard with undo and restore; a much newer remote copy revives them. | none |
| `#294` | Empty, filtered and error list states explain what to do; partial counts show +; failed refreshes keep rows. | none |
| `#295` | More assignments, tokens and recovery phrases in several languages are detected; several false alarms are gone. | none |
| `#296` | Refused clips are remembered and shown in Sync Details; Sync Now retries them; they no longer fill the push batch. | `#298` |
| `#297` | Two cold Linux starts make one owner and the other forwards its arguments. | none |
| `#298` | A captive portal or HTML 200 reply no longer marks a clip as synced. | none |
| `#299` | Remote entries without content are skipped instead of becoming empty clips. | none |
| `#300` | Phone rows show two lines of 16 px text instead of a short clipped line. | none |
| `#301` | Preview actions fit small windows; First copied and Last changed appear; image type and decode failures are handled. | none |
| `#302` | Phone sync shows a named stage, percent and spoken progress strip. | `#288`, `#294`, `#296`, `#301` |
| `#303` | Admin Lock leaves the browser at once; auth forms fit, submit by Enter and include password change. | `#284` |
| `#304` | Linux fallback single-instance socket lives in a private directory and refuses foreign paths. | `#297` |
| `#306` | Android sensitive clipboard markers are honored and sensitive writes are marked secret. | none |
| `#307` | A clipboard read that was empty or locked is retried a bounded number of times. | none |
| `#308` | Linux paste failure names the real cause (ydotool missing, daemon, permission) and leaves no zombie. | none |
| `#309` | One-letter typos in longer searches still find clips with a notice that results are approximate. | none |
| `#310` | A slow push upload no longer blocks pulls; Sync Now runs both and reports a background upload. | `#281` |
| `#311` | Admin works on phones and by keyboard, shows Last changed and names the page Copywraith Admin. | `#284`, `#303` |
| `#312` | Optional age, count and size limits spare starred clips, preview removals and ask before cleanup. | none |
| `#313` | Windows clips marked no cloud upload stay local and are never pushed. | none |
| `#314` | Oversized or unreadable Android shares are reported by name and their intent is consumed once. | none |
| `#315` | Encrypted server search streams rows and the list count is cached; damaged search pages keep other rows. | `#283`, `#287` |
| `#316` | Android cold start shows a blank page then the phone shell, without desktop chrome flashing first. | none |
| `#317` | Server rejects bad hashes, base64 and cursors, normalizes timestamps and trims search. | `#283`, `#287` |
| `#318` | Android Back closes preview, Settings or Sync Details before leaving the app. | none |
| `#319` | Choosing a clip on Windows sends Ctrl+V to the previous app with held keys and AltGr handled. | none |
| `#320` | Android shared files paste on desktop as real private temp files and are cleaned with their blob. | `#293`, `#312` |
| `#321` | Admin search keeps rows visible, errors are readable, late answers cannot return after Lock, double deletes send once, unreadable rows show a note. | `#284`, `#303`, `#311` |
| `#322` | Settings shows local storage use, text and picture bytes, and warnings for missing, damaged or leftover files. | `#312` |
| `#323` | Shizuku helper uses the shell package where needed and keeps the helper's error status. | none |
| `#324` | Phone controls reach 44 px, the star has a stable name and pressed state, and the date is read in full. | none |
| `#325` | Failed Android share batches and their staged files are removed after 24 hours. | none |
| `#326` | Admin downloads work for every type, never save a mask, reuse and revoke blob URLs, lazy-load images and truncate large detail. | `#284`, `#303`, `#311`, `#321` |
| `#327` | Settings can export and import local history as a checksummed backup; clips that look like secrets are optional, and imported clips stay on this device until they are starred. | `#282`, `#293`, `#312`, `#322` |
| `#328` | Phone focus events within 5 s of an online full sync only check local shares, capture and reload. | none |
| `#329` | Encrypted server file clips return their real decrypted file names and sensitivity is checked on them. | `#283`, `#287`, `#317` |
| `#330` | Ordinary file paths stop being masked as secrets while key-like paths and content stay sensitive. | `#295` |
| `#331` | Settings records shortcuts by keys, blocks bare keys and duplicates, and reports refused shortcuts while keeping the last working set. | none |
| `#332` | A late answer on X11 can no longer make a private clipboard source look ordinary and record its secret. | `#286`, `#307`, `#313` |
| `#333` | No visible change; four clipboard tests are steady on a busy Linux machine and outdated runs of their workflow are cancelled. | `#332` |
| `#334` | Starting Copywraith from the application menu opens the popup; at login it stays in the background. | `#297`, `#304` |
| `#335` | A masked clip can be shown for 15 seconds, and a false alarm cleared, or an ordinary clip masked, on this device. | none |

Closed draft: #305 was superseded by #282, which contains the same listener commands, permissions and removed grants, plus the clipboard-manager grants; its test was offered to #282.

### Decisions for the owner

#### 1. Old plain text in database free pages and backups

Today: An encrypted server whose password was set after entries already existed still holds old plain text in free pages of copywraith.db on main; a test found 114 of 300 texts there. Draft #283 rewrites the database once after the update with VACUUM and a WAL checkpoint. Backups made before that update keep the old plain text.

Choices: Decide whether to warn server owners before or after upgrading, what the notice says (upgrade, delete or replace old backups, treat old database copies as unencrypted), and whether the warning belongs in the upgrade steps, a startup warning, or both.

Costs: A warning alarms owners and cannot clean old backup files. Delaying the upgrade leaves live free-page plaintext in place; deleting backups costs history. The support text must state clearly which copies are cleaned and which are not.

#### 2. Default limits for age, count and size

Today: Draft #312 adds optional age, count and byte limits, all off by default. Starred clips are never removed or counted. Unsynced clips are spared only while a server URL is configured; without a server the limits also remove clips that exist nowhere else, and after a change of the server clips that only the old one has count as synced. Saving or Clean Up Now shows a preview and asks before removal. Age uses updated_at, so a freshly imported old clip can be removed at the next sweep.

Choices: Choose the defaults a new installation starts with (unlimited, or specific age, count and byte values), whether an older imported clip gets a grace period based on import time, and whether automatic sweeps ever remove clips without a confirmation or only after one.

Costs: A non-zero default can remove clips a person expects to keep; unlimited retention grows the database and blob folder without bound. A grace period delays space recovery and makes preview and sweep differ. Shorter expiry for sensitive clips needs its own decision.

#### 3. Clips on other devices when one device limits or clears history

Today: Delete, the graveyard and retention are local to one device, with no tombstones on main. Retention removes only local rows and unreferenced blobs and never tells the server. Other devices and the server keep their clips. A local delete can return after a cursor reset until a tombstone protocol exists; Draft #293 keeps a deleted row hidden while its local graveyard row remains.

Choices: Keep history and retention per device and explain that other devices keep their copies, or complete the synchronized tombstone design (#113, started in draft #234) so delete and possibly retention reach every device and the server.

Costs: Tombstones need schema, wire protocol, client migration and conflict rules for recopy, expiry and offline devices. Propagating retention could remove clips on another device that still wants them. Local-only retention is cheaper but cannot promise that a cleared clip disappears elsewhere.

#### 4. Sync against a much older server and two endpoints

Today: The client resets its pull cursor when a server URL changes. A server replaced behind the same URL is not detected because server_id is not built yet. New drafts keep pull and failure state locally and add optional request fields old servers ignore. Primary and fallback endpoints share one cursor, and a push may land on the fallback, which assumes they are aliases of one server.

Choices: Decide whether an old server without server_id is accepted without a reset (maximum compatibility) or gets a version handshake and reset or prompt. Decide whether primary and fallback must be documented as aliases of one server or whether cursor and failure state are kept per endpoint or server identity.

Costs: Accepting missing server_id is cheaper and keeps old deployments working, but a replaced server can hide older history. Requiring a handshake or reset breaks old servers or forces a full re-pull. Per-endpoint state costs storage and makes alias setups pull twice.

#### 5. Desktop dialogs use Times

Today: Dialogs sit outside the window frame. The dialog layer receives the s7-root class only on phones, and a comment in the code says desktop keeps its existing dialog styling. Desktop dialog text therefore renders in Times instead of the System 7 font.

Choices: Put s7-root on the dialog layer on desktop too, set the dialog font explicitly, or keep Times as the intended desktop look.

Costs: Restoring the System 7 font changes every desktop dialog and can move wrapping, heights and screenshots. Keeping Times costs visual consistency and makes the dialogs look unfinished next to the list.

#### 6. Reporting two clipboard-rs 0.3.5 faults upstream

Today: Under X11 a late SelectionClear drops data that was copied meanwhile; a test context that copied again lost its new copy in 17 of 60 busy runs before the tests worked around it. The library's has call turns a missing answer into "no". That let a private marker be missed when the source answered after 700 ms or 2.2 s, and let the owner check miss Copywraith's own token in 1 of 60 busy runs. Draft #332 retries marker checks and adds a marker recheck after reading.

Choices: Report both faults upstream and wait for a release, submit or pin a patched fork, or keep local retries and workarounds and document the limits. Also decide whether a dependency patch or vendored crate is acceptable for release keeps.

Costs: Upstream fixes may take time; a patched fork needs maintenance and license notices. Local retries add about 50 ms to an ordinary capture (460 ms instead of 410 ms on X11) and still cannot recover data already dropped by a late SelectionClear.

#### 7. Presentation shapes: words, picture, or both

Today: Draft #286 prefers non-blank words over a rendering when a source publishes text, HTML or RTF next to a bitmap. That keeps spreadsheet cells searchable, but a presentation shape that publishes its words beside its picture will be stored as words instead of the shape image. One entry cannot hold both text flavours and image bytes.

Choices: Keep the current text preference, prefer the picture for presentation shapes, or extend the model, database and paste path to keep both and write both back so the target application chooses.

Costs: Keeping both needs a schema and hash compatibility migration and changes paste, preview and search behaviour. Preferring text can lose shape formatting; preferring the picture can make copied words unsearchable.

#### 8. Who may set the first server password

Today: POST /api/auth/setup is open to anyone who can reach an uninitialized server. The server listens on loopback by default, but the Docker setup exposes 0.0.0.0. There is no setup token, loopback-only rule or rate limit.

Choices: Keep the current flow with a stronger warning and immediate setup, require a one-time token printed by the server, or require loopback or CLI setup with an environment opt-in for Docker and LAN use.

Costs: A token or loopback rule is the safer choice but changes server, admin, desktop and Android setup and breaks the old setup flow unless an opt-in remains. It adds a step for every new owner.

#### 9. Master password as bearer token over HTTP and HTTPS

Today: The master encryption password doubles as the bearer token, and it is commonly sent over plain HTTP. Non-loopback HTTPS is documented but not required, and Android trusts only bundled roots so a private CA may fail. There are no per-device tokens to revoke.

Choices: Keep the trusted-LAN posture and document it, require HTTPS for non-loopback URLs with platform and user CA support, or introduce revocable per-device tokens with a versioned auth header.

Costs: HTTPS and private CA support need certificate guidance and platform integration. Per-device tokens change auth storage, all clients and migration. Keeping the current flow is cheapest but leaves one shared secret on every device and link.

#### 10. Per-device tokens, OS keystore and encrypted local storage

Today: The server password is stored in plain local SQLite on every client, and local database, blobs and staging are plaintext. Revoking one device means changing the password everywhere. Local history still has no app lock or Android backup exclusion.

Choices: Move the password into macOS Keychain, Windows Credential Manager, Linux Secret Service or Android Keystore, add encrypted local storage and app lock with backup exclusion rules, or keep plaintext with documented risk. This pairs with per-device tokens.

Costs: Each platform needs integration and migration, and losing a local key makes local history unreadable. Backup rules and app lock add recovery and support questions.

#### 11. Where the answer "Not Sensitive" counts

Today: On main sensitive clips are masked in the list and the preview, with no way to look at one and no way to clear a false alarm. Draft #335 adds Show to the preview (hidden again when the preview closes, the window loses focus or 15 seconds have passed) and "Not Sensitive on This Device", which can be chosen only after the clip was shown. The answer stays in the local database: the server, its admin page and other devices go on judging the clip themselves.

Choices: Keep the answer on the device; send it to the server so that every device and the admin page follow it; or keep only Show and no lasting answer. Apart from that: check stored clips once more with the new rules of #295 and #330, or leave old marks until somebody clears them.

Costs: On the device only, a false alarm has to be cleared on each device, but no device can unmask a real secret for the others. Sent to the server, one wrong click unmasks a password everywhere, and older apps and servers do not know the field. Checking stored clips again removes old false alarms at once, and also unmasks what only the older rules caught.

#### 12. More recovery word lists

Today: Only the English 2,048-word BIP-39 list is bundled. Unlabelled recovery phrases in other languages are missed, a typo outside the English list fails a bare phrase, labelled phrases in other languages check only shape and count, and checksums are not validated.

Choices: Keep English only, bundle curated word lists for other languages, or document the limit and rely on labelled assignment detection.

Costs: More lists add third-party data, licenses and notices, and still cannot validate the checksum of an arbitrary phrase. Each list needs maintenance and careful false-positive tests.

#### 13. Memory-only admin password

Today: The admin page keeps the password in sessionStorage, so a reload stays unlocked. Draft #284 clears it before sending Lock and draft #303 enters the unlock screen at once, but a reload or tab duplication still keeps the session.

Choices: Keep sessionStorage with a shorter expiry or clear on hide, or switch to memory-only storage so every reload asks for the password even while the server stays unlocked.

Costs: Memory-only is safer for a shared browser but logs the owner out on every reload. It also changes tests and the flow after a failed lock request.

#### 14. macOS Dock icon or menu bar

Today: macOS has a Dock icon and a global shortcut. It has no menu bar item and no launch at login; Settings and Quit are reachable through the popup or the Dock menu. The proposed tray work keeps the Dock icon.

Choices: Keep the Dock icon and add a menu bar item, or make Copywraith a menu-bar-only application. Decide also whether Start at login belongs in the same change.

Costs: Menu-bar-only removes the Dock entry and changes discoverability and activation policy; keeping both gives two entry points and two places to show state. Launch at login adds a login item and moved-application handling.

#### 15. Bounding the first pull

Today: A fresh device has no bootstrap limit. It pages the whole server history and downloads every blob inline and sequentially, so a large history can take a long time and fill the device before first use.

Choices: Keep the unbounded first pull, or start with the recent N clips or last M days with a setting and backfill older pages in the background. Decide whether blobs are fetched eagerly for the recent window or lazily on view and paste.

Costs: A bound makes first use faster and smaller but hides older history until backfill finishes. Lazy blobs complicate offline paste and preview. A setting needs defaults, UI and migration.

#### 16. A local cap or notice for oversized clips

Today: Capture stores clipboard images and text flavours without a local cap; only a single copied image file has a 32 MiB limit. The server rejects text fields over 10 MiB and a body over 64 MiB, and draft #296 remembers that refusal in Sync Details. The earlier draft cap was reverted because it dropped clips silently.

Choices: Keep the server as the authority and show the refusal, add a visible capture cap or choice with a clear notice, or refuse capture with an explicit message when a clip is above the server or local limit.

Costs: Unlimited capture can store a huge clip locally and spend time on uploads the server will refuse. A cap can surprise someone who copied a large screenshot, so it must be visible and never silent.

#### 17. Linux launch from the application menu

Today: A Linux start without a command shows only a tray icon, and the READMEs document that the popup starts hidden. Choosing Copywraith from the application menu or starting an AppImage therefore appears to do nothing. Draft #334 opens the popup on such a start and gives the autostart entry a `--background` flag; an old entry gets only its `Exec=` line repaired at the next start.

Choices: Merge #334, or keep the hidden start and document it.

Costs: Showing the popup changes documented behaviour. An entry that somebody wrote by hand keeps opening the popup at login until `--background` is added.

#### 18. What an import does with a server

Today: Draft #327 keeps imported clips on the device that imported them. A push carries the local star and the server overwrites its own with it and dates the clip now, so pushing an old backup would take away stars that were set later and move old clips to the top of every other list. Somebody who lost the server cannot fill a new one from a backup.

Choices: Keep it that way, or add a push that carries the original times and leaves stars alone, and let the import use it.

Costs: The second choice changes the API and needs a rule for clips that exist on both sides.

### How the drafts fit together

A merge order that matches the dependencies:

1. Outside this review: #274 (RTF text extraction), #276 (star retention), #277 (encrypted-looking text).
2. Server: #283, #287, #315, #317, #329, and #278 before the admin stack.
3. Sync: #275, #281, #299, #298, #296, #310.
4. Admin: #284, #303, #311, #321, #326.
5. Privacy: #295, #330, #282, #291, #304, #306, #313.
6. History: #285, #293, #312, #322, #327, #320.
7. Capture and shortcuts: #286, #289, #290, #292, #297, #307, #332, #308, #319, #331, #334.
8. Popup: #280, #288, #294, #301, #309, #335.
9. Phone: #300, #302, #314, #316, #318, #323, #324, #325, #328.
10. #333 last in the clipboard test files.

Keep these points when merging.

- #310 with #281, `sync_now` in `commands.rs`: push and pull run side by side (#310), but the pull is `pull_new_entries_retrying_all` without the outer limit of 35 s (#281). The `Err(_)` arm for the pull timeout goes away.
- #299 with #281, `ingest_remote_entry`: an entry without content returns `Ok(IngestOutcome::Gone)` instead of `Ok(false)`.
- #298 with #276 and #310, tests: an answer `{}` no longer counts as accepted. `recording_server` (#276) and the slow server in `a_second_push_request_returns_while_a_slow_upload_is_running` (#310) have to answer with `CREATED_ENTRY_REPLY`.
- #283 with #281 and #299, `ingest_remote_entry`: an unreadable entry also returns `Ok(IngestOutcome::Gone)`. In tests `history_server` comes from #283, `scripted_history_server` from #281 stays, and every `EntryResponse { ... }` needs `unreadable: false`.
- #287 goes in without conflicts. #315 with #277: both test modules in `server/src/storage.rs` stay.
- Most Rust conflicts are only new functions at the same place. Compare by function and treat what remains as a real conflict.
- #317 with #287, `create_entry` and `list_entries` in `server/src/api.rs`: the key comes from `authorize_data(&state, &headers).await?` at the top (#287), so `let dek = get_dek(&state)` goes away; the trimmed `search` of #317 and `Some(&dek)` go into `list_entries_checked`.
- #317 and #329 with #287, tests: `AppState::new(storage, Mutex::new(crypto))` instead of the struct, `create_auth_material` plus `install_setup` instead of `setup_password`.
- #278 by functions. The admin stack #284, #303, #311, #321, #326 goes in without conflicts after it.
- #291 with #282, `update_settings`: first `settings.apply_to(&previous)`, then `sync::validate_settings_urls(&settings)?`.
- #306 with #282, build.rs of the plugin: all commands stay in the list.
- #313 with #276 and #306: keep both columns `star_changed` and `local_only`; SENSITIVE.md loses the sentence that Android does not check the marker.
- #285 by functions.
- #293 with #313, `insert_entry_with_local_only`: all three updates of an existing clip also set `deleted_at = NULL`, otherwise a deleted clip that is copied again stays in the graveyard. `get_unsynced_entries`: `synced = 0 AND local_only = 0 AND deleted_at IS NULL`.
- #293 with #281, `ingest_remote_entry`: `Revived` returns `Inserted`, `Existing` returns `AlreadyPresent`.
- #293 with #282: keep imports in `commands.rs` and `src/lib/tauri.ts` from both.
- #312 with #282 (important): `SettingsForFrontend`, its `From`, and `Settings` in `src/lib/types.ts` need the three limits as well. Git merges without a word about it, and then the settings show empty limits and the next Save turns them off. In `SettingsUpdate` the limits are `Option`, missing ones keep the saved value. `buildSettings` in `SettingsDialog.svelte` sends `api_key` only when it was typed or removed (#282).
- #312 with #281: one helper `pull_and_apply_retention` around `pull_new_entries_inner`, used by both public pull functions, instead of the calls inside the old pull.
- #312 with #293 and #313, `storage.rs`: in `new` first the graveyard, then the limits; `maybe_apply_configured_retention` goes into `insert_entry_with_local_only` (after `drop(db)`, for new and for repeated clips).
- #312 and #322 with #291: `validateServerUrl` comes from `src/lib/util/serverUrl.ts`, the copy in the dialog goes away.
- Settings sections in order: History (graveyard), History Limits, Storage, Backup, each with a divider.
- #327 with #282, #293, #312, #322: imports and command lists from all; `SettingsDialog.svelte` keeps one `formatBytes` and one `ConfirmDialog` import. An import brings back clips that rest in the graveyard.
- #286 with #313, `read_payload` in `native_clipboard.rs`: every return is a pair with `local_only`, also the new one for text over an image and the one with `read_files`.
- #296 with #276, #293 and #313, `storage.rs`: all three new columns; `toggle_star` sets `star_changed = 1` and `push_error = NULL`; a clip waits for sync when `synced = 0 AND local_only = 0 AND push_error IS NULL AND deleted_at IS NULL`; after a push `synced = 1, star_changed = 0, push_error = NULL`; the three updates of a repeated clip in `insert_entry_with_local_only` also set `push_error = NULL`.
- #297 with #304, `linux/mod.rs`: the lock file of #297 decides who owns the instance, the socket keeps the rules of #304. `single_instance_socket_path` returns `io::Result<PathBuf>` (its error becomes the warning `lib.rs` logs later); in `claim_instance_at` `remove_stale_socket(path, current_uid())` instead of `remove_file`, and `set_private_socket_mode` after the bind; `forward_argv` first asks `owned_socket`. `forward_to_running_instance` goes away.
- #307 with #313, `handle_clipboard_change`: the closure given to `read_with_retry` calls `read_with_local_only` and keeps the flag in a variable outside, so the helper and its tests stay as they are; `read_payload` returns `(OwnWrite, false)`.
- #320 with #293 and #312, `storage.rs`: `paste_files_dir` joins the other fields of `LocalStorage`; the copy made for pasting is removed in `remove_blob_if_unreferenced` (used by the graveyard and by the limits), not in `delete_entry`. Its test also calls `delete_entry_permanently` before it looks for the copy.
- Build each merged branch in its own Cargo target folder so Cargo does not take another branch's core crate for current.
- #294 with #288, `clipboardStore.ts`: `cancelDebounce` from #294, and `resetSearchForPopup` calls it instead of clearing the timer itself. `StatusBar.svelte` keeps both imports (#294, #296).
- #309 with #293 (important): `get_entries_with_search` must begin with `let mut base_conditions = vec!["deleted_at IS NULL".to_string()];`. Without it deleted clips show up in the list again, and no compiler or existing test says so.
- #309 with #294, `EntryList.svelte`: the notice "No exact match" goes inside `{#if $entries.length > 0}`, before the rows.
- #281 with #310, `sync.rs`: each takes one of the two uses of `checking_status`; with both nobody calls it any more and clippy stops ("never used"). Remove the function.
- #302 with #288, #294, #296 and #301, `StatusBar.svelte`: the layout of #302 (`.status-row`), in it the count label of #294 with `aria-live`, and inside `{#if !$isMobile}` the "?" button before `CapturePauseControl`. `+page.svelte` passes both `onshortcuts` and `progressLabel`.
- #318 with #302 and #288, `StatusBar.svelte`: the props `progressLabel`, `syncDetailsOpen = $bindable(false)` and `onshortcuts`; `showSyncDetails` is gone, the button uses `aria-expanded={syncDetailsOpen}`.
- #318 with #314, #293 and #312, the back button: `resolveBackAction` gets `shareResultOpen` as the topmost case (closes with `closeShareProgress`), and `SettingsDialog.svelte` exports `closeNestedDialog()` (cleanup question, then graveyard), which the page asks before it closes Settings.
- #288 with #314 and #318: the mocked modules in `scripts/tests/popup-keyboard.test.mjs` need `@tauri-apps/api/app`, `#lib/util/shareImport.ts` and `#lib/util/androidBack.ts`, as in `window-activity.test.mjs`, and the binding `$effect: () => {}`.
- #324 with #280, `EntryRow.svelte`: the star button keeps `aria-label="Star"` (#324); with `aria-pressed` a changing name would be read as "Unstar, pressed".
- #328 with #288: the same mocks also need `#lib/util/mobileRefresh.ts`. The imports of the page come from both.
- #278 with #287, tests in `server/src/api.rs`: the new test for the blob headers also needs `create_auth_material` plus `install_setup` and `AppState::new(...)` instead of `setup_password` and the struct.
- #332 (secret whose source answers late) with #313, #286 and #307 in `src-tauri/src/native_clipboard.rs`: `read_payload` returns `(payload, local_only)` since #313, so `unless_replaced_by_private` takes and returns that pair; the marker check stays first and keeps its `?`; `OwnWrite` of #307 is not asked about again; the test of the rule uses pairs too.
- #333 goes in without a conflict after #332.
- #335 adds a column to `ENTRY_SELECT_COLUMNS` in `storage.rs`. #327 (export) and #293 (deleted clips) read their own extra columns by name, so nothing has to move. A query that adds columns behind the shared list has to do the same: read by number, the export would take another column for `rowid` and never end.
- #335 with #301, `EntryPreview.svelte`: `imageSrc` of #301 is made from `visibleImageData`, `displayText` replaces `fullText`, and a shown picture that cannot be decoded is hidden again with the error text.
- #335 with #313, `insert_entry_with_local_only`: `effective_sensitive(...)` of #335 and the line for `synced` of #313. With #293 nothing is to be done: a deleted clip keeps its row and so its answer.
- #331 with #292, `lib.rs`: a shortcut acts when it is released (`ShortcutState::Released`, #292), also in the new registration of #331.
- #331 with #319, `toggle_popup`: the third argument (paste target) stays in every call that #331 moves.
- #331 with #282 and #312, `update_settings` and `SettingsDialog.svelte`: save, limits, sync and `loadEntries` first, then the notes about shortcuts; `SettingsForFrontend` needs the fields of all three.
- #334 with #319: `toggle_popup(app, ..., false)` for a plain start, and a paste as plain text without a popup calls `paste::forget_paste_target(app)` first.
- #334 with #297 and #304, `lib.rs`: the arguments are read after the listener has started; the autostart entry is refreshed after `dispatch_cli_command`.
- #283 with #277 belong together: a copied text that already looks like ciphertext (`ENC:1:` and base64) stays in plain text on an encrypted server and is shown as unreadable until #277 is merged as well.
- #283, order of the update: an app that is older than the server stores unreadable rows as one empty clip. #299 and #283 skip them, so update the apps first or together with the server.
- #327 with #312: after an import, clips older than the age limit go at the next cleanup. The message after the import does not say so yet.
- #315: the cached count is right as long as every insert and delete goes through `create_entry` and `delete_entry`. A later cleanup on the server has to correct it.
- #283 with #277 (outside this review): keep #277's full-envelope `is_encrypted_text` and always-encrypt `encrypt_optional_text` alongside #283's `has_encrypted_text_envelope`, `migrate_text_field`, done markers, atomic blob helpers and unreadable-list changes.
- #329 with #277 (outside this review): either merge order works; keep both #277's always-encrypt rule and #329's clearing of the pre-decryption `file_list`.
- #270 (outside this review) changes rich clipboard identity in core models and clipboard flavours; keep its compatibility tradeoff in mind when merging #286, #289, #313 and #332.
- #274 (outside this review) changes `strip_rtf` in `crates/copywraith-core/src/content.rs`; keep its picture skipping and group state reset when touching that file.
- #273 (outside this review) changes workflow triggers in `.github/workflows/ci.yml`; #333 changes concurrency in the clipboard workflow.
- #234 (outside this review) starts the delete-sync protocol and storage changes; check it against #293's graveyard and local deletion rules.
- After #283 and #285 merge, share one `write_file_atomic` helper between local and server storage instead of keeping two copies with the same name.
- After #288 and #293 merge, Mod+Z can call the graveyard's `undoDelete`; it is not wired yet.

### New findings

#### Sync

**REV-1. Two endpoints share one cursor and one push fallback (M).** Where: `src-tauri/src/sync.rs` `configured_server_urls`, `fetch_entries_page_with_fallback`, `push_entry_with_fallback`, `reset_pull_cursor`; `src-tauri/src/commands.rs` `update_settings`. What happens: primary and fallback share one pull watermark and one push path, and a push may land on the fallback while the pull cursor came from the primary. The design assumes both URLs are aliases of one server, but nothing checks or documents that. Seen: source reading of the sync client and the two-endpoint tests; no test runs two distinct servers behind primary and fallback. Proposal: document that both URLs must be aliases, or key cursor, failure state and server identity per endpoint; add a test with two distinct servers and a test against a fake old server.

**REV-2. List total counts only rows after the cursor (S).** Where: `server/src/storage.rs` `list_entries`; `server/src/api.rs` `list_entries`; `src-tauri/src/sync.rs` pull loop. What happens: with `before_updated_at`, the same WHERE clause builds `total`, so `total` is the number of remaining rows rather than all matching rows. The client ignores `total`, but the API and admin page can read it as a full count. Seen: source reading of `count_sql` and the cursor condition; the client only reads `has_more`. Proposal: return both a total independent of the cursor and a remaining count, or document the current field as remaining and fix any admin display.

**REV-3. A server clock that moves backwards hides new rows (M).** Where: `server/src/storage.rs` `create_entry`, `update_entry_starred`; `src-tauri/src/sync.rs` `pull_new_entries`. What happens: ordering and the cursor use `updated_at` from the server wall clock. If the clock steps back, a newly created clip gets a timestamp below a client watermark and is never pulled until the watermark is reset. Seen: source reading of the descending `(updated_at, id)` walk and the watermark comparison; no test moves the clock backwards. Proposal: add a monotonic server sequence or revision column to the cursor, or at least detect backwards clocks and warn; test a rollback with two devices.

**REV-4. Push failures do not feed the retry interval (M).** Where: `src-tauri/src/lib.rs` `start_sync_loop`; `src-tauri/src/sync.rs` `sync_unsynced_entries`. What happens: the loop only checks the pull result for backoff. A push that fails with 500, another non-credential error or an unreachable endpoint while the pull succeeds still retries every 5 seconds, and with draft #310 the detached push is not reflected in the interval at all. Seen: source reading of `start_sync_loop`; draft #296 measures a refused 50 MB image uploaded for 2.34 s on every pass before refusal memory exists. Proposal: return a push outcome that includes failure class, feed it into the backoff and Sync Details, and test a failing push with a healthy pull.

#### Server

**REV-5. Blob downloads buffer and decrypt the whole file (M).** Where: `server/src/api.rs` `get_blob`; `server/src/storage.rs` `get_blob`; `server/src/crypto.rs` `decrypt_blob`. What happens: `get_blob` reads the entire file into a `Vec`, decrypts the whole AES-GCM envelope into a second `Vec` and builds the response from memory. A 64 MiB max-size blob holds several copies at once and cannot stream or range. Seen: source reading of read, decrypt and response construction; the server body limit is 64 MiB. Proposal: add a chunked encrypted blob format with a versioned migration and stream both raw and encrypted reads; pour a bounded memory test and coordinate headers with #278.

**REV-6. Damaged rows are silently rewritten and health says ok (M).** Where: `server/src/storage.rs` `row_to_entry`; `server/src/api.rs` `health`. What happens: `row_to_entry` substitutes `Utc::now()` for an unparsable timestamp and `Text` for an unknown content type, hiding corruption and moving the row in history. `health` uses `count_entries().unwrap_or(0)`, so a database error still returns status ok with zero entries. Seen: source reading of both functions. Proposal: return a parse error or a redacted unreadable row instead of fabricated defaults, distinguish liveness from database readiness, and test a damaged row and a closed database.

**REV-7. COPYWRAITH_HOST accepts IPv4 only and falls back silently (S).** Where: `server/src/main.rs` `main`. What happens: the variable is parsed as `Ipv4Addr`; `::1`, a hostname or a typo silently becomes `127.0.0.1`. A server configured for IPv6 or a DNS name starts on loopback without an error. Seen: source reading of the parse and `unwrap_or`. Proposal: accept IPv6 and hostnames, or exit with a clear message on an invalid value; add startup tests for IPv4, IPv6, hostname and invalid input.

#### Trust and privacy

**REV-8. An old saved URL with credentials stays visible in Settings (S).** Where: `src-tauri/src/commands.rs` `get_settings`; `src-tauri/src/models.rs` settings; `src/lib/components/SettingsDialog.svelte`. What happens: draft #291 strips credentials when building endpoints and rejects a URL with credentials on save, but an older saved `http://user:password@host` value is still returned to the popup and shown in the Settings field until replaced. Seen: source reading of `get_settings` and the Settings load path; #291's description records the remaining display as outside its change. Proposal: strip or mask userinfo when reading settings for display, and clear or prompt to replace the old stored value; test an old database with a credentialed URL.

**REV-9. Sensitive detection still misses some phrases and has no error-rate data (M).** Where: `crates/copywraith-core/src/sensitive.rs` `contains_sensitive_data`, `check_recovery_phrase`. What happens: unlabelled recovery phrases outside English, a typo outside the English BIP-39 list in a bare phrase, and labelled phrases in other languages with unusual words are still missed; checksums are not validated. The 445-sample corpus is invented for the tests and cannot estimate real false-positive or false-negative rates. Seen: #295 measured 248 true positives, 0 misses, 0 false alarms and 197 true negatives on 445 invented samples across 11 languages; its description lists the gaps. Proposal: decide on more language lists or document the limit, add checksum validation where the phrase is unlabelled, and collect a consented real-world sample before claiming an error rate. Two more gaps after #295 and #330: a password named in a sentence without a colon ("The password is ...") is not found, and a file clip that is the path of a private key (`~/.ssh/id_rsa`) is no longer marked, because a path is not the key itself.

**REV-10. Detection reruns on every read and write (S).** Where: `crates/copywraith-core/src/sensitive.rs` `contains_sensitive_data`; `server/src/storage.rs` `decrypt_entry_text_fields`, `create_entry`. What happens: up to nine regex passes run on every create and again on every decrypt and list page, to cover old rows. The detector grew slower with #295 and #330. Seen: release timing on 1 MB inputs rose from 2.01 ms to 6.34 ms for prose and 3.11 ms to 8.13 ms for HTML; #330 measured 6.03 ms median for 1 MB prose. Proposal: store a detection version and flag once per row with a background migration, or add a cheap prefilter before regexes; add a timing test on a list page with many rows.

#### Popup

**REV-11. Desktop dialogs render their text in Times (S).** Where: `src/routes/+page.svelte` `dialog-layer` class binding; `src/lib/components/SettingsDialog.svelte`; `src/lib/components/EntryPreview.svelte`; `src/app.css`. What happens: the dialog layer is outside the window frame and gets `s7-root` only when `$isMobile` is true. A comment says desktop keeps its existing dialog styling, so desktop dialog labels, inputs and paragraphs fall back to Times instead of the System 7 screen font used by the list. Seen: source reading of the class binding and comment; desktop dialogs in the popup show Times text. Proposal: apply the System 7 font on the dialog layer for desktop too, or set the dialog font explicitly; check wrapping and dialog heights at 560x480 and 400x300.

**REV-12. Every filter query replaces the list with a loading message (S).** Where: `src/lib/util/clipboardStore.ts` `debouncedLoad`, `loadEntries`; `src/lib/components/EntryList.svelte` DataTable `loading` prop. What happens: `debouncedLoad` sets `isLoading` immediately and desktop `EntryList` swaps all rows for "Loading clipboard..." while a new query or reload is pending. Chips and rows disappear and clicks are blocked for the whole request. Seen: source reading of the store and list; with a 1500 ms backend delay the placeholder stays 1.5 s per query. Proposal: keep the current rows visible but dimmed and non-interactive while pending, gate row clicks on the pending state, and add a store test for rows surviving a query change.

**REV-13. The Pause button sits 2 px lower than its neighbours (S).** Where: `src/lib/components/StatusBar.svelte` `.sync-status-wrap`; `src/lib/components/CapturePauseControl.svelte` `.capture-pause`, `.pause-button`. What happens: the Pause button and the sync endpoint button sit in the same flex row but the wrapper around Pause changes its line box, so Pause lies 2 px lower than the button beside it. Seen: rendered desktop popup measurement on main, Pause 2 px lower than its neighbours. Proposal: make the wrapper and button flex or block aligned with the sibling button and add a computed-position or screenshot check at 560x480.

**REV-14. Opening an image preview fetches the same image twice (S).** Where: `src/lib/components/EntryRow.svelte` image load; `src/lib/components/EntryPreview.svelte` `getEntryImage`. What happens: a visible image row already calls `get_entry_image`; opening the preview calls it again for the same entry, sending the base64 image through IPC a second time and holding two copies in the page. Seen: source reading of both components; two IPC calls for one opened image. Proposal: share one image promise or cache keyed by entry id between row and preview, revoke it on close or reload, and test one call.

**REV-15. The popup can be taller than the remaining display (S).** Where: `src-tauri/src/lib.rs` `position_popup_near_cursor`, `clamp_popup_axis`. What happens: after resizing the popup on a large display and unplugging that display, the size is not reduced to the work area. Clamping moves the window to the start of the work area but leaves its height, so the status bar and bottom rows fall below the screen edge. Seen: source reading of the positioning and clamp helpers; not tried with a second display. Proposal: shrink to the work area before positioning and optionally remember size in a setting; add a pure size-rule unit test.

#### History on the device

**REV-16. The sync watermark is saved in two separate statements (S).** Where: `src-tauri/src/storage.rs` `save_sync_watermark`. What happens: `updated_at` and `id` are written with two autocommit `INSERT OR REPLACE` statements. A crash between them leaves one half of a cursor, which can replay or skip entries on the next start. Seen: source reading of `save_sync_watermark`; a crash test is not present. Proposal: put both keys in one transaction, as draft #293 does for its multi-row writes, and test an injected failure between the two writes.

**REV-17. A second process can delete a blob while the first commits a row (M).** Where: `src-tauri/src/storage.rs` `insert_entry`, `insert_remote_entry`, `write_blob`, `delete_entry`. What happens: blob reference counting and deletion are guarded by a process-local mutex and a separate database read. A second instance can see zero references and remove a blob while the first process is between writing the blob and committing its row, leaving a committed row with missing bytes. Seen: source reading of the mutex and the two-step count and remove; not reproduced with two processes. Proposal: serialize writers with the same lock as the single-instance guard or SQLite immediate transaction, or defer deletion behind a grace pass and test two processes.

**REV-18. A storage failure at startup panics without a visible message (M).** Where: `src-tauri/src/lib.rs` `run`, setup storage initialization; `src-tauri/src/main.rs` logging. What happens: `LocalStorage::new(&data_dir).expect("failed to init storage")` and the app data path expect panic in setup. A graphical launch shows no window and no message, and only stderr receives the panic. There is no bounded log file. Seen: source reading of the expects and stderr-only logging. Proposal: catch storage open errors, show a recovery message or dialog with the data folder, and write a bounded log file next to the database that never records clipboard text or the password; do it after #291 so old URL credentials cannot reach disk.

**REV-19. Devices keep broken file clip names after the server fix (M).** Where: `src-tauri/src/sync.rs` `ingest_remote_entry`; `src-tauri/src/storage.rs` `insert_remote_entry`; `server/src/storage.rs` `decrypt_entry_text_fields`. What happens: draft #329 fixes new server responses, but a device that already pulled a file clip under a password stored `ENC:...` names and a hash computed from them. Local ingest treats a known id and hash as immutable, so resetting the cursor does not replace the bad row; the entry must be deleted and pulled again or repaired. Seen: #329 reports the stored ciphertext names in the failing test and states the immutable-row rule; no repair command exists. Proposal: add a local repair pass that detects file rows with encrypted-looking names for a known server id, or document delete and re-create for affected devices; test a seeded bad row.

#### Copying and pasting

**REV-20. X11 capture asks the source for formats many times with a fixed 500 ms timeout (M).** Where: `src-tauri/src/native_clipboard.rs` `read_payload`, `is_marked_private`, `read_text_flavors`; `Cargo.lock` clipboard-rs 0.3.5. What happens: a capture checks the private marker, owner token, image, files and three text formats with separate `has` calls, each a TARGETS request with a 500 ms timeout. A source that takes 200 ms to answer costs about 1 s of watcher time, and a source slower than 500 ms returns empty. Draft #307 retries empty reads twice, but the repeated requests and the fixed timeout stay. Seen: source reading of the checks; clipboard-rs 0.3.5 sets a 500 ms default read timeout and each `has` reads TARGETS. Proposal: call `available_formats()` once and build a read plan from it, avoid requesting absent formats, and keep the bounded retry; add a pure planner test and a slow-owner X11 test.

**REV-21. Own writes are recorded again when the owner query times out (M).** Where: `src-tauri/src/native_clipboard.rs` `read_payload` owner-token check; `src-tauri/src/clipboard.rs` `handle_clipboard_change`. What happens: the check `context.get_buffer(OWNER_FORMAT).is_ok_and(...)` treats an unanswered or failed query as "not our write". If the source or compositor does not answer within 500 ms, Copywraith reads its own pasted content and stores it as a new clip. Seen: the steady-test run in #333 had 1 failure in 60 busy runs, and the adapter had recorded its own copy because the owner question was not answered within 500 ms; on an idle run the same test passed 60 of 60. Proposal: retry the owner query like the private marker in #332, bound the wait, and treat repeated failure as an uncertain capture rather than a new clip; add a slow-owner test with the app token.

**REV-22. Two clipboard-rs 0.3.5 faults remain upstream (M).** Where: `Cargo.lock` clipboard-rs 0.3.5; `src-tauri/src/native_clipboard.rs` `read_payload`, `is_marked_private`, `read_consistent`; `server/tests/native_clipboard.rs` test stand-in. What happens: under X11 a late SelectionClear drops data that a context copied meanwhile, and `has` turns a missing answer into "no". The second fault let a private source answering after 700 ms or 2.2 s be recorded before #332, and let the owner check miss the app token in the busy run above; the first caused 17 of 60 busy test failures before #333 changed the test stand-in to use fresh contexts. Seen: #332 measured private answers and #333 measured four tests across 60 busy runs before and after. Proposal: report both upstream with the reproductions, decide whether to pin a patched fork, and keep the local retries and regression tests; document the remaining limits.

**REV-23. Paste commands can finish with nothing pasted and no error (S).** Where: `src-tauri/src/commands.rs` `paste_entry`, `paste_entry_plaintext`; `src-tauri/src/paste.rs` `paste_most_recent_plaintext`. What happens: an image entry with a missing blob, a file entry with no file list, or a plaintext paste of an entry without text returns `Ok(())` without pasting or notifying. The global plaintext shortcut likewise does nothing when the newest entry is an image or history is empty. Draft #320 adds errors for file entries and missing shared blobs; the image, text and shortcut cases remain. Seen: source reading of the three paths; #320's description lists the remaining gaps. Proposal: return explicit errors for missing blob data, missing file list and absent plaintext, and emit `paste-failed` or show the popup when the shortcut has nothing to paste; add command tests for each.

**REV-24. The `paste-manual` event has no frontend listener (S).** Where: `src-tauri/src/linux/mod.rs` `notify_manual_paste`; `src/routes/+page.svelte` event listeners. What happens: when a native notification fails on Linux, the backend emits `paste-manual`, but the page only listens for `paste-failed`. If D-Bus and `notify-send` are both unavailable the popup is hidden and the user sees nothing. Draft #319 also emits `paste-manual` on Windows focus or SendInput failure, which the page will not show either. Seen: source search finds one emit in Linux and no listener in `src`; the popup listens only to `paste-failed`. Proposal: listen for `paste-manual` in the page and show it like `paste-failed`, or re-show the popup with the message when no native notification can be shown; test the event path.

**REV-25. macOS paste puts the target app name into AppleScript source (S).** Where: `src-tauri/src/paste.rs` `run_macos_paste_script`, `restore_previous_focus`; `src-tauri/src/paste.rs` frontmost app lookup. What happens: the remembered display name is escaped for quotes and backslashes and inserted into `tell application "..."`, but newlines and other control characters are not handled. Display names can be ambiguous, and each paste spawns osascript with fixed delays. Seen: source reading of the escape function and script construction. Proposal: pass the target as an argv parameter to an `on run argv` script or activate by PID or bundle id natively, validate display names, and test quotes, newlines and control characters.

**REV-26. Copywraith records no source app on Windows or Linux (S).** Where: `src-tauri/src/clipboard.rs` `read_cached_source_app`; `src-tauri/src/paste.rs` `remember_frontmost_app`, `start_frontmost_app_cache`. What happens: only macOS populates `last_focused_app`. Windows and Linux captures always store `source_app = None`, so the preview's Source app row is empty and future per-app exclusion cannot work there. Seen: source reading of the cfg gates around the cache and capture; draft #319 stores a Windows HWND for paste but does not resolve a process name. Proposal: resolve the foreground process basename on Windows at capture, and optionally `_NET_ACTIVE_WINDOW` or `WM_CLASS` on X11; add native capture tests.

#### Admin page

**REV-27. The admin entry list has no keyboard row navigation (S).** Where: `server/ui/src/App.svelte` key handler; `server/ui/src/lib/EntryDetail.svelte`, `EntryRow.svelte` controls. What happens: moving between rows needs Tab through every action, and Up, Down, Enter, Space or Delete do not select rows or open detail. Keyboard use works but is slow on a long list. Seen: source reading of the admin key handler. Proposal: add roving tabindex with Up, Down, Home, End, Enter, Space and Delete between rows, keep row buttons reachable, and test with vitest and a keyboard walkthrough.

**REV-28. Admin image rows fetch full blobs with no thumbnail endpoints (M).** Where: `server/ui/src/App.svelte` image loading; `server/src/api.rs` `get_blob`; `server/ui/src/lib/api.ts` `fetchBlob`. What happens: draft #326 lazy-loads only visible rows and caches blobs, but every visible image row still downloads the full original, and opening detail reuses it. A list of large screenshots transfers full files just to show small cells. Seen: #326 browser check made 1 full blob request for 6 visible images and saved a 109,431 byte PNG; large images still transfer their full size. Proposal: add a server thumbnail or preview endpoint with a bounded size, cache thumbnails separately, and keep the full blob for detail and download.

**REV-38. The admin page is a dead end after the first setup (S).** Where: `server/ui/src/App.svelte`, screen `setup` and `emptyText`. What happens: after Create Password the page shows an empty table with "No clipboard entries found." It does not say which address belongs in the app, that the password just created is the one for Settings in Copywraith, or what a working first sync looks like. Seen: played with a new server at 900x700; the setup itself took 1.8 s. Proposal: while the server has no entries, show its address, name the two fields of the app's Settings, and say that the first copied text appears here; #294 does the same for the popup.

#### Android

**REV-29. A share while Copywraith is visible does not notify the page (M).** Where: `crates/copywraith-share-target/android/src/main/java/CopywraithSharePlugin.kt` `onNewIntent`; `src/routes/+page.svelte` mobile listeners. What happens: `onNewIntent` stages the shared batch but emits no event. The mounted page does not know until the next focus change or its own refresh, so a share from another app while Copywraith is open can appear late. Seen: source reading of `onNewIntent` and the page's listeners; only `shizuku-clipboard-staged` is triggered. Proposal: add a `share-staged` plugin event and `addPluginListener` in the page after #282 supplies the listener permission, and test a second share while the page is mounted.

**REV-30. Large shared files are copied on the main thread (M).** Where: `crates/copywraith-share-target/android/src/main/java/CopywraithSharePlugin.kt` `persistSharedUri`, `handleShareIntent`, `handleSendIntent`; app `load` and `onNewIntent`. What happens: draft #314 checks declared size before copying and consumes the intent once, but an accepted 60 MiB video is still copied synchronously inside `load` or `onNewIntent` on the main thread. That can freeze the UI and risk a timeout during a cold share. Seen: source reading of the staging call chain; not timed on a device. Proposal: move staging to a worker with a completion signal and make `has_pending_shares` wait for it; test a large accepted file without blocking the main thread.

**REV-31. Non-text clipboard content shows a capture error on resume (S).** Where: `src-tauri/src/commands.rs` `capture_clipboard`; `src/routes/+page.svelte` mobile refresh. What happens: `capture_clipboard` calls `read_text()` and returns an error when the clipboard holds an image or file. On resume that appears as "Clipboard capture failed" even though there was simply no text to capture. Seen: source reading of the mobile branch; not tried on a device. Proposal: treat a no-text clipboard as `Ok(false)` and optionally read Android `ClipData` through the plugin for images and files; add a test for empty and non-text clips.

**REV-32. Phone Preview and Delete buttons remain 32 px targets (S).** Where: `src/lib/components/EntryRow.svelte` `.row-action-btn`, `.preview-btn`, `.delete-btn`. What happens: draft #324 raises the filter, star, settings and sync controls to 44 px, but the row Preview and Delete buttons keep the 32 px mobile size. They are adjacent and one of them deletes, so a missed tap is easy. Draft #293 adds undo, which softens deletion but not the target size. Seen: source reading of the mobile row action CSS; the phone measurements showed 32 px wide row targets. Proposal: raise both to at least 44 px or combine them into one action menu on narrow screens, and recheck the content column at 320 and 390 px.

**REV-33. Toasts can cover the Settings Save row on a 320 px phone (S).** Where: `src/routes/+page.svelte` `--system7-notification-offset-bottom`; `src/lib/components/SettingsDialog.svelte` pinned actions. What happens: the toast stack is moved above the status bar on mobile, but with Settings open on a 320 px screen a toast such as "Copied to clipboard" can sit over the pinned Cancel and Save row. The dialog layer is not lifted above notifications. Seen: before screenshots at 320 px show a toast covering Cancel and Save; draft #331 moved one settings note into the dialog after a toast covered the buttons. Proposal: raise the dialog backdrop above notifications or offset toasts while a modal is open; test with a toast and a 320 px Settings screen.

#### Documents and packages

**REV-34. macOS asks for Automation permission without a reason (S).** Where: `src-tauri/tauri.conf.json` bundle macOS settings; `src-tauri/src/paste.rs` `run_macos_paste_script`. What happens: paste sends Apple Events to System Events through osascript. The bundle has no `NSAppleEventsUsageDescription`, so the first prompt asks to control System Events without a sentence explaining why. Seen: source reading of `tauri.conf.json` and the paste script. Proposal: add the usage description to `bundle.macOS.infoDictionary` or the plist configuration, such as "Copywraith tells System Events to paste the entry you choose into the application in front." and check the prompt on a fresh macOS account.

**REV-35. The server README names the wrong crate version (S).** Where: `server/README.md` tag section; `server/Cargo.toml`; version sync scripts. What happens: the README says the default image tag follows the server crate version, currently 0.2.0, while `server/Cargo.toml` is 0.4.1. Docs also still describe FTS search behaviour that does not apply when encryption is always active. Seen: source reading of both version strings. Proposal: generate or check the version in the README from Cargo.toml in CI, update the tag sentence and remove stale FTS claims after the FTS decision.

#### Tests and build

**REV-36. Workflow package downloads have no retry (S).** Where: `.github/workflows/ci.yml`, `clipboard.yml`, `kde.yml`, `release.yml` apt-get steps; the Android build jobs that run Gradle. What happens: ten `apt-get install` blocks across four workflows and two Android Gradle build jobs call network package downloads with no retry or outer timeout. A transient mirror or Maven hang fails a job or stalls it until the job timeout. Seen: source reading of the workflows and repeated intermittent download failures in CI; there are 10 apt-get blocks and no retry wrapper. Proposal: add a bounded retry with backoff around apt-get update and install and around Gradle fetches, keep caches keyed as now, and test with a forced first failure in a fork.

**REV-37. Platform runtime paths are checked only by compilation or a browser stub (M).** Where: `.github/workflows/ci.yml`, `release.yml`, `clipboard.yml`; Android plugin Kotlin; desktop `src-tauri`. What happens: the workflows compile every target and run the native clipboard tests, but the Tauri WebView with its CSP, Android Back, the share sheet, Shizuku, TalkBack, focus and paste into another application are exercised with a browser stub or not at all. A regression there reaches a release. Seen: none of the drafts of this review ran on an Android device, with TalkBack or in a packaged WebView; the Linux client smoke test and the Flatpak test are the only ones that start the packaged application. Proposal: add a small emulator job for Android and a native smoke test for macOS and Windows covering paste, Back, share and CSP; report skipped jobs rather than treating them as passed.

### Ideas

- **IDEA-1.** One clipboard entry that keeps both text flavours and image bytes when a source publishes both, and writes both back on paste so the target application chooses. It needs a model, database and hash compatibility plan.
- **IDEA-2.** A Recent entries submenu in the tray and macOS menu bar with the last five clips; sensitive entries show their mask and long text is cut to one line.
- **IDEA-3.** Draw shortcut keys as small System 7 key caps in the recorder and shortcut help, using one shared component.
- **IDEA-4.** Warn in the shortcut recorder about combinations the system reserves, such as Cmd+Space and Cmd+Tab, before Save is pressed.
- **IDEA-5.** Trigger a sync immediately after wake on macOS and Linux logind instead of waiting out the loop backoff.
- **IDEA-6.** Export a local backup through the Android share sheet or document provider; the Backup section is hidden on phones today.
- **IDEA-7.** Express the phone type scale in rem or variables and verify it with the WebView text zoom setting on a device, so Android system font size has an effect.
- **IDEA-8.** On phones, hide the Type badge or move it to the second line to gain about 40 px for copied text.
- **IDEA-9.** Announce a finished filter or approximate result with one concise polite live message instead of per-letter count changes.
- **IDEA-10.** Add a password strength meter and generator to the admin password forms; currently only length and ASCII rules are shown.
- **IDEA-11.** Fix the MovableDialog markup upstream: its backdrop is a role button wrapping a role dialog, which is invalid nesting.
- **IDEA-12.** Offer a persisted Preview lines setting with 1 or 2 lines, default 1; keep 9 quick-paste keycaps and 10 rows visible at default.
- **IDEA-13.** Add a Test connection button to Settings backed by a real status or auth probe; the popup has no endpoint check today.

### Measured

- **All drafts of this review together**, with #274, #276 and #277: 568 Rust tests passed (7 native clipboard tests ignored), 165 popup tests and 110 tests of the admin page; Clippy is clean for macOS, Linux and Windows.
- **Server encryption migration (#283).** Release build, 100,000 rows with three text fields and 256 x 4 MiB = 1 GiB blobs in a temporary data folder on an external disk: rows 12.42 s, FTS rebuild + VACUUM + WAL checkpoint 6.80 s, 1 GiB blobs 13.73 s. Before cleanup, a test found 114 of 300 texts in free pages of copywraith.db.
- **Encrypted server search (#315).** Release build, 100,000 encrypted entries, temporary benchmark: open 4.75 ms, first 50-row page 0.30 ms, rare search 104.1 ms, common search 93.4 ms, deep offset 3.78 ms, cursor page 2.45 ms, cached count about 0 ns.
- **Retention sweep (#312).** Debug build, 20,000 invented clips in a temporary database, preview with age + count + byte limits 52 ms; applying it and deleting 15,000 rows with blob cleanup 226 ms.
- **Storage usage report (#322).** Debug build, 20,000 clips and 3,000 referenced blob files: `storage_usage()` 37.9 ms with the database lock released before the file scan.
- **Export and import (#327).** Release test binary, 2,000 image clips of 512 KiB each (1,048,576,000 bytes of pictures), `time -l`: export 12.7 s, import 24.4 s, max RSS 19,136,512 bytes (about 18.3 MiB), peak memory footprint 10,617,360 bytes (about 10.1 MiB), export file 1,399,192,272 bytes.
- **Sensitive detection (#295, #330).** Invented 445-sample corpus (248 positives, 197 negatives, 11 languages): main 130 true positives, 118 misses, 19 false alarms, 178 true negatives; after #295 248 true positives, 0 misses, 0 false alarms, 197 true negatives. Release timing on 1 MB inputs: prose 2.01 -> 6.34 ms, HTML 3.11 -> 8.13 ms. Path follow-up on 238 test strings changed 29 true -> false (11 ordinary paths, 18 #295 negatives) and 28 false -> true (#295 positives); 1 MB prose median 6.03 ms; 66 core tests pass; 126 notice components checked.
- **Server refusal probe (#296).** On main with a real local server, a 50 MB image then a small text clip: elapsed 1.80 s, the small clip arrived, the image stayed unsynced; a direct push of the image returned 413 after 2.34 s uploading, and every pass repeated that upload.
- **Clipboard tests on a busy Linux machine (#333).** Six ignored native tests in one process under Xvfb, two processors and six busy loops, four series of 30 runs in turn: before the change 17 of 60 runs failed (13 at line 541, twice 509, once each 141 and 180), after it 1 of 60 (own copy recorded because the owner question was unanswered within 500 ms). Idle container: 60 of 60 passed before the change.
- **Private marker timing on X11 (#332).** A test X11 source answering late: private after 0 or 400 ms not recorded before or after; private after 700 ms and 2.2 s recorded before, not recorded after; private silent for 9 s error after 3.1 s after the change; ordinary text recorded at 0, 700 ms and 2.2 s both; ordinary capture took about 460 ms instead of 410 ms after.
- **Local search at 50k clips.** Debug build, 50,000 invented clips: startup 120 ms, first 100-row list 13 ms, substring search 31 ms, new clip 1.2 ms.
- **Popup row layout (#280).** Invented backend at 560x480, 400x300 and 390x844: an emoji text row measured 43 px before and 30 px after; 10 text rows and all 9 quick-paste keycaps fit at 560x480; hover background rgb(228, 228, 228) vs selected rgb(0, 0, 0); a match at character 90 stays visible in a snippet at 560 and 400 px.
- **Phone row text (#300).** Invented backend at 320, 390 and 430 px: content column 126, 196 and 236 px; rows went from a 24 px one-line preview (about 10-16 visible characters) to two 16 px lines in the same 44.5 px row with no horizontal scroll.
- **Phone progress strip (#302).** Android viewport 390x844 and 320x700: status bar 41 px before, 85 px while progress visible; before the accessibility tree exposed `progressbar "Mobile sync progress"` with no stage text, after it shows "Capturing clipboard..." and 30% plus a named progress bar; desktop 560x480 stays 29 px.
- **Platform before mount (#316).** Cold Android start with a 1200 ms slow backend at 850 ms: before 2 title bar buttons, 1 Pause, 8 resize handles and 0 mobile header; after 0 early chrome and the mobile shell after settle.
- **Phone controls (#324).** 390x844 and 320x700: filter input 40 -> 44 px, clear button 42x32 -> 52x44, Settings 110x36 -> 110x44, Starred checkbox 130x40 -> 130x44, sync endpoint 168x32 -> 168x44; no horizontal overflow.
- **Phone refresh cooldown (#328).** Served popup on Android: focus soon after initial sync changed sync count 1 -> 2 before and 1 -> 1 after while capture still incremented; a failed sync followed by focus 1 s later ran a full sync (1 -> 2); desktop stayed unchanged.
- **Shortcut recorder (#331).** Desktop popup settings at 560x480 and 400x300: Keyboard Shortcuts section 287 -> 160 px, dialog content 814 -> 687 px, Save top y=811 -> y=684; Rust tests 81 passed, popup tests 84 passed, 17 new popup cases.
- **Preview dialog (#301).** At 400x300 before buttons overflowed left to x=-11 and were 60 px tall; after 160x24 at x=37..363 inside a 376x237 dialog; invalid image bytes show the existing load error. With long text or a picture the lower button row ends at 261 px of 300, 321 of 341, 380 of 400 and 460 of 480; at first it ended at 306 of 300 and 460 of 341.
- **Marking as sensitive (#335).** Invented backend at 560x480, 400x300, 390x844, 360x640 and 780x360: marking a picture removes its thumbnail from the list at once, taking the answer back fetches it again; a shown clip is hidden after 15 seconds, on blur and on close. At 560x480 the buttons below an ordinary clip stay within 2 px of where main has them.
- **Admin phone layout (#311).** At 390x844: content column width 0 -> 218 px, row height 120 px, all action buttons inside the viewport; at 320 px Delete right edge 298 inside 320 and detail dialog x=7 w=306; at 400x300 first row 77 px and detail 386x241.
- **Admin downloads and detail (#326).** Browser check with 6 image rows: 1 blob request initially, +0 on opening detail, +0 on download; saved PNG 109,431 bytes; detail capped at 50,000 of 120,006 characters with Show all; Lock revoked 6 object URLs and refetched after unlock; 110 vitest cases pass.
- **Admin auth forms (#303).** Browser check at 1280 and 390 px: card 440 px, setup card 358x435 and dialog 376x472 at 390x844, description and labels 18 px, hints 16 px; 80 vitest cases pass on the branch alone.
- **Android share rejections (#314).** Served popup at 390x844 with two long rejected names: detail box 89 px client and 89 px scroll, OK button 88x44 px focused, dialog inside viewport, capture and sync still ran after import; 7 frontend summary cases pass.
