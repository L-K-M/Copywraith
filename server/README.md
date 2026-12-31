# Copywraith Server

The Copywraith server stores clipboard entries for sync and long-term history. It is a Rust/Axum service backed by SQLite and filesystem blob storage, with a bundled Svelte admin UI.

## Security Model

Do not expose this server directly to the Internet. Run it on a trusted LAN or behind a secure VPN such as Tailscale or Netbird.

The server is single-user and password-protected, but it intentionally does not include public-service protections such as rate limiting or brute-force defense.

On first use, create a password in the admin UI. Once configured:

- Text and blob data are encrypted at rest with AES-256-GCM.
- API requests to protected endpoints require `Authorization: Bearer <password>`.
- The admin UI stores the unlocked password in `sessionStorage`.
- Desktop and Android clients use the same password field in Settings.

If the password is forgotten, deleting `auth.json` from the data directory resets auth, but encrypted data becomes permanently unreadable.

## Prerequisites

- Rust 1.98 or newer; this repository pins the toolchain in `rust-toolchain.toml`.
- Node.js and npm if you need to build the bundled admin UI.
- Docker if you run the containerized server.

## Run With Cargo

From the repository root:

```bash
cargo run -p copywraith-server
```

Defaults:

- API base: `http://localhost:3742/api`
- Admin UI: `http://localhost:3742/`
- Data directory: `./data`

Useful environment variables:

- `COPYWRAITH_DATA_DIR`: data directory, default `./data`
- `PORT`: listen port, default `3742`
- `COPYWRAITH_HOST`: bind host, default `127.0.0.1`; use `0.0.0.0` in Docker
- `COPYWRAITH_UI_DIR`: path to built admin UI assets
- `COPYWRAITH_MAX_BODY_BYTES`: max request body size
- `RUST_LOG`: Rust logging filter

Tip: copy `.env.example` to `.env` and adjust values for local or Docker runs.

## Run With Docker

From the repository root:

```bash
docker compose up --build
```

On systems where Docker requires sudo:

```bash
sudo docker compose up --build
```

The root compose file exposes port `3742` and persists data in `./copywraith-data`.

Don't edit `docker-compose.yml` for deployment-specific settings: its image tag is bumped on every release, so local edits block `./update.sh` from pulling. Put them in a git-ignored `docker-compose.override.yml` next to it instead; `docker compose` (and `./update.sh`) merge it automatically. For example, to change the host port and data path:

```yaml
services:
  copywraith-server:
    ports: !override
      - "8080:3742"
    volumes:
      - /path/on/host/copywraith-data:/data
```

`ports` entries are appended, so `!override` (Docker Compose 2.24.4+) is needed to replace the default mapping; `volumes` entries are merged by container path, so the `/data` entry simply replaces the default one. `scripts/redeploy-server-docker.sh` passes an explicit `-f`, which skips the override file.

For repeat deployments, use the helper script:

```bash
./scripts/redeploy-server-docker.sh
```

With sudo Docker:

```bash
USE_SUDO=1 ./scripts/redeploy-server-docker.sh
```

The script tags the image as `copywraith-server:<server-version>` from `server/Cargo.toml` and uses the same tag for build and startup, which helps avoid stale-image confusion.

You can also run from the `server/` directory:

```bash
docker compose up --build
```

## Admin UI

The admin UI lives in `server/ui/` and is a plain Svelte + Vite app. The server serves the built UI from `/`.

Build it manually with:

```bash
cd server/ui
npm install
npm run build
```

The Dockerfile builds and embeds the UI automatically. If the UI has not been built for a cargo run, the server shows a fallback page with build instructions.

## API

Base path: `/api`

- `GET /health`
- `GET /auth/status`
- `POST /auth/setup`
- `POST /auth/unlock`
- `POST /auth/change-password`
- `POST /auth/lock`
- `POST /entries`
- `GET /entries`
- `GET /entries/{id}`
- `PATCH /entries/{id}`
- `DELETE /entries/{id}`
- `GET /entries/{id}/blob`

The `/swagger-ui/` page links to the OpenAPI JSON at `/api-docs/openapi.json`.

`GET /entries` supports `limit`, `offset`, `content_type`, `starred_only`, and `search` query parameters.

## Data Storage

Server data is stored under `COPYWRAITH_DATA_DIR`:

- SQLite database for metadata and text entries.
- Blob directory for binary payloads.
- `auth.json` for password verifier and encrypted data key.

Entries are deduplicated by SHA-256 `content_hash`.

### Upgrading an existing password-protected server

On the first authorized request after upgrading (or first unlock), the server
checks stored data once in the background: rows are encrypted where needed,
the search index is rebuilt, SQLite `VACUUM` and a WAL truncation remove old
plaintext remnants, and blobs are encrypted where needed. Expect one longer
moment for that first request, and make sure the data directory has free disk
space roughly equal to the size of `copywraith.db` for `VACUUM`. If that space
is not available, the server logs a warning, keeps serving, and retries after
the next start. New and migrated blob files get mode `0600` on Unix, so backup
jobs running as another user may no longer read them. A blob that cannot be
read is logged once per start and does not block serving.

The upgrade only affects the live data directory. Earlier backups and snapshots
can still contain plaintext clips and files. Restrict access to them and keep
a verified, protected backup during the upgrade.

### Upgrading clients with text, markup and file lists

Upgrade the server first. It accepts the old and new identities for HTML, RTF
and file lists. The client upgrades local identities once on startup. The server
updates older encrypted rows when a matching clip arrives. IDs, stars and
timestamps stay attached to the existing clip during migration.

An older client or server can still treat markup or a file list as its literal
text. An upgraded client keeps a mismatched upload pending. Upgrade both peers
to keep both versions of a clip. An upgrade cannot recover a clip that an
older version already discarded as a duplicate.

## Docker Notes

The server Docker builder image must use Rust 1.98 or newer. If a build fails with ``feature `edition2024` is required``, rebuild with the current Dockerfile:

```bash
docker compose build --no-cache --pull copywraith-server
```

Containers must bind `COPYWRAITH_HOST=0.0.0.0`; both compose files already set this. If `/api/health` from the host fails with connection reset or refused, verify that environment variable first.

The compose files support explicit image tags with `COPYWRAITH_SERVER_IMAGE_REPO` and `COPYWRAITH_SERVER_IMAGE_TAG`. The default tag is kept aligned with the server crate version, currently `0.2.0`.

After bumping the server crate version, run:

```bash
./scripts/sync-version.sh --write
```

## Troubleshooting

- `npm install` fails in `server/ui`: verify network access and npm registry settings.
- Docker build fails with `edition2024`: rebuild with `docker compose build --no-cache --pull copywraith-server` and confirm `server/Dockerfile` uses Rust 1.98 or newer.
- `/api/health` fails after container start: confirm `COPYWRAITH_HOST=0.0.0.0` and redeploy with `./scripts/redeploy-server-docker.sh`.
- Server reports an old version after deploy: redeploy with the helper script and verify the running image tag in script output.
