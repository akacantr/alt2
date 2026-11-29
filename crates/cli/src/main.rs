use dlbar_core::{classify, quality_options, LinkKind, YtDlp};
use std::io::{self, Write};
use std::path::PathBuf;

fn read_line(prompt: &str) -> String {
    print!("{prompt}");
    io::stdout().flush().ok();
    let mut s = String::new();
    io::stdin().read_line(&mut s).ok();
    s.trim().to_string()
}

fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Downloads"))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = std::env::args()
        .nth(1)
        .unwrap_or_else(|| read_line("Link: "));

    let Some(kind) = classify(&input) else {
        println!("Bu bir link gibi görünmüyor.");
        return Ok(());
    };
    println!("Algılanan tür: {kind:?}");

    match kind {
        LinkKind::Magnet | LinkKind::TorrentFile => {
            println!("-> sonraki adım: qBittorrent'e aktarılacak");
        }
        LinkKind::Spotify(k) => {
            println!("-> sonraki adım: Spotify ({k:?}) akışı");
        }
        LinkKind::DirectFile => {
            println!("-> sonraki adım: doğrudan dosya indirici");
        }
        LinkKind::Media => {
            let yt = YtDlp::default();
            println!("yt-dlp ile bilgi alınıyor...");
            let info = match yt.probe(&input).await {
                Ok(i) => i,
                Err(e) => {
                    println!("Bu link çözümlenemedi: {e}");
                    return Ok(());
                }
            };
            println!(
                "Başlık: {}",
                info.title.as_deref().unwrap_or("(başlık yok)")
            );
            if info.is_playlist() {
                println!(
                    "Bu bir oynatma listesi ({} öğe). Liste desteği sonraki adımda.",
                    info.entries.len()
                );
                return Ok(());
            }

            let opts = quality_options(&info);
            for (i, o) in opts.iter().enumerate() {
                println!("  [{}] {}", i + 1, o.label);
            }
            let choice: usize = read_line("Seçim (Enter = 1): ").parse().unwrap_or(1);
            let opt = opts.get(choice.saturating_sub(1)).unwrap_or(&opts[0]);

            let dir = downloads_dir();
            println!("İndiriliyor -> {}", dir.display());
            yt.download(&input, &dir, opt, |p| {
                print!("\r{:5.1}%  {}  ETA {}      ", p.percent, p.speed, p.eta);
                io::stdout().flush().ok();
            })
            .await?;
            println!("\nTamamlandı.");
        }
    }
    Ok(())
}
