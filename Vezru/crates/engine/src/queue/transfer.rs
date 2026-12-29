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
    Published(WorkMetrics),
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

pub(super) struct WorkerResources {
    pub(super) client: reqwest::Client,
    pub(super) updates: mpsc::Sender<Update>,
    pub(super) live: mpsc::Sender<LiveUpdate>,
    pub(super) cooldowns: Cooldowns,
    pub(super) reservations: Reservations,
    pub(super) performance: PerformanceOptions,
    #[cfg(test)]
    pub(super) write_fault_after: Option<u64>,
}

pub(super) async fn run(
    mut job: Job,
    mut stop: watch::Receiver<Stop>,
    resources: WorkerResources,
) -> (u64, u64, Outcome, u64) {
    let result = attempt(&mut job, &mut stop, &resources).await;
    let result = match result {
        Ok(()) => Outcome::Published(job.work),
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
    (job.id, job.generation, result, job.received)
}

async fn attempt(
    job: &mut Job,
    stop: &mut watch::Receiver<Stop>,
    resources: &WorkerResources,
) -> AttemptResult<()> {
    let WorkerResources {
        client,
        updates,
        live,
        cooldowns,
        reservations,
        performance,
        ..
    } = resources;
    let performance = *performance;
    let root = anchor_root(job)?;
    let filesystem = FileSystem::inspect(root.last().ok_or(QueueError::Destination)?)?;
    let _stage = anchor_stage(job)?;
    let payload = job.stage_path().join("payload.part");
    if !job.body_digest.is_empty() && !job.link_requires_restart {
        job.reused = job.bytes;
        job.fetched = 0;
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
                        check_stop(stop)?;
                        job.state = State::Publishing;
                        commit(updates, job).await?;
                        let prior = job.clone();
                        tokio::task::spawn_blocking(move || recover_publication(&prior))
                            .await
                            .map_err(|_| QueueError::Stopped)??;
                        return Ok(());
                    }
                }
            }
        }
        job.state = State::Checking;
        commit(updates, job).await?;
        return finalize(job, updates, stop, &payload, filesystem, true).await;
    }
    let source = String::from_utf8(unprotect(&job.secret)?).map_err(|_| QueueError::Link)?;
    let source = url(&source)?;
    let opened = open_payload(&payload)?;
    let payload_id = identity(&opened)?;
    let mut file = tokio::fs::File::from_std(opened);
    let mut ordered = Sha256::new();
    let mut offset = reconcile(job, &mut file, stop, &mut ordered).await?;
    if offset > 0
        && !job.expected.is_empty()
        && job.total.is_none_or(|total| offset == total)
        && hex::encode(ordered.clone().finalize()) == job.expected
        && file.metadata().await?.len() == offset
    {
        if job.body_source.is_empty() && fingerprint(source.as_str()) == job.resource {
            let mut policy_source = source.clone();
            policy_source.set_query(None);
            job.body_source = protect(policy_source.as_str().as_bytes())?;
        }
        if !job.body_source.is_empty() {
            file.sync_all().await?;
            drop(file);
            job.work.payload_syncs += 1;
            job.body_id = payload_id;
            job.body_digest = job.expected.clone();
            job.bytes = offset;
            job.link_requires_restart = false;
            job.reused = offset;
            job.fetched = 0;
            job.state = State::Checking;
            commit(updates, job).await?;
            return finalize(job, updates, stop, &payload, filesystem, true).await;
        }
    }
    if job.link_requires_restart
        && (offset == 0 || job.etag.is_empty() || job.total.is_none_or(|total| offset >= total))
    {
        return Err(QueueError::ReplacementUnproven.into());
    }
    if offset > 0 && job.total == Some(offset) {
        return Err(QueueError::CompleteUnproven.into());
    }
    if offset > 0 && (job.etag.is_empty() || job.total.is_none_or(|total| offset >= total)) {
        offset = 0;
        job.clear_representation();
        ordered = Sha256::new();
        job.reason =
            "Saved bytes did not have a reusable HTTP validator. Restarting from byte zero.".into();
    }
    if !job.link_requires_restart {
        // Commit any reduced coverage before truncating disk bytes.
        commit(updates, job).await?;
        file.set_len(offset).await?;
        file.seek(SeekFrom::Start(offset)).await?;
    }
    check_stop(stop)?;

    let mut response = request(client, &source, job, offset, stop, cooldowns, filesystem).await?;
    if offset != 0 && !range_matches(&response, job, offset) {
        if response.status() != StatusCode::OK
            && response.status() != StatusCode::PARTIAL_CONTENT
            && response.status() != StatusCode::RANGE_NOT_SATISFIABLE
        {
            return Err(http_error(&response));
        }
        if job.link_requires_restart {
            return Err(QueueError::ReplacementUnproven.into());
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
    if job.link_requires_restart {
        job.link_requires_restart = false;
        commit(updates, job).await?;
        file.set_len(offset).await?;
        file.seek(SeekFrom::Start(offset)).await?;
    }
    if offset == 0 && response.headers().contains_key(header::CONTENT_RANGE) {
        return Err(DownloadError::PartialResponse.into());
    }
    let effective = response.url().clone();
    let origin = fingerprint(&effective.origin().ascii_serialization());
    let resource = fingerprint(effective.as_str());
    let mut policy_source = effective;
    policy_source.set_fragment(None);
    policy_source.set_query(None);
    let protected_source = protect(policy_source.as_str().as_bytes())?;
    job.body_source = protected_source;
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

    let started = std::time::Instant::now();
    let mut pending = Pending::new(performance);
    let mut prefix = Vec::with_capacity(512);
    let mut received = 0u64;
    let mut sample = (std::time::Instant::now(), 0);
    loop {
        let read = tokio::select! {
            biased;
            _ = stop.changed() => {
                pending.checkpoint(job, &mut file, received, updates).await?;
                return Err(QueueError::Stopped.into());
            }
            _ = pending.wait() => {
                pending.checkpoint(job, &mut file, received, updates).await?;
                continue;
            }
            result = response.chunk() => result,
        };
        let chunk = match read {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                pending
                    .checkpoint(job, &mut file, received, updates)
                    .await?;
                return Err(AttemptError::Transient {
                    reason: "Connection ended before the response was complete. Saved checkpoints are available.",
                    retry_after: 0,
                    origin,
                });
            }
        };
        received = received
            .checked_add(chunk.len() as u64)
            .ok_or(QueueError::Record)?;
        job.received = received;
        let elapsed = sample.0.elapsed();
        if elapsed >= Duration::from_millis(250) {
            let bytes_per_second = (received - sample.1) as f64 / elapsed.as_secs_f64();
            let _ = live.try_send(LiveUpdate {
                id: job.id,
                generation: job.generation,
                received,
                bytes_per_second,
            });
            sample = (std::time::Instant::now(), received);
        }
        if offset == 0 && prefix.len() < 512 {
            prefix.extend_from_slice(&chunk[..chunk.len().min(512 - prefix.len())]);
            if crate::looks_like_html(&prefix) {
                return Err(DownloadError::HtmlPage.into());
            }
        }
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
            let (piece, remainder) = left.split_at(left.len().min(BLOCK - pending.block.len()));
            if pending.block.is_empty() {
                storage::check_free(&stage, if job.total.is_none() { BLOCK as u64 } else { 0 })?;
            }
            #[cfg(test)]
            if let Some(limit) = resources.write_fault_after {
                let written = offset + received - left.len() as u64;
                let allowed = limit.saturating_sub(written);
                if allowed < piece.len() as u64 {
                    file.write_all(&piece[..allowed as usize]).await?;
                    file.flush().await?;
                    return Err(io::Error::from(io::ErrorKind::StorageFull).into());
                }
            }
            file.write_all(piece).await?;
            reservation.written(piece.len() as u64)?;
            ordered.update(piece);
            pending.push(piece);
            left = remainder;
            if pending.ready() {
                pending
                    .checkpoint(job, &mut file, received - left.len() as u64, updates)
                    .await?;
            }
        }
    }
    pending
        .checkpoint(job, &mut file, received, updates)
        .await?;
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
    job.work.payload_syncs += 1;
    job.work.transfer = started.elapsed();
    drop(file);
    job.body_id = payload_id;
    job.body_digest = hash;
    job.bytes = count;
    job.state = State::Checking;
    commit(updates, job).await?;
    finalize(
        job,
        updates,
        stop,
        &payload,
        filesystem,
        performance.conservative_verify,
    )
    .await
}

async fn finalize(
    job: &mut Job,
    updates: &mpsc::Sender<Update>,
    stop: &watch::Receiver<Stop>,
    payload: &Path,
    filesystem: FileSystem,
    conservative: bool,
) -> AttemptResult<()> {
    let verification = std::time::Instant::now();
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
    let hash = job.body_digest.clone();
    if conservative || filesystem != FileSystem::Ntfs {
        let expected = hash.clone();
        let blocks = job.blocks.clone();
        let stop_disk = stop.clone();
        tokio::task::spawn_blocking(move || {
            verify_open_file(opened, &expected, &blocks, &stop_disk)
        })
        .await
        .map_err(|_| QueueError::Stopped)??;
    } else {
        drop(opened);
    }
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
    let policy_path = ready.clone();
    let policy_hash = hash.clone();
    let blocks = job.blocks.clone();
    let stop_policy = stop.clone();
    let checked = tokio::task::spawn_blocking(move || {
        crate::attachment::save(&policy_path, &policy_source).map_err(DownloadError::Attachment)?;
        verify_after_policy(
            &policy_path,
            &policy_hash,
            filesystem,
            &blocks,
            &stop_policy,
        )
    })
    .await
    .map_err(|_| QueueError::Stopped)??;
    job.work.verification = verification.elapsed();
    let publication = std::time::Instant::now();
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
            Ok(()) => {
                job.work.publication = publication.elapsed();
                return Ok(());
            }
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

struct Pending {
    block: Vec<u8>,
    blocks: Vec<Block>,
    bytes: usize,
    deadline: Option<tokio::time::Instant>,
    policy: PerformanceOptions,
}

impl Pending {
    fn new(policy: PerformanceOptions) -> Self {
        Self {
            block: Vec::with_capacity(BLOCK),
            blocks: Vec::with_capacity(policy.batch_bytes / BLOCK),
            bytes: 0,
            deadline: None,
            policy,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.bytes == 0 {
            self.deadline = self
                .policy
                .max_pending
                .map(|wait| tokio::time::Instant::now() + wait);
        }
        self.bytes += bytes.len();
        self.block.extend_from_slice(bytes);
        if self.block.len() == BLOCK {
            self.seal();
        }
    }

    fn seal(&mut self) {
        if !self.block.is_empty() {
            self.blocks.push(Block {
                size: self.block.len() as u64,
                hash: hex::encode(Sha256::digest(&self.block)),
            });
            self.block.clear();
        }
    }

    fn ready(&self) -> bool {
        self.bytes >= self.policy.batch_bytes
            || self
                .deadline
                .is_some_and(|at| at <= tokio::time::Instant::now())
    }

    async fn wait(&self) {
        if let Some(at) = self.deadline {
            tokio::time::sleep_until(at).await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    async fn checkpoint(
        &mut self,
        job: &mut Job,
        file: &mut tokio::fs::File,
        fetched: u64,
        updates: &mpsc::Sender<Update>,
    ) -> Result<()> {
        if self.bytes == 0 {
            return Ok(());
        }
        self.seal();
        file.flush().await?;
        file.sync_data().await?;
        for block in self.blocks.drain(..) {
            job.blocks.push(block);
        }
        self.bytes = 0;
        self.deadline = None;
        job.fetched = fetched;
        job.work.checkpoint_commits += 1;
        job.work.payload_syncs += 1;
        commit(updates, job).await
    }
}

fn verify_after_policy(
    path: &Path,
    digest: &str,
    filesystem: FileSystem,
    blocks: &Coverage,
    stop: &watch::Receiver<Stop>,
) -> Result<File> {
    let file = crate::open_staged_file(path, filesystem != FileSystem::Ntfs)?;
    verify_open_file(file, digest, blocks, stop)
}

fn verify_open_file(
    mut file: File,
    digest: &str,
    blocks: &Coverage,
    stop: &watch::Receiver<Stop>,
) -> Result<File> {
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; BLOCK];
    for block in blocks.ordered() {
        check_stop(stop)?;
        let bytes = &mut buffer[..block.size as usize];
        file.read_exact(bytes)?;
        if hex::encode(Sha256::digest(&*bytes)) != block.hash {
            return Err(QueueError::Stage);
        }
        hash.update(bytes);
    }
    if file.read(&mut buffer[..1])? != 0 || hex::encode(hash.finalize()) != digest {
        return Err(QueueError::Stage);
    }
    Ok(file)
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
        job.network.validate(&source)?;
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
            if network::blocked_dns(&error) {
                return QueueError::NetworkPolicy.into();
            }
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
        if job.network == Network::Public
            && response
                .remote_addr()
                .is_some_and(|address| !network::public(address.ip()))
        {
            return Err(QueueError::NetworkPolicy.into());
        }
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
