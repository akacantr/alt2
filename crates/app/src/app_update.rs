use super::*;
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{SystemTime, UNIX_EPOCH};

const RELEASE_API: &str = "https://api.github.com/repos/akacantr/alt2/releases/latest";
const CHECK_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_RELEASE_RESPONSE_BYTES: usize = 256 * 1024;

struct CheckGate {
    in_progress: AtomicBool,
    last_check_unix: AtomicU64,
}

impl CheckGate {
    const fn new() -> Self {
        Self {
            in_progress: AtomicBool::new(false),
            last_check_unix: AtomicU64::new(0),
        }
    }

    fn try_start(&self, now: u64) -> Result<(), CheckGateError> {
        if self
            .in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(CheckGateError::AlreadyRunning);
        }
        let previous = self.last_check_unix.load(Ordering::Acquire);
        if previous != 0 && now.saturating_sub(previous) < CHECK_COOLDOWN.as_secs() {
            self.in_progress.store(false, Ordering::Release);
            return Err(CheckGateError::CoolingDown);
        }
        self.last_check_unix.store(now, Ordering::Release);
        Ok(())
    }

    fn finish(&self) {
        self.in_progress.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckGateError {
    AlreadyRunning,
    CoolingDown,
}

static CHECK_GATE: CheckGate = CheckGate::new();
static CHECK_GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReleaseStatus {
    UpToDate {
        current: String,
    },
    UpdateAvailable {
        current: String,
        latest: String,
        url: String,
    },
    NoStableRelease,
}

fn parse_release_status(
    current: &str,
    tag: &str,
    url: &str,
    prerelease: bool,
    draft: bool,
) -> Result<ReleaseStatus, String> {
    if prerelease || draft {
        return Err("GitHub API returned a non-stable release".into());
    }
    // Do not display an arbitrary URL from the API response. The update check
    // only trusts the canonical release-tag page for this repository.
    const RELEASE_PAGE_PREFIX: &str = "https://github.com/akacantr/alt2/releases/tag/";
    let release_path = url
        .strip_prefix(RELEASE_PAGE_PREFIX)
        .filter(|path| {
            !path.is_empty()
                && !path.starts_with('/')
                && !path.contains('?')
                && !path.contains('#')
                && !path.contains('\\')
                && !path.chars().any(char::is_control)
                && !path.chars().any(char::is_whitespace)
        })
        .ok_or_else(|| "GitHub returned an unexpected release URL".to_string())?;
    if release_path != tag {
        return Err("GitHub release URL does not match its tag".into());
    }
    // The repository has one already-published legacy tag with an accidental
    // dot after the `v` (`v.0.1.3`). Accept that exact historical shape while
    // keeping all future tags on strict SemVer parsing.
    let latest_text = tag
        .strip_prefix("v.")
        .or_else(|| tag.strip_prefix('v'))
        .unwrap_or(tag);
    let current_version = semver::Version::parse(current)
        .map_err(|error| format!("invalid installed version: {error}"))?;
    let latest_version = semver::Version::parse(latest_text)
        .map_err(|error| format!("invalid release tag '{tag}': {error}"))?;
    if !latest_version.pre.is_empty() {
        return Err(format!("release tag '{tag}' is not a stable version"));
    }
    if latest_version > current_version {
        Ok(ReleaseStatus::UpdateAvailable {
            current: current.to_string(),
            latest: latest_text.to_string(),
            url: url.to_string(),
        })
    } else {
        Ok(ReleaseStatus::UpToDate {
            current: current.to_string(),
        })
    }
}

async fn fetch_latest_release() -> Result<ReleaseStatus, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        // The production endpoint is fixed to GitHub's API. Do not follow a
        // server-provided redirect to a different host or protocol.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Alt2/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("HTTP client initialization failed: {error}"))?;
    #[cfg(debug_assertions)]
    let endpoint =
        std::env::var("ALT2_TEST_UPDATE_ENDPOINT").unwrap_or_else(|_| RELEASE_API.into());
    #[cfg(not(debug_assertions))]
    let endpoint = RELEASE_API.to_string();
    fetch_latest_release_from(&client, &endpoint, env!("CARGO_PKG_VERSION")).await
}

async fn fetch_latest_release_from(
    client: &reqwest::Client,
    endpoint: &str,
    current_version: &str,
) -> Result<ReleaseStatus, String> {
    let response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                format!("GitHub connection timed out: {error}")
            } else {
                format!("GitHub connection failed: {error}")
            }
        })?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(ReleaseStatus::NoStableRelease);
    }
    if !response.status().is_success() {
        let status = response.status();
        let retry_after = response
            .headers()
            .get("X-RateLimit-Reset")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        return Err(match retry_after {
            Some(reset) if status == reqwest::StatusCode::FORBIDDEN => {
                format!("GitHub API rate limit reached (reset at Unix {reset})")
            }
            _ => format!("GitHub returned HTTP {status}"),
        });
    }

    if response
        .content_length()
        .is_some_and(|length| length > MAX_RELEASE_RESPONSE_BYTES as u64)
    {
        return Err("GitHub release response exceeded the size limit".into());
    }
    let mut body = Vec::new();
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("GitHub release response could not be read: {error}"))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RELEASE_RESPONSE_BYTES {
            return Err("GitHub release response exceeded the size limit".into());
        }
        body.extend_from_slice(&chunk);
    }
    let release: GithubRelease = serde_json::from_slice(&body)
        .map_err(|error| format!("GitHub release response was invalid: {error}"))?;
    parse_release_status(
        current_version,
        &release.tag_name,
        &release.html_url,
        release.prerelease,
        release.draft,
    )
}

fn format_result_status(result: Result<ReleaseStatus, String>, english: bool) -> String {
    match result {
        Ok(ReleaseStatus::UpToDate { current }) => {
            if english {
                format!("Alt2 {current} is up to date.")
            } else {
                format!("Alt2 {current} güncel.")
            }
        }
        Ok(ReleaseStatus::UpdateAvailable {
            current,
            latest,
            url,
        }) => {
            crate::diagnostic_log!("Alt2 güncellemesi mevcut: {latest} ({url})");
            if english {
                format!(
                    "Alt2 {latest} is available (installed: {current}). See GitHub Releases: {url}"
                )
            } else {
                format!("Alt2 {latest} sürümü mevcut (yüklü: {current}). GitHub Releases: {url}")
            }
        }
        Ok(ReleaseStatus::NoStableRelease) => {
            if english {
                "GitHub returned 404 for the latest stable release. No stable release may be published yet, or the repository may be unavailable.".to_string()
            } else {
                "En son kararlı sürüm için GitHub 404 döndürdü. Henüz kararlı sürüm yayımlanmamış veya depoya erişilemiyor olabilir.".to_string()
            }
        }
        Err(error) => {
            crate::diagnostic_log!("Alt2 sürüm denetimi başarısız: {error}");
            if english {
                "Could not check for Alt2 updates. Check your internet connection and try again."
                    .to_string()
            } else {
                "Alt2 güncellemeleri denetlenemedi. İnternet bağlantınızı kontrol edip yeniden deneyin.".to_string()
            }
        }
    }
}

fn checking_message(english: bool) -> &'static str {
    if english {
        "Checking for a new Alt2 version..."
    } else {
        "Alt2'nin yeni sürümü denetleniyor..."
    }
}

pub(super) fn check_for_app_update(ui: &BarWindow, _rt: &Handle) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Err(reason) = CHECK_GATE.try_start(now) {
        let status = match reason {
            CheckGateError::AlreadyRunning => localized(
                ui,
                "Uygulama güncelleme denetimi zaten sürüyor.",
                "App update check is already running.",
            ),
            CheckGateError::CoolingDown => localized(
                ui,
                "Az önce kontrol edildi. Yeniden denemek için biraz bekleyin.",
                "Checked recently. Please wait before trying again.",
            ),
        };
        with_state(|state| state.app_update_status = status.to_string());
        ui.set_app_update_checking(false);
        ui.set_app_update_status(status);
        return;
    }
    ui.set_app_update_checking(true);
    let status = checking_message(ui.get_ui_language() == 1);
    with_state(|state| state.app_update_status = status.to_string());
    ui.set_app_update_status(status.into());
    with_state(|state| state.app_update_in_progress = true);

    let generation = CHECK_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let weak = ui.as_weak();
    let english = ui.get_ui_language() == 1;
    // This UI-thread watchdog is independent of Tokio. If the runtime worker
    // is starved, the button still leaves Checking and the user can retry.
    let watchdog_weak = weak.clone();
    slint::Timer::single_shot(Duration::from_secs(15), move || {
        if CHECK_GENERATION
            .compare_exchange(
                generation,
                generation.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            CHECK_GATE.finish();
            with_state(|state| {
                state.app_update_in_progress = false;
                state.app_update_status = if english {
                    "Update check timed out. Please try again.".to_string()
                } else {
                    "Güncelleme denetimi zaman aşımına uğradı. Lütfen yeniden deneyin.".to_string()
                };
            });
            if let Some(ui) = watchdog_weak.upgrade() {
                ui.set_app_update_checking(false);
                ui.set_app_update_status(if english {
                    "Update check timed out. Please try again.".into()
                } else {
                    "Güncelleme denetimi zaman aşımına uğradı. Lütfen yeniden deneyin.".into()
                });
            }
            crate::diagnostic_log!("Alt2 sürüm denetimi UI watchdog tarafından sonlandırıldı.");
        }
    });

    // Do not queue this behind downloads on the app's single-worker runtime.
    // A private runtime guarantees the update request gets CPU time even when
    // another long-running app task monopolizes the shared executor.
    let spawn_error_weak = weak.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("alt2-app-update-check".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    if CHECK_GENERATION
                        .compare_exchange(
                            generation,
                            generation.wrapping_add(1),
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        CHECK_GATE.finish();
                        let message = if english {
                            "Could not start update checker. Please try again.".to_string()
                        } else {
                            "Güncelleme denetleyicisi başlatılamadı. Yeniden deneyin.".to_string()
                        };
                        with_state(|state| {
                            state.app_update_in_progress = false;
                            state.app_update_status = message.clone();
                        });
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            ui.set_app_update_checking(false);
                            ui.set_app_update_status(message.into());
                        });
                    }
                    crate::diagnostic_log!("Alt2 update runtime could not start: {error}");
                    return;
                }
            };
            let result = runtime.block_on(async {
                // Keep the UI state bounded even if DNS/TLS/socket teardown behaves
                // unexpectedly beyond reqwest's own per-request timeout.
                match tokio::time::timeout(Duration::from_secs(12), fetch_latest_release()).await {
                    Ok(result) => result,
                    Err(_) => Err("Alt2 update check exceeded its 12-second deadline".to_string()),
                }
            });
            if CHECK_GENERATION
                .compare_exchange(
                    generation,
                    generation.wrapping_add(1),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                return;
            }
            CHECK_GATE.finish();
            let status = format_result_status(result, english);
            with_state(|state| {
                state.app_update_in_progress = false;
                state.app_update_status = status.clone();
            });
            if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
                ui.set_app_update_checking(false);
                ui.set_app_update_status(status.into());
            }) {
                crate::diagnostic_log!("Alt2 sürüm denetimi sonucu arayüze aktarılamadı: {error}");
            }
        })
    {
        if CHECK_GENERATION
            .compare_exchange(
                generation,
                generation.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            CHECK_GATE.finish();
            let message = if english {
                "Could not start update checker. Please try again.".to_string()
            } else {
                "Güncelleme denetleyicisi başlatılamadı. Yeniden deneyin.".to_string()
            };
            with_state(|state| {
                state.app_update_in_progress = false;
                state.app_update_status = message.clone();
            });
            let _ = spawn_error_weak.upgrade_in_event_loop(move |ui| {
                ui.set_app_update_checking(false);
                ui.set_app_update_status(message.into());
            });
        }
        crate::diagnostic_log!("Alt2 update worker could not start: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        fetch_latest_release_from, format_result_status, parse_release_status, CheckGate,
        CheckGateError, ReleaseStatus,
    };
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    fn mock_server(status: &str, body: &str, delay: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let status = status.to_string();
        let body = body.to_string();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let redirect = if status.starts_with("302") {
                    "Location: http://127.0.0.1:1/redirect-target\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{redirect}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{address}/latest")
    }

    fn test_client(timeout: Duration) -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    fn release_json(tag: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://github.com/akacantr/alt2/releases/tag/{tag}","prerelease":false,"draft":false}}"#
        )
    }

    #[test]
    fn release_comparison_uses_semantic_versions_not_lexical_order() {
        assert!(matches!(
            parse_release_status("0.1.9", "v0.1.10", "https://github.com/akacantr/alt2/releases/tag/v0.1.10", false, false),
            Ok(ReleaseStatus::UpdateAvailable { latest, .. }) if latest == "0.1.10"
        ));
    }

    #[test]
    fn older_or_equal_release_is_reported_as_current() {
        assert_eq!(
            parse_release_status(
                "0.1.3",
                "v0.1.2",
                "https://github.com/akacantr/alt2/releases/tag/v0.1.2",
                false,
                false
            ),
            Ok(ReleaseStatus::UpToDate {
                current: "0.1.3".into()
            })
        );
        assert_eq!(
            parse_release_status(
                "0.1.3",
                "v0.1.3",
                "https://github.com/akacantr/alt2/releases/tag/v0.1.3",
                false,
                false
            ),
            Ok(ReleaseStatus::UpToDate {
                current: "0.1.3".into()
            })
        );
    }

    #[test]
    fn prerelease_and_invalid_tags_are_not_accepted_as_stable_versions() {
        let release_url = "https://github.com/akacantr/alt2/releases/tag/v0.2.0";
        assert!(parse_release_status("0.1.3", "v0.2.0-rc.1", release_url, false, false).is_err());
        assert!(parse_release_status("0.1.3", "v0.2.0", release_url, true, false).is_err());
        assert!(parse_release_status("0.1.3", "v0.2.0", release_url, false, true).is_err());
    }

    #[test]
    fn release_links_must_use_the_canonical_github_repository_page() {
        for url in [
            "https://evil.example/alt2/releases/tag/v0.2.0",
            "http://github.com/akacantr/alt2/releases/tag/v0.2.0",
            "https://github.com.evil.example/akacantr/alt2/releases/tag/v0.2.0",
            "https://github.com/other/repo/releases/tag/v0.2.0",
            "https://github.com/akacantr/alt2/releases/tag/",
            "https://github.com/akacantr/alt2/releases/tag/v0.2.0?redirect=evil",
        ] {
            assert!(
                parse_release_status("0.1.3", "v0.2.0", url, false, false).is_err(),
                "{url}"
            );
        }
        assert!(matches!(
            parse_release_status(
                "0.1.3",
                "v0.2.0",
                "https://github.com/akacantr/alt2/releases/tag/v0.2.0",
                false,
                false
            ),
            Ok(ReleaseStatus::UpdateAvailable { .. })
        ));
        assert!(parse_release_status(
            "0.1.3",
            "v0.2.0",
            "https://github.com/akacantr/alt2/releases/tag/v0.2.1",
            false,
            false
        )
        .is_err());
    }

    #[test]
    fn stable_semver_build_metadata_is_accepted() {
        assert!(matches!(
            parse_release_status(
                "0.1.3",
                "v0.2.0+windows.x64",
                "https://github.com/akacantr/alt2/releases/tag/v0.2.0+windows.x64",
                false,
                false
            ),
            Ok(ReleaseStatus::UpdateAvailable { latest, .. }) if latest == "0.2.0+windows.x64"
        ));
    }

    #[test]
    fn existing_legacy_release_tag_with_extra_dot_is_normalized() {
        assert_eq!(
            parse_release_status(
                "0.1.2",
                "v.0.1.3",
                "https://github.com/akacantr/alt2/releases/tag/v.0.1.3",
                false,
                false
            ),
            Ok(ReleaseStatus::UpdateAvailable {
                current: "0.1.2".into(),
                latest: "0.1.3".into(),
                url: "https://github.com/akacantr/alt2/releases/tag/v.0.1.3".into(),
            })
        );
    }

    #[test]
    fn http_fetch_reports_up_to_date_and_newer_release() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let same = mock_server("200 OK", &release_json("v0.1.3"), Duration::ZERO);
                assert_eq!(
                    fetch_latest_release_from(&test_client(Duration::from_secs(1)), &same, "0.1.3")
                        .await,
                    Ok(ReleaseStatus::UpToDate {
                        current: "0.1.3".into()
                    })
                );

                let newer = mock_server("200 OK", &release_json("v0.2.0"), Duration::ZERO);
                assert!(matches!(
                    fetch_latest_release_from(&test_client(Duration::from_secs(1)), &newer, "0.1.3")
                        .await,
                    Ok(ReleaseStatus::UpdateAvailable { latest, .. }) if latest == "0.2.0"
                ));
            });
    }

    #[test]
    fn http_fetch_handles_missing_release_invalid_tag_and_server_error() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let missing = mock_server("404 Not Found", "{}", Duration::ZERO);
                assert_eq!(
                    fetch_latest_release_from(
                        &test_client(Duration::from_secs(1)),
                        &missing,
                        "0.1.3"
                    )
                    .await,
                    Ok(ReleaseStatus::NoStableRelease)
                );

                let invalid = mock_server("200 OK", &release_json("v-not-semver"), Duration::ZERO);
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_secs(1)),
                    &invalid,
                    "0.1.3"
                )
                .await
                .is_err());

                let failure = mock_server("503 Service Unavailable", "{}", Duration::ZERO);
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_secs(1)),
                    &failure,
                    "0.1.3"
                )
                .await
                .unwrap_err()
                .contains("HTTP 503"));

                let redirect = mock_server("302 Found", "{}", Duration::ZERO);
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_secs(1)),
                    &redirect,
                    "0.1.3"
                )
                .await
                .unwrap_err()
                .contains("HTTP 302"));

                let rate_limited = mock_server("403 Forbidden", "{}", Duration::ZERO);
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_secs(1)),
                    &rate_limited,
                    "0.1.3"
                )
                .await
                .unwrap_err()
                .contains("HTTP 403"));

                let invalid_json = mock_server("200 OK", "not-json", Duration::ZERO);
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_secs(1)),
                    &invalid_json,
                    "0.1.3"
                )
                .await
                .unwrap_err()
                .contains("response was invalid"));
            });
    }

    #[test]
    fn http_fetch_rejects_release_responses_larger_than_the_limit() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let oversized = format!("{{\"padding\":\"{}\"}}", "x".repeat(300 * 1024));
                let endpoint = mock_server("200 OK", &oversized, Duration::ZERO);
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_secs(1)),
                    &endpoint,
                    "0.1.3"
                )
                .await
                .unwrap_err()
                .contains("size limit"));
            });
    }

    #[test]
    fn http_fetch_times_out_and_reports_offline_connection_errors() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let slow = mock_server(
                    "200 OK",
                    &release_json("v0.2.0"),
                    Duration::from_millis(200),
                );
                let timeout_error = fetch_latest_release_from(
                    &test_client(Duration::from_millis(40)),
                    &slow,
                    "0.1.3",
                )
                .await
                .unwrap_err();
                assert!(
                    timeout_error.to_lowercase().contains("timed out")
                        || timeout_error.to_lowercase().contains("deadline"),
                    "{timeout_error}"
                );

                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let address = listener.local_addr().unwrap();
                drop(listener);
                let offline = format!("http://{address}/latest");
                assert!(fetch_latest_release_from(
                    &test_client(Duration::from_millis(300)),
                    &offline,
                    "0.1.3"
                )
                .await
                .is_err());
            });
    }

    #[test]
    fn update_result_messages_are_localized_and_failures_are_nonfatal() {
        assert!(super::checking_message(false).contains("denetleniyor"));
        assert!(super::checking_message(true).contains("Checking"));
        let current = format_result_status(
            Ok(ReleaseStatus::UpToDate {
                current: "0.1.3".into(),
            }),
            false,
        );
        assert!(current.contains("0.1.3"));
        assert!(current.contains("güncel"));

        let update = format_result_status(
            Ok(ReleaseStatus::UpdateAvailable {
                current: "0.1.3".into(),
                latest: "0.2.0".into(),
                url: "https://github.com/akacantr/alt2/releases/tag/v0.2.0".into(),
            }),
            true,
        );
        assert!(update.contains("0.2.0"));
        assert!(update.contains("0.1.3"));
        assert!(update.contains("github.com"));

        let error = format_result_status(Err("offline".into()), true);
        assert!(error.contains("Could not check"));
        let missing = format_result_status(Ok(ReleaseStatus::NoStableRelease), false);
        assert!(missing.contains("404"));
    }

    #[test]
    fn update_check_gate_rejects_concurrent_and_cooldown_requests() {
        let gate = std::sync::Arc::new(CheckGate::new());
        gate.try_start(1_000).unwrap();
        assert_eq!(gate.try_start(1_001), Err(CheckGateError::AlreadyRunning));
        gate.finish();
        assert_eq!(gate.try_start(1_030), Err(CheckGateError::CoolingDown));
        gate.try_start(1_060).unwrap();
        gate.finish();
    }

    #[test]
    fn update_check_gate_allows_only_one_simultaneous_winner() {
        let gate = std::sync::Arc::new(CheckGate::new());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let gate = gate.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    gate.try_start(10_000).is_ok()
                })
            })
            .collect();
        let winners = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
        gate.finish();
    }
}
