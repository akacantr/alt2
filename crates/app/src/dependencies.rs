use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const MAX_YTDLP_BYTES: u64 = 40 * 1024 * 1024;
const MAX_DENO_ZIP_BYTES: u64 = 80 * 1024 * 1024;
const MAX_FFMPEG_ZIP_BYTES: u64 = 140 * 1024 * 1024;

#[derive(serde::Deserialize)]
struct GithubRelease {
    assets: Vec<GithubAsset>,
}

#[derive(serde::Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

pub(super) async fn install(kind: &str) -> Result<(), String> {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is not available".to_string())?;
    let root = local.join("alt2");
    let bin = root.join("bin");
    let staging = root.join("dependencies").join(format!("{}-staging", kind));
    tokio::fs::create_dir_all(&bin)
        .await
        .map_err(|error| format!("Could not create user install folder: {error}"))?;
    if tokio::fs::metadata(&staging).await.is_ok() {
        tokio::fs::remove_dir_all(&staging)
            .await
            .map_err(|error| format!("Could not clear previous staging data: {error}"))?;
    }
    tokio::fs::create_dir_all(&staging)
        .await
        .map_err(|error| error.to_string())?;

    let result = match kind {
        "yt-dlp" => install_ytdlp(&staging, &bin).await,
        "deno" => install_deno(&staging, &bin).await,
        "ffmpeg" => install_ffmpeg(&staging, &bin).await,
        _ => Err("Unknown dependency".to_string()),
    };
    let _ = tokio::fs::remove_dir_all(&staging).await;
    result
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("Alt2-Dependency-Manager/0.1.5")
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let host = attempt.url().host_str().unwrap_or_default();
            if attempt.previous().len() >= 5 {
                attempt.stop()
            } else if matches!(
                host,
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "www.gyan.dev"
                    | "gyan.dev"
            ) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|error| error.to_string())
}

async fn github_release(repository: &str) -> Result<GithubRelease, String> {
    client()?
        .get(format!(
            "https://api.github.com/repos/{repository}/releases/latest"
        ))
        .send()
        .await
        .map_err(|error| format!("Could not query {repository} releases: {error}"))?
        .error_for_status()
        .map_err(|error| error.to_string())?
        .json()
        .await
        .map_err(|error| format!("Invalid release metadata: {error}"))
}

fn approved_https_url(url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    if parsed.scheme() != "https"
        || !matches!(
            parsed.host_str(),
            Some(
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "www.gyan.dev"
                    | "gyan.dev"
            )
        )
    {
        return Err("The URL is not from an approved HTTPS host".to_string());
    }
    Ok(parsed)
}

async fn download(url: &str, path: &Path, maximum: u64) -> Result<(), String> {
    let parsed = approved_https_url(url)?;
    let mut response = client()?
        .get(parsed)
        .send()
        .await
        .map_err(|error| format!("Download failed: {error}"))?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    if response
        .content_length()
        .is_some_and(|length| length > maximum)
    {
        return Err("The dependency archive exceeds the permitted size".to_string());
    }
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|error| error.to_string())?;
    let mut written = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        written = written.saturating_add(chunk.len() as u64);
        if written > maximum {
            drop(file);
            let _ = tokio::fs::remove_file(path).await;
            return Err("The dependency download exceeded the permitted size".to_string());
        }
        file.write_all(&chunk)
            .await
            .map_err(|error| error.to_string())?;
    }
    file.flush().await.map_err(|error| error.to_string())?;
    if written == 0 {
        return Err("The dependency download was empty".to_string());
    }
    Ok(())
}

async fn verify_sha256(file: &Path, expected: &str) -> Result<(), String> {
    let output = Command::new("certutil.exe")
        .args(["-hashfile"])
        .arg(file)
        .arg("SHA256")
        .creation_flags(0x0800_0000)
        .output()
        .await
        .map_err(|error| format!("Could not verify SHA-256: {error}"))?;
    if !output.status.success() {
        return Err("Windows could not calculate the download checksum".to_string());
    }
    let actual = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim().replace(' ', ""))
        .find(|line| line.len() == 64 && line.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| "Windows returned an invalid SHA-256 digest".to_string())?;
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        return Err(format!(
            "SHA-256 verification failed (expected {}, received {}); the existing installation was kept",
            expected.trim(),
            actual
        ));
    }
    Ok(())
}

fn asset<'a>(release: &'a GithubRelease, name: &str) -> Result<&'a GithubAsset, String> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| format!("The release does not contain the expected asset: {name}"))
}

async fn checksum_text(url: &str) -> Result<String, String> {
    let response = client()?
        .get(approved_https_url(url)?)
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    if response
        .content_length()
        .is_some_and(|length| length > 1024 * 1024)
    {
        return Err("Publisher checksum response exceeded the permitted size".to_string());
    }
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    if bytes.len() > 1024 * 1024 {
        return Err("Publisher checksum response exceeded the permitted size".to_string());
    }
    String::from_utf8(bytes.to_vec()).map_err(|error| error.to_string())
}

fn checksum_for(contents: &str, filename: &str) -> Result<String, String> {
    contents
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let hash = fields.next()?;
            let name = fields.next()?.trim_start_matches('*');
            (name == filename
                && hash.len() == 64
                && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| hash.to_string())
        })
        .ok_or_else(|| format!("No SHA-256 checksum was published for {filename}"))
}

fn checksum_digest(contents: &str) -> Result<String, String> {
    let digest = contents
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case("Hash")
                .then(|| value.trim().to_string())
        })
        .or_else(|| {
            contents
                .split_whitespace()
                .find(|token| {
                    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                .map(str::to_string)
        })
        .ok_or_else(|| "Publisher checksum did not contain a SHA-256 digest".to_string())?;
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Publisher returned an invalid SHA-256 digest".to_string());
    }
    Ok(digest)
}

async fn install_ytdlp(staging: &Path, bin: &Path) -> Result<(), String> {
    let release = github_release("yt-dlp/yt-dlp").await?;
    let binary = asset(&release, "yt-dlp.exe")?;
    let sums = asset(&release, "SHA2-256SUMS")?;
    let destination = staging.join("yt-dlp.exe");
    download(&binary.browser_download_url, &destination, MAX_YTDLP_BYTES).await?;
    let expected = checksum_for(
        &checksum_text(&sums.browser_download_url).await?,
        "yt-dlp.exe",
    )?;
    verify_sha256(&destination, &expected).await?;
    verify_binary(&destination, "--version").await?;
    publish(&destination, &bin.join("yt-dlp.exe")).await
}

async fn install_deno(staging: &Path, bin: &Path) -> Result<(), String> {
    let release = github_release("denoland/deno").await?;
    let archive = "deno-x86_64-pc-windows-msvc.zip";
    let zip_asset = asset(&release, archive)?;
    let sum_asset = asset(&release, &format!("{archive}.sha256sum"))?;
    let zip_path = staging.join(archive);
    download(
        &zip_asset.browser_download_url,
        &zip_path,
        MAX_DENO_ZIP_BYTES,
    )
    .await?;
    let expected = checksum_digest(&checksum_text(&sum_asset.browser_download_url).await?)?;
    verify_sha256(&zip_path, &expected).await?;
    extract_zip(&zip_path, staging).await?;
    let binary = staging.join("deno.exe");
    verify_binary(&binary, "--version").await?;
    publish(&binary, &bin.join("deno.exe")).await
}

async fn install_ffmpeg(staging: &Path, bin: &Path) -> Result<(), String> {
    // Gyan publishes a detached SHA-256 file alongside its official Windows
    // essentials ZIP. Verify the archive before inspecting or extracting it.
    let archive = staging.join("ffmpeg-release-essentials.zip");
    download(
        "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip",
        &archive,
        MAX_FFMPEG_ZIP_BYTES,
    )
    .await?;
    let expected = checksum_digest(
        &checksum_text("https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256")
            .await?,
    )?;
    verify_sha256(&archive, &expected).await?;
    extract_zip(&archive, staging).await?;
    let ffmpeg = find_extracted(staging, "ffmpeg.exe", 5).await?;
    let ffprobe = find_extracted(staging, "ffprobe.exe", 5).await?;
    verify_binary(&ffmpeg, "-version").await?;
    verify_binary(&ffprobe, "-version").await?;
    publish_pair(
        &[
            (ffprobe, bin.join("ffprobe.exe")),
            (ffmpeg, bin.join("ffmpeg.exe")),
        ],
        staging,
    )
    .await
}

async fn extract_zip(archive: &Path, destination: &Path) -> Result<(), String> {
    // Validate the ZIP central directory completely before writing any entry.
    // Extraction is deliberately performed through .NET ZipArchive so that
    // traversal, drive paths, links and expansion bombs are rejected up front.
    const SAFE_EXTRACT: &str = r#"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archivePath = $args[0]
$destination = [IO.Path]::GetFullPath($args[1])
$root = $destination.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
$zip = [IO.Compression.ZipFile]::OpenRead($archivePath)
try {
    $entries = $zip.Entries
    if ($entries.Count -gt 20000) { throw 'Archive contains too many entries' }
    [long]$expanded = 0
    foreach ($entry in $entries) {
        $name = $entry.FullName.Replace('/', '\')
        $segments = $name.Split([char]92)
        if ([string]::IsNullOrWhiteSpace($name) -or $name.StartsWith('\') -or $name -match '^[A-Za-z]:' -or ($segments -contains '..') -or $name.Contains(':') -or $name.Contains([char]0)) { throw 'Archive contains an unsafe path' }
        $mode = ($entry.ExternalAttributes -shr 16) -band 0xF000
        if ($mode -eq 0xA000) { throw 'Archive contains a symbolic link' }
        $target = [IO.Path]::GetFullPath([IO.Path]::Combine($destination, $name))
        if (-not $target.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { throw 'Archive path escapes extraction folder' }
        $expanded += $entry.Length
        if ($expanded -gt 1073741824) { throw 'Archive expands beyond 1 GiB' }
        if ($entry.Length -gt 1048576 -and $entry.CompressedLength -gt 0 -and ($entry.Length / [double]$entry.CompressedLength) -gt 1000) { throw 'Archive entry compression ratio is excessive' }
    }
    foreach ($entry in $entries) {
        $target = [IO.Path]::GetFullPath([IO.Path]::Combine($destination, $entry.FullName.Replace('/', '\')))
        if ($entry.FullName.EndsWith('/') -or $entry.FullName.EndsWith('\')) {
            [IO.Directory]::CreateDirectory($target) | Out-Null
        } else {
            [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target)) | Out-Null
            $entryStream = $entry.Open()
            try {
                $output = [IO.File]::Open($target, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
                try { $entryStream.CopyTo($output) } finally { $output.Dispose() }
            } finally { $entryStream.Dispose() }
        }
    }
} finally { $zip.Dispose() }
"#;
    let script_path = destination.join("alt2-safe-extract.ps1");
    tokio::fs::write(&script_path, SAFE_EXTRACT)
        .await
        .map_err(|error| format!("Could not prepare safe archive extraction: {error}"))?;
    let output = Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .arg(archive)
        .arg(destination)
        .creation_flags(0x0800_0000)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("Could not extract dependency archive: {error}"))?;
    let _ = tokio::fs::remove_file(&script_path).await;
    if output.status.success() {
        validate_extracted(destination).await
    } else {
        Err(format!(
            "Archive extraction failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

async fn publish_pair(files: &[(PathBuf, PathBuf)], staging: &Path) -> Result<(), String> {
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut published: Vec<PathBuf> = Vec::new();
    for (index, (_, destination)) in files.iter().enumerate() {
        if tokio::fs::metadata(destination).await.is_ok() {
            let backup = staging.join(format!("ffmpeg-previous-{index}.exe"));
            if let Err(error) = tokio::fs::rename(destination, &backup).await {
                for (original, saved) in backups.iter().rev() {
                    let _ = tokio::fs::rename(saved, original).await;
                }
                return Err(format!(
                    "Could not preserve the current FFmpeg files: {error}"
                ));
            }
            backups.push((destination.clone(), backup));
        }
    }
    for (source, destination) in files {
        if let Err(error) = tokio::fs::rename(source, destination).await {
            for path in published.iter().rev() {
                let _ = tokio::fs::remove_file(path).await;
            }
            for (original, saved) in backups.iter().rev() {
                let _ = tokio::fs::rename(saved, original).await;
            }
            return Err(format!(
                "Could not activate the verified FFmpeg pair: {error}"
            ));
        }
        published.push(destination.clone());
    }
    for (_, backup) in backups {
        let _ = tokio::fs::remove_file(backup).await;
    }
    Ok(())
}

async fn validate_extracted(root: &Path) -> Result<(), String> {
    let canonical_root = tokio::fs::canonicalize(root)
        .await
        .map_err(|error| error.to_string())?;
    let mut pending = vec![canonical_root.clone()];
    let mut entries = 0_usize;
    let mut expanded = 0_u64;
    while let Some(directory) = pending.pop() {
        let mut listing = tokio::fs::read_dir(&directory)
            .await
            .map_err(|error| error.to_string())?;
        while let Some(entry) = listing
            .next_entry()
            .await
            .map_err(|error| error.to_string())?
        {
            entries += 1;
            if entries > 20_000 {
                return Err("The dependency archive contains too many entries".to_string());
            }
            let kind = entry.file_type().await.map_err(|error| error.to_string())?;
            if kind.is_symlink() {
                return Err("The dependency archive contains a symbolic link".to_string());
            }
            let path = tokio::fs::canonicalize(entry.path())
                .await
                .map_err(|error| error.to_string())?;
            if !path.starts_with(&canonical_root) {
                return Err(
                    "The dependency archive contains a path outside its extraction folder"
                        .to_string(),
                );
            }
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                expanded = expanded.saturating_add(
                    entry
                        .metadata()
                        .await
                        .map_err(|error| error.to_string())?
                        .len(),
                );
                if expanded > 1024 * 1024 * 1024 {
                    return Err(
                        "The extracted dependency exceeds the 1 GiB safety limit".to_string()
                    );
                }
            }
        }
    }
    Ok(())
}

async fn find_extracted(root: &Path, name: &str, depth: usize) -> Result<PathBuf, String> {
    let mut pending = vec![(root.to_path_buf(), depth)];
    while let Some((directory, remaining)) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&directory)
            .await
            .map_err(|error| error.to_string())?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| error.to_string())?
        {
            let kind = entry.file_type().await.map_err(|error| error.to_string())?;
            if kind.is_file()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(name)
            {
                return Ok(entry.path());
            }
            if kind.is_dir() && remaining > 0 {
                pending.push((entry.path(), remaining - 1));
            }
        }
    }
    Err(format!("The archive did not contain {name}"))
}

async fn verify_binary(binary: &Path, argument: &str) -> Result<(), String> {
    let output = tokio::time::timeout(
        Duration::from_secs(20),
        Command::new(binary)
            .arg(argument)
            .creation_flags(0x0800_0000)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "The downloaded executable did not respond to its version check".to_string())?
    .map_err(|error| format!("Downloaded executable could not start: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Downloaded executable failed verification: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

async fn publish(source: &Path, destination: &Path) -> Result<(), String> {
    let backup = destination.with_extension("exe.alt2-backup");
    let had_previous = tokio::fs::metadata(destination).await.is_ok();
    if had_previous {
        let _ = tokio::fs::remove_file(&backup).await;
        tokio::fs::rename(destination, &backup)
            .await
            .map_err(|error| format!("Could not preserve the current executable: {error}"))?;
    }
    if let Err(error) = tokio::fs::rename(source, destination).await {
        if had_previous {
            let _ = tokio::fs::rename(&backup, destination).await;
        }
        return Err(format!(
            "Could not activate the verified dependency: {error}"
        ));
    }
    if had_previous {
        let _ = tokio::fs::remove_file(backup).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{checksum_digest, checksum_for, extract_zip, install, publish_pair, verify_binary};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("alt2-dependencies-{}-{unique}", std::process::id()))
    }

    #[test]
    fn checksum_parser_matches_the_exact_asset_name() {
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  yt-dlp.exe\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *other.exe";
        assert_eq!(checksum_for(sums, "yt-dlp.exe").unwrap(), "a".repeat(64));
        assert!(checksum_for(sums, "yt-dlp_arm64.exe").is_err());
    }

    #[test]
    fn checksum_parser_rejects_malformed_digests() {
        assert!(checksum_for("not-a-hash  yt-dlp.exe", "yt-dlp.exe").is_err());
        assert!(checksum_for("aaaaaaaa  yt-dlp.exe", "yt-dlp.exe").is_err());
    }

    #[test]
    fn checksum_parser_accepts_windows_get_file_hash_and_sha256sum_formats() {
        let powershell = "Algorithm : SHA256\nHash      : CBA84B26E0DF5AE7F74FC66B86A95B866872A86292EBD84FA1E959927EDD93BF\nPath      : C:\\build\\deno.zip";
        assert_eq!(
            checksum_digest(powershell).unwrap(),
            "CBA84B26E0DF5AE7F74FC66B86A95B866872A86292EBD84FA1E959927EDD93BF"
        );
        assert_eq!(
            checksum_digest(&format!("{}  archive.zip", "a".repeat(64))).unwrap(),
            "a".repeat(64)
        );
        assert!(checksum_digest("Algorithm : SHA256\nHash : invalid").is_err());
    }

    #[tokio::test]
    async fn ffmpeg_pair_publish_rolls_back_both_old_files_on_partial_failure() {
        let root = temp_root();
        let staging = root.join("staging");
        let bin = root.join("bin");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::create_dir_all(&bin).await.unwrap();
        let source_probe = staging.join("new-ffprobe.exe");
        let source_ffmpeg = staging.join("missing-ffmpeg.exe");
        let destination_probe = bin.join("ffprobe.exe");
        let destination_ffmpeg = bin.join("ffmpeg.exe");
        tokio::fs::write(&source_probe, b"new probe").await.unwrap();
        tokio::fs::write(&destination_probe, b"old probe")
            .await
            .unwrap();
        tokio::fs::write(&destination_ffmpeg, b"old ffmpeg")
            .await
            .unwrap();

        let result = publish_pair(
            &[
                (source_probe, destination_probe.clone()),
                (source_ffmpeg, destination_ffmpeg.clone()),
            ],
            &staging,
        )
        .await;

        assert!(result.is_err());
        assert_eq!(
            tokio::fs::read(destination_probe).await.unwrap(),
            b"old probe"
        );
        assert_eq!(
            tokio::fs::read(destination_ffmpeg).await.unwrap(),
            b"old ffmpeg"
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn zip_preflight_rejects_parent_traversal_before_writing_outside_root() {
        let root = temp_root();
        let staging = root.join("staging");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        let archive = staging.join("malicious.zip");
        let escaped = root.join("escaped.txt");
        let script = r#"Add-Type -AssemblyName System.IO.Compression; $file = [IO.File]::Open($args[0], [IO.FileMode]::Create); try { $zip = [IO.Compression.ZipArchive]::new($file, [IO.Compression.ZipArchiveMode]::Create); try { $entry = $zip.CreateEntry('../escaped.txt'); $stream = $entry.Open(); try { $bytes = [Text.Encoding]::UTF8.GetBytes('must not escape'); $stream.Write($bytes, 0, $bytes.Length) } finally { $stream.Dispose() } } finally { $zip.Dispose() } } finally { $file.Dispose() }"#;
        let script_path = staging.join("create-zip.ps1");
        tokio::fs::write(&script_path, script).await.unwrap();
        let created = tokio::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script_path)
            .arg(&archive)
            .creation_flags(0x0800_0000)
            .output()
            .await
            .unwrap();
        assert!(
            created.status.success(),
            "ZIP fixture creation failed: {}",
            String::from_utf8_lossy(&created.stderr)
        );

        let result = extract_zip(&archive, &staging).await;
        let error = result.expect_err("parent traversal entry must be rejected");
        assert!(
            error.to_ascii_lowercase().contains("unsafe path"),
            "unexpected preflight error: {error}"
        );
        assert!(!escaped.exists());

        let safe_archive = staging.join("safe.zip");
        let safe_script = staging.join("create-safe-zip.ps1");
        let safe_contents = script
            .replace("../escaped.txt", "safe.txt")
            .replace("must not escape", "safe extraction");
        tokio::fs::write(&safe_script, safe_contents).await.unwrap();
        let safe_created = tokio::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&safe_script)
            .arg(&safe_archive)
            .creation_flags(0x0800_0000)
            .output()
            .await
            .unwrap();
        assert!(safe_created.status.success());
        extract_zip(&safe_archive, &staging).await.unwrap();
        assert_eq!(
            tokio::fs::read(staging.join("safe.txt")).await.unwrap(),
            b"safe extraction"
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires live GitHub and Gyan downloads; uses an isolated LOCALAPPDATA"]
    async fn live_dependency_installers_verify_and_publish_all_supported_tools() {
        let root = temp_root();
        tokio::fs::create_dir_all(&root).await.unwrap();
        let previous = std::env::var_os("LOCALAPPDATA");
        std::env::set_var("LOCALAPPDATA", &root);
        let requested = std::env::var("ALT2_LIVE_DEPENDENCY_KIND").ok();

        let result = async {
            let kinds = requested
                .as_deref()
                .map(|kind| vec![kind])
                .unwrap_or_else(|| vec!["yt-dlp", "deno", "ffmpeg"]);
            for kind in kinds {
                install(kind)
                    .await
                    .map_err(|error| format!("{kind} installation failed: {error}"))?;
            }
            let bin = root.join("alt2").join("bin");
            let binaries: &[(&str, &str)] = match requested.as_deref() {
                Some("yt-dlp") => &[("yt-dlp.exe", "--version")],
                Some("deno") => &[("deno.exe", "--version")],
                Some("ffmpeg") => &[("ffmpeg.exe", "-version"), ("ffprobe.exe", "-version")],
                _ => &[
                    ("yt-dlp.exe", "--version"),
                    ("deno.exe", "--version"),
                    ("ffmpeg.exe", "-version"),
                    ("ffprobe.exe", "-version"),
                ],
            };
            for (name, argument) in binaries {
                verify_binary(&bin.join(name), argument).await?;
            }
            Ok::<(), String>(())
        }
        .await;

        if let Some(value) = previous {
            std::env::set_var("LOCALAPPDATA", value);
        } else {
            std::env::remove_var("LOCALAPPDATA");
        }
        tokio::fs::remove_dir_all(&root).await.unwrap();
        result.unwrap();
    }
}
