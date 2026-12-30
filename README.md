# Copywraith

> [!IMPORTANT]
> LLM disclosure: This codebase was written with substantial help from large language models: AI coding agents working from the [`AGENTS.md`](AGENTS.md) brief in this repo.

Copywraith is a local-first clipboard manager with an optional sync server for durable, searchable clipboard history across devices.

**Latest release:** v<!-- version -->0.4.1<!-- /version --> · [Download](https://github.com/L-K-M/Copywraith/releases/latest)

It has three main pieces:

- [Server](server/README.md): Rust/Axum API, SQLite storage, encrypted blobs, and Svelte admin UI.
- [Mac app](README.mac.md): Tauri v2 + Svelte popup app with clipboard capture, search, hotkeys, and paste helpers.
- [Ubuntu/GNOME app](README.ubuntu.md): the same desktop app on the Ubuntu default session, with GNOME-registered global shortcuts, a system tray, and ydotool paste.
- [KDE/Linux app](README.kde.md): the same desktop app on KDE Plasma (Wayland-first) with a system tray, ydotool paste, KDE global shortcuts, and autostart.
- [Android app](README.android.md): Tauri mobile app with foreground clipboard capture, share-sheet import, and optional Shizuku listener.

On Windows, Copywraith cannot send the paste keystroke to an application that runs as administrator; the clip stays on the clipboard for Ctrl+V.

> [!IMPORTANT]
> LLM Disclosure: Much of this code base was written with the help of large language models — AI coding agents working from the [`AGENTS.md`](memory/AGENTS.md) brief in this repo.

## Important Security Note

Do not expose the Copywraith server directly to the Internet. It is intended for a trusted local network or secure VPN such as Tailscale or Netbird. The server is single-user and password-protected, but it does not implement rate limiting or brute-force protection.

## Install on Linux

The [latest release](https://github.com/L-K-M/Copywraith/releases/latest) has x86_64 packages:

- Debian, Ubuntu: `sudo apt install ./Copywraith_<version>_amd64.deb`
- Fedora: `sudo dnf install ./Copywraith-<version>-1.x86_64.rpm`
- openSUSE: `sudo zypper install --allow-unsigned-rpm ./Copywraith-<version>-1.x86_64.rpm`
- Flatpak: `flatpak install ./Copywraith-<version>-linux.flatpak`. It uses the GNOME runtime from [Flathub](https://flathub.org/setup). It cannot use `ydotool`, so you paste with Ctrl+V. On GNOME with Wayland it cannot register the keyboard shortcuts either: bind the commands that Settings shows.
- AppImage: make the file executable and run it.

The pages for [GNOME](README.ubuntu.md) and [KDE](README.kde.md) describe shortcuts and automatic paste.

## Quick Start

Install shared frontend dependencies from the repository root:

```bash
npm install
```

Run the server:

```bash
cargo run -p copywraith-server
```

Run the Mac desktop app:

```bash
npm run tauri dev
```

Optional repository checks:

```bash
cargo check --workspace
cargo test --workspace
npm run build
```

Build every target this host supports (artifacts stage into `dist/`; missing
toolchains are skipped unless the target is named explicitly):

```bash
scripts/build.sh              # frontend, server UI, server, desktop, Android, docker
scripts/build.sh --install    # also install: cargo install, deb/AppImage, adb, compose
scripts/build.sh --help       # target list and per-target prerequisites
```

## Repository Layout

```text
crates/copywraith-core/   Shared models, API types, hashing, and content helpers
server/                   Rust server, persistence, encryption, and admin UI
src-tauri/                Tauri Rust backend for desktop and mobile apps
src/                      Svelte popup frontend
scripts/                  Android setup helpers and server deployment scripts
```

## More Documentation

- [Architecture](ARCHITECTURE.md)
- [Implementation notes](IMPLEMENTATION.md)
- [Encryption design](ENCRYPTION.md)
- [API notes](API.md)
- [Sensitive data notes](SENSITIVE.md)

## License

Copywraith's own code is released under the [Unlicense](LICENSE). The builds
bundle third-party code that keeps its own licenses: the desktop and Android
apps bundle Tauri and other Rust crates, the Rust standard library, Svelte,
markdown-it and other npm packages, and the Geneva 9.1 and Sysfont fonts
(SIL Open Font License 1.1). The Windows app adds Microsoft's WebView2 loader;
the Android app adds AndroidX, Material Components, Kotlin, Jackson and Shizuku
libraries; the AppImage adds GTK, WebKitGTK, GLib and other Ubuntu system
libraries, many of them under the LGPL. The server image bundles the server's
Rust crates, the Rust standard library, and the admin UI's npm packages and
fonts. Their notices ship inside each artifact as `Third-Party-Notices.txt` and
`Rust-Licenses.html`:

- macOS: `Copywraith.app/Contents/Resources/`
- Linux packages: `/usr/share/doc/copywraith/` (Flatpak:
  `/app/share/doc/copywraith/`), next to a Debian `copyright` file in the deb,
  Flatpak and AppImage. The AppImage also carries each bundled system
  library's `copyright` file and `SOURCES.txt`, which names the exact Ubuntu
  source packages.
- Windows: the installation directory
- Desktop and Android apps: Settings > Open-Source Licenses
- Docker image: `/usr/share/doc/copywraith-server/`, with
  `Third-Party-Notices.txt` also served at the admin UI's root. System packages
  from the base image keep their notices in `/usr/share/doc/*/copyright`.

MPL-2.0 crates (option-ext, plus cssparser, selectors and dtoa-short on
Android) are used unmodified; the notices give the location of their source.
