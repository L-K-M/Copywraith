# Copywraith API

This document describes the server API and how to access interactive API docs.

## OpenAPI and Swagger UI

Start the server first:

```bash
cargo run -p copywraith-server
```

Then open:

- Swagger UI: `http://localhost:3742/swagger-ui/`
- OpenAPI JSON: `http://localhost:3742/api-docs/openapi.json`

Notes:

- Base API path is `/api`.
- In Swagger UI, click **Authorize** and enter your server password as a bearer token when testing protected endpoints.
- Swagger UI assets are loaded from `unpkg.com`; if you are offline, use the raw OpenAPI JSON URL.

## Authentication model

Copywraith uses a single server password.

- Auth setup/unlock endpoints do not require bearer auth.
- Most `/api/entries*` endpoints and some `/api/auth/*` endpoints require:

```http
Authorization: Bearer <password>
```

If no password is configured yet, protected endpoints return `403` until password setup is completed.

Because the password travels in that header, setup and password change accept
only printable ASCII (letters, digits, punctuation and spaces) with no leading
or trailing space, and between 8 and 1024 bytes. Anything else is rejected with
`400` rather than accepted and then refused on every later request.

A server set up before this rule with such a password cannot authenticate any
request, including `change-password`. There is no in-place recovery: the key
that encrypts stored entries is wrapped with that password, so starting over
means removing `auth.json` (and with it access to the existing encrypted data)
and running setup again.

## Endpoint groups

### System

- `GET /api/health`

### Auth

- `GET /api/auth/status`
- `POST /api/auth/setup`
- `POST /api/auth/unlock`
- `POST /api/auth/change-password`
- `POST /api/auth/lock`

### Entries

- `POST /api/entries`
- `GET /api/entries`
- `GET /api/entries/{id}`
- `PATCH /api/entries/{id}`
- `DELETE /api/entries/{id}`
- `GET /api/entries/{id}/blob`

## Behavior notes

- Entries are deduplicated by `content_hash`. `POST /api/entries` requires the
  64-character SHA-256 hex digest of the canonical payload (see
  `ClipboardFlavors::payload_hash`), rejects invalid base64 with `400`, and
  rejects a hash that does not match the uploaded payload with `400`. Image and
  file entries sent without `blob_base64` are accepted when an entry with that
  `content_hash` already exists, so a device whose blob copy is missing can
  still update the existing entry's star and timestamp; an unknown hash without
  its blob is `400`. Text entries still require a matching content hash.
- Sensitive text is masked in API responses by default. Authenticated native
  sync clients can request original payloads from `GET /api/entries` with
  `include_sensitive=true`; callers must protect both transport and output.
- Blob payloads are fetched separately with `/api/entries/{id}/blob`.
- An entry whose stored ciphertext cannot be decrypted is still returned by
  both `GET /api/entries` and `GET /api/entries/{id}` with its metadata and its
  text fields withheld, plus `"unreadable": true` on that response item. The
  field is omitted for normal entries. Clients should skip syncing such an
  item; it can still be viewed and deleted by id.
- `GET /api/entries` supports pagination and filtering via query params (`limit`, `offset`, `content_type`, `starred_only`, `search`, `include_sensitive`).
- For stable sync pagination on mutable datasets, it also supports cursor params `before_updated_at` + `before_id` (descending by `(updated_at, id)`). `before_updated_at` accepts any RFC 3339 timestamp and is normalized to UTC before comparing; `before_id` must be a ULID. Search terms are trimmed and blank searches are ignored.
- Responses are gzip-compressed when the request sends `Accept-Encoding: gzip`
  (the desktop and Android clients do). Images, file blobs and very small
  bodies are sent uncompressed.
