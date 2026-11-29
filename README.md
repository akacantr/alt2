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

**alt2** is a Windows desktop app that opens with a double-`Alt` shortcut and uses `yt-dlp` to inspect media links and manage video/audio downloads. While downloads are running, the window can collapse to a compact progress view; history and settings are available from the system tray.

### Features

- **Quick Access:** Floating download bar triggered by double-`Alt`, with a customizable global shortcut.
- **Smart Link Inspection:** Displays title, thumbnail, and available quality options for `yt-dlp`-supported media links.
- **Format & Quality Support:**
  - **Video:** `MP4`, `MKV`, `WEBM` (`144p` – `4320p` / `8K` targets)
  - **Audio:** `MP3`, `M4A`, `OPUS`, `FLAC`, `WAV` with audio quality preferences
- **Queue Management:** Up to 3 concurrent downloads; additional items are queued automatically.
- **Compact Mode:** Collapses to a minimal progress bar during downloads; press the shortcut again to expand.
- **System Tray:** Access download history, settings, and exit from the tray icon; click a completed item to reveal it in File Explorer.
- **Bilingual UI:** English and Turkish interface with automatic system language detection.
- **Built-in Tool Management:** Separate `yt-dlp` and `FFmpeg` detection/installation via `winget`, plus `yt-dlp` update checks.

### Platform & Requirements

| Component | Details |
| :--- | :--- |
| **OS** | Windows (uses Windows APIs and system tray) |
| **Rust Toolchain** | Rust stable with MSVC toolchain via `rustup` |
| **Build Tools** | Visual Studio Build Tools (**Desktop development with C++**) and Windows SDK |
| **Media Engine** | `yt-dlp` (required) and `FFmpeg` (for merging / audio conversion) |
| **Package Manager** | `winget` for in-app install buttons (optional; tools can be added to `PATH` manually) |

> The GUI searches `PATH` and known WinGet install locations automatically. The CLI requires `yt-dlp` to be available on `PATH`.

### Getting Started

Open PowerShell in the workspace root:

```powershell
# Build the workspace
cargo build --workspace

# Run tests
cargo test --workspace

# Launch the desktop app
cargo run -p alt2-app
```

### Usage

1. Launch the app and press `Alt` twice quickly (default shortcut).
2. If a recognized link is in your clipboard, the input field is filled automatically; otherwise paste a link.
3. Press `Enter`. The link is inspected with `yt-dlp` and quality options are listed.
4. Click an option or select it with the keyboard and press `Enter`.
5. Click the **alt2** icon in the system tray to open download history (right-click for history, settings, and exit).

> Closing the bar while a download is running does not cancel it. Pressing `Esc` closes the bar on the main screen, or returns to the input field from the quality list.

### Settings

Settings are stored in `%APPDATA%\alt2\settings.json`. The default output folder is the user's `Downloads` directory.

- Output folder and global shortcut
- UI language (System default, English, Türkçe)
- Default video format and quality (Best available or `144p`–`8K`)
- Audio format, quality target, subtitles, metadata, and thumbnail options
- Advanced `yt-dlp` arguments (one argument per line)
- `yt-dlp` and `FFmpeg` detection, installation, and update checks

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
- Torrent, Spotify, and direct file download flows are classified in code but not yet implemented.
- Playlist downloading is not yet supported.
- The CLI requires `yt-dlp` to be available on `PATH`.
