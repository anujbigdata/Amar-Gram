# Amar Gram for Windows 11

A native Windows 11 desktop app for sending a folder of files to a Telegram group or
channel you own. Files are sent **as documents**, **one at a time**, in **natural order**
(1, 2, 3, 10 rather than 1, 10, 2, 3), with pause, resume, automatic recovery
from a dropped internet connection, and per-file progress.

## Download

Download the latest Windows x64 build from
[GitHub Releases](https://github.com/anujbigdata/Amar-Gram/releases):

### Installer (recommended)

1. Download `Amar-Gram-v<version>-windows-x64-setup.msi` and its `.sha256` file.
2. Verify the MSI in PowerShell:
   `Get-FileHash .\Amar-Gram-v<version>-windows-x64-setup.msi -Algorithm SHA256`
3. Run the MSI. It installs per-machine to `%ProgramFiles%\AmarGram` (an administrator
   prompt is expected), adds an **Amar Gram** Start Menu shortcut, and appears in
   Settings > Apps for repair or uninstall. Uninstalling removes the app but keeps your
   `%APPDATA%\AmarGram` profile (session, config, and queue).

### Portable

1. Download `Amar-Gram-v<version>-windows-x64-portable.zip` and its `.sha256` file.
2. Verify the zip in PowerShell:
   `Get-FileHash .\Amar-Gram-v<version>-windows-x64-portable.zip -Algorithm SHA256`
3. Extract the zip, open the `Amar-Gram-v<version>-windows-x64` folder, and run
   `amar-gram.exe`.

No installer is required for the portable option. The bundle contains the statically linked
x64 executable, `README.txt`, and `LICENSE`; app data is still stored in
`%APPDATA%\AmarGram`. Builds are not code-signed, so Windows SmartScreen may show a warning
on first launch.

Built with **100% pure Rust**:

| Layer | Technology |
| --- | --- |
| UI | `egui` / `eframe` 0.37, wgpu renderer |
| Telegram | `grammers-client` 0.12 (MTProto, no TDLib) |
| Runtime | Tokio |
| Media probe | pure-Rust `image`, `infer`, bounded ISO-BMFF header parser |
| Session storage | atomically-written DPAPI-encrypted JSON (no SQLite, no C toolchain) |

There is no WebView, no Tauri, no C/C++ dependency and no `unsafe` code
(`#![forbid(unsafe_code)]` in every crate).

## Build

Prerequisites: Windows 11 and Rust 1.95+ (edition 2024) with either the GNU or MSVC
toolchain. This build was verified with `stable-x86_64-pc-windows-gnu`.

```powershell
cargo build --release -p amar-gram
.\target\release\amar-gram.exe
```

The release profile uses thin LTO, one codegen unit and symbol stripping. The binary
links only against the system libraries used by wgpu/winit.

### Portable release package

Packaging requires the MSVC toolchain and reads the version from `Cargo.toml`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-portable.ps1
```

The script builds `x86_64-pc-windows-msvc` with the C runtime linked statically and
writes `Amar-Gram-v<version>-windows-x64-portable.zip` plus a `.sha256` checksum to
`dist/`. To publish a release, tag the matching version (for example `v0.1.0`) and
attach both generated files to the GitHub Release.

### MSI installer

Packaging the installer requires the WiX CLI (`winget install --id WiXToolset.WiXCLI -e`)
and reads the version from `Cargo.toml`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\packaging\installer\build-installer.ps1
```

The script builds the executable, stages it with `LICENSE`, `README.txt`, and
`amar-gram.ico`, and compiles `packaging/installer/AmarGram.wxs` into
`Amar-Gram-v<version>-windows-x64-setup.msi` plus a `.sha256` checksum in `dist/`. The MSI
installs per-machine to `%ProgramFiles%\AmarGram`; attach it to the GitHub Release
alongside the portable zip.

## First run

1. Create a Telegram application at <https://my.telegram.org/apps>.
2. Enter the **api_id** and **api_hash** in the login card.
3. Enter your phone number in international format (`+...`).
4. Enter the login code, then your 2FA password if one is configured.

The session is cached in `%APPDATA%\AmarGram\session.json`, so later launches
connect without asking for a code. The API credentials are saved in `config.json` in the
same folder. The upload queue is persisted in `queue.json` and restored on startup.

The session, config and queue files are **encrypted at rest** on Windows using Windows
DPAPI (`DataProtectionProvider` scoped to `"LOCAL=user"`), so they are bound to your
Windows user account and cannot be decrypted on another machine or by another local user.
Existing legacy plaintext files are automatically migrated to encrypted storage on load.
If the known-folder lookup fails, the app falls back to a per-user temporary directory
rather than the current working directory.

## Using it

- **Destinations** lists the groups, channels and communities visible to your account.
  The *Created* filter shows chats where your account is the creator. Search and the
  Groups/Channels filters narrow the list.
- Use **New** in the Destinations header to create a group or broadcast channel directly
  from the app. Enter a name and optional description; the engine creates it on Telegram,
  refreshes the list and selects it as the destination. Creation is disabled while an
  upload is running so a pause command is never delayed.
- Pick a destination, then **Add files** or **Add a folder**. Folders are scanned
  recursively; empty, oversized, unreadable, symbolic-link and junction entries are
  skipped, so a link placed in a folder cannot pull in files from outside it. A scan stops
  at the queue limit instead of walking an unlimited tree.
- Files are queued in natural order and delivered **strictly one at a time**. The worker
  never runs a second transfer, so ordering is deterministic.
- Use the queue header to **Start**, **Pause all** or **Resume**; each row has its own
  pause, retry, remove and reorder controls. Pausing cancels the in-flight transfer, and
  resuming restarts that file from the beginning (the high-level grammers uploader does
  not expose a resumable byte offset). Files already delivered are never re-sent.
- The destination and forum topic are locked while the queue is running. Pause all
  first if you need to switch, so the remaining files cannot silently go somewhere else.
- If the internet connection drops, the engine immediately cancels the active transfer,
  marks it **Waiting**, and pauses dispatch without reordering the queue. When
  connectivity returns it moves that item back to the front of the remaining work and
  retries the same file automatically. Manual **Pause all** disables this auto-resume,
  so a deliberate pause is never overridden by a reconnect.
- **Upload settings** changes the delivery mode (Document or Auto), caption, caption
  formatting (plain/HTML/Markdown) and silent delivery. Delivery is always serial.
- Forums expose their topics in the inspector. *General* is topic `1` and is sent without
  a reply header.
- Drag files or folders anywhere onto the window to add them.

### Ordering

`uploader-engine::sort_paths` compares names by runs of digits: a numeric run is compared
by value (leading zeroes ignored), text is compared case-insensitively, and the full path
breaks ties. The queue keeps that order when files are added, and the worker dispatches
from the front. Moving rows manually is allowed but never automatic.

### Delivery

Every item uses `InputMessage::file` by default, so Telegram stores it as a document with
the original filename and bytes. *Auto* mode lets Telegram process photos and videos while
all other files remain documents. Captions are applied on send; per-file captions can be
edited from the queue row.

## Architecture

```
apps/amar-gram      binary: Tokio runtime + eframe event loop
crates/uploader-ui          egui interface, theme, icons, widgets
crates/uploader-engine      Telegram client, auth state machine, queue worker, persistence
crates/uploader-media       pure-Rust file type/metadata probing
```

The UI never talks to Telegram directly. It sends typed `EngineCommand` values over an
unbounded channel and reads an `Arc<RwLock<EngineSnapshot>>`. The engine calls a repaint
callback after each state change, keeping the GUI responsive while uploads run on the
Tokio runtime. `uploader-engine` has no dependency on `egui`, `eframe` or `winit`.

### Pause and resume

Uploads use a `ProgressReader` that checks a cancellation flag between file chunks and
stops the stream promptly. Pausing cancels the in-flight request and moves the item to
`Paused`; resuming queues it again and the file is uploaded from the start. Flood waits are
surfaced as a `RateLimited` state with an automatic retry timestamp.

A background connectivity monitor probes several direct-IP endpoints every four seconds.
On loss it moves active items to `Waiting`, cancels their tokens and records
`auto_paused`; on recovery it restores them to `Pending` at their original queue
positions and restarts dispatch. Upload I/O errors are classified as network failures
rather than permanent Telegram rejections, so a cable pull never marks a file `Failed`.
The top bar, queue banner and footer all reflect the offline/auto-resume state.

### Session storage deviation

The specification allows a file-backed session when SQLite would add native build
dependencies. Grammers' default `sqlite-storage` feature pulls in bundled libsqlite3,
which requires a C compiler. This project uses `grammers-session` with
`default-features = false, features = ["serde"]` and a small pure-Rust `FileSession`
implementation instead. It stores the home DC, update state, cached peer access hashes
and the authorization key as DPAPI-encrypted JSON, writes atomically through a temporary
file, throttles saves to at most one every 750 ms, and quarantines corrupt files as
`session.json.corrupt` rather than failing to start. Signing out removes the session file
and both the temporary and quarantined copies. This is the only intentional deviation
from the SQLite path in the spec.

## Tests and checks

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

The engine tests cover natural ordering, session persistence, upload error classification
and small state helpers. The media crate tests its probing and thumbnail pipeline. The
release executable is smoke-tested by launching it and capturing the window. A live
disconnect/reconnect needs an authenticated Telegram session, so that path is covered by
code inspection and the network-error classification tests rather than an offline unit
test.

## Privacy

API credentials, the Telegram session and the queue stay in
`%APPDATA%\AmarGram` (or a per-user temporary folder if that location cannot be
resolved). Uploads go only to Telegram's MTProto endpoints. The connectivity monitor
opens short TCP connections to three fixed public addresses to detect an outage; it sends
no application data to them. Signing out removes the cached session and its temporary or
quarantined copies, and clears the queue; clearing the queue never deletes files from
disk.

Local state files are encrypted at rest with Windows DPAPI, scoped to your Windows
account, including the API hash, session authorization key and upload queue. The queue
also records which Telegram account created it, so a different account signing in after
a restart cannot inherit files queued by the previous account. Do not commit
`config.json`, `session.json` or `queue.json`; the repository root ignores those names.
