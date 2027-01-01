//! Persistent Windows queue. Workers move bytes; the scheduler alone commits job state.
mod coverage;
mod network;
mod platform;
mod service;
mod storage;
#[cfg(test)]
mod tests;
mod transfer;

use crate::{DownloadError, open_directory};
use coverage::Coverage;
use network::Network;
use platform::{Database, decode_path, encode_path, identity, protect, unprotect};
use reqwest::Url;
pub use service::{
    Aggregate, CommandAck, CommandFailure, CommandFailureKind, Engine, EngineCommand, EngineEvent,
    EngineOptions, EngineResponse, JobFilter, QueuePage, file_category,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};

type Result<T> = std::result::Result<T, QueueError>;

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("another Vezru process owns this queue")]
    Owned,
    #[error("queue database error (SQLite code {0})")]
    Database(i32),
    #[error("queue record is damaged or from an unsupported version")]
    Record,
    #[error("the link could not be protected or recovered; supply it again")]
    Link,
    #[error("unknown job")]
    Missing,
    #[error("that action is unavailable in the current job state")]
    State,
    #[error("the approved destination is unavailable or has changed")]
    Destination,
    #[error("the staged file or folder has changed; review this job")]
    Stage,
    #[error("this filesystem or network location is unsupported; choose a local NTFS destination")]
    UnsupportedVolume,
    #[error("approve a writable staging root on the destination drive using --staging-root")]
    StagingRequired,
    #[error("the destination, application state and staging paths must not overlap")]
    StorageOverlap,
    #[error("insufficient storage for the remaining download and queue overhead")]
    StorageFull,
    #[error(
        "the response exceeded the explicit download byte budget; no over-budget bytes were written"
    )]
    DataBudget,
    #[error("FAT32 supports at most 4,294,967,295 bytes per file; choose another destination")]
    FileSizeLimit,
    #[error(
        "this volume cannot preserve Windows origin marking for Internet files; choose a local NTFS location"
    )]
    OriginPolicy,
    #[error("this download address is outside the approved network policy")]
    NetworkPolicy,
    #[error("select a destination approved by the local engine owner")]
    UnapprovedDestination,
    #[error("command is stale or its replay window has expired; refresh the snapshot")]
    StaleCommand,
    #[error("the server did not prove this is the same representation")]
    Representation,
    #[error(
        "cannot safely release {0} verified staged bytes. Retry with a link for the original file, or choose Restart to discard saved progress."
    )]
    SavedProgressWouldBeLost(u64),
    #[error(
        "the replacement did not prove that it serves the saved representation; existing bytes were retained; use restart for a fresh transfer"
    )]
    ReplacementUnproven,
    #[error("this transfer has no verifiable end; supply a trusted SHA-256")]
    Ambiguous,
    #[error(
        "all advertised bytes were staged without durable end-of-body proof; saved bytes were retained; supply a trusted SHA-256 or restart explicitly"
    )]
    CompleteUnproven,
    #[error("checksum mismatch; retry with a verified link and checksum")]
    Checksum,
    #[error("queue scheduler stopped")]
    Stopped,
    #[error("the submitted filename must be a safe Windows filename")]
    Filename,
    #[error("the completed file is missing or has moved")]
    FileMoved,
    #[error("job {0} did not finish; use status {0} to inspect its state")]
    Incomplete(u64),
    #[error(
        "checkpoint batches must be 1, 4 or 8 MiB and any deadline must be between 1 and 1000 ms"
    )]
    CheckpointOptions,
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error("file operation failed: {0}")]
    Io(#[from] io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Queued,
    Resolving,
    Transferring,
    Pausing,
    Paused,
    Waiting,
    Attention,
    Checking,
    Publishing,
    Complete,
    Failed,
    Canceling,
    Canceled,
    Discarding,
    Deferred,
}

impl State {
    fn from_number(value: u8) -> Result<Self> {
        [
            Self::Queued,
            Self::Resolving,
            Self::Transferring,
            Self::Pausing,
            Self::Paused,
            Self::Waiting,
            Self::Attention,
            Self::Checking,
            Self::Publishing,
            Self::Complete,
            Self::Failed,
            Self::Canceling,
            Self::Canceled,
            Self::Discarding,
            Self::Deferred,
        ]
        .get(value as usize)
        .copied()
        .ok_or(QueueError::Record)
    }
}

#[derive(Clone)]
struct Block {
    offset: u64,
    size: u64,
    hash: String,
}

#[derive(Clone)]
struct Job {
    id: u64,
    state: State,
    root: PathBuf,
    root_id: String,
    stage: String,
    stage_id: String,
    secret: Vec<u8>,
    origin: String,
    resource: String,
    etag: String,
    total: Option<u64>,
    expected: String,
    blocks: Coverage,
    name: String,
    attempts: u8,
    generation: u64,
    created: u64,
    updated: u64,
    ready_at: u64,
    reused: u64,
    fetched: u64,
    reason: String,
    target: String,
    sha256: String,
    file_id: String,
    bytes: u64,
    body_digest: String,
    body_source: Vec<u8>,
    body_id: String,
    stage_root: Option<PathBuf>,
    migration_root: Option<PathBuf>,
    link_requires_restart: bool,
    work: WorkMetrics,
    network: Network,
    failure: Option<FailureKind>,
    received: u64,
    duplicate_bytes: u64,
    network_received_bytes: u64,
    retried_bytes: u64,
    discarded_bytes: u64,
    retry_pending_bytes: u64,
    live_rate: f64,
    requested_name: String,
    display_host: String,
}

#[derive(Clone, Debug)]
pub struct JobReport {
    pub id: u64,
    pub updated_at: u64,
    pub display_host: String,
    pub state: State,
    pub durable_bytes: u64,
    pub reused_bytes: u64,
    pub fetched_bytes: u64,
    pub duplicate_bytes: u64,
    pub total: Option<u64>,
    pub saved_path: Option<PathBuf>,
    pub sha256: Option<String>,
    pub checksum_matched: bool,
    pub reason: String,
    pub available_actions: Vec<Action>,
    pub work: WorkMetrics,
    pub generation: u64,
    pub filename: Option<String>,
    pub destination: PathBuf,
    pub received_bytes: u64,
    pub remaining_bytes: Option<u64>,
    pub bytes_per_second: f64,
    pub eta: Option<Duration>,
    pub retry_at_unix_seconds: Option<u64>,
    pub attempts: u8,
    pub integrity: Integrity,
    pub failure: Option<FailureKind>,
    pub can_replace_link: bool,
    pub body_complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integrity {
    Pending,
    Verifying,
    Fingerprint,
    SizeChecked,
    ChecksumMatched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FailureKind {
    LinkRequired,
    LinkInaccessible,
    DestinationUnavailable,
    Space,
    Permission,
    Policy,
    NetworkPolicy,
    ServerCooldown,
    Connection,
    Integrity,
    Publication,
    Other,
}

impl FailureKind {
    fn decode(value: &str) -> Result<Option<Self>> {
        if value.is_empty() {
            return Ok(None);
        }
        [
            Self::LinkRequired,
            Self::LinkInaccessible,
            Self::DestinationUnavailable,
            Self::Space,
            Self::Permission,
            Self::Policy,
            Self::NetworkPolicy,
            Self::ServerCooldown,
            Self::Connection,
            Self::Integrity,
            Self::Publication,
            Self::Other,
        ]
        .get(number::<usize>(value)?)
        .copied()
        .map(Some)
        .ok_or(QueueError::Record)
    }

    fn from_error(error: &QueueError) -> Self {
        match error {
            QueueError::Link => Self::LinkRequired,
            QueueError::Download(DownloadError::Http(status))
                if matches!(status.as_u16(), 401 | 403 | 404 | 410) =>
            {
                Self::LinkInaccessible
            }
            QueueError::Destination => Self::DestinationUnavailable,
            QueueError::StorageFull => Self::Space,
            QueueError::OriginPolicy | QueueError::Download(DownloadError::Attachment(_)) => {
                Self::Policy
            }
            QueueError::NetworkPolicy => Self::NetworkPolicy,
            QueueError::Checksum
            | QueueError::Stage
            | QueueError::Ambiguous
            | QueueError::CompleteUnproven
            | QueueError::Representation
            | QueueError::SavedProgressWouldBeLost(_)
            | QueueError::ReplacementUnproven => Self::Integrity,
            QueueError::Io(io) if io.kind() == io::ErrorKind::StorageFull => Self::Space,
            QueueError::Io(io) if io.kind() == io::ErrorKind::PermissionDenied => Self::Permission,
            QueueError::Io(io) if matches!(io.raw_os_error(), Some(3 | 21 | 55 | 1167)) => {
                Self::DestinationUnavailable
            }
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WorkMetrics {
    pub checkpoint_commits: u64,
    pub payload_syncs: u64,
    pub transfer: Duration,
    pub verification: Duration,
    pub publication: Duration,
}

#[derive(Debug)]
pub struct AbandonedStage {
    pub path: PathBuf,
    pub payload_bytes: Option<u64>,
}

#[derive(Clone, Copy)]
pub struct PerformanceOptions {
    batch_bytes: usize,
    max_pending: Option<Duration>,
    conservative_verify: bool,
    adaptive_ranges: bool,
    save_data: bool,
    max_payload_bytes: Option<u64>,
}

impl PerformanceOptions {
    pub fn new(mib: usize, max_ms: Option<u64>, conservative_verify: bool) -> Result<Self> {
        if !matches!(mib, 1 | 4 | 8) || max_ms.is_some_and(|ms| !(1..=1000).contains(&ms)) {
            return Err(QueueError::CheckpointOptions);
        }
        Ok(Self {
            batch_bytes: mib * transfer::BLOCK,
            max_pending: max_ms.map(Duration::from_millis),
            conservative_verify,
            adaptive_ranges: false,
            save_data: false,
            max_payload_bytes: None,
        })
    }
}

impl Default for PerformanceOptions {
    fn default() -> Self {
        Self {
            batch_bytes: transfer::BLOCK,
            max_pending: None,
            conservative_verify: false,
            adaptive_ranges: false,
            save_data: false,
            max_payload_bytes: None,
        }
    }
}

impl PerformanceOptions {
    pub fn with_transfer_mode(mut self, adaptive_ranges: bool, save_data: bool) -> Self {
        self.adaptive_ranges = adaptive_ranges && !save_data;
        self.save_data = save_data;
        self
    }

    /// Limit useful payload bytes accepted by one transfer attempt.
    /// This is intended for explicit, user-budgeted network checks.
    pub fn with_max_payload_bytes(mut self, limit: Option<u64>) -> Self {
        self.max_payload_bytes = limit;
        self
    }
}

impl Job {
    fn coverage(&self) -> u64 {
        self.blocks.bytes()
    }

    fn contiguous_coverage(&self) -> u64 {
        self.blocks.contiguous_bytes()
    }

    fn report(&self) -> JobReport {
        let remaining = self
            .total
            .map(|total| total.saturating_sub(self.reused.saturating_add(self.received)));
        let rate = if self.state == State::Transferring {
            self.live_rate
        } else {
            0.0
        };
        JobReport {
            id: self.id,
            updated_at: self.updated,
            display_host: self.display_host.clone(),
            state: self.state,
            durable_bytes: if self.state == State::Complete {
                self.bytes
            } else {
                self.contiguous_coverage()
            },
            reused_bytes: self.reused,
            fetched_bytes: self.received,
            duplicate_bytes: self.duplicate_bytes,
            total: self.total,
            saved_path: (self.state == State::Complete).then(|| self.root.join(&self.target)),
            sha256: (self.state == State::Complete).then(|| self.sha256.clone()),
            checksum_matched: self.state == State::Complete && !self.expected.is_empty(),
            reason: self.reason.clone(),
            available_actions: self.available_actions(),
            work: self.work,
            generation: self.generation,
            filename: (!self.name.is_empty()).then(|| self.name.clone()),
            destination: self.root.clone(),
            received_bytes: self.received,
            remaining_bytes: remaining,
            bytes_per_second: rate,
            eta: remaining
                .filter(|_| rate > 0.0)
                .and_then(|bytes| Duration::try_from_secs_f64(bytes as f64 / rate).ok()),
            retry_at_unix_seconds: (self.ready_at != 0).then_some(self.ready_at),
            attempts: self.attempts,
            integrity: match self.state {
                State::Checking => Integrity::Verifying,
                State::Publishing | State::Complete if !self.expected.is_empty() => {
                    Integrity::ChecksumMatched
                }
                State::Publishing | State::Complete if self.total.is_some() => {
                    Integrity::SizeChecked
                }
                State::Publishing | State::Complete => Integrity::Fingerprint,
                _ => Integrity::Pending,
            },
            failure: self.failure,
            can_replace_link: matches!(
                self.state,
                State::Attention | State::Failed | State::Paused
            ),
            body_complete: self.state == State::Complete || !self.body_digest.is_empty(),
        }
    }

    fn available_actions(&self) -> Vec<Action> {
        use Action::*;
        let mut actions = match self.state {
            State::Queued | State::Waiting => vec![Pause, Cancel, Discard],
            State::Deferred => vec![Start, Cancel, Discard],
            State::Paused | State::Attention => vec![Cancel, Discard],
            State::Failed | State::Canceled | State::Discarding => vec![Discard],
            State::Resolving | State::Transferring | State::Checking => vec![Pause, Cancel],
            State::Pausing => vec![Cancel],
            State::Publishing | State::Complete | State::Canceling => Vec::new(),
        };
        if !self.secret.is_empty() || !self.body_digest.is_empty() {
            if matches!(
                self.state,
                State::Paused | State::Attention | State::Waiting
            ) {
                actions.push(Resume);
            }
            if matches!(self.state, State::Paused | State::Attention | State::Failed) {
                actions.push(Retry);
                if !self.secret.is_empty() {
                    actions.push(Restart);
                }
            }
        }
        actions
    }

    fn stage_path(&self) -> PathBuf {
        self.stage_root
            .as_deref()
            .unwrap_or(&self.root)
            .join(&self.stage)
    }

    fn clear_representation(&mut self) {
        self.blocks.clear();
        self.resource.clear();
        self.etag.clear();
        self.total = None;
        self.reused = 0;
        self.body_digest.clear();
        self.body_source.clear();
        self.body_id.clear();
        self.link_requires_restart = false;
    }

    fn encode(&self) -> String {
        [
            "7".into(),
            self.id.to_string(),
            (self.state as u8).to_string(),
            encode_path(&self.root),
            self.root_id.clone(),
            self.stage.clone(),
            self.stage_id.clone(),
            hex::encode(&self.secret),
            self.origin.clone(),
            self.resource.clone(),
            self.etag.clone(),
            self.total.map(|n| n.to_string()).unwrap_or_default(),
            self.expected.clone(),
            self.name.clone(),
            self.attempts.to_string(),
            self.generation.to_string(),
            self.created.to_string(),
            self.updated.to_string(),
            self.ready_at.to_string(),
            self.reused.to_string(),
            self.fetched.to_string(),
            self.reason.clone(),
            self.target.clone(),
            self.sha256.clone(),
            self.file_id.clone(),
            self.bytes.to_string(),
            self.body_digest.clone(),
            hex::encode(&self.body_source),
            self.body_id.clone(),
            self.stage_root
                .as_deref()
                .map(encode_path)
                .unwrap_or_default(),
            self.migration_root
                .as_deref()
                .map(encode_path)
                .unwrap_or_default(),
            u8::from(self.link_requires_restart).to_string(),
            self.network.encode().to_owned(),
            self.failure
                .map(|kind| (kind as u8).to_string())
                .unwrap_or_default(),
            self.received.to_string(),
            self.requested_name.clone(),
            self.display_host.clone(),
            self.duplicate_bytes.to_string(),
            self.network_received_bytes.to_string(),
            self.retried_bytes.to_string(),
            self.discarded_bytes.to_string(),
            self.retry_pending_bytes.to_string(),
        ]
        .iter()
        .map(hex::encode)
        .collect::<Vec<_>>()
        .join(".")
    }

    fn decode(value: &str) -> Result<Self> {
        let mut fields = value
            .split('.')
            .map(|item| {
                String::from_utf8(hex::decode(item).map_err(|_| QueueError::Record)?)
                    .map_err(|_| QueueError::Record)
            })
            .collect::<Result<Vec<_>>>()?;
        if matches!(
            (fields.len(), fields.first().map(String::as_str)),
            (26, Some("2")) | (32, Some("3")) | (35, Some("4")) | (37, Some("5")) | (38, Some("6"))
        ) {
            fields.resize(42, String::new());
        }
        let [
            version,
            id,
            state,
            root,
            root_id,
            stage,
            stage_id,
            secret,
            origin,
            resource,
            etag,
            total,
            expected,
            name,
            attempts,
            generation,
            created,
            updated,
            ready_at,
            reused,
            fetched,
            reason,
            target,
            sha256,
            file_id,
            bytes,
            body_digest,
            body_source,
            body_id,
            stage_root,
            migration_root,
            link_requires_restart,
            network,
            failure,
            received,
            requested_name,
            display_host,
            duplicate_bytes,
            network_received_bytes,
            retried_bytes,
            discarded_bytes,
            retry_pending_bytes,
        ] = fields.as_slice()
        else {
            return Err(QueueError::Record);
        };
        let valid_leaf = |value: &str| {
            value.is_empty() || crate::sanitize_filename(value).as_deref() == Some(value)
        };
        if !matches!(version.as_str(), "2" | "3" | "4" | "5" | "6" | "7")
            || !stage.starts_with(".vezru-queue-")
            || !stage
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            || !valid_leaf(name)
            || !valid_leaf(requested_name)
            || (!target.is_empty() && !valid_target(name, target))
            || (!body_digest.is_empty()
                && (!is_hash(body_digest) || body_id.is_empty() || name.is_empty()))
        {
            return Err(QueueError::Record);
        }
        let root = decode_path(root)?;
        if !root.is_absolute() {
            return Err(QueueError::Record);
        }
        let stage_root = decode_optional_path(stage_root)?;
        let migration_root = decode_optional_path(migration_root)?;
        Ok(Self {
            id: number(id)?,
            state: State::from_number(number(state)?)?,
            root,
            root_id: root_id.clone(),
            stage: stage.clone(),
            stage_id: stage_id.clone(),
            secret: hex::decode(secret).map_err(|_| QueueError::Record)?,
            origin: origin.clone(),
            resource: resource.clone(),
            etag: etag.clone(),
            total: if total.is_empty() {
                None
            } else {
                Some(number(total)?)
            },
            expected: expected.clone(),
            blocks: Coverage::default(),
            name: name.clone(),
            attempts: number(attempts)?,
            generation: number(generation)?,
            created: number(created)?,
            updated: number(updated)?,
            ready_at: number(ready_at)?,
            reused: number(reused)?,
            fetched: number(fetched)?,
            reason: reason.clone(),
            target: target.clone(),
            sha256: sha256.clone(),
            file_id: file_id.clone(),
            bytes: number(bytes)?,
            body_digest: body_digest.clone(),
            body_source: hex::decode(body_source).map_err(|_| QueueError::Record)?,
            body_id: body_id.clone(),
            stage_root,
            migration_root,
            link_requires_restart: match link_requires_restart.as_str() {
                "" | "0" => false,
                "1" => true,
                _ => return Err(QueueError::Record),
            },
            work: WorkMetrics::default(),
            network: Network::decode(network)?,
            failure: FailureKind::decode(failure)?,
            received: number::<u64>(if received.is_empty() {
                fetched
            } else {
                received
            })?,
            live_rate: 0.0,
            requested_name: requested_name.clone(),
            display_host: display_host.clone(),
            duplicate_bytes: number::<u64>(if duplicate_bytes.is_empty() {
                "0"
            } else {
                duplicate_bytes
            })?,
            network_received_bytes: number::<u64>(if network_received_bytes.is_empty() {
                "0"
            } else {
                network_received_bytes
            })?,
            retried_bytes: number::<u64>(if retried_bytes.is_empty() {
                "0"
            } else {
                retried_bytes
            })?,
            discarded_bytes: number::<u64>(if discarded_bytes.is_empty() {
                "0"
            } else {
                discarded_bytes
            })?,
            retry_pending_bytes: number::<u64>(if retry_pending_bytes.is_empty() {
                "0"
            } else {
                retry_pending_bytes
            })?,
        })
    }
}

fn number<T: std::str::FromStr>(value: &str) -> Result<T> {
    value.parse().map_err(|_| QueueError::Record)
}

fn decode_optional_path(value: &str) -> Result<Option<PathBuf>> {
    if value.is_empty() {
        return Ok(None);
    }
    let path = decode_path(value)?;
    if !path.is_absolute() {
        return Err(QueueError::Record);
    }
    Ok(Some(path))
}

fn decode_db_text(encoded: &str) -> Option<String> {
    // SQLite opened with sqlite3_open16 can store TEXT as UTF-16LE.
    // hex() exposes that storage encoding, while older databases may use UTF-8.
    let bytes = hex::decode(encoded).ok()?;
    let (pairs, rest) = bytes.as_chunks::<2>();
    if rest.is_empty() && pairs.iter().all(|pair| pair[1] == 0) {
        return String::from_utf8(pairs.iter().map(|pair| pair[0]).collect()).ok();
    }
    String::from_utf8(bytes).ok()
}

fn is_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_target(name: &str, target: &str) -> bool {
    if name == target {
        return true;
    }
    let (stem, ext) = name
        .rfind('.')
        .map_or((name, ""), |index| name.split_at(index));
    target
        .strip_prefix(stem)
        .and_then(|tail| tail.strip_suffix(ext))
        .and_then(|tail| tail.strip_prefix(" ("))
        .and_then(|tail| tail.strip_suffix(')'))
        .and_then(|tail| tail.parse::<u32>().ok())
        .is_some_and(|n| (2..=10_000).contains(&n))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn url(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).map_err(|_| QueueError::Link)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(QueueError::Link);
    }
    url.set_fragment(None);
    Ok(url)
}

fn fingerprint(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn default_path() -> Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|path| PathBuf::from(path).join("Vezru").join("queue"))
        .ok_or(QueueError::Destination)
}

pub fn default_destination() -> Result<PathBuf> {
    platform::downloads_folder().map(|path| path.join("Vezru"))
}

pub struct Queue {
    db: Database,
    jobs: BTreeMap<u64, Job>,
    _lock: File,
    _dirs: Vec<File>,
    storage: storage::Storage,
    damaged: std::collections::BTreeSet<u64>,
    performance: PerformanceOptions,
    #[cfg(test)]
    write_fault_after: Option<u64>,
    #[cfg(test)]
    storage_test_fault: Option<Arc<transfer::StorageTestFault>>,
    #[cfg(test)]
    storage_test_faults_by_job: HashMap<u64, Arc<transfer::StorageTestFault>>,
}

type Cooldowns = Arc<Mutex<HashMap<String, u64>>>;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Start,
    Pause,
    Resume,
    Retry,
    Restart,
    Cancel,
    Discard,
    /// Stop scheduling new jobs and drain workers into a persistent pause.
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    No,
    Pause,
    Cancel,
}

struct Update {
    job: Job,
    done: oneshot::Sender<bool>,
}

struct LiveUpdate {
    id: u64,
    generation: u64,
    received: u64,
    bytes_per_second: f64,
}

async fn commit(updates: &mpsc::Sender<Update>, job: &Job) -> Result<()> {
    let (done, ack) = oneshot::channel();
    updates
        .send(Update {
            job: job.clone(),
            done,
        })
        .await
        .map_err(|_| QueueError::Stopped)?;
    if ack.await.map_err(|_| QueueError::Stopped)? {
        Ok(())
    } else {
        Err(QueueError::Stopped)
    }
}

#[derive(Default)]
struct Submission<'a> {
    filename: Option<&'a str>,
    token: Option<&'a str>,
    deferred: bool,
}

impl Queue {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_staging(path, None)
    }

    pub fn validate_layout(state: &Path, destination: &Path) -> Result<()> {
        let state = std::path::absolute(state)?;
        let destination = std::path::absolute(destination)?;
        if storage::contains(&destination, &state)
            || storage::contains(&state, &destination)
            || storage::overlaps_identity(&destination, &state)?
            || storage::overlaps_identity(&state, &destination)?
        {
            return Err(QueueError::StorageOverlap);
        }
        Ok(())
    }

    pub fn open_with_staging(path: &Path, staging_root: Option<&Path>) -> Result<Self> {
        let path = std::path::absolute(path)?;
        if !platform::fixed_drive(&path) {
            return Err(QueueError::UnsupportedVolume);
        }
        let staging_root = staging_root.map(std::path::absolute).transpose()?;
        let dirs = crate::open_destination(&path)?;
        if storage::FileSystem::inspect(dirs.last().ok_or(QueueError::Destination)?)?
            != storage::FileSystem::Ntfs
        {
            return Err(QueueError::UnsupportedVolume);
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(0x00200000)
            .open(path.join("owner.lock"))?;
        if lock.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(QueueError::Destination);
        }
        lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => QueueError::Owned,
            std::fs::TryLockError::Error(error) => QueueError::Io(error),
        })?;
        let db_path = path.join("queue.sqlite3");
        if fs::symlink_metadata(&db_path).is_ok_and(|meta| meta.file_attributes() & 0x400 != 0) {
            return Err(QueueError::Destination);
        }
        let db = Database::open(&db_path)?;
        let mut jobs = BTreeMap::new();
        let mut damaged = std::collections::BTreeSet::new();
        for row in db.exec("SELECT printf('%lld', id) || ':' || hex(record) FROM jobs")? {
            let (id, encoded) = row.split_once(':').ok_or(QueueError::Record)?;
            let id = number::<u64>(id)?;
            if let Some(record) = decode_db_text(encoded)
                && let Ok(job) = Job::decode(&record)
                && job.id == id
            {
                jobs.insert(id, job);
            } else {
                damaged.insert(id);
            }
        }
        for row in db.exec(
            "SELECT job || ':' || pos || ':' || size || ':' || hex(hash) || ':' || offset FROM blocks ORDER BY job, pos",
        )? {
            let columns = row.split(':').collect::<Vec<_>>();
            let [id, pos, size, encoded_hash, stored_offset] = columns.as_slice() else {
                return Err(QueueError::Record);
            };
            let id = number::<u64>(id)?;
            let Some(job) = jobs.get_mut(&id) else {
                continue;
            };
            let hash = decode_db_text(encoded_hash).unwrap_or_default();
            let size = number::<u64>(size)?;
            let offset = if *stored_offset == "-1" {
                job.blocks.coverage_end()
            } else {
                number::<u64>(stored_offset)?
            };
            if number::<u64>(pos).ok() != Some(job.blocks.count() + 1)
                || size == 0
                || size > transfer::BLOCK as u64
                || offset.checked_add(size).is_none()
                || !is_hash(&hash)
            {
                damaged.insert(id);
                jobs.remove(&id);
                continue;
            }
            job.blocks.push(Block {
                offset,
                size,
                hash,
            });
        }
        for job in jobs.values() {
            let mut previous_end = 0;
            for block in job.blocks.ordered() {
                let end = block
                    .offset
                    .checked_add(block.size)
                    .ok_or(QueueError::Record)?;
                if block.offset < previous_end || job.total.is_some_and(|total| end > total) {
                    return Err(QueueError::Record);
                }
                previous_end = end;
            }
        }
        let mut queue = Self {
            db,
            jobs,
            storage: storage::Storage::new(path, staging_root, identity(&lock)?),
            damaged,
            performance: PerformanceOptions::default(),
            #[cfg(test)]
            write_fault_after: None,
            #[cfg(test)]
            storage_test_fault: None,
            #[cfg(test)]
            storage_test_faults_by_job: HashMap::new(),
            _lock: lock,
            _dirs: dirs,
        };
        queue.recover()?;
        queue.migrate_legacy()?;
        Ok(queue)
    }

    fn store(&mut self, mut job: Job) -> Result<()> {
        job.updated = now();
        let previous = self.jobs.get(&job.id).ok_or(QueueError::Missing)?;
        if previous.generation == job.generation && job.state == State::Transferring {
            job.received = job.received.max(previous.received);
            job.live_rate = previous.live_rate;
        }
        let old = &previous.blocks;
        let (shared, additions) = old.delta(&job.blocks);
        let mut sql = format!(
            "BEGIN IMMEDIATE; UPDATE jobs SET record='{}' WHERE id={};",
            job.encode(),
            job.id
        );
        use std::fmt::Write;
        if old.count() > shared {
            let _ = write!(
                sql,
                "DELETE FROM blocks WHERE job={} AND pos>{shared};",
                job.id
            );
        }
        for (index, block) in additions.iter().enumerate() {
            let _ = write!(
                sql,
                "INSERT INTO blocks(job, pos, size, hash, offset) VALUES({}, {}, {}, '{}', {});",
                job.id,
                shared + index as u64 + 1,
                block.size,
                block.hash,
                block.offset
            );
        }
        sql.push_str("COMMIT;");
        // Checkpoints and the job snapshot become durable in one transaction.
        if let Err(error) = self.db.exec(&sql) {
            let _ = self.db.exec("ROLLBACK");
            return Err(error);
        }
        self.jobs.insert(job.id, job);
        Ok(())
    }

    pub fn add(&mut self, raw_url: &str, root: &Path, expected: Option<&str>) -> Result<u64> {
        self.add_with_network(
            raw_url,
            root,
            expected,
            Network::Local,
            Submission::default(),
        )
    }

    fn add_with_network(
        &mut self,
        raw_url: &str,
        root: &Path,
        expected: Option<&str>,
        network: Network,
        submission: Submission<'_>,
    ) -> Result<u64> {
        let source = url(raw_url)?;
        network.validate(&source)?;
        let expected = expected.unwrap_or_default().to_ascii_lowercase();
        if !expected.is_empty() && !is_hash(&expected) {
            return Err(DownloadError::InvalidHash.into());
        }
        let requested_name = submission.filename.unwrap_or_default();
        if !requested_name.is_empty()
            && crate::sanitize_filename(requested_name).as_deref() != Some(requested_name)
        {
            return Err(QueueError::Filename);
        }
        let receipt = if let Some(token) = submission.token {
            if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(QueueError::Record);
            }
            let digest = fingerprint(&format!(
                "{:?}",
                (
                    source.as_str(),
                    root,
                    &expected,
                    requested_name,
                    submission.deferred
                )
            ));
            if let Some(row) = self
                .db
                .exec(&format!(
                    "SELECT job || ':' || digest FROM submissions WHERE token='{token}'"
                ))?
                .first()
            {
                let (id, previous) = row.split_once(':').ok_or(QueueError::Record)?;
                if previous != digest {
                    return Err(QueueError::StaleCommand);
                }
                return number(id);
            }
            Some((token, digest))
        } else {
            None
        };
        let root = std::path::absolute(root)?;
        Self::validate_layout(self.storage.state(), &root)?;
        if self
            .jobs
            .values()
            .filter_map(|job| job.stage_root.as_ref())
            .any(|stage| storage::contains(&root, stage) || storage::contains(stage, &root))
        {
            return Err(QueueError::StorageOverlap);
        }
        let dirs = crate::open_destination(&root)?;
        let root_handle = dirs.last().ok_or(QueueError::Destination)?;
        let root_id = identity(root_handle)?;
        for job in self.jobs.values() {
            if receipt.is_none()
                && job.root_id == root_id
                && job.network == network
                && job.expected == expected
                && !job.secret.is_empty()
                && unprotect(&job.secret)
                    .is_ok_and(|source_bytes| source_bytes == source.as_str().as_bytes())
            {
                return Ok(job.id);
            }
        }
        let filesystem = storage::FileSystem::inspect(root_handle)?;
        if filesystem != storage::FileSystem::Ntfs && !is_loopback(&source) {
            return Err(QueueError::OriginPolicy);
        }
        let secret = protect(source.as_str().as_bytes())?;
        let stage_root = self.storage.prepare(
            &root,
            root_handle,
            self.jobs.values().map(|job| job.root.as_path()),
        )?;
        let (stage, stage_id) = storage::create_job(&stage_root, filesystem)?;
        let now = now();
        let mut job = Job {
            id: 0,
            state: if submission.deferred {
                State::Deferred
            } else {
                State::Queued
            },
            root,
            root_id,
            stage,
            stage_id,
            secret,
            origin: fingerprint(&source.origin().ascii_serialization()),
            resource: String::new(),
            etag: String::new(),
            total: None,
            expected,
            blocks: Coverage::default(),
            name: if requested_name.is_empty() {
                crate::url_filename(&source)
            } else {
                requested_name.to_owned()
            },
            attempts: 0,
            generation: 0,
            created: now,
            updated: now,
            ready_at: 0,
            reused: 0,
            fetched: 0,
            reason: String::new(),
            target: String::new(),
            sha256: String::new(),
            file_id: String::new(),
            bytes: 0,
            body_digest: String::new(),
            body_source: Vec::new(),
            body_id: String::new(),
            stage_root: Some(stage_root),
            migration_root: None,
            link_requires_restart: false,
            work: WorkMetrics::default(),
            network,
            failure: None,
            received: 0,
            duplicate_bytes: 0,
            network_received_bytes: 0,
            retried_bytes: 0,
            discarded_bytes: 0,
            retry_pending_bytes: 0,
            live_rate: 0.0,
            requested_name: requested_name.to_owned(),
            display_host: source.host_str().unwrap_or_default().to_owned(),
        };
        let result = (|| {
            self.db.exec("BEGIN IMMEDIATE")?;
            let id = self
                .db
                .exec("INSERT INTO jobs(record) VALUES(''); SELECT last_insert_rowid();")?;
            job.id = number(id.first().ok_or(QueueError::Record)?)?;
            self.db.exec(&format!(
                "UPDATE jobs SET record='{}' WHERE id={}",
                job.encode(),
                job.id
            ))?;
            if let Some((token, digest)) = receipt {
                self.db.exec(&format!(
                    "INSERT INTO submissions VALUES('{token}', {id}, '{digest}')",
                    id = job.id
                ))?;
            }
            self.db.exec("COMMIT")?;
            Ok(job.id)
        })();
        if result.is_err() {
            let _ = self.db.exec("ROLLBACK");
            let _ = remove_stage(&job);
        } else {
            self.jobs.insert(job.id, job);
        }
        result
    }

    pub fn reports(&self) -> Vec<JobReport> {
        self.jobs.values().map(Job::report).collect()
    }

    pub fn report(&self, id: u64) -> Result<JobReport> {
        self.jobs
            .get(&id)
            .map(Job::report)
            .ok_or(QueueError::Missing)
    }

    pub fn set_performance_options(&mut self, options: PerformanceOptions) {
        self.performance = options;
    }

    pub fn set_transfer_mode(&mut self, adaptive_ranges: bool, save_data: bool) {
        self.performance = self
            .performance
            .with_transfer_mode(adaptive_ranges, save_data);
    }

    pub fn abandoned_stages(&self) -> Result<Vec<AbandonedStage>> {
        let mut parents = std::collections::BTreeSet::from([self.storage.state().join("staging")]);
        parents.extend(self.jobs.values().filter_map(|job| job.stage_root.clone()));
        let owned: std::collections::BTreeSet<_> =
            self.jobs.values().map(Job::stage_path).collect();
        let mut abandoned = Vec::new();
        for parent in parents {
            if parent.try_exists()? {
                abandoned.extend(
                    storage::inventory(&parent)?
                        .into_iter()
                        .filter(|path| !owned.contains(path))
                        .map(|path| {
                            let payload_bytes = fs::symlink_metadata(path.join("payload.part"))
                                .ok()
                                .filter(|meta| {
                                    meta.is_file() && meta.file_attributes() & 0x400 == 0
                                })
                                .map(|meta| meta.len());
                            AbandonedStage {
                                path,
                                payload_bytes,
                            }
                        }),
                );
            }
        }
        Ok(abandoned)
    }

    pub fn damaged_job_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.damaged.iter().copied()
    }

    pub fn action(&mut self, id: u64, action: Action) -> Result<()> {
        let mut job = self.jobs.get(&id).ok_or(QueueError::Missing)?.clone();
        match action {
            Action::Start if job.state == State::Deferred => job.state = State::Queued,
            Action::Pause
                if matches!(job.state, State::Queued | State::Waiting | State::Paused) =>
            {
                job.state = State::Paused
            }
            Action::Resume
                if matches!(
                    job.state,
                    State::Paused | State::Attention | State::Waiting | State::Queued
                ) =>
            {
                if job.secret.is_empty() && job.body_digest.is_empty() {
                    return Err(QueueError::Link);
                }
                if job.state != State::Queued {
                    job.attempts = 0;
                    job.ready_at = 0;
                    job.state = State::Queued;
                    job.reason.clear();
                }
            }
            Action::Retry | Action::Restart
                if matches!(job.state, State::Attention | State::Failed | State::Paused) =>
            {
                if job.secret.is_empty()
                    && (job.body_digest.is_empty() || matches!(action, Action::Restart))
                {
                    return Err(QueueError::Link);
                }
                if matches!(action, Action::Restart) {
                    job.clear_representation();
                }
                job.attempts = 0;
                job.ready_at = 0;
                job.state = State::Queued;
                job.reason = if matches!(action, Action::Restart) {
                    "Explicit restart starts from byte zero.".into()
                } else {
                    String::new()
                };
            }
            Action::Cancel
                if matches!(
                    job.state,
                    State::Queued
                        | State::Waiting
                        | State::Attention
                        | State::Paused
                        | State::Canceled
                        | State::Deferred
                ) =>
            {
                job.state = State::Canceled;
                job.secret.clear();
            }
            Action::Discard
                if !matches!(
                    job.state,
                    State::Complete
                        | State::Publishing
                        | State::Resolving
                        | State::Transferring
                        | State::Checking
                ) =>
            {
                job.state = State::Discarding;
                self.store(job.clone())?;
                return self.discard(&job);
            }
            _ => return Err(QueueError::State),
        }
        self.store(job)
    }

    pub fn replace_link(&mut self, id: u64, raw_url: &str, expected: Option<&str>) -> Result<()> {
        let mut job = self.jobs.get(&id).ok_or(QueueError::Missing)?.clone();
        if !matches!(job.state, State::Attention | State::Paused | State::Failed) {
            return Err(QueueError::State);
        }
        let source = url(raw_url)?;
        job.network.validate(&source)?;
        let expected = expected.unwrap_or_default().to_ascii_lowercase();
        if !expected.is_empty() && !is_hash(&expected) {
            return Err(DownloadError::InvalidHash.into());
        }
        let same_source = unprotect(&job.secret).is_ok_and(|old| old == source.as_str().as_bytes());
        let local =
            !job.body_digest.is_empty() && (expected.is_empty() || expected == job.body_digest);
        job.secret = protect(source.as_str().as_bytes())?;
        job.origin = fingerprint(&source.origin().ascii_serialization());
        job.display_host = source.host_str().unwrap_or_default().to_owned();
        job.expected = expected;
        job.link_requires_restart = !local
            && (!same_source || job.link_requires_restart || !job.body_digest.is_empty())
            && job.coverage() > 0;
        job.attempts = 0;
        job.ready_at = 0;
        if job.link_requires_restart {
            job.state = State::Attention;
            job.reason = "Existing bytes were retained. Resume will test the replacement for safe reuse. Restart explicitly releases the saved prefix.".into();
        } else {
            job.state = State::Queued;
            job.reason.clear();
        }
        self.store(job)
    }

    pub fn clear_history(&mut self) -> Result<()> {
        let ids: Vec<_> = self
            .jobs
            .values()
            .filter(|job| job.state == State::Complete)
            .map(|job| job.id)
            .collect();
        self.clear_completed(&ids)
    }

    fn clear_completed(&mut self, ids: &[u64]) -> Result<()> {
        for id in ids {
            let job = self.jobs.get(id).ok_or(QueueError::Missing)?;
            if job.state != State::Complete {
                return Err(QueueError::State);
            }
            remove_stage(job)?;
        }
        if !ids.is_empty() {
            let numbers = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            self.db
                .exec(&format!("DELETE FROM jobs WHERE id IN ({numbers})"))?;
            for id in ids {
                self.jobs.remove(id);
            }
        }
        Ok(())
    }

    fn reveal(&self, job: &Job) -> Result<()> {
        if job.state != State::Complete || job.target.is_empty() {
            return Err(QueueError::State);
        }
        let _root = anchor_root(job).map_err(|_| QueueError::FileMoved)?;
        let path = job.root.join(&job.target);
        let file = crate::open_staged_file(&path, false).map_err(|_| QueueError::FileMoved)?;
        if identity(&file).map_err(|_| QueueError::FileMoved)? != job.file_id {
            return Err(QueueError::FileMoved);
        }
        platform::reveal_file(&path)?;
        Ok(())
    }

    pub fn prepare_approved_folder(path: &Path) -> Result<()> {
        let path = std::path::absolute(path)?;
        if !platform::local_drive(&path) {
            return Err(QueueError::UnsupportedVolume);
        }
        let volume = path.ancestors().last().ok_or(QueueError::Destination)?;
        if storage::FileSystem::inspect(&open_directory(volume)?)? != storage::FileSystem::Ntfs {
            return Err(QueueError::UnsupportedVolume);
        }
        let directories = crate::open_destination(&path)?;
        let last = directories.last().ok_or(QueueError::Destination)?;
        if storage::FileSystem::inspect(last)? != storage::FileSystem::Ntfs {
            return Err(QueueError::UnsupportedVolume);
        }
        Ok(())
    }

    pub fn retry_cleanup(&self, id: u64) -> Result<()> {
        let job = self.jobs.get(&id).ok_or(QueueError::Missing)?;
        if job.state != State::Complete {
            return Err(QueueError::State);
        }
        remove_stage(job)
    }

    fn discard(&mut self, job: &Job) -> Result<()> {
        remove_stage(job)?;
        self.db
            .exec(&format!("DELETE FROM jobs WHERE id={}", job.id))?;
        self.jobs.remove(&job.id);
        Ok(())
    }

    fn recover(&mut self) -> Result<()> {
        for mut job in self.jobs.values().cloned().collect::<Vec<_>>() {
            match job.state {
                State::Resolving | State::Transferring | State::Checking => {
                    job.state = State::Queued;
                    job.reason =
                        "Interrupted process. Checkpoints will be verified before reuse.".into();
                }
                State::Pausing => job.state = State::Paused,
                State::Canceling => {
                    job.state = State::Canceled;
                    job.secret.clear();
                }
                State::Publishing => match transfer::recover_publication(&job) {
                    Ok(()) => complete(&mut job),
                    Err(_) => {
                        job.state = State::Attention;
                        job.reason =
                            "Uncertain publication. Check the destination before retrying.".into();
                    }
                },
                State::Discarding => {
                    let _ = self.discard(&job);
                    continue;
                }
                State::Complete => {
                    let _ = remove_stage(&job);
                    continue;
                }
                _ => continue,
            }
            self.store(job.clone())?;
            if job.state == State::Complete {
                let _ = remove_stage(&job);
            }
        }
        Ok(())
    }

    fn migrate_legacy(&mut self) -> Result<()> {
        for mut job in self
            .jobs
            .values()
            .filter(|job| {
                job.stage_root.is_none()
                    && !matches!(
                        job.state,
                        State::Complete | State::Discarding | State::Publishing
                    )
            })
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Err(error) = self.migrate_stage(&mut job) {
                if matches!(error, QueueError::Database(_)) {
                    return Err(error);
                }
                let mut saved = self.jobs[&job.id].clone();
                saved.reason =
                    format!("Legacy stage retained. Migration could not finish: {error}");
                if matches!(saved.state, State::Queued | State::Waiting) {
                    saved.state = State::Attention;
                }
                self.store(saved)?;
            }
        }
        Ok(())
    }

    fn migrate_stage(&mut self, job: &mut Job) -> Result<()> {
        let root = anchor_root(job)?;
        let root = root.last().ok_or(QueueError::Destination)?;
        if storage::FileSystem::inspect(root)? != storage::FileSystem::Ntfs {
            return Err(QueueError::UnsupportedVolume);
        }
        let new_root = match &job.migration_root {
            Some(path) => path.clone(),
            None => self.storage.prepare(
                &job.root,
                root,
                self.jobs.values().map(|job| job.root.as_path()),
            )?,
        };
        if self
            .jobs
            .values()
            .any(|other| storage::contains(&other.root, &new_root))
        {
            return Err(QueueError::StorageOverlap);
        }
        let _new_root = crate::anchor_existing(&new_root)?;
        let previous = job.stage_path();
        let next = new_root.join(&job.stage);
        if previous.try_exists()? {
            let stage = anchor_stage(job)?;
            transfer::validate_legacy(job)?;
            if job.migration_root.is_none() {
                job.migration_root = Some(new_root.clone());
                self.store(job.clone())?;
            }
            drop(stage);
            platform::rename_no_replace(&previous, &next)?;
        } else if job.migration_root.is_none() {
            return Err(QueueError::Stage);
        }
        if identity(&open_directory(&next)?)? != job.stage_id {
            return Err(QueueError::Stage);
        }
        job.stage_root = Some(new_root);
        job.migration_root = None;
        self.store(job.clone())
    }

    fn cooldown(&self, origin: &str) -> Result<u64> {
        if !is_hash(origin) {
            return Err(QueueError::Record);
        }
        self.db
            .exec(&format!(
                "SELECT until FROM cooldowns WHERE origin='{origin}'"
            ))?
            .first()
            .map(|value| number(value))
            .transpose()
            .map(|value| value.unwrap_or(0))
    }

    pub async fn run(&mut self, once: bool, controls: mpsc::Receiver<(u64, Action)>) -> Result<()> {
        self.run_selected(None, once, controls, None, |_| {}).await
    }

    pub async fn run_job(
        &mut self,
        id: u64,
        once: bool,
        controls: mpsc::Receiver<(u64, Action)>,
        observe: impl FnMut(&JobReport),
    ) -> Result<JobReport> {
        self.report(id)?;
        self.run_selected(Some(id), once, controls, None, observe)
            .await?;
        self.report(id)
    }

    async fn run_selected(
        &mut self,
        selected: Option<u64>,
        once: bool,
        mut controls: mpsc::Receiver<(u64, Action)>,
        mut service: Option<service::Port>,
        mut observe: impl FnMut(&JobReport),
    ) -> Result<()> {
        let mut clients = [None, None, None];
        let cooldowns = Cooldowns::default();
        let origin_slots = transfer::OriginSlots::default();
        let global_slots = transfer::GlobalSlots::default();
        let active_jobs = Arc::new(AtomicUsize::new(0));
        let reservations = storage::Reservations::default();
        for row in self
            .db
            .exec("SELECT origin || ':' || until FROM cooldowns")?
        {
            let (origin, until) = row.split_once(':').ok_or(QueueError::Record)?;
            cooldowns
                .lock()
                .map_err(|_| QueueError::Stopped)?
                .insert(origin.to_owned(), number(until)?);
        }
        let (send, mut updates) = mpsc::channel::<Update>(4);
        let (progress, mut live) = mpsc::channel::<LiveUpdate>(4);
        let mut workers = JoinSet::new();
        let mut active = HashMap::<u64, watch::Sender<Stop>>::new();
        let mut attempted = std::collections::HashSet::new();
        let mut stopping = false;
        loop {
            let mut next_time = None::<u64>;
            let eligible: Vec<_> = if stopping || active.len() >= 2 {
                Vec::new()
            } else {
                self.jobs
                    .values()
                    .filter(|job| {
                        !active.contains_key(&job.id)
                            && selected.is_none_or(|id| job.id == id)
                            && service.as_ref().is_none_or(|port| port.session.allows(job))
                            && !(once && attempted.contains(&job.id))
                            && matches!(job.state, State::Queued | State::Waiting)
                    })
                    .map(|job| job.id)
                    .collect()
            };
            for id in eligible {
                if active.len() >= 2 {
                    break;
                }
                let mut job = self.jobs[&id].clone();
                let host_ready = cooldowns
                    .lock()
                    .map_err(|_| QueueError::Stopped)?
                    .get(&job.origin)
                    .copied()
                    .unwrap_or(0);
                let at = job.ready_at.max(host_ready);
                if now() < at {
                    if !once {
                        next_time = Some(next_time.map_or(at, |old| old.min(at)));
                    }
                    continue;
                }
                job.state = State::Resolving;
                job.work = WorkMetrics::default();
                job.received = 0;
                job.live_rate = 0.0;
                job.failure = None;
                job.generation = job.generation.checked_add(1).ok_or(QueueError::Record)?;
                job.attempts = job.attempts.saturating_add(1);
                self.store(job.clone())?;
                observe(&self.report(job.id)?);
                if let Some(port) = &mut service {
                    port.session.emit(&self.jobs[&job.id]);
                }
                let (stop, receiver) = watch::channel(Stop::No);
                attempted.insert(job.id);
                active.insert(job.id, stop);
                active_jobs.store(active.len(), Ordering::Release);
                let slot = match job.network {
                    Network::Local => &mut clients[0],
                    Network::Public => &mut clients[1],
                    Network::Fixture => &mut clients[2],
                };
                if slot.is_none() {
                    *slot = Some(job.network.client()?);
                }
                let client = slot.as_ref().expect("pool initialized");
                let (
                    client,
                    send,
                    cooldowns,
                    reservations,
                    origin_slots,
                    global_slots_for_worker,
                    active_jobs,
                ) = (
                    client.clone(),
                    send.clone(),
                    cooldowns.clone(),
                    reservations.clone(),
                    origin_slots.clone(),
                    global_slots.clone(),
                    active_jobs.clone(),
                );
                let resources = transfer::WorkerResources {
                    client,
                    updates: send,
                    live: progress.clone(),
                    cooldowns,
                    reservations,
                    performance: self.performance,
                    origin_slots,
                    global_slots: global_slots_for_worker,
                    active_jobs,
                    #[cfg(test)]
                    write_fault_after: self.write_fault_after,
                    #[cfg(test)]
                    storage_test_fault: self
                        .storage_test_faults_by_job
                        .get(&job.id)
                        .cloned()
                        .or_else(|| self.storage_test_fault.clone()),
                };
                let registration = global_slots.register(job.id)?;
                workers.spawn(async move {
                    let result = transfer::run(job, receiver, resources).await;
                    registration.finish(if matches!(&result.2, transfer::Outcome::Published(_)) {
                        "JobCompleted"
                    } else {
                        "JobEnded"
                    });
                    result
                });
            }
            if active.is_empty() && next_time.is_none() && (service.is_none() || stopping) {
                return Ok(());
            }
            tokio::select! {
                Some(progress) = live.recv(), if !active.is_empty() => {
                    if let Some(job) = self.jobs.get_mut(&progress.id)
                        && job.generation == progress.generation && job.state == State::Transferring {
                        job.received = job.received.max(progress.received);
                        job.live_rate = progress.bytes_per_second;
                        observe(&job.report());
                        if let Some(port) = &mut service { port.session.emit(job); }
                    }
                }
                request = async { service.as_mut().expect("guarded service port").requests.recv().await },
                    if service.is_some() && !stopping => {
                    if let Some(request) = request {
                        service.as_mut().expect("guarded service port").session.handle(self, &active, request);
                    } else {
                        stopping = true;
                        self.pause_workers(&active)?;
                    }
                }
                Some(update) = updates.recv(), if !active.is_empty() => {
                    let mut job = update.job;
                    let old = self.jobs.get(&job.id).ok_or(QueueError::Missing)?;
                    let mut accepted = old.generation == job.generation && active.contains_key(&job.id);
                    if accepted && matches!(old.state, State::Pausing | State::Canceling) {
                        if job.state == State::Publishing { accepted = false; }
                        else { job.state = old.state; }
                    }
                    if accepted {
                        let id = job.id;
                        self.store(job)?;
                        observe(&self.report(id)?);
                        if let Some(port) = &mut service { port.session.emit(&self.jobs[&id]); }
                    }
                    let _ = update.done.send(accepted);
                }
                Some(result) = workers.join_next(), if !active.is_empty() => {
                    let (id, generation, outcome, received, accounting) = result.map_err(|_| QueueError::Stopped)?;
                    if let Some(job) = self.jobs.get_mut(&id) && job.generation == generation {
                        job.received = received;
                    }
                    active.remove(&id);
                    active_jobs.store(active.len(), Ordering::Release);
                    self.finish(id, generation, outcome, accounting, once, &cooldowns)?;
                    observe(&self.report(id)?);
                    if let Some(port) = &mut service { port.session.emit(&self.jobs[&id]); }
                }
                Some((id, action)) = controls.recv() => {
                    if matches!(action, Action::Shutdown) {
                        stopping = true;
                        self.pause_workers(&active)?;
                    } else if let Err(error) = self.control(&active, id, action) {
                        eprintln!("Job {id}: {error}");
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(next_time.unwrap_or(u64::MAX).saturating_sub(now()).min(3600))), if next_time.is_some() => {}
            }
        }
    }

    fn pause_workers(&mut self, active: &HashMap<u64, watch::Sender<Stop>>) -> Result<()> {
        for &id in active.keys() {
            let job = self.jobs.get(&id).ok_or(QueueError::Missing)?;
            if !matches!(job.state, State::Publishing | State::Canceling) {
                self.control(active, id, Action::Pause)?;
            }
        }
        Ok(())
    }

    fn control(
        &mut self,
        active: &HashMap<u64, watch::Sender<Stop>>,
        id: u64,
        action: Action,
    ) -> Result<()> {
        let Some(worker) = active.get(&id) else {
            return self.action(id, action);
        };
        let mut job = self.jobs.get(&id).ok_or(QueueError::Missing)?.clone();
        if job.state == State::Publishing || !matches!(action, Action::Pause | Action::Cancel) {
            return Err(QueueError::State);
        }
        let cancel = matches!(action, Action::Cancel) || job.state == State::Canceling;
        job.state = if cancel {
            State::Canceling
        } else {
            State::Pausing
        };
        self.store(job)?;
        let _ = worker.send(if cancel { Stop::Cancel } else { Stop::Pause });
        Ok(())
    }

    fn finish(
        &mut self,
        id: u64,
        generation: u64,
        outcome: transfer::Outcome,
        accounting: transfer::PayloadAccounting,
        once: bool,
        cooldowns: &Cooldowns,
    ) -> Result<()> {
        use transfer::Outcome;
        let mut job = self.jobs.get(&id).ok_or(QueueError::Missing)?.clone();
        if job.generation != generation {
            return Ok(());
        }
        job.network_received_bytes = accounting.network_received_bytes;
        job.retried_bytes = accounting.retried_bytes;
        job.discarded_bytes = accounting.discarded_bytes;
        job.retry_pending_bytes = accounting.retry_pending_bytes;
        match (job.state, outcome) {
            (State::Pausing, _) => {
                job.state = State::Paused;
                job.reason = "Paused; file writes drained.".into();
            }
            (State::Canceling, _) => {
                job.state = State::Canceled;
                job.secret.clear();
                job.reason = "Canceled; use discard to clear staged bytes.".into();
            }
            (_, Outcome::Published(work)) => {
                job.work = work;
                complete(&mut job);
            }
            (State::Publishing, _) => {
                job.state = State::Attention;
                job.failure = Some(FailureKind::Publication);
                job.reason = "Publication could not be confirmed. Use retry to recheck the saved file and destination.".into();
            }
            (
                _,
                Outcome::Transient {
                    reason,
                    retry_after,
                    origin,
                },
            ) => {
                let delay = retry_delay(job.attempts, id, generation).max(retry_after);
                job.reason = reason;
                job.failure = Some(if retry_after == 0 {
                    FailureKind::Connection
                } else {
                    FailureKind::ServerCooldown
                });
                job.ready_at = now().saturating_add(delay);
                if retry_after != 0 {
                    for origin in [&job.origin, &origin] {
                        if is_hash(origin) {
                            self.db.exec(&format!("INSERT INTO cooldowns VALUES('{origin}', {}) ON CONFLICT(origin) DO UPDATE SET until=max(until, excluded.until)", job.ready_at))?;
                            let until = self.cooldown(origin)?;
                            cooldowns
                                .lock()
                                .map_err(|_| QueueError::Stopped)?
                                .insert(origin.clone(), until);
                        }
                    }
                }
                job.state = if once || job.attempts >= 4 {
                    State::Attention
                } else {
                    State::Waiting
                };
                if once && retry_after == 0 {
                    job.ready_at = 0;
                }
            }
            (_, Outcome::Bad(error)) => {
                job.failure = Some(FailureKind::from_error(&error));
                if matches!(error, QueueError::Checksum) {
                    job.clear_representation();
                }
                if matches!(error, QueueError::Link) {
                    job.secret.clear();
                }
                if matches!(error, QueueError::DataBudget) {
                    // A later unconstrained retry must not silently exceed a
                    // user-supplied one-shot payload budget. The owner can
                    // submit a new explicitly budgeted request if desired.
                    job.secret.clear();
                }
                job.state = if matches!(
                    error,
                    QueueError::Checksum | QueueError::Download(DownloadError::HtmlPage)
                ) {
                    State::Failed
                } else {
                    State::Attention
                };
                job.reason = error.to_string();
            }
        }
        self.store(job.clone())?;
        if job.state == State::Complete {
            let _ = remove_stage(&job);
        }
        Ok(())
    }
}

fn complete(job: &mut Job) {
    job.state = State::Complete;
    job.secret.clear();
    job.resource.clear();
    job.etag.clear();
    job.blocks.clear();
    job.body_source.clear();
    job.body_digest.clear();
    job.body_id.clear();
    job.failure = None;
    job.reason = job.reason.trim().to_owned();
}

fn retry_delay(attempt: u8, id: u64, generation: u64) -> u64 {
    let base = 2u64.pow(u32::from(attempt.min(5)));
    base + (id ^ generation ^ now()) % (base / 2 + 1)
}

fn anchor_root(job: &Job) -> Result<Vec<File>> {
    let handles = crate::anchor_existing(&job.root).map_err(|_| QueueError::Destination)?;
    if identity(handles.last().ok_or(QueueError::Destination)?)? != job.root_id {
        return Err(QueueError::Destination);
    }
    Ok(handles)
}

fn anchor_stage(job: &Job) -> Result<Vec<File>> {
    let stage = crate::anchor_existing(&job.stage_path()).map_err(|_| QueueError::Stage)?;
    if identity(stage.last().ok_or(QueueError::Stage)?)? != job.stage_id {
        return Err(QueueError::Stage);
    }
    Ok(stage)
}

fn remove_stage(job: &Job) -> Result<()> {
    if job.migration_root.is_some() {
        return Err(QueueError::Stage);
    }
    let _legacy_root = job
        .stage_root
        .is_none()
        .then(|| anchor_root(job))
        .transpose()?;
    if !job.stage_path().try_exists()? {
        return Ok(());
    }
    let mut anchor = anchor_stage(job)?;
    // Deny deletion of the staged directory while deleting its known files.
    // Remove the now-empty directory with a non-recursive operation.
    let payload = job.stage_path().join("payload.part");
    if payload.is_file() {
        fs::remove_file(payload)?;
    }
    let attachment = job.stage_path().join("attachment");
    if fs::symlink_metadata(&attachment).is_ok() {
        let directory = open_directory(&attachment)?;
        let alias = attachment.join(&job.name);
        if !job.name.is_empty() && alias.is_file() {
            fs::remove_file(alias)?;
        }
        drop(directory);
        fs::remove_dir(attachment)?;
    }
    drop(anchor.pop());
    fs::remove_dir(job.stage_path())?;
    Ok(())
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    }
}
