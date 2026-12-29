use super::*;
use reqwest::{Response, StatusCode, header};
use std::{
    io::SeekFrom,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
};
use storage::{FileSystem, Reservations};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub(super) const BLOCK: usize = 1024 * 1024;

pub(super) enum Outcome {
    Published,
    Transient {
        reason: String,
        retry_after: u64,
        origin: String,
    },
    Bad(QueueError),
}

enum AttemptError {
    Bad(QueueError),
    Transient {
        reason: &'static str,
        retry_after: u64,
        origin: String,
    },
}

impl From<QueueError> for AttemptError {
    fn from(error: QueueError) -> Self {
        Self::Bad(error)
    }
}
impl From<DownloadError> for AttemptError {
    fn from(error: DownloadError) -> Self {
        QueueError::from(error).into()
    }
}
impl From<io::Error> for AttemptError {
    fn from(error: io::Error) -> Self {
        QueueError::from(error).into()
    }
}

type AttemptResult<T> = std::result::Result<T, AttemptError>;

pub(super) async fn run(
    client: reqwest::Client,
    mut job: Job,
    updates: mpsc::Sender<Update>,
    mut stop: watch::Receiver<Stop>,
    cooldowns: Cooldowns,
    reservations: Reservations,
) -> (u64, u64, Outcome) {
    let result = attempt(
        &client,
        &mut job,
        &updates,
        &mut stop,
        &cooldowns,
        &reservations,
    )
    .await;
    let result = match result {
        Ok(()) => Outcome::Published,
        Err(AttemptError::Bad(error)) => Outcome::Bad(error),
        Err(AttemptError::Transient {
            reason,
            retry_after,
            origin,
        }) => Outcome::Transient {
            reason: reason.into(),
            retry_after,
            origin,
        },
    };
    (job.id, job.generation, result)
}

async fn attempt(
    client: &reqwest::Client,
    job: &mut Job,
    updates: &mpsc::Sender<Update>,
    stop: &mut watch::Receiver<Stop>,
    cooldowns: &Cooldowns,
    reservations: &Reservations,
) -> AttemptResult<()> {
    let root = anchor_root(job)?;
    let filesystem = FileSystem::inspect(root.last().ok_or(QueueError::Destination)?)?;
    let _stage = anchor_stage(job)?;
    let payload = job.stage_path().join("payload.part");
    if !job.body_digest.is_empty() {
        if !job.target.is_empty() && !job.file_id.is_empty() {
            let target = job.root.join(&job.target);
            if target.try_exists()? {
                if filesystem != FileSystem::Ntfs {
                    let ready = job.stage_path().join("attachment").join(&job.name);
                    if !ready.try_exists()? {
                        return Err(QueueError::Stage.into());
                    }
                } else {
                    let existing = open_existing_read(&target)?;
                    if identity(&existing)? == job.file_id {
                        drop(existing);
                        recover_publication(job)?;
                        return Ok(());
                    }
                }
            }
        }
        job.state = State::Checking;
        commit(updates, job).await?;
        return finalize(job, updates, stop, &payload, filesystem).await;
    }
    let source = String::from_utf8(unprotect(&job.secret)?).map_err(|_| QueueError::Link)?;
    let source = url(&source)?;
    let opened = open_payload(&payload)?;
    let payload_id = identity(&opened)?;
    let mut file = tokio::fs::File::from_std(opened);
    let mut ordered = Sha256::new();
    let mut offset = reconcile(job, &mut file, stop, &mut ordered).await?;
    if offset > 0 && (job.etag.is_empty() || job.total.is_none_or(|total| offset >= total)) {
        offset = 0;
        job.clear_representation();
        ordered = Sha256::new();
        job.reason =
            "Saved bytes did not have a reusable HTTP validator. Restarting from byte zero.".into();
    }
    // Commit any reduced coverage before truncating disk bytes.
    commit(updates, job).await?;
    file.set_len(offset).await?;
    file.seek(SeekFrom::Start(offset)).await?;
    check_stop(stop)?;

    let mut response = request(client, &source, job, offset, stop, cooldowns, filesystem).await?;
    if offset != 0 && !range_matches(&response, job, offset) {
        if response.status() != StatusCode::OK
            && response.status() != StatusCode::PARTIAL_CONTENT
            && response.status() != StatusCode::RANGE_NOT_SATISFIABLE
        {
            return Err(http_error(&response));
        }
        job.reason = "The server changed the file or did not honor the requested range. Restarting from byte zero.".into();
        job.clear_representation();
        ordered = Sha256::new();
        commit(updates, job).await?;
        file.set_len(0).await?;
        file.seek(SeekFrom::Start(0)).await?;
        offset = 0;
        if response.status() != StatusCode::OK {
            response = request(client, &source, job, 0, stop, cooldowns, filesystem).await?;
        }
    }
    if offset == 0 && response.status() != StatusCode::OK {
        return Err(http_error(&response));
    }
    let (length, ambiguous) = crate::response_framing(&response)?;
    if offset == 0 && response.headers().contains_key(header::CONTENT_RANGE) {
        return Err(DownloadError::PartialResponse.into());
    }
    let effective = response.url().clone();
    let origin = fingerprint(&effective.origin().ascii_serialization());
    let resource = fingerprint(effective.as_str());
    if offset == 0 {
        job.name = crate::response_filename(&response);
        job.resource = resource;
        job.etag = strong_etag(&response).unwrap_or_default().to_owned();
        job.total = length;
    }
    filesystem.check_size(job.total.unwrap_or(0))?;
    let stage = job.stage_path();
    let reservation = reservations.reserve(
        job.id,
        &job.root_id[..8],
        &stage,
        job.total.unwrap_or(offset).saturating_sub(offset),
    )?;
    job.reused = offset;
    job.fetched = 0;
    job.ready_at = 0;
    job.state = State::Transferring;
    commit(updates, job).await?;

    let mut block = Vec::with_capacity(BLOCK);
    let mut prefix = Vec::with_capacity(512);
    let mut received = 0u64;
    loop {
        let read = tokio::select! {
            biased;
            _ = stop.changed() => {
                checkpoint(job, &mut file, &mut block, received, updates).await?;
                return Err(QueueError::Stopped.into());
            }
            result = response.chunk() => result,
        };
        let chunk = match read {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                checkpoint(job, &mut file, &mut block, received, updates).await?;
                return Err(AttemptError::Transient {
                    reason: "Connection ended before the response was complete. Saved checkpoints are available.",
                    retry_after: 0,
                    origin,
                });
            }
        };
        if offset == 0 && prefix.len() < 512 {
            prefix.extend_from_slice(&chunk[..chunk.len().min(512 - prefix.len())]);
            if crate::looks_like_html(&prefix) {
                return Err(DownloadError::HtmlPage.into());
            }
        }
        received = received
            .checked_add(chunk.len() as u64)
            .ok_or(QueueError::Record)?;
        if length.is_some_and(|length| received > length)
            || job
                .total
                .is_some_and(|total| offset.saturating_add(received) > total)
        {
            return Err(QueueError::Representation.into());
        }
        filesystem.check_size(offset.checked_add(received).ok_or(QueueError::Record)?)?;
        let mut left = chunk.as_ref();
        while !left.is_empty() {
            let (piece, remainder) = left.split_at(left.len().min(BLOCK - block.len()));
            if block.is_empty() {
                storage::check_free(&stage, if job.total.is_none() { BLOCK as u64 } else { 0 })?;
            }
            file.write_all(piece).await?;
            reservation.written(piece.len() as u64)?;
            ordered.update(piece);
            block.extend_from_slice(piece);
            left = remainder;
            if block.len() == BLOCK {
                checkpoint(
                    job,
                    &mut file,
                    &mut block,
                    received - left.len() as u64,
                    updates,
                )
                .await?;
            }
        }
    }
    checkpoint(job, &mut file, &mut block, received, updates).await?;
    let count = offset.checked_add(received).ok_or(QueueError::Record)?;
    if length.is_some_and(|length| received != length)
        || job.total.is_some_and(|total| count != total)
    {
        return Err(AttemptError::Transient {
            reason: "Response size did not match the promised size.",
            retry_after: 0,
            origin,
        });
    }
    if ambiguous && job.expected.is_empty() {
        return Err(QueueError::Ambiguous.into());
    }
    let hash = hex::encode(ordered.finalize());
    if !job.expected.is_empty() && hash != job.expected {
        return Err(QueueError::Checksum.into());
    }
    file.sync_all().await?;
    drop(file);
    let mut policy_source = effective;
    policy_source.set_fragment(None);
    policy_source.set_query(None);
    job.body_source = protect(policy_source.as_str().as_bytes())?;
    job.body_id = payload_id;
    job.body_digest = hash;
    job.bytes = count;
    job.state = State::Checking;
    commit(updates, job).await?;
    finalize(job, updates, stop, &payload, filesystem).await
}

async fn finalize(
    job: &mut Job,
    updates: &mpsc::Sender<Update>,
    stop: &watch::Receiver<Stop>,
    payload: &Path,
    filesystem: FileSystem,
) -> AttemptResult<()> {
    check_stop(stop)?;
    if job.coverage() != job.bytes || (!job.expected.is_empty() && job.expected != job.body_digest)
    {
        return Err(QueueError::Stage.into());
    }
    let attachment = job.stage_path().join("attachment");
    match fs::create_dir(&attachment) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let _attachment = open_directory(&attachment)?;
    let ready = attachment.join(&job.name);
    let fresh_payload = filesystem == FileSystem::Ntfs || payload.try_exists()?;
    let input = if fresh_payload { payload } else { &ready };
    let opened = open_existing_payload(input)?;
    if fresh_payload && identity(&opened)? != job.body_id {
        return Err(QueueError::Stage.into());
    }
    let mut file = tokio::fs::File::from_std(opened);
    let hash = verify_all(job, &mut file, stop).await?;
    if hash != job.body_digest {
        return Err(QueueError::Stage.into());
    }
    drop(file);
    check_stop(stop)?;
    if filesystem == FileSystem::Ntfs {
        match fs::remove_file(&ready) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        fs::hard_link(payload, &ready)?;
    } else if fresh_payload {
        let payload = crate::verify_staged_file_with(payload, &hash, true)?;
        if identity(&payload)? != job.body_id {
            return Err(QueueError::Stage.into());
        }
        platform::rename_open_file(&payload, &ready)?;
    }
    let source = String::from_utf8(unprotect(&job.body_source)?).map_err(|_| QueueError::Link)?;
    let policy_source = url(&source)?;
    if filesystem != FileSystem::Ntfs && !is_loopback(&policy_source) {
        return Err(QueueError::OriginPolicy.into());
    }
    crate::attachment::save(&ready, &policy_source).map_err(DownloadError::Attachment)?;
    let checked = crate::verify_staged_file_with(&ready, &hash, filesystem != FileSystem::Ntfs)?;
    job.file_id = identity(&checked)?;
    if filesystem == FileSystem::Ntfs && job.file_id != job.body_id {
        return Err(QueueError::Stage.into());
    }
    job.sha256 = hash;
    let (stem, ext) = job
        .name
        .rsplit_once('.')
        .map_or((job.name.as_str(), ""), |(stem, ext)| (stem, ext));
    let stem = stem.to_owned();
    let ext = if ext.is_empty() {
        String::new()
    } else {
        format!(".{ext}")
    };
    for suffix in 1..=10_000 {
        check_stop(stop)?;
        job.target = if suffix == 1 {
            job.name.clone()
        } else {
            format!("{stem} ({suffix}){ext}")
        };
        job.state = State::Publishing;
        // The publication intent and exact file identity must be durable
        // before any operation makes a destination filename visible.
        commit(updates, job).await?;
        let target = job.root.join(&job.target);
        let result = if filesystem == FileSystem::Ntfs {
            fs::hard_link(&ready, &target)
        } else {
            platform::rename_open_file(&checked, &target)
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many files with the same name",
    )
    .into())
}

fn open_payload(path: &Path) -> Result<File> {
    open_payload_with(path, true)
}

fn open_existing_payload(path: &Path) -> Result<File> {
    open_payload_with(path, false)
}

fn open_existing_read(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x00200000)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err(QueueError::Stage);
    }
    Ok(file)
}

pub(super) fn validate_legacy(job: &Job) -> Result<()> {
    use std::io::Read;
    if job.coverage() == 0 {
        return Ok(());
    }
    let mut file = open_existing_payload(&job.stage_path().join("payload.part"))?;
    let mut buffer = vec![0; BLOCK];
    for block in job.blocks.ordered() {
        let bytes = &mut buffer[..block.size as usize];
        file.read_exact(bytes)?;
        if hex::encode(Sha256::digest(bytes)) != block.hash {
            return Err(QueueError::Stage);
        }
    }
    Ok(())
}

fn open_payload_with(path: &Path, create: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .share_mode(1)
        .custom_flags(0x00200000)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
        return Err(QueueError::Stage);
    }
    Ok(file)
}

async fn reconcile(
    job: &mut Job,
    file: &mut tokio::fs::File,
    stop: &watch::Receiver<Stop>,
    ordered: &mut Sha256,
) -> Result<u64> {
    let mut buffer = vec![0; BLOCK];
    let mut offset = 0u64;
    for (index, block) in job.blocks.ordered().iter().enumerate() {
        check_stop(stop)?;
        let bytes = &mut buffer[..block.size as usize];
        match file.read_exact(bytes).await {
            Ok(_) if hex::encode(Sha256::digest(&*bytes)) == block.hash => {
                offset += block.size;
                ordered.update(bytes);
            }
            Ok(_) => {
                job.blocks.truncate(index as u64);
                job.reason =
                    "A saved checkpoint changed. Only the verified prefix can be reused.".into();
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                job.blocks.truncate(index as u64);
                job.reason =
                    "The staging file was truncated. Only the verified prefix can be reused."
                        .into();
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(offset)
}

async fn verify_all(
    job: &Job,
    file: &mut tokio::fs::File,
    stop: &watch::Receiver<Stop>,
) -> Result<String> {
    file.seek(SeekFrom::Start(0)).await?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; BLOCK];
    for block in job.blocks.ordered() {
        check_stop(stop)?;
        let bytes = &mut buffer[..block.size as usize];
        file.read_exact(bytes).await?;
        if hex::encode(Sha256::digest(&*bytes)) != block.hash {
            return Err(QueueError::Stage);
        }
        hash.update(bytes);
    }
    if file.read(&mut buffer[..1]).await? != 0 {
        return Err(QueueError::Stage);
    }
    Ok(hex::encode(hash.finalize()))
}

async fn checkpoint(
    job: &mut Job,
    file: &mut tokio::fs::File,
    block: &mut Vec<u8>,
    fetched: u64,
    updates: &mpsc::Sender<Update>,
) -> Result<()> {
    if block.is_empty() {
        return Ok(());
    }
    file.flush().await?;
    file.sync_data().await?;
    job.blocks.push(Block {
        size: block.len() as u64,
        hash: hex::encode(Sha256::digest(&*block)),
    });
    job.fetched = fetched;
    block.clear();
    commit(updates, job).await
}

fn check_stop(stop: &watch::Receiver<Stop>) -> Result<()> {
    if *stop.borrow() == Stop::No {
        Ok(())
    } else {
        Err(QueueError::Stopped)
    }
}

fn strong_etag(response: &Response) -> Option<&str> {
    let values = response.headers().get_all(header::ETAG);
    let mut values = values.iter();
    let tag = values.next()?.to_str().ok()?;
    let opaque = tag.strip_prefix('"')?.strip_suffix('"')?;
    if values.next().is_some()
        || !opaque
            .bytes()
            .all(|c| c == 0x21 || (0x23..=0x7e).contains(&c))
    {
        return None;
    }
    Some(tag)
}

fn range_matches(response: &Response, job: &Job, offset: u64) -> bool {
    if response.status() != StatusCode::PARTIAL_CONTENT
        || fingerprint(response.url().as_str()) != job.resource
        || strong_etag(response) != Some(job.etag.as_str())
    {
        return false;
    }
    let Some(total) = job.total else {
        return false;
    };
    let ranges = response.headers().get_all(header::CONTENT_RANGE);
    let mut ranges = ranges.iter();
    let Some(range) = ranges.next() else {
        return false;
    };
    if ranges.next().is_some() {
        return false;
    }
    let expected = format!("bytes {offset}-{}/{total}", total - 1);
    let Ok((length, ambiguous)) = crate::response_framing(response) else {
        return false;
    };
    range.as_bytes() == expected.as_bytes()
        && !ambiguous
        && length.is_none_or(|length| length == total - offset)
}

async fn request(
    client: &reqwest::Client,
    source: &Url,
    job: &Job,
    offset: u64,
    stop: &mut watch::Receiver<Stop>,
    cooldowns: &Cooldowns,
    filesystem: FileSystem,
) -> AttemptResult<Response> {
    let mut source = source.clone();
    for _ in 0..=10 {
        if filesystem != FileSystem::Ntfs && !is_loopback(&source) {
            return Err(QueueError::OriginPolicy.into());
        }
        let origin = fingerprint(&source.origin().ascii_serialization());
        let until = cooldowns
            .lock()
            .map_err(|_| QueueError::Stopped)?
            .get(&origin)
            .copied()
            .unwrap_or(0);
        if until > now() {
            return Err(AttemptError::Transient {
                reason: "This host is cooling down before another request.",
                retry_after: until.saturating_sub(now()),
                origin,
            });
        }
        let mut request = client
            .get(source.clone())
            .header(header::ACCEPT_ENCODING, "identity");
        // A validator belongs to this specific URL. In particular, it must not
        // be sent to a different destination that appears during a redirect.
        if offset > 0 && fingerprint(source.as_str()) == job.resource {
            request = request
                .header(header::RANGE, format!("bytes={offset}-"))
                .header(header::IF_RANGE, &job.etag);
        }
        let result = tokio::select! {
            biased;
            _ = stop.changed() => return Err(QueueError::Stopped.into()),
            response = request.send() => response,
        };
        let response = result.map_err(|error| {
            if error.is_timeout() || error.is_connect() {
                AttemptError::Transient {
                    reason: "Connection stalled or failed; retry scheduled.",
                    retry_after: 0,
                    origin,
                }
            } else {
                DownloadError::from(error).into()
            }
        })?;
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(DownloadError::Request(
                "redirect was missing a valid target",
            ))?;
        let next = source
            .join(location)
            .map_err(|_| DownloadError::Request("redirect target is invalid"))?;
        let next =
            url(next.as_str()).map_err(|_| DownloadError::Request("redirect target is invalid"))?;
        if source.scheme() == "https" && next.scheme() == "http" {
            return Err(DownloadError::Request("HTTPS downgrade redirect blocked").into());
        }
        source = next;
    }
    Err(DownloadError::Request("redirect limit reached").into())
}

fn http_error(response: &Response) -> AttemptError {
    let status = response.status();
    if matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
        let delay = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(platform::retry_after)
            .unwrap_or(if matches!(status.as_u16(), 429 | 503) {
                5
            } else {
                0
            });
        return AttemptError::Transient {
            reason: "Server requested a retry or is temporarily unavailable.",
            retry_after: delay,
            origin: fingerprint(&response.url().origin().ascii_serialization()),
        };
    }
    DownloadError::Http(status).into()
}

pub(super) fn recover_publication(job: &Job) -> Result<()> {
    let root = anchor_root(job)?;
    let filesystem = FileSystem::inspect(root.last().ok_or(QueueError::Destination)?)?;
    let _stage = anchor_stage(job)?;
    let directory = job.stage_path().join("attachment");
    let _attachment = open_directory(&directory)?;
    let ready = directory.join(&job.name);
    let checked =
        crate::verify_staged_file_with(&ready, &job.sha256, filesystem != FileSystem::Ntfs)?;
    if identity(&checked)? != job.file_id {
        return Err(QueueError::Stage);
    }
    let target = job.root.join(&job.target);
    if filesystem != FileSystem::Ntfs {
        // FAT identifiers can change on rename. A missing alias is left for explicit review.
        platform::rename_open_file(&checked, &target)?;
        return Ok(());
    }
    match fs::hard_link(&ready, &target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = crate::verify_staged_file(&target, &job.sha256)?;
            if identity(&existing)? == job.file_id {
                Ok(())
            } else {
                Err(QueueError::Stage)
            }
        }
        Err(error) => Err(error.into()),
    }
}
