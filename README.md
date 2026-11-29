# DLBar

**DLBar**, Windows için çift Alt ile açılan, bağlantıları yt-dlp ile çözümleyip video ve ses indirmelerini yönetmeye yarayan kompakt bir masaüstü uygulamasıdır. Uygulama, indirme sürerken küçük bir ilerleme çubuğuna küçülebilir; geçmiş ve ayarlar sistem tepsisinden açılır.

[English](#english)

## Özellikler

- Çift Alt ile açılan yüzer indirme çubuğu ve kullanıcı tarafından değiştirilebilen genel kısayol.
- yt-dlp destekli medya bağlantılarında başlık ve mevcut kalite seçeneklerini gösterme.
- MP4, MKV ve WEBM video biçimleri; 144p–4320p (8K) kalite hedefleri.
- MP3, M4A, OPUS, FLAC ve WAV ses biçimleri ile ses kalitesi tercihleri.
- Aynı anda en fazla üç etkin indirme; indirmeler kuyruğa alınır.
- İlerleme, hız, kalan süre ve desteklenen sayfalarda video küçük resmi.
- Tamamlanmış indirmeye tıklayarak dosyayı Dosya Gezgini'nde seçme.
- İndirme sürerken kompakt görünüm; çubuğu yeniden açınca devam eden işlemleri görüntüleme.
- Sistem tepsisinden indirme geçmişine, ayarlara ve çıkış seçeneğine erişim.
- Türkçe ve İngilizce arayüz; bilgisayar dilini otomatik algılama seçeneği.
- Ayarlardan yt-dlp ve FFmpeg'i ayrı algılama/yükleme (WinGet kullanır).
- İndirme klasörü, varsayılan biçim/kalite, ses tercihleri, altyazı, metadata ve gelişmiş yt-dlp argümanları.

## Platform ve gereksinimler

- Windows (uygulama Windows API'lerini ve sistem tepsisini kullanır).
- Rust stable ve `rustup` ile kurulan MSVC toolchain.
- MSVC toolchain için Visual Studio Build Tools'un **Desktop development with C++** bileşenleri ve Windows SDK.
- Video/ses bağlantıları için `yt-dlp`. Birleştirme ve ses dönüştürme işlemleri için FFmpeg gerekebilir.
- Ayarlardaki motor yükleme düğmeleri için Windows Package Manager (`winget`). `winget` yoksa araçlar ayrı kurulup `PATH`'e eklenebilir.

GUI, araçları `PATH` ve bilinen WinGet kurulum konumlarında arar. CLI aracı `yt-dlp` komutunun `PATH` üzerinden erişilebilir olmasını bekler. Uygulamadaki yt-dlp yükleme düğmesi bağımlılıkları otomatik kurmaz; FFmpeg için ayrı düğme bulunur.

## Başlarken

PowerShell'i workspace kök klasöründe açın:

```powershell
# Kaynak kodunu derle
cargo build --workspace

# Testleri çalıştır
cargo test --workspace

# Masaüstü uygulamasını başlat
cargo run -p dlbar-app
```

### GUI kullanımı

1. Uygulamayı başlatın. Varsayılan kısayol olarak Alt tuşuna hızlıca iki kez basın.
2. Panoda tanınan bir bağlantı varsa giriş alanı otomatik doldurulur; yoksa bağlantıyı yapıştırın.
3. Enter'a basın. Video/ses bağlantısı yt-dlp ile çözümlenir ve kalite seçenekleri görüntülenir.
4. İstediğiniz seçeneğe tıklayın veya klavyeyle seçip Enter'a basın.
5. İndirme geçmişi penceresi sistem tepsisindeki DLBar simgesine tıklayarak açılır. Tepsi simgesinin sağ tık menüsünde geçmiş, ayarlar ve çıkış seçenekleri vardır.

İndirme devam ederken bar kompakt görünüme geçebilir. Kısayola yeniden basarak barı genişletin; barı kapatmak devam eden indirmeyi sonlandırmaz. Esc, normal giriş/sonuç ekranında barı kapatır; kalite listesi veya çözümleme ekranındaysa giriş alanına döner.

### Ayarlar

Ayarlar penceresinden şunlar yapılandırılabilir:

- İndirme klasörü ve genel kısayol.
- Arayüz dili: sistem dili, Türkçe veya İngilizce.
- Varsayılan video biçimi ve kalitesi; en iyi kalite veya 144p–8K hedefleri.
- Ses biçimi, kalite hedefi, altyazılar, metadata ve thumbnail seçenekleri.
- Gelişmiş yt-dlp argümanları (her satıra bir argüman).
- yt-dlp ve FFmpeg algılama/kurulumu; yt-dlp güncelleme denetimi.

Ayarlar `%APPDATA%\DLBar\settings.json` içinde saklanır. Varsayılan indirme klasörü Windows kullanıcısının `Downloads` klasörüdür.

### Komut satırı prototipi

CLI, medya bağlantılarını yt-dlp ile çözümleyip kalite seçimi sunar:

```powershell
cargo run -p dlbar-cli -- "https://www.youtube.com/watch?v=VIDEO_ID"
```

Argüman verilmezse bağlantı etkileşimli olarak sorulur. CLI şu anda GUI'deki tüm indirme özelliklerini sunmaz. Torrent, Spotify, doğrudan dosya ve oynatma listesi akışları projede sınıflandırılır ancak indirme desteği henüz tamamlanmamıştır.

## Geliştirme

```powershell
# Biçim kontrolü
cargo fmt --all -- --check

# Tüm workspace testleri
cargo test --workspace

# Tüm crate'leri kontrol et
cargo check --workspace

# Optimizasyonlu Windows uygulaması
cargo build --release -p dlbar-app
```

Release çalıştırılabilir dosyası `target\release\dlbar-app.exe` altında oluşur. `target` derleme çıktısıdır; Git'e eklenmemelidir. Cargo workspace uygulama odaklı olduğundan `Cargo.lock` sürüm kontrolünde tutulmalıdır.

### GitHub'a yükleme

1. GitHub'da boş bir repository oluşturun (README, `.gitignore` veya lisans dosyalarını GitHub'da ayrıca oluşturmayın; bu klasörde zaten README ve `.gitignore` bulunuyor).
2. Bu klasörün kökünde PowerShell açıp GitHub repository adresini kendi adresinizle değiştirerek çalıştırın:

```powershell
git init
git add .
git commit -m "Initial project upload"
git branch -M main
git remote add origin https://github.com/USERNAME/REPOSITORY.git
git push -u origin main
```

`.gitignore`, `target` ve yerel dosyaların eklenmesini engeller. `Cargo.lock` ise uygulama workspace'i için repository'de tutulur.

### Proje yapısı

```text
crates/
  app/       Slint arayüzü, Windows tepsi/kısayol entegrasyonu ve uygulama akışı
  cli/       Etkileşimli komut satırı prototipi
  core/      Bağlantı sınıflandırma, yt-dlp sarmalayıcısı ve kalite seçenekleri
Cargo.toml   Workspace ve release profili
Cargo.lock   Sabitlenmiş bağımlılık sürümleri
```

## Bilinen sınırlamalar

- Uygulama Windows'a özeldir.
- Torrent, Spotify ve doğrudan dosya indirme akışları henüz tamamlanmamıştır.
- Oynatma listesi indirme desteği henüz yoktur.
- CLI, GUI'den ayrı olarak yt-dlp'yi `PATH` üzerinden bulmalıdır.

## Lisans

Bu klasörde henüz bir `LICENSE` dosyası bulunmuyor. Herkese açık yayımlamadan önce tercih edilen lisansı ekleyin; lisans eklenene kadar başkalarının kodu kullanma ve dağıtma hakları açıkça tanımlanmış değildir.

---

## English

**DLBar** is a Windows desktop app that opens with a double-Alt shortcut and uses yt-dlp to inspect media links and manage video/audio downloads. While downloads are running, the window can collapse to a compact progress view; history and settings are available from the system tray.

### Features

- Floating download bar with a configurable global shortcut.
- Resolve yt-dlp-supported media links and display available quality choices.
- MP4, MKV, and WEBM video containers; quality targets from 144p to 4320p (8K).
- MP3, M4A, OPUS, FLAC, and WAV audio formats and quality preferences.
- Up to three active downloads; additional work is queued.
- Progress, speed, ETA, and thumbnails where available.
- Click a completed download to select its file in File Explorer.
- Compact mode during downloads; reopen the bar to view active work.
- System-tray access to download history, settings, and exit.
- Turkish and English UI with automatic system-language detection.
- Separate yt-dlp and FFmpeg detection/installation controls powered by WinGet.
- Configurable output folder, defaults, subtitles, metadata, and advanced yt-dlp arguments.

### Requirements

- Windows; the desktop app uses Windows APIs and the system tray.
- Stable Rust with the MSVC toolchain installed through `rustup`.
- Visual Studio Build Tools with **Desktop development with C++** and a Windows SDK.
- `yt-dlp` for media downloads. FFmpeg may be needed for merging formats and audio conversion.
- Windows Package Manager (`winget`) for the in-app engine installers. Alternatively, install the tools separately and add them to `PATH`.

The GUI searches `PATH` and known WinGet installation locations. The CLI expects `yt-dlp` to be available through `PATH`. The in-app yt-dlp installer does not install its package dependencies; FFmpeg has its own installer button.

### Build and run

Run these commands from the workspace root in PowerShell:

```powershell
cargo build --workspace
cargo test --workspace
cargo run -p dlbar-app
```

Press Alt twice quickly to open the bar. If the clipboard contains a recognized link, it is filled in automatically. Press Enter to resolve a media link, then choose a format and quality. Click the tray icon to open download history; right-click it for history, settings, and exit.

Settings are stored in `%APPDATA%\DLBar\settings.json`. The default output folder is the current Windows user's `Downloads` directory.

Run the CLI prototype with:

```powershell
cargo run -p dlbar-cli -- "https://www.youtube.com/watch?v=VIDEO_ID"
```

### Development commands

```powershell
cargo fmt --all -- --check
cargo test --workspace
cargo check --workspace
cargo build --release -p dlbar-app
```

The release executable is created at `target\release\dlbar-app.exe`. Do not commit the generated `target` directory. Keep `Cargo.lock` under version control for this application workspace.

### Publish to GitHub

1. Create an empty GitHub repository. Do not generate another README, `.gitignore`, or license file on GitHub; this folder already contains a README and `.gitignore`.
2. Open PowerShell in this folder and replace the remote URL with your repository URL:

```powershell
git init
git add .
git commit -m "Initial project upload"
git branch -M main
git remote add origin https://github.com/USERNAME/REPOSITORY.git
git push -u origin main
```

The `.gitignore` excludes `target` and local files. Keep `Cargo.lock` in the repository.

### Workspace layout

- `crates/app`: Slint UI, Windows tray/shortcut integration, and desktop application.
- `crates/cli`: interactive command-line prototype.
- `crates/core`: link classification, yt-dlp wrapper, and quality-option generation.

### Limitations and license

The app currently targets Windows. Torrent, Spotify, direct-file, and playlist download flows are not implemented yet; those link types may be recognized but are not downloaded. The CLI requires yt-dlp on `PATH`.

There is no `LICENSE` file yet. Add the license you choose before publishing if you want to grant others explicit rights to use, modify, or distribute the project.
