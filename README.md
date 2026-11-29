<div align="center">
  <img src="crates/app/ui/icon.svg" alt="alt2 icon" width="96" height="96" />
  <h1>alt2</h1>
  <p>
    <strong>Windows için çift Alt kısayoluyla açılan, yt-dlp tabanlı kompakt medya indirme yöneticisi.</strong><br />
    <sub>A compact, double-Alt triggered media download bar for Windows powered by yt-dlp.</sub>
  </p>
  <p>
    <img src="https://img.shields.io/badge/Platform-Windows-0078D6?style=flat-square&logo=windows" alt="Platform: Windows" />
    <img src="https://img.shields.io/badge/Rust-Stable%20(MSVC)-orange?style=flat-square&logo=rust" alt="Rust" />
    <img src="https://img.shields.io/badge/UI-Slint-2379F4?style=flat-square" alt="Slint UI" />
    <img src="https://img.shields.io/badge/Engine-yt--dlp%20%2B%20FFmpeg-red?style=flat-square" alt="yt-dlp" />
  </p>
  <p>
    <a href="#türkçe">Türkçe</a> · <a href="#english">English</a>
  </p>
</div>

---

## Türkçe

**alt2**, Windows için çift `Alt` tuşuyla açılan, medya bağlantılarını `yt-dlp` ile çözümleyip video ve ses indirmelerini yönetmeye yarayan kompakt bir masaüstü uygulamasıdır. İndirme sürerken küçük bir ilerleme çubuğuna küçülebilir; indirme geçmişi ve ayarlar sistem tepsisinden yönetilir.

### Özellikler

- **Hızlı Erişim:** Çift `Alt` ile açılan yüzer indirme çubuğu ve özelleştirilebilir genel kısayol.
- **Akıllı Bağlantı Çözümleme:** `yt-dlp` destekli medya bağlantılarında başlık, küçük resim ve mevcut kalite seçeneklerini anında listeleme.
- **Geniş Biçim Desteği:**
  - **Video:** `MP4`, `MKV`, `WEBM` (`144p` – `4320p` / `8K` kalite hedefleri)
  - **Ses:** `MP3`, `M4A`, `OPUS`, `FLAC`, `WAV` ve özelleştirilebilir ses kalitesi
- **Kuyruk Yönetimi:** Aynı anda en fazla 3 etkin indirme; kalanlar otomatik olarak kuyruğa alınır.
- **Kompakt Görünüm:** İndirme sürerken küçük ilerleme çubuğuna daralma; kısayolla yeniden genişletme.
- **Sistem Tepsisi Entegrasyonu:** Tepsi simgesinden indirme geçmişine, ayarlara ve çıkış seçeneğine hızlı erişim; tamamlanan dosyayı Dosya Gezgini'nde seçerek açma.
- **Çoklu Dil:** Sistem dilini otomatik algılayan Türkçe ve İngilizce arayüz.
- **Otomatik Araç Yönetimi:** Ayarlardan `yt-dlp` ve `FFmpeg` kurulumu/algılaması (`winget` ile) ve `yt-dlp` güncelleme denetimi.

### Platform ve Gereksinimler

| Bileşen | Açıklama |
| :--- | :--- |
| **İşletim Sistemi** | Windows (Windows API ve sistem tepsisi entegrasyonu) |
| **Rust Toolchain** | Rust stable (`rustup` ile MSVC toolchain) |
| **Derleme Araçları** | Visual Studio Build Tools (**Desktop development with C++**) ve Windows SDK |
| **Medya Motoru** | `yt-dlp` (zorunlu) ve `FFmpeg` (birleştirme / ses dönüştürme için) |
| **Paket Yöneticisi** | Ayarlardaki kurulum düğmeleri için `winget` (isteğe bağlı; araçlar `PATH`'e manuel eklenebilir) |

> GUI, araçları `PATH` ve bilinen WinGet kurulum konumlarında otomatik arar. CLI aracı `yt-dlp` komutunun `PATH` üzerinde bulunmasını bekler.

### Başlarken

PowerShell'i proje kök klasöründe açın:

```powershell
# Kaynak kodunu derle
cargo build --workspace

# Testleri çalıştır
cargo test --workspace

# Masaüstü uygulamasını başlat
cargo run -p alt2-app
```

### Kullanım

1. Uygulamayı başlatın ve varsayılan kısayol olarak `Alt` tuşuna hızlıca iki kez basın.
2. Panoda tanınan bir bağlantı varsa giriş alanı otomatik doldurulur; yoksa bağlantıyı yapıştırın.
3. `Enter`'a basın. Bağlantı `yt-dlp` ile çözümlenir ve kalite seçenekleri listelenir.
4. İstediğiniz seçeneğe tıklayın veya klavyeyle seçip `Enter`'a basın.
5. İndirme geçmişi penceresini açmak için sistem tepsisindeki **alt2** simgesine tıklayın (sağ tık menüsünde geçmiş, ayarlar ve çıkış yer alır).

> İndirme devam ederken barı kapatmak indirmeyi sonlandırmaz. `Esc` tuşu normal ekranda barı kapatır; kalite listesi veya çözümleme ekranındaysa giriş alanına döner.

### Ayarlar

Ayarlar `%APPDATA%\alt2\settings.json` dosyasında saklanır. Varsayılan indirme klasörü Windows kullanıcısının `Downloads` klasörüdür.

- İndirme klasörü ve genel kısayol tuşu
- Arayüz dili (Sistem dili, Türkçe, English)
- Varsayılan video biçimi ve kalitesi (En iyi kalite veya `144p`–`8K`)
- Ses biçimi, kalite hedefi, altyazılar, metadata ve thumbnail seçenekleri
- Gelişmiş `yt-dlp` argümanları (her satıra bir argüman)
- `yt-dlp` ve `FFmpeg` algılama, kurulum ve güncelleme denetimi

### Komut Satırı Prototipi (CLI)

```powershell
cargo run -p alt2-cli -- "https://www.youtube.com/watch?v=VIDEO_ID"
```

Argüman verilmezse bağlantı etkileşimli olarak sorulur. CLI şu anda GUI'deki tüm indirme özelliklerini sunmaz.

### Geliştirme ve Proje Yapısı

```powershell
# Biçim kontrolü
cargo fmt --all -- --check

# Tüm workspace testleri
cargo test --workspace

# Tüm crate'leri kontrol et
cargo check --workspace

# Release derlemesi (target\release\alt2-app.exe)
cargo build --release -p alt2-app
```

```text
crates/
  app/       Slint arayüzü, Windows tepsi/kısayol entegrasyonu ve uygulama akışı
  cli/       Etkileşimli komut satırı prototipi
  core/      Bağlantı sınıflandırma, yt-dlp sarmalayıcısı ve kalite seçenekleri
Cargo.toml   Workspace ve release profili
Cargo.lock   Sabitlenmiş bağımlılık sürümleri
```

### Bilinen Sınırlamalar

- Uygulama yalnızca Windows içindir.
- Torrent, Spotify ve doğrudan dosya indirme akışları sınıflandırılır ancak henüz tamamlanmamıştır.
- Oynatma listesi indirme desteği henüz yoktur.
- CLI, `yt-dlp`'yi `PATH` üzerinden bulmalıdır.

---

## English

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

### CLI Prototype

```powershell
cargo run -p alt2-cli -- "https://www.youtube.com/watch?v=VIDEO_ID"
```

### Settings & Build

- Settings are stored in `%APPDATA%\alt2\settings.json`. The default output folder is the user's `Downloads` directory.
- Build a release binary with:

```powershell
cargo build --release -p alt2-app
```

The release executable is created at `target\release\alt2-app.exe`.

### Known Limitations

- Windows only.
- Torrent, Spotify, and direct file download flows are classified in code but not yet implemented.
- Playlist downloading is not yet supported.
- The CLI requires `yt-dlp` to be available on `PATH`.
