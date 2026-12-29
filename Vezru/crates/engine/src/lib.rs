//! Small, single-stream HTTP download engine. The public API is deliberately independent of the CLI.
use reqwest::{Client, StatusCode, Url, Version, header};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::io::AsyncWriteExt;

#[cfg(windows)]
mod attachment;
#[cfg(windows)]
pub mod queue;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("invalid URL: {0}")]
    Url(String),
    #[error("request failed: {0}")]
    Request(&'static str),
    #[error("server returned HTTP {0}")]
    Http(StatusCode),
    #[error("server returned a partial response to a fresh download")]
    PartialResponse,
    #[error("unsupported content encoding; use a server that can send the original file bytes")]
    ContentEncoding,
    #[error("unsupported or conflicting HTTP transfer framing")]
    Framing,
    #[error("the response looks like an HTML page, not a file; provide a direct download URL")]
    HtmlPage,
    #[error(
        "server closed the connection without verifiable framing. Unverified bytes are in {0}. Retry with a trusted SHA-256 or delete this staging file"
    )]
    AmbiguousLength(PathBuf),
    #[error("Windows attachment checks failed; the file was not published: {0}")]
    Attachment(std::io::Error),
    #[error("the staged file changed during final checks; retry the download")]
    StagedFileChanged,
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
    pub expected_bytes: Option<u64>,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub bytes: u64,
    pub total: Option<u64>,
    pub bytes_per_second: f64,
    pub eta: Option<Duration>,
}

impl From<reqwest::Error> for DownloadError {
    fn from(error: reqwest::Error) -> Self {
        // Neither the request URL nor the underlying error chain is safe to display.
        Self::Request(if error.is_redirect() {
            "redirect blocked or redirect limit reached; try the direct file link"
        } else if error.is_timeout() {
            "connection or read timed out; retry the download"
        } else if error.is_body() || error.is_decode() {
            "the response body did not finish cleanly; retry the download"
        } else {
            "check the link, network connection and server certificate"
        })
    }
}

#[derive(Clone)]
pub struct DownloadEngine {
    client: Client,
}

impl DownloadEngine {
    fn client_builder() -> reqwest::ClientBuilder {
        Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(90))
            .referer(false)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
    }

    pub fn new() -> Result<Self, DownloadError> {
        let client = Self::client_builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() > 10 {
                    return attempt.error("redirect limit reached");
                }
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
        self.download_with_progress(raw_url, dir, expected_sha256, |_| {})
            .await
    }

    pub async fn download_with_progress(
        &self,
        raw_url: &str,
        dir: &Path,
        expected_sha256: Option<&str>,
        progress: impl FnMut(Progress),
    ) -> Result<DownloadResult, DownloadError> {
        self.transfer(
            raw_url,
            dir,
            expected_sha256,
            progress,
            async |file, bytes| file.write_all(bytes).await,
        )
        .await
    }

    async fn transfer(
        &self,
        raw_url: &str,
        dir: &Path,
        expected_sha256: Option<&str>,
        mut progress: impl FnMut(Progress),
        mut write_chunk: impl AsyncFnMut(&mut tokio::fs::File, &[u8]) -> std::io::Result<()>,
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
        let mut response = self
            .client
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await?;
        if response.status() == StatusCode::PARTIAL_CONTENT
            || response.headers().contains_key(header::CONTENT_RANGE)
        {
            return Err(DownloadError::PartialResponse);
        }
        if response.status() != StatusCode::OK {
            return Err(DownloadError::Http(response.status()));
        }
        let (total, ambiguous) = response_framing(&response)?;
        let name = response_filename(&response);
        let dir = std::path::absolute(dir)?;
        let _destination = open_destination(&dir)?;
        let staging = create_staging_dir(&dir)?;
        let mut cleanup = StagingCleanup(Some(staging.clone()));
        #[cfg(windows)]
        let _staging_anchor = open_directory(&staging)?;
        let part = staging.join("payload.part");
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .await?;
        let mut hasher = Sha256::new();
        let mut bytes = 0u64;
        let mut prefix = Vec::with_capacity(512);
        let mut last_update = Instant::now();
        let mut last_bytes = 0;
        progress(Progress {
            bytes,
            total,
            bytes_per_second: 0.0,
            eta: None,
        });
        while let Some(chunk) = response.chunk().await? {
            if prefix.len() < 512 {
                prefix.extend_from_slice(&chunk[..chunk.len().min(512 - prefix.len())]);
                if looks_like_html(&prefix) {
                    return Err(DownloadError::HtmlPage);
                }
            }
            write_chunk(&mut file, &chunk).await?;
            hasher.update(&chunk);
            bytes = bytes
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| std::io::Error::other("byte count overflow"))?;
            let now = Instant::now();
            let elapsed = now.duration_since(last_update);
            if elapsed >= Duration::from_millis(500) {
                let rate = (bytes - last_bytes) as f64 / elapsed.as_secs_f64();
                let eta = total.filter(|_| rate > 0.0).and_then(|total| {
                    Duration::try_from_secs_f64(total.saturating_sub(bytes) as f64 / rate).ok()
                });
                progress(Progress {
                    bytes,
                    total,
                    bytes_per_second: rate,
                    eta,
                });
                last_update = now;
                last_bytes = bytes;
            }
        }
        if let Some(expected_len) = total
            && bytes != expected_len
        {
            return Err(DownloadError::SizeMismatch {
                expected: expected_len,
                actual: bytes,
            });
        }
        let actual_hash = hex::encode(hasher.finalize());
        if let Some(expected_hash) = expected.as_ref()
            && &actual_hash != expected_hash
        {
            return Err(DownloadError::HashMismatch {
                expected: expected_hash.clone(),
                actual: actual_hash,
            });
        }
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        if ambiguous && expected.is_none() {
            cleanup.0 = None;
            return Err(DownloadError::AmbiguousLength(part));
        }
        #[cfg(windows)]
        let part = {
            let attachment_path = staging.join(&name);
            fs::rename(&part, &attachment_path)?;
            let mut source = response.url().clone();
            source.set_query(None);
            source.set_fragment(None);
            attachment::save(&attachment_path, &source).map_err(DownloadError::Attachment)?;
            attachment_path
        };
        #[cfg(windows)]
        let _checked_file = verify_staged_file(&part, &actual_hash)?;
        let target = publish_no_replace(&part, &dir, &name)?;
        Ok(DownloadResult {
            path: target,
            bytes,
            expected_bytes: total,
            sha256: actual_hash,
        })
    }
}

fn response_framing(response: &reqwest::Response) -> Result<(Option<u64>, bool), DownloadError> {
    if response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(DownloadError::ContentEncoding);
    }
    let total = response.content_length();
    let encoding = response.headers().get_all(header::TRANSFER_ENCODING);
    let mut encodings = encoding.iter();
    let chunked = encodings
        .next()
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"chunked"));
    if (encoding.iter().next().is_some() && !chunked)
        || encodings.next().is_some()
        || (chunked && response.headers().contains_key(header::CONTENT_LENGTH))
    {
        return Err(DownloadError::Framing);
    }
    let ambiguous = total.is_none()
        && !chunked
        && matches!(response.version(), Version::HTTP_10 | Version::HTTP_11);
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(';').next().is_some_and(|mime| {
                mime.trim().eq_ignore_ascii_case("text/html")
                    || mime.trim().eq_ignore_ascii_case("application/xhtml+xml")
            })
        })
    {
        return Err(DownloadError::HtmlPage);
    }
    Ok((total, ambiguous))
}

fn response_filename(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(filename_from_disposition)
        .and_then(|name| sanitize_filename(&name))
        .or_else(|| {
            response
                .url()
                .path_segments()
                .and_then(|mut s| s.next_back())
                .and_then(percent_decode)
                .and_then(|name| sanitize_filename(&name))
        })
        .unwrap_or_else(|| "download.bin".to_owned())
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let prefix = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    [
        "<!doctype html",
        "<html",
        "<head",
        "<script",
        "<body",
        "<!--",
    ]
    .iter()
    .any(|tag| prefix.starts_with(tag))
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

struct StagingCleanup(Option<PathBuf>);
impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(windows)]
fn open_destination(dir: &Path) -> std::io::Result<Vec<fs::File>> {
    let parents: Vec<_> = dir.ancestors().collect();
    let mut guards = Vec::new();
    for path in parents.into_iter().rev() {
        match open_directory(path) {
            Ok(guard) => guards.push(guard),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Err(error) = fs::create_dir(path)
                    && error.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(error);
                }
                guards.push(open_directory(path)?);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(guards)
}

#[cfg(windows)]
fn open_directory(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    // Hold each component open without sharing deletion. Open the component
    // itself so a junction or symlink cannot redirect the next operation.
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "destination component is not a regular directory or is a reparse point",
        ));
    }
    Ok(handle)
}

#[cfg(not(windows))]
fn open_destination(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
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
    let mut extended = None;
    let mut quoted = false;
    let mut escaped = false;
    let parameters = value.split(|c| {
        if escaped {
            escaped = false;
            return false;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => return true,
            _ => {}
        }
        false
    });
    for part in parameters.skip(1) {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("filename*") {
            if let Some((charset, rest)) = val.split_once('\'')
                && charset.eq_ignore_ascii_case("utf-8")
                && let Some((_, encoded)) = rest.split_once('\'')
            {
                extended = percent_decode(encoded);
            }
        } else if key.eq_ignore_ascii_case("filename") {
            plain = if let Some(inner) = val.strip_prefix('"') {
                inner.strip_suffix('"').map(str::to_owned)
            } else {
                Some(val.to_owned())
            };
        }
    }
    extended.filter(|name| !name.is_empty()).or(plain)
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
fn sanitize_filename(input: &str) -> Option<String> {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or(input);
    let leaf = leaf.split(':').next().unwrap_or_default();
    let mut out: String = leaf.chars().filter(|c| !c.is_control() && !matches!(*c, ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
    out = out
        .trim_start_matches([' ', '.'])
        .trim_end_matches([' ', '.'])
        .to_owned();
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
            | "COM¹"
            | "COM²"
            | "COM³"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT¹"
            | "LPT²"
            | "LPT³"
            | "CONIN$"
            | "CONOUT$"
    );
    if out.is_empty() || reserved {
        return None;
    }
    if out.encode_utf16().count() > 180 {
        let (stem, suffix) = out
            .rsplit_once('.')
            .filter(|(_, suffix)| !suffix.is_empty() && suffix.encode_utf16().count() <= 24)
            .map_or((out.as_str(), None), |(stem, suffix)| (stem, Some(suffix)));
        let budget = 180 - suffix.map_or(0, |suffix| 1 + suffix.encode_utf16().count());
        let mut units = 0;
        let mut short: String = stem
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= budget
            })
            .collect::<String>()
            .trim_end_matches([' ', '.'])
            .to_owned();
        if let Some(suffix) = suffix {
            short.push('.');
            short.push_str(suffix);
        }
        out = short;
    }
    Some(out)
}
#[cfg(windows)]
fn verify_staged_file(path: &Path, sha256: &str) -> Result<fs::File, DownloadError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let mut file = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .custom_flags(0x00200000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err(DownloadError::StagedFileChanged);
    }
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    if hex::encode(hash.finalize()) != sha256 {
        return Err(DownloadError::StagedFileChanged);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sanitizes_paths_devices_and_bidi() {
        assert_eq!(sanitize_filename("C:\\evil\\CON.txt"), None);
        assert_eq!(
            sanitize_filename("../../nice\u{202e}exe.txt").as_deref(),
            Some("niceexe.txt")
        );
        assert_eq!(
            sanitize_filename("report.txt:evil.exe").as_deref(),
            Some("report.txt")
        );
        assert_eq!(sanitize_filename("LPT².bin"), None);
        let long = sanitize_filename(&format!("{}.mp4", "🙂".repeat(100))).unwrap();
        assert!(long.ends_with(".mp4") && long.encode_utf16().count() <= 180);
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
        assert_eq!(
            filename_from_disposition(
                "attachment; filename=\"two; parts.txt\"; filename*=UTF-8''%zz"
            )
            .as_deref(),
            Some("two; parts.txt")
        );
    }

    #[tokio::test]
    async fn write_failure_after_partial_write_cleans_staging() {
        use tokio::{io::AsyncReadExt, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata")
                .await
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let result = DownloadEngine::new()
            .unwrap()
            .transfer(
                &format!("http://{address}/disk.bin"),
                dir.path(),
                None,
                |_| {},
                async |file, chunk| {
                    file.write_all(&chunk[..1]).await?;
                    file.flush().await?;
                    Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
                },
            )
            .await;
        server.await.unwrap();
        assert!(
            matches!(result, Err(DownloadError::Io(error)) if error.kind() == std::io::ErrorKind::StorageFull)
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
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
