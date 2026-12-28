# CI/CD

Copywraith is a cross-platform Tauri app (Rust backend + Svelte frontend) with a companion server. CI validates the frontend and Rust workspace on every change, and the release workflow builds desktop bundles, an Android APK, and a server container image, then publishes a GitHub Release.

**Mac jobs.** GitHub has few Mac machines, so the Mac jobs run only for releases and
when started by hand (`gh workflow run clipboard.yml --ref <branch>`). On pull requests
and pushes to `main` they are skipped.

## Workflows

| Workflow | Trigger | Purpose |
| --- | --- | --- |
| `.github/workflows/ci.yml` | Pull requests, pushes to `main`, and manual `workflow_dispatch` | Type-check & build the frontends; format, lint, and test the Rust workspace. |
| `.github/workflows/release.yml` | Pushing a `v*.*.*` tag | Build desktop/Android/server artifacts and publish them in a GitHub Release. |
| `.github/workflows/clipboard.yml` | Pull requests, pushes to `main`, and manual dispatch | Run native clipboard tests on Linux and Windows, and on macOS when started by hand. |
| `.github/workflows/kde.yml` | Pull requests, pushes to `main`, and manual dispatch | Run mock D-Bus and real Plasma 5/6 shortcut tests. |

## Continuous integration (`ci.yml`)

Frontend, Rust, and Linux packaging jobs run in parallel on `ubuntu-22.04`. Installed-client smoke tests follow on Ubuntu 22.04 and 24.04. In-progress runs for the same ref are cancelled when a new commit is pushed.

**Frontend (check & build)** — uses Node 22.17 or later with npm caching:

- `npm ci`, `npm run check` (TS7), and `npm run check:ts6` in both frontends.
- `npm run test:frontend` at the root and `npm test` in `server/ui`.
- `npm run build` in both frontends. Each build also writes `Third-Party-Notices.txt` (see "Third-party notices" below); the job checks it and the banner comment in every emitted chunk.
- Checks that the manifests and Tauri bundle metadata declare the Unlicense, like `LICENSE`.

**Native clipboard (`clipboard.yml`)** — runs the display-dependent `native_clipboard` tests in `copywraith-server` with `--ignored`. Linux uses `xvfb-run`; macOS and Windows use the disposable runner's native clipboard. These tests cover the adapter, not the full desktop application.

**Rust (fmt, clippy, test)** — runs on the Rust `1.98.0` toolchain (with `rustfmt` and `clippy`), cargo build cache enabled:

- Installs Tauri's Linux system dependencies (`libwebkit2gtk-4.1-dev`, `build-essential`, `libxdo-dev`, `libssl-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, and others) — the desktop backend in `src-tauri` links against the system webview and GTK.
- Builds the frontend first (`npm ci && npm run build`) because `src-tauri` embeds it via `tauri::generate_context!`, so `build/` must exist before any cargo command.
- `cargo fmt --all --check` — formatting must be clean.
- `scripts/rust-notices.py --check` for every target the release ships (desktop, Android, server) — every linked crate needs its license text, and the workspace members must declare the Unlicense.
- `cargo clippy --workspace --all-targets -- -D warnings` — clippy warnings are treated as errors.
- `cargo test --workspace` — run the test suite.

**Linux bundle (deb, rpm, AppImage)** — builds the desktop bundles the release workflow ships, using the same `tauri-apps/tauri-action@v1` action, so packaging breakage surfaces on a pull request instead of at tag time:

- Installs the same Tauri system dependencies as the Rust job.
- `tauri build --bundles deb,rpm,appimage` (the action runs `npm run build` and the notices scripts first via `beforeBuildCommand`).
- `scripts/appimage-notices.py` adds the copyright files and exact source packages of the system libraries linuxdeploy copied into the AppImage, plus the AppImage runtime's notices.
- `scripts/check-linux-bundle.sh` — asserts the `.deb` installs `/usr/bin/copywraith`, ships a `copywraith.png` icon, execs `copywraith` from its desktop entry, and that the `.deb`, `.rpm` and AppImage ship the third-party notices (the `.rpm` is unpacked with `bsdtar` from `libarchive-tools`). The Ubuntu and KDE docs tell users to bind `copywraith --toggle` to a global shortcut, and the app writes `Icon=copywraith` into its autostart entry, so a renamed binary would silently break both. The binary name comes from `mainBinaryName` in `src-tauri/tauri.conf.json`.
- Uploads the `.deb`, `.rpm` and AppImage as a build artifact (7-day retention).

**Server Docker image** — builds `server/Dockerfile` like the release (without pushing) and checks the notices in `/usr/share/doc/copywraith-server/`.

**Linux rpm check and Flatpak** — `scripts/test-rpm.sh` installs the `linux-bundle` job's `.rpm` in clean Fedora and openSUSE Tumbleweed containers without recommended packages and checks every linked library. The job then repacks the `.deb` under flatpak's `/app` prefix via `scripts/build-flatpak.sh` (GNOME runtime; X11 socket, not Wayland, because clipboard capture / global shortcut / XTest paste are X11 protocols). `scripts/test-flatpak.sh` installs the bundle, starts it, and opens the window with a second start and `--toggle`. The job uploads `Copywraith-<version>-linux.flatpak` plus a `.sha256` (7-day retention). The release workflow does the same with the `.deb` and `.rpm` of the draft release, attaches the Flatpak, and publishes only when that worked. The sandbox cannot use `ydotool` or set GNOME's shortcuts; the README says what to do instead.

**Ubuntu client smoke** — installs the `.deb` on fresh Ubuntu 22.04 and 24.04 runners, then runs `scripts/smoke-linux-client.py` in isolated D-Bus/Xvfb/Openbox sessions. It checks startup, clipboard capture, single-instance commands, the X11 global shortcut, frontend Escape handling, search-and-paste, and plaintext restoration without duplicate history.

The release workflow also checks package contents and smoke-tests its actual release `.deb` before publication. These tests do not validate a physical GNOME Wayland session, tray rendering, or `/dev/uinput` keystroke injection.

### Running CI checks locally

```sh
# Frontend (popup) — from the repo root
npm ci
npm run check
npm run build

# Server UI
npm ci --prefix server/ui
npm run build --prefix server/ui

# Rust workspace (frontend build/ must exist first; see above)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

```sh
# Linux bundle (needs the Tauri system dependencies below)
npm ci
npm run tauri -- build --bundles deb,appimage
python3 scripts/appimage-notices.py appimage target/release/bundle/appimage/*.AppImage \
  --package copywraith --overrides licenses/appimage/appimage-notices.json
./scripts/check-linux-bundle.sh
```

On Linux you also need the Tauri system dependencies listed above before running the cargo commands.

### KDE shortcut tests

`kde.yml` uses Rust 1.98.0 on Ubuntu (Plasma 5) and Fedora (Plasma 6).
Both jobs run `scripts/test-kde.sh` for ignored mock-bus tests and
`scripts/test-kde-runtime.sh` for real key delivery, saved assignments,
daemon restart and notification focus. Scripts isolate D-Bus, XDG configuration
and Xvfb; they must not alter host shortcuts. This does not test native Wayland.
Cleanup timeout tests bound individual calls, not the entire application's exit.

### GNOME keybinding test

`cargo test --workspace` covers accelerator translation and `gsettings` parsing. CI separately enables the real `gsettings` round-trip — creating, updating, and removing GNOME custom keybindings — in a disposable configuration and D-Bus session. Keep it isolated locally too:

```sh
sudo apt install gnome-settings-daemon-common dconf-gsettings-backend dbus-x11
XDG_CONFIG_HOME=$(mktemp -d) COPYWRAITH_TEST_GSETTINGS=1 \
  dbus-run-session -- cargo test -p copywraith-tauri gnome_keybinding
```

## Releases (`release.yml`)

To cut a release:

```
git tag v1.2.3
git push origin v1.2.3
```

The tag must match `v*.*.*`. A tag containing `-` (e.g. `v1.2.3-rc.1`) is treated as a prerelease.

The workflow first runs CI (including Ubuntu runtime checks) and validates that the tag matches all manifests. It then fans out:

1. **Create draft release** — creates a draft GitHub Release named `Copywraith <tag>` with auto-generated notes. Every build job uploads into this draft.
2. **Desktop** (`tauri-action`, matrix, `fail-fast: false`) — builds bundles for:
   - macOS Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`) on `macos-latest`,
   - Linux on `ubuntu-22.04` (with Tauri system deps installed),
   - Windows on `windows-latest`.
3. **Android APK** — sets up JDK 17, the Android SDK, NDK `26.1.10909125`, and the four Android Rust targets, then runs `tauri android init` / `android build` to produce a universal APK. The APK is **signed only when an upload keystore is provided via secrets**; otherwise the unsigned release APK is attached and a warning is logged. The asset is named `copywraith-<tag>-android-universal.apk` (or `…-unsigned.apk`) and uploaded with `gh release upload`.
4. **Server Docker image** — builds `server/Dockerfile` and pushes to GHCR at `ghcr.io/<owner>/copywraith-server`, tagged with the semver `{{version}}`, `{{major}}.{{minor}}`, and `latest` (the `latest` tag is skipped for prereleases).
5. **Publish release** — once all build jobs succeed, the draft is flipped to published.

Every build job checks the third-party notices inside what it publishes before the draft can be published: the macOS `.app` and `.dmg`, the Windows installer resources, the deb, rpm and AppImage (the annotated AppImage replaces the one `tauri-action` uploaded), the APK (`scripts/add-android-notices.sh` adds the AboutLibraries plugin after `tauri android init`; `scripts/android_notices.py` checks the APK), and the server image before it is pushed.

### Third-party notices

Every artifact ships `Third-Party-Notices.txt` and `Rust-Licenses.html` (see the README's License section for where). `src-tauri/tauri.conf.json`'s `beforeBuildCommand` writes them into `build/` after the frontend build: `scripts/rust-notices.py` for the crates of the target being built and the toolchain's `COPYRIGHT-library.html`, then `scripts/third-party-notices.mjs` for the bundled npm packages and fonts. `tauri.windows.conf.json` and `tauri.android.conf.json` adjust the command per platform; `tauri.linux.conf.json` adds `npm run notices:deb`, which writes the Debian `copyright` file (DEP-5) for the deb and the AppImage with `scripts/deb-copyright.py` from `licenses/linux/copyright.json`. The generators fail on a component without license text; overrides live in `licenses/`.

**Signing/notarization caveats:** the **macOS bundles are unsigned and un-notarized by design** — `release.yml` deliberately does not pass any `APPLE_*` secrets to `tauri-action`. macOS will warn on first launch. Users approve the app under **System Settings → Privacy & Security → Open Anyway** (which appears for about an hour after the first blocked launch attempt), or clear the quarantine attribute. The older Control-click → Open bypass no longer works — Apple removed it in macOS Sequoia (15) — so don't document it; see [`README.mac.md`](README.mac.md) for the steps given to users.

This is not an oversight. `tauri-action` attempts code-signing whenever `APPLE_CERTIFICATE` is set, and a certificate it cannot import fails the build outright (`failed codesign application: failed to run command security import: failed to import keychain certificate`). That sank both macOS jobs on v0.2.0 and v0.3.0, and since `publish-release` requires the whole `build-desktop` matrix, both releases were left as drafts. Not passing the secrets makes the result independent of whatever happens to be in the secret store. To sign again, restore the `APPLE_*` environment entries on the "Build and upload Tauri bundles" step and verify the certificate imports (`security import`) before relying on it.

The Android APK is only properly signed when the keystore secrets are set — without them it is unsigned and suitable only for sideloading. The optional `TAURI_SIGNING_*` secrets enable Tauri updater signatures.

## Secrets

`GITHUB_TOKEN` is provided automatically (used to create the release and push to GHCR). Every secret below is **optional — release builds complete without them**, just unsigned.

| Secret | Enables |
| --- | --- |
| `TAURI_SIGNING_PRIVATE_KEY` | Tauri updater signing key. |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Password for the Tauri updater key. |
| `ANDROID_KEYSTORE_BASE64` | Android upload keystore (base64); without it the APK is unsigned. |
| `ANDROID_KEYSTORE_PASSWORD` | Keystore password. |
| `ANDROID_KEY_ALIAS` | Key alias within the keystore. |
| `ANDROID_KEY_PASSWORD` | Password for the signing key. |

The `APPLE_*` secrets are **not** read by any workflow — see the signing caveats above. Any that remain in the repository's secret store are inert; deleting them avoids the impression that macOS builds are signed.
