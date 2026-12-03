use std::fmt::Arguments;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub fn write(message: Arguments<'_>) {
    let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return;
    };
    let directory = local_app_data.join("alt2").join("logs");
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    let path = directory.join("alt2.log");
    if fs::metadata(&path)
        .map(|metadata| metadata.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let backup = directory.join("alt2.log.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, backup);
    }
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let message = redact_url_queries(&message.to_string()).replace(['\r', '\n', '\0'], " ");
    let _ = writeln!(file, "[{timestamp}] {message}");
}

fn redact_url_queries(message: &str) -> String {
    message
        .split_whitespace()
        .map(|token| {
            if !token.contains("://") {
                return token.to_string();
            }
            let (url, suffix) =
                token.split_at(token.trim_end_matches(['.', ',', ';', ')', ']', '}']).len());
            if let Some(query) = url.find('?') {
                format!("{}?<redacted>{suffix}", &url[..query])
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[macro_export]
macro_rules! diagnostic_log {
    ($($argument:tt)*) => {
        $crate::diagnostics::write(format_args!($($argument)*))
    };
}

#[cfg(test)]
mod tests {
    use super::redact_url_queries;

    #[test]
    fn log_redacts_query_parameters_but_keeps_url_context() {
        assert_eq!(
            redact_url_queries("failed https://example.com/video?id=123&token=secret."),
            "failed https://example.com/video?<redacted>."
        );
    }
}
