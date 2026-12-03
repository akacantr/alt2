<div align="center">
  <img src="crates/app/ui/icon.svg" alt="alt2 icon" width="96" height="96" />
  <h1>alt2</h1>
  <p>
    <strong>A compact, double-Alt triggered media download bar for Windows powered by yt-dlp.</strong>
  </p>
  <p>
    <img src="https://img.shields.io/badge/Platform-Windows-0078D6?style=flat-square&logo=windows" alt="Platform: Windows" />
    <img src="https://img.shields.io/badge/Rust-Stable%20(MSVC)-orange?style=flat-square&logo=rust" alt="Rust" />
    <img src="https://img.shields.io/badge/UI-Slint-2379F4?style=flat-square" alt="Slint UI" />
    <img src="https://img.shields.io/badge/Engine-yt--dlp%20%2B%20FFmpeg-red?style=flat-square" alt="yt-dlp" />
  </p>
</div>

---

**alt2** is a small Windows link-to-download app. Paste one URL into the floating bar (opened with a double-`Alt` shortcut), let alt2 inspect the available media or file, choose a source-provided quality/format, and save it to your download folder. It is intentionally not a general-purpose download manager.

### Features

- **Quick Access:** Floating download bar triggered by double-`Alt`, with a customizable global shortcut.
- **Smart Link Inspection:** Uses `yt-dlp`'s full JSON metadata (not flat playlist entries) to inspect titles, source/channel, thumbnails, and real formats. Playlist inspection is bounded to the first 30 entries while retaining the source's reported total count.
- **Source Coverage:** Prioritizes YouTube, X (Twitter), and Pinterest; also uses available `yt-dlp` extractors for TikTok, Instagram, Reddit, Facebook, Vimeo, Dailymotion, and other supported sites.
- **Source Quality:** Offers the best available video+audio streams and real resolution choices; separate streams are merged by FFmpeg without re-encoding. Audio-only extraction supports MP3, M4A, OPUS, FLAC, and WAV.
- **Direct Files:** Inspects HTTP/HTTPS file links before download and displays the server-provided filename, MIME type, size, and whether safe byte-range resume is confirmed. Uses `Content-Disposition` when available and safely sanitizes filenames. Interrupted transfers resume only with a matching validator and verified range; unverifiable range responses restart from byte zero rather than appending potentially corrupt data.
- **Multi-item Pages:** Enumerates playlists with lightweight flat metadata, then fetches real formats only for the first 30 entries (four probes at a time). Entries retain correctly matched titles, URLs, and quality options; playlists also retain an explicit whole-list choice and source-reported total count. If yt-dlp returns valid partial metadata alongside item errors, accessible entries remain selectable.
- **Format & Quality Support:**
  - **Video:** `MP4`, `MKV`, `WEBM` (`144p` – `4320p` / `8K` targets)
  - **Audio:** `MP3`, `M4A`, `OPUS`, `FLAC`, `WAV` with audio quality preferences
- **Compact Progress:** Shows download progress, speed, completion, pause/resume, and cancellation in the existing small bar.
- **Lightweight Queue:** Choose 1–5 simultaneous video jobs and an optional per-video (per child download) speed cap (unlimited, 256 KiB/s, 512 KiB/s, 1/2/5 MiB/s). A playlist's aggregate throughput can reach the per-video cap multiplied by its active child count; concurrency remains globally shared with normal video jobs. Completed outputs are checkpointed, and recent published files are reconciled on recovery to reduce duplicate downloads after an interrupted checkpoint.
- **Download History:** Search by title, URL, or failure; filter active/completed/failed items; open completed files in Explorer; retry or re-download; and copy source URLs.
- **Personalization:** Dark/light appearance, language, and one persistent global shortcut configurable by clicking a standard 104-key keyboard illustration or capturing a physical key combination. Existing tray and mini-bar behavior is retained.
- **Optional Sound:** Independently enable a small Windows system sound for successful and failed downloads; disabled by default.
- **Clipboard Assist:** A supported URL copied within the last five seconds is automatically inspected when the bar opens. If alt2 was not running at copy time, Windows clipboard history is checked for that exact URL and its timestamp; this cold-start path requires Windows clipboard history to be enabled. If history is unavailable or disabled, the existing manual Enter workflow is preserved. Clipboard contents are not persisted by alt2.
- **System Tray:** Access download history, settings, and exit from the tray icon; click a completed item to reveal it in File Explorer.
- **Windows Startup:** Optionally start Alt2 when the current Windows user signs in. This is off by default and uses a per-user Run entry; no administrator permission is required.
- **App Updates:** Check the latest stable Alt2 release on GitHub from Settings, or opt into a background check at app launch. The check only reports the available version and release page; it never downloads or installs an update.
- **Bilingual UI:** English and Turkish interface with automatic system language detection.
- **Built-in Tool Management:** A consolidated Dependencies & Updates section detects `yt-dlp`, Deno, an existing Node.js runtime, and `FFmpeg`. Alt2 can install or update `yt-dlp`, Deno, and `FFmpeg` directly in its per-user folder; an existing Node.js installation is detected but not managed. WinGet is not required and no administrator permission or system PATH change is needed.

### Platform & Requirements

| Component | Details |
| :--- | :--- |
| **OS** | Windows (uses Windows APIs and system tray) |
| **Rust Toolchain** | Rust stable with MSVC toolchain via `rustup` |
| **Build Tools** | Visual Studio Build Tools (**Desktop development with C++**) and Windows SDK |
| **Media Engine** | `yt-dlp` (required); `Deno` (recommended) or `Node.js` for current YouTube JavaScript challenges; `FFmpeg` for separate-stream merging and audio conversion |
| **Package Manager** | None required. Alt2 downloads supported Windows binaries directly; WinGet remains optional for users who prefer managing tools themselves. |

> The GUI searches Alt2's private `%LOCALAPPDATA%\alt2\bin` folder, `PATH`, and known package-manager locations automatically. `yt-dlp` should be kept up to date; extractor support and access rules change as source sites change.
>
> Current YouTube extraction needs a supported JavaScript runtime for complete format discovery. alt2 prefers an explicitly detected Deno runtime (or yt-dlp's normal Node.js discovery) and enables yt-dlp's official EJS challenge component from GitHub. The Settings screen can download and install Deno, yt-dlp, and FFmpeg directly; nothing is installed without clicking its Install or Update action. All three downloads are checked against publisher-provided SHA-256 checksums before extraction or activation. ZIP entries are validated before extraction, and FFmpeg/FFprobe are replaced as one rollback-capable pair.

### Getting Started

Download the latest portable Windows x64 executable from [GitHub Releases](https://github.com/akacantr/alt2/releases/latest). No installer is required. The matching `.sha256` file is published alongside the executable for integrity verification.

To verify the downloaded file in PowerShell, run `Get-FileHash .\alt2-vX.Y.Z-windows-x64.exe -Algorithm SHA256` and compare the result with the published checksum.

To build from source, open PowerShell in the workspace root:

```powershell
# Build the workspace
cargo build --workspace

# Run tests
cargo test --workspace

# Launch the desktop app
cargo run -p alt2-app
```

### Usage

1. Launch the downloaded `alt2-vX.Y.Z-windows-x64.exe` (or build `target\release\alt2-app.exe` from source) and press `Alt` twice quickly (default shortcut). A second launch exits quietly; only one tray icon and global shortcut listener are kept per Windows session.
2. If a recognized link was copied within the last five seconds, opening the bar starts inspection automatically. When alt2 was not running at copy time, this uses Windows clipboard history (if enabled) to verify the exact URL and copy timestamp. If history is unavailable, the recognized clipboard link fills the input and Enter is required; you can also paste a link manually.
3. Press `Enter`. alt2 inspects the page or direct file and lists available media/quality choices.
4. For pages with multiple media entries, choose the intended item and its quality; for a playlist, choose an individual entry or the whole list.
5. Click an option or select it with the keyboard and press `Enter` to download.
6. Downloads are saved to the configured folder. The compact bar shows progress and provides pause/resume/cancel controls; history and settings remain available from the system tray.

> Closing the bar while a download is running does not cancel it. Pressing `Esc` closes the bar on the main screen, or returns to the input field from the quality list.

### Settings

Settings are stored in `%APPDATA%\alt2\settings.json`. The default output folder is the user's `Downloads` directory. A portable release EXE does not bundle yt-dlp, Deno/Node, or FFmpeg; install missing tools from Settings when a workflow needs them. Alt2 stores directly installed dependencies in `%LOCALAPPDATA%\alt2\bin`, without administrator permission or modifying the system PATH. Direct HTTP/HTTPS file downloads do not require yt-dlp.

Windows sign-in startup is opt-in and stored per user. If the portable EXE is moved while startup is enabled, launch it once from its new location so Alt2 can update its startup path; disable the option before deleting the executable.

Diagnostic logs are written to `%LOCALAPPDATA%\alt2\logs\alt2.log` (with one rotated backup). URL query strings are redacted before logging.

- Output folder and global shortcut
- Simultaneous download count, per-video/per-download speed cap, optional success/failure sounds
- Dark/light theme
- Optional Windows sign-in startup and optional Alt2 update check on launch (both off by default)
- UI language (System default, English, Türkçe)
- Default video format and quality (Best available or `144p`–`8K`)
- Audio format, quality target, subtitles, metadata, and thumbnail options
- Advanced `yt-dlp` arguments (one argument per line)
- Consolidated Dependencies & Updates section: `yt-dlp`, Deno/Node.js runtime, and FFmpeg detection; publisher-based update checks and direct per-user install/update without WinGet; GitHub stable-release checks for Alt2 (no automatic app installation)

### CLI Prototype

```powershell
cargo run -p alt2-cli -- "https://www.youtube.com/watch?v=VIDEO_ID"
```

If no argument is provided, the CLI prompts for a link interactively. The CLI does not currently expose all GUI download features.

### Development & Project Structure

```powershell
# Format check
cargo fmt --all -- --check

# Run all workspace tests
cargo test --workspace

# Check all crates
cargo check --workspace

# Build release binary (target\release\alt2-app.exe)
cargo build --release -p alt2-app
```

```text
crates/
  app/       Slint UI, Windows tray/hotkey integration, and app workflow
  cli/       Interactive command-line prototype
  core/      Link classification, yt-dlp wrapper, and quality options
Cargo.toml   Workspace configuration and release profile
Cargo.lock   Locked dependency versions
```

### Known Limitations

- Windows only.
- Platform extraction depends on the current `yt-dlp` extractor and each site's availability, region, account, and authentication rules. If a site requires login, users may configure their own cookies through the advanced `yt-dlp` arguments.
- DRM-protected streams and access controls are not bypassed. Only media the current account/session can access and that the source exposes for download can be processed.
- FFmpeg is required when the selected media has separate audio/video streams or a requested audio conversion; without it those operations can fail with a clear tool error.
- On Windows, yt-dlp and its FFmpeg descendants are placed in a kill-on-close process job so cancelling a download also terminates its child processes.
- The CLI requires `yt-dlp` to be available on `PATH`.
