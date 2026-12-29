//! Small, single-stream HTTP download engine. The public API is deliberately independent of the CLI.
use reqwest::{Client, StatusCode, Url, Version, header, redirect::Attempt};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("invalid URL: {0}")]
    Url(String),
    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("server returned HTTP {0}")]
    Http(StatusCode),
    #[error("server returned a partial response to a fresh download")]
    PartialResponse,
    #[error("unsupported content encoding: {0}")]
    ContentEncoding(String),
    #[error("the response looks like an HTML page, not a file; provide a direct download URL")]
    HtmlPage,
    #[error("ambiguous close-delimited response; the server did not provide a trustworthy length")]
    AmbiguousLength,
    #[error("download ended early: expected {expected} bytes, received {actual}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("SHA-256 mismatch (expected {expected}, received {actual}); staged data was discarded")]
    HashMismatch { expected: String, actual: String },
    #[error("invalid SHA-256: expected exactly 64 hexadecimal characters")]
    InvalidHash,
    #[error("filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub struct DownloadResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone)]
pub struct DownloadEngine {
    client: Client,
}

impl DownloadEngine {
    pub fn new() -> Result<Self, DownloadError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::custom(|attempt: Attempt<'_>| {
                let next = attempt.url();
                let valid = matches!(next.scheme(), "http" | "https")
                    && next.username().is_empty()
                    && next.password().is_none();
                if !valid {
                    return attempt.error("redirect target is not an allowed HTTP(S) URL");
                }
                if attempt.previous().iter().any(|u| u.scheme() == "https")
                    && next.scheme() == "http"
                {
                    return attempt.error("HTTPS downgrade redirect blocked");
                }
                attempt.follow()
            }))
            .build()?;
        Ok(Self { client })
    }

    pub async fn download(
        &self,
        raw_url: &str,
        dir: &Path,
        expected_sha256: Option<&str>,
    ) -> Result<DownloadResult, DownloadError> {
        let url = Url::parse(raw_url).map_err(|e| DownloadError::Url(e.to_string()))?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(DownloadError::Url(
                "use an HTTP(S) URL without embedded credentials".into(),
            ));
        }
        let expected = expected_sha256
            .map(|s| {
                if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                    Err(DownloadError::InvalidHash)
                } else {
                    Ok(s.to_ascii_lowercase())
                }
            })
            .transpose()?;
        fs::create_dir_all(dir)?;
        verify_destination(dir)?;
        let mut response = self
            .client
            .get(url.clone())
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await?;
        if response.status() == StatusCode::PARTIAL_CONTENT {
            return Err(DownloadError::PartialResponse);
        }
        if !response.status().is_success() {
            return Err(DownloadError::Http(response.status()));
        }
        if let Some(enc) = response.headers().get(header::CONTENT_ENCODING) {
            let enc = enc.to_str().unwrap_or("unknown");
            if !enc.eq_ignore_ascii_case("identity") {
                return Err(DownloadError::ContentEncoding(enc.to_owned()));
            }
        }
        let total = response.content_length();
        let chunked = response
            .headers()
            .get(header::TRANSFER_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("chunked"))
            });
        let explicit_close = response
            .headers()
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("close"))
            });
        if total.is_none()
            && explicit_close
            && !chunked
            && response.version() != Version::HTTP_2
            && response.version() != Version::HTTP_3
        {
            return Err(DownloadError::AmbiguousLength);
        }
        let name = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(filename_from_disposition)
            .or_else(|| {
                url.path_segments()
                    .and_then(|mut s| s.next_back())
                    .and_then(percent_decode)
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "download.bin".to_owned());
        let name = sanitize_filename(&name);
        let staging = create_staging_dir(dir)?;
        let _cleanup = StagingCleanup(staging.clone());
        let part = staging.join("payload.part");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        let mut hasher = Sha256::new();
        let mut bytes = 0u64;
        let mut first = true;
        while let Some(chunk) = response.chunk().await? {
            if first {
                first = false;
                let prefix = String::from_utf8_lossy(&chunk[..chunk.len().min(512)])
                    .trim_start()
                    .to_ascii_lowercase();
                if prefix.starts_with("<!doctype html")
                    || prefix.starts_with("<html")
                    || prefix.starts_with("<head")
                    || prefix.starts_with("<script")
                    || prefix.starts_with("<body")
                {
                    drop(file);
                    let _ = fs::remove_dir_all(&staging);
                    return Err(DownloadError::HtmlPage);
                }
            }
            file.write_all(&chunk)?;
            hasher.update(&chunk);
            bytes = bytes
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| std::io::Error::other("byte count overflow"))?;
        }
        if let Some(expected_len) = total
            && bytes != expected_len
        {
            drop(file);
            let _ = fs::remove_dir_all(&staging);
            return Err(DownloadError::SizeMismatch {
                expected: expected_len,
                actual: bytes,
            });
        }
        let actual_hash = hex::encode(hasher.finalize());
        if let Some(expected_hash) = expected
            && actual_hash != expected_hash
        {
            drop(file);
            let _ = fs::remove_dir_all(&staging);
            return Err(DownloadError::HashMismatch {
                expected: expected_hash,
                actual: actual_hash,
            });
        }
        file.flush()?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        mark_of_the_web(&part)?;
        let target = publish_no_replace(&part, dir, &name)?;
        let _ = fs::remove_dir_all(&staging);
        Ok(DownloadResult {
            path: target,
            bytes,
            sha256: actual_hash,
        })
    }
}

fn create_staging_dir(dir: &Path) -> std::io::Result<PathBuf> {
    for _ in 0..32 {
        let candidate = dir.join(format!(".vezru-{}", unique_token()));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate private staging directory",
    ))
}

struct StagingCleanup(PathBuf);
impl Drop for StagingCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
fn verify_destination(dir: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    let path = if dir.is_absolute() {
        dir.to_owned()
    } else {
        std::env::current_dir()?.join(dir)
    };
    for component in path.ancestors() {
        if fs::metadata(component)?.file_attributes() & 0x400 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "destination includes a Windows reparse point",
            ));
        }
    }
    Ok(())
}
#[cfg(not(windows))]
fn verify_destination(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        Ok(())
    } else {
        Err(std::io::Error::other("destination is not a directory"))
    }
}
fn unique_token() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}

fn publish_no_replace(part: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..=10_000 {
        let candidate = if n == 1 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        match fs::hard_link(part, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many files with the same name",
    ))
}

fn filename_from_disposition(value: &str) -> Option<String> {
    let mut plain = None;
    for part in value.split(';').skip(1) {
        let (key, val) = part.trim().split_once('=')?;
        if key.eq_ignore_ascii_case("filename*") {
            let encoded = val.trim().trim_matches('"');
            let (_, data) = encoded.split_once("''")?;
            return percent_decode(data);
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(val.trim().trim_matches('"').to_owned());
        }
    }
    plain
}
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
fn sanitize_filename(input: &str) -> String {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or(input);
    let mut out: String = leaf.chars().filter(|c| !c.is_control() && !matches!(*c, ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
    out = out.trim().trim_matches('.').to_owned();
    let stem = out
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if out.is_empty() || reserved {
        out = "download.bin".into();
    }
    if out.encode_utf16().count() > 180 {
        let mut short = String::new();
        for c in out.chars() {
            if (short.encode_utf16().count() + c.len_utf16()) > 160 {
                break;
            }
            short.push(c);
        }
        out = short;
    }
    out
}
#[cfg(windows)]
fn mark_of_the_web(path: &Path) -> std::io::Result<()> {
    use std::fs::File;
    let ads = PathBuf::from(format!("{}:Zone.Identifier", path.display()));
    let mut f = File::create(ads)?;
    f.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sanitizes_paths_devices_and_bidi() {
        assert_eq!(sanitize_filename("C:\\evil\\CON.txt"), "download.bin");
        assert_eq!(
            sanitize_filename("../../nice\u{202e}exe.txt"),
            "niceexe.txt"
        );
    }
    #[test]
    fn disposition_prefer_extended_filename() {
        assert_eq!(
            filename_from_disposition(
                "attachment; filename=old.txt; filename*=UTF-8''new%20name.bin"
            )
            .as_deref(),
            Some("new name.bin")
        );
    }
    #[test]
    fn unsafe_urls_rejected() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let e = DownloadEngine::new().unwrap();
            let r = e.download("file:///x", Path::new("."), None).await;
            assert!(matches!(r, Err(DownloadError::Url(_))));
        });
    }
}
