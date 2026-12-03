use alt2_core::{DownloadCommand, DownloadControl, DownloadJob, QualityOption, YtDlp, YtDlpError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(label: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "alt2-ytdlp-process-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compile_fake_ytdlp(directory: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_ytdlp.rs");
    let executable = directory.join(if cfg!(windows) {
        "fake-ytdlp.exe"
    } else {
        "fake-ytdlp"
    });
    let output = Command::new("rustc")
        .args(["--edition=2021", "-O"])
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("run rustc to build fake yt-dlp");
    assert!(
        output.status.success(),
        "fake yt-dlp compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    executable
}

fn fake_client(directory: &Path) -> YtDlp {
    YtDlp::new(compile_fake_ytdlp(directory))
}

#[tokio::test]
async fn fake_ytdlp_enumerates_all_entries_and_downloads_them_as_independent_jobs() {
    let temp = TestDirectory::new("fanout");
    let yt = fake_client(temp.path());
    let entries = yt
        .playlist_entries("https://example.com/playlist")
        .await
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].index, 1);
    assert_eq!(entries[1].index, 2);
    assert_eq!(entries[0].id.as_deref(), Some("one"));
    assert_eq!(entries[1].id.as_deref(), Some("two"));

    let output = temp.path().join("downloads");
    tokio::fs::create_dir_all(&output).await.unwrap();
    let option = QualityOption {
        label: "Best".into(),
        args: Vec::new(),
    };
    let mut workers = tokio::task::JoinSet::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let client = yt.clone();
        let directory = output.clone();
        let selected = option.clone();
        workers.spawn(async move {
            let (_control, mut receiver) = DownloadControl::new();
            client
                .download_controlled(
                    &entry.url,
                    &directory,
                    &selected,
                    DownloadJob {
                        id: 9000 + index as u64,
                        is_playlist: false,
                    },
                    &mut receiver,
                    |_| {},
                )
                .await
        });
    }

    let mut paths = Vec::new();
    while let Some(result) = workers.join_next().await {
        paths.push(result.unwrap().unwrap());
    }
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    for path in paths {
        assert!(path.starts_with(&output));
        assert!(tokio::fs::metadata(path).await.unwrap().len() > 0);
    }
}

#[tokio::test]
async fn fake_ytdlp_rejects_an_empty_playlist_without_inventing_video_entries() {
    let temp = TestDirectory::new("empty-playlist");
    let mut yt = fake_client(temp.path());
    yt.extra_args.push("--fake-empty-playlist".into());
    let (_control, mut receiver) = DownloadControl::new();
    let result = yt
        .playlist_entries_controlled("https://example.com/empty-playlist", &mut receiver)
        .await;
    assert!(matches!(
        result,
        Err(YtDlpError::Failed(message)) if message.contains("no downloadable entries")
    ));
}

#[tokio::test]
async fn fake_ytdlp_pause_preserves_staging_and_resume_finishes_the_same_child_job() {
    let temp = TestDirectory::new("pause-resume");
    let mut yt = fake_client(temp.path());
    yt.extra_args.push("--fake-sleep-ms=5000".into());
    let output = temp.path().join("downloads");
    tokio::fs::create_dir_all(&output).await.unwrap();
    let option = QualityOption {
        label: "Best".into(),
        args: Vec::new(),
    };
    let (control, mut receiver) = DownloadControl::new();
    let client = yt.clone();
    let directory = output.clone();
    let selected = option.clone();
    let task = tokio::spawn(async move {
        client
            .download_controlled(
                "https://example.com/one",
                &directory,
                &selected,
                DownloadJob {
                    id: 9100,
                    is_playlist: false,
                },
                &mut receiver,
                |_| {},
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !output.join(".alt2-job-9100").join("partial.part").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fake child should create its partial staging file");
    control.command(DownloadCommand::Paused);
    assert!(matches!(task.await.unwrap(), Err(YtDlpError::Paused)));
    assert!(output.join(".alt2-job-9100").join("partial.part").exists());

    yt.extra_args.clear();
    let (_resume_control, mut resume_receiver) = DownloadControl::new();
    let path = yt
        .download_controlled(
            "https://example.com/one",
            &output,
            &option,
            DownloadJob {
                id: 9100,
                is_playlist: false,
            },
            &mut resume_receiver,
            |_| {},
        )
        .await
        .unwrap();
    assert!(path.exists());
    assert!(!output.join(".alt2-job-9100").exists());
}

#[tokio::test]
async fn fake_ytdlp_cancel_kills_child_and_removes_its_staging_directory() {
    let temp = TestDirectory::new("cancel");
    let mut yt = fake_client(temp.path());
    yt.extra_args.push("--fake-sleep-ms=5000".into());
    let output = temp.path().join("downloads");
    tokio::fs::create_dir_all(&output).await.unwrap();
    let option = QualityOption {
        label: "Best".into(),
        args: Vec::new(),
    };
    let (control, mut receiver) = DownloadControl::new();
    let client = yt.clone();
    let directory = output.clone();
    let task = tokio::spawn(async move {
        client
            .download_controlled(
                "https://example.com/two",
                &directory,
                &option,
                DownloadJob {
                    id: 9200,
                    is_playlist: false,
                },
                &mut receiver,
                |_| {},
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !output.join(".alt2-job-9200").join("partial.part").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fake child should create its partial staging file");
    control.command(DownloadCommand::Cancelled);
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("cancel must terminate the fake process promptly")
        .unwrap();
    assert!(matches!(result, Err(YtDlpError::Cancelled)));
    assert!(!output.join(".alt2-job-9200").exists());
}

#[tokio::test]
async fn fake_ytdlp_pause_terminates_playlist_enumeration_process() {
    let temp = TestDirectory::new("enumeration-pause");
    let mut yt = fake_client(temp.path());
    let pid_file = temp.path().join("enumeration.pid");
    yt.extra_args.extend([
        "--fake-enumeration-sleep-ms=5000".into(),
        format!("--fake-pid-file={}", pid_file.display()),
    ]);
    let (control, mut receiver) = DownloadControl::new();
    let task = tokio::spawn(async move {
        yt.playlist_entries_controlled("https://example.com/playlist", &mut receiver)
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !pid_file.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fake enumeration process should start");
    control.command(DownloadCommand::Paused);
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("pause must terminate playlist enumeration promptly")
        .unwrap();
    assert!(matches!(result, Err(YtDlpError::Paused)));
}
