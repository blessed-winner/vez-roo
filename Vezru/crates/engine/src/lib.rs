//! Small, single-stream HTTP download engine. The public API is deliberately independent of the CLI.
use reqwest::StatusCode;
#[cfg(windows)]
use reqwest::{Client, Version, header};
#[cfg(windows)]
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::{fs, path::Path, time::Duration};
use thiserror::Error;

#[cfg(windows)]
mod attachment;
#[cfg(windows)]
pub mod queue;

#[derive(Debug, Error)]
pub enum DownloadError {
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
    #[error("Windows attachment checks failed; the file was not published: {0}")]
    Attachment(std::io::Error),
    #[error("the staged file changed during final checks; retry the download")]
    StagedFileChanged,
    #[error("invalid SHA-256: expected exactly 64 hexadecimal characters")]
    InvalidHash,
    #[error("filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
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

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(windows)]
fn response_filename(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(filename_from_disposition)
        .and_then(|name| sanitize_filename(&name))
        .unwrap_or_else(|| url_filename(response.url()))
}

#[cfg(windows)]
fn url_filename(url: &reqwest::Url) -> String {
    url.path_segments()
        .and_then(|mut parts| parts.next_back())
        .and_then(percent_decode)
        .and_then(|name| sanitize_filename(&name))
        .unwrap_or_else(|| "download.bin".to_owned())
}

#[cfg(windows)]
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
fn anchor_existing(dir: &Path) -> std::io::Result<Vec<fs::File>> {
    let parents: Vec<_> = dir.ancestors().collect();
    parents.into_iter().rev().map(open_directory).collect()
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

#[cfg(any(windows, test))]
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
#[cfg(any(windows, test))]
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
#[cfg(any(windows, test))]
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
    verify_staged_file_with(path, sha256, false)
}

#[cfg(windows)]
fn verify_staged_file_with(
    path: &Path,
    sha256: &str,
    rename: bool,
) -> Result<fs::File, DownloadError> {
    let mut file = open_staged_file(path, rename)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    if hex::encode(hash.finalize()) != sha256 {
        return Err(DownloadError::StagedFileChanged);
    }
    Ok(file)
}

#[cfg(windows)]
fn open_staged_file(path: &Path, rename: bool) -> Result<fs::File, DownloadError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let file = fs::OpenOptions::new()
        .read(true)
        .access_mode(0x80000000 | if rename { 0x00010000 } else { 0 }) // GENERIC_READ | DELETE
        .share_mode(1) // FILE_SHARE_READ
        .custom_flags(0x00200000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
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

    #[cfg(windows)]
    #[test]
    fn unsafe_urls_rejected() {
        assert!(queue::url("file:///x").is_err());
        assert!(queue::url("http://user:password@localhost/").is_err());
    }
}
