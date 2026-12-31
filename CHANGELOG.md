# Changelog

## 0.5.0 - 2026-12-31

Upgrade the server before the desktop and Android clients. The new typed clipboard identities are accepted by servers from this release on; an older server can still treat markup and file lists as their plain-text spelling.

### Added

- Restore deleted clips for 24 hours and undo a deletion; permanent deletion is still available. (#293)
- Export and import local history as a streaming JSONL file. Clips that look sensitive are left out, and imported clips stay on the device until you star them. (#327)
- Optional local history limits by age, entry count and size. They are off by default and never remove starred clips. Settings also shows local storage use and blob health. (#312, #322)
- Correct automatic sensitivity detection per clip on this device: mark a clip as sensitive or not sensitive. A sensitive clip needs a temporary reveal before it can be marked safe. (#335)
- Type-to-filter in the popup, search snippets with highlighted matches, and a one-character typo fallback for local search. (#280, #288, #309)
- End-to-end sync tests against the real server. (#275)
- Show why a shortcut could not be registered and record shortcuts with the pressed keys, including the number pad and function keys. (#331)
- On Windows, pasting a chosen entry now simulates Ctrl+V in the target application. (#319)
- On Android, shared files can be materialised and pasted on the desktop, Back closes open dialogs, failed share batches are reported and cleaned up, and controls have proper labels and 44px touch targets. Sync progress is labelled, and the Shizuku helper reports its status correctly. (#302, #314, #318, #320, #323, #324, #325)

### Changed

- Rich clipboard entries carry a typed identity for text, markup and file lists. Plain text and images keep their existing identities, and the server accepts legacy digests while clients upgrade. (#270)
- Long pulls resume from the last completed page instead of starting over. Clips the server refuses are remembered until they change, unreadable 2xx push replies keep entries queued, remote entries without content are skipped, and a slow push no longer blocks pulls. (#281, #296, #298, #299, #310)
- Sync keeps a star made on another device when a duplicate clip arrives, and imported clips do not overwrite server stars or timestamps. (#276, #327)
- Server blob writes are atomic, encryption maintenance records completion markers and cleans old plaintext remnants once after upgrading, and every authorized request uses its own key snapshot. Encrypted search streams rows and the entry count is cached. (#283, #287, #315)
- Entry creation validates content hashes, base64 and payload size; list pagination handles cursor formats and large offsets. (#317)
- Text that looks encrypted is stored and encrypted like any other text, and file clips return decrypted names. (#277, #329)
- Local blob writes are atomic and verify existing files, replacing corrupt or truncated blobs. (#285)
- Clipboard capture retries an empty or locked read, waits for late X11 private markers, and keeps plain text when a spreadsheet cell or office document also offers a bitmap. (#286, #289, #307, #332)
- Rich text extraction drops picture data and keeps letters with accents correct. (#274)
- Credentials are stripped from server URLs and sync diagnostics, and the popup WebView and its capabilities are restricted. (#282, #291)
- On Linux, the single-instance socket binds before startup and the fallback socket lives in a private 0700 directory with owner checks. Starting Copywraith from the application menu or without a command opens the popup, and automatic paste explains why it did not run. (#297, #304, #308, #334)
- On macOS, the popup no longer polls osascript while it has focus; plaintext paste fires after the shortcut keys are released. (#290, #292)
- The admin page has a phone layout with keyboard-accessible controls, reliable search, errors, deletes, downloads, lazy images and entry details, and clears the browser session before locking. (#284, #303, #311, #321, #326)
- The popup list has clear empty, filtered and failed states; Entry Preview fits small windows, and phone rows show more text. (#294, #300, #301)

### Fixed

- Sensitive-data detection recognises more password and secret formats across languages, including modern token prefixes, wallet recovery phrases and credential URLs, while ignoring ordinary file paths. (#295, #330)
- The server sends restrictive security headers with admin and API responses, including CSP, nosniff, frame and referrer protection, and safe download dispositions. (#278)
- Windows clips marked not to leave the device stay local and are not uploaded. (#313)
- Android honours the system sensitive-clipboard marker when capturing and pasting. (#306)
- Android focus changes no longer repeat a full sync, the page resolves the platform before mounting, and the clipboard helper uses its own package identity. (#316, #323, #328)
- File clip names decrypt correctly when rebuilding `file_list`, and entries from an older server upgrade stay compatible. (#270, #329)

### Security

- The popup WebView has a strict content security policy and no longer exposes unused clipboard, shortcut or Shizuku commands to the frontend. (#282)
- Server API and admin responses add CSP, `X-Content-Type-Options`, frame, referrer and download protections. (#278)
- Server encryption migration and blob writes are crash-safe, authorization pins each request to a key snapshot, and unlock request bodies are bounded. (#283, #287)
- Server payload and cursor validation rejects malformed hashes, base64 and oversized or invalid list requests. (#317)

Earlier history lives in the commit log and any GitHub releases.

## 0.4.1 - 2026-12-28

### Fixed

- The Android app builds again with version 9 of the Android build tools and
  keeps its list of open-source licenses. Because of these errors 0.4.0 was
  tagged but never published, so this release contains all of its changes.

## 0.4.0 - 2026-12-28

### Added

- A Flatpak for Linux, next to the `.deb`, the `.rpm` and the AppImage. The
  README lists what it cannot do. Every release now installs the `.rpm` on
  Fedora and openSUSE before it goes out.
- Pause clipboard capture for 5 minutes, 1 hour or until resumed from the
  status bar. A restart always resumes capture. (#161)
- Popup keyboard shortcuts: Mod+1 to Mod+9 paste a row, Mod+S stars,
  Mod+Y previews, Mod+Backspace deletes, Shift+Enter or Alt+Enter pastes as
  plain text, and Page Up/Down, Home and End move the selection. Mod is Cmd
  on macOS and Ctrl elsewhere. (#158)

### Changed

- The desktop popup moves to SvelteKit 3 and adapter-static 4, with the
  SvelteKit config in `vite.config.js` and `#lib` subpath imports. The desktop
  Node minimum is now 22.17.
- The Android app is laid out for a phone. It has a System 7 title bar,
  copied text uses the same 24px font as the desktop popup, and the type,
  age and action columns are only as wide as their contents, so the text
  column gets about 60% more room. Rows are 44px touch targets, a tap
  flashes the row instead of leaving it highlighted, and ages older than
  30 days read "5mo" or "2y". The keyboard's search key closes the
  keyboard instead of copying the first row.
- On Android the Entry Preview and Settings dialogs use the System 7 fonts
  at readable sizes. Preview's buttons are a 2x2 grid labelled Copy and
  Copy as Text, and Settings keeps Cancel and Save pinned below its
  scrolling form.
- Pasting sensitive history marks the clipboard confidential, limits macOS
  copies to this device, and clears the copy after 60 seconds if it still
  belongs to that write. macOS capture discards reads spanning clipboard
  changes. Desktop capture ignores its own writes without suppressing new
  copies from other apps.
- Content that a password manager marks as concealed, transient or
  auto-generated is no longer captured or synced. (#147)
- The sync status reports a rejected password or a server error instead of
  showing "online", and a push batch stops at the first rejected password.
  (#148)
- Sync starts at launch and checks for changes with a one-entry request, so
  an idle server no longer sends its newest 100 entries every 5 seconds.
  (#149)
- The server gzip-compresses API and admin UI responses, and the clients
  accept them. Images and file blobs are sent as they are. (#150)
- Starring responds immediately; the change syncs in the background. (#153)
- Changing the server URL makes the next sync re-read the new server's
  history instead of skipping entries older than the old server's cursor.
  (#154)
- Copying several files keeps all of them instead of storing only the first
  image. Linux file URIs with spaces or other escaped characters are decoded
  and pasted correctly. (#155)
- Sync deadlines scale with the size of each upload or download, so large
  images and files no longer fail after 30 seconds. (#157)
- Pasting as plain text keeps the copied indentation and trailing newlines.
  (#159)
- Sensitive entries show a mask that reveals the first and last four
  characters and one mask character per hidden character, so the value's
  length stays recognizable. Values too short to hide at least eight
  characters show mask characters alone.

### Fixed

- The AppImage starts on distributions with a recent Mesa, such as Fedora 45.
  An old Wayland library inside it left the window empty there.
- "Start at login" works in the AppImage. The saved entry pointed to a
  temporary folder that is gone after a restart.
- On an Android phone in dark mode the status bar clock and battery, and
  the navigation buttons, were drawn white on Copywraith's white window
  and could not be seen. They are now dark (the navigation buttons from
  Android 8 on; Android 7 has no dark navigation buttons and keeps its
  dark bar behind them).
- On Android, Entry Preview's buttons no longer run off the left edge of
  the screen, toasts no longer cover the status bar's Sync button, and
  the status bar's grey reaches the bottom edge under the gesture bar.
- On Android, reloading the list on every resume and sync no longer
  replaces it with "Loading clipboard..." and scrolls back to the top.
- `scripts/build.sh` stops with a clear message when Node is older than a
  package's `engines` range, instead of failing in vite with "Cannot find
  native binding", and reinstalls npm dependencies after a Node upgrade. A
  new `.nvmrc` selects Node 22; when nvm is installed the script switches to
  it automatically. Missing Android Rust targets are added with rustup, and
  `scripts/android-dev-bootstrap.sh` installs all four instead of only
  aarch64.
- `scripts/build.sh --install` for Android names the attached devices when it
  cannot choose one: several ready devices or an unknown `ANDROID_SERIAL` are
  listed with their models, and the command to rerun with `ANDROID_SERIAL` is
  printed.
- Server setup and password change reject passwords that cannot be sent in
  an HTTP header (non-ASCII, or a leading or trailing space), which
  previously locked every client out. (#152)
- Android no longer imports `file://` shares or shares from Copywraith's own
  providers, and a shared file's name is reduced to its final component.
  (#151)
- The server's text-flavor backfill runs once per database instead of on
  every start. (#156)
- The Docker build context no longer includes live server data, `.env`
  files, `node_modules` or build output. (#162)

### Dependencies

- argon2 0.6 on the server; Vite 8.3 and Vitest 5 for the admin UI; Vite 8.3
  and @types/node 26.6 for the popup; actions/setup-java 6.0.1. CI, releases
  and the Docker UI build stage use Node 22. (#163)
- @lkmc/system7-ui 0.3.0 for the popup and the admin UI. Dialog title bars
  keep their full height instead of being squashed when a dialog is taller
  than the window, and the shaded popup is 39px tall so the title bar is not
  clipped. Dialogs keep their 12px margin and Android toasts their position
  through the library's new safe-area and toast offset tokens.

Earlier history lives in the commit log and any GitHub releases.
