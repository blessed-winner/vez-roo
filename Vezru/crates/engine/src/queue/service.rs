//! In-process queue interface. Only a trusted local caller supplies folder approvals.
use super::*;
use std::{collections::VecDeque, time::Instant};
use tokio::sync::broadcast;

const PAGE_LIMIT: usize = 128;
const REPLAY_LIMIT: usize = 64;
const URL_LIMIT: usize = 8192;

pub struct EngineOptions {
    pub state_directory: PathBuf,
    pub staging_root: Option<PathBuf>,
    pub approved_destinations: BTreeMap<u32, PathBuf>,
    pub loopback_fixtures: bool,
}

#[derive(Clone)]
pub struct Engine {
    commands: mpsc::Sender<Request>,
    finished: watch::Receiver<bool>,
    events: broadcast::Sender<EngineEvent>,
    network: Network,
}

pub enum EngineCommand {
    Submit {
        url: String,
        destination: u32,
        sha256: Option<String>,
    },
    SubmitDownload {
        url: String,
        destination: u32,
        filename: Option<String>,
        token: String,
        deferred: bool,
    },
    Query {
        after: Option<u64>,
        limit: usize,
        filter: JobFilter,
    },
    PauseAll,
    SetTransferMode {
        adaptive_ranges: bool,
        save_data: bool,
    },
    ClearCompleted,
    Reveal {
        id: u64,
    },
    Preview {
        url: String,
    },
    Status {
        id: u64,
    },
    List {
        after: Option<u64>,
        limit: usize,
    },
    Act {
        id: u64,
        generation: u64,
        action: Action,
    },
    ReplaceLink {
        id: u64,
        generation: u64,
        url: String,
        sha256: Option<String>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct JobFilter {
    pub scope: String,
    pub search: String,
    pub kind: String,
    pub from: Option<u64>,
    pub until: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct CommandAck {
    pub request_id: u64,
    pub result: std::result::Result<EngineResponse, CommandFailure>,
}

#[derive(Clone, Debug)]
pub struct CommandFailure {
    pub kind: CommandFailureKind,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandFailureKind {
    Stale,
    Missing,
    State,
    Destination,
    Network,
    InvalidLink,
    Storage,
    Database,
    Other,
}

impl From<QueueError> for CommandFailure {
    fn from(error: QueueError) -> Self {
        let kind = match error {
            QueueError::StaleCommand => CommandFailureKind::Stale,
            QueueError::Missing => CommandFailureKind::Missing,
            QueueError::State => CommandFailureKind::State,
            QueueError::UnapprovedDestination
            | QueueError::Destination
            | QueueError::StorageOverlap => CommandFailureKind::Destination,
            QueueError::NetworkPolicy | QueueError::OriginPolicy => CommandFailureKind::Network,
            QueueError::Link
            | QueueError::Filename
            | QueueError::Download(DownloadError::InvalidHash) => CommandFailureKind::InvalidLink,
            QueueError::UnsupportedVolume
            | QueueError::StagingRequired
            | QueueError::StorageFull
            | QueueError::FileSizeLimit
            | QueueError::Io(_) => CommandFailureKind::Storage,
            QueueError::Database(_) | QueueError::Record => CommandFailureKind::Database,
            _ => CommandFailureKind::Other,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum EngineResponse {
    Job(Box<JobReport>),
    Page(QueuePage),
    Removed { id: u64 },
    Changed { accepted: usize, rejected: usize },
    Preview { name: String, host: String },
    Revealed,
}

#[derive(Clone, Debug)]
pub struct QueuePage {
    pub jobs: Vec<JobReport>,
    pub active_jobs: Vec<JobReport>,
    pub total: usize,
    pub next_after: Option<u64>,
    pub sequence: u64,
    pub aggregate: Aggregate,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Aggregate {
    pub active: usize,
    pub pending: usize,
    pub paused: usize,
    pub queued: usize,
    pub attention: usize,
    pub received_bytes: u64,
    pub durable_bytes: u64,
    pub bytes_per_second: f64,
}

#[derive(Clone, Debug)]
pub struct EngineEvent {
    pub sequence: u64,
    pub id: u64,
    pub job: Option<JobReport>,
}

pub(super) struct Request {
    pub(super) id: u64,
    pub(super) command: EngineCommand,
    pub(super) answer: oneshot::Sender<CommandAck>,
}

pub(super) struct Port {
    pub(super) requests: mpsc::Receiver<Request>,
    pub(super) session: Session,
}

struct Approval {
    path: PathBuf,
    identity: Option<String>,
}

pub(super) struct Session {
    approvals: BTreeMap<u32, Approval>,
    network: Network,
    events: broadcast::Sender<EngineEvent>,
    remembered: VecDeque<(String, CommandAck)>,
    latest_id: Option<u64>,
    last: HashMap<u64, ((State, u64), Instant)>,
    sequence: u64,
}

impl Engine {
    pub async fn open(options: EngineOptions) -> Result<Self> {
        let network = if options.loopback_fixtures {
            Network::Fixture
        } else {
            Network::Public
        };
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| QueueError::Stopped)?;
        let (commands, requests) = mpsc::channel(16);
        let (finished, completion) = watch::channel(false);
        let (events, _) = broadcast::channel(64);
        let event_sender = events.clone();
        let (started, ready) = oneshot::channel::<Result<()>>();
        std::thread::Builder::new()
            .name("vezru-queue".to_owned())
            .spawn(move || {
                let setup = (|| {
                    let session = Session::new(&options, event_sender)?;
                    let queue = Queue::open_with_staging(
                        &options.state_directory,
                        options.staging_root.as_deref(),
                    )?;
                    Ok((queue, session))
                })();
                match setup {
                    Ok((mut queue, session)) => {
                        if started.send(Ok(())).is_ok() {
                            let (_, controls) = mpsc::channel(1);
                            let _ = runtime.block_on(queue.run_selected(
                                None,
                                false,
                                controls,
                                Some(Port { requests, session }),
                                |_| {},
                            ));
                        }
                    }
                    Err(error) => {
                        let _ = started.send(Err(error));
                    }
                }
                let _ = finished.send(true);
            })?;
        ready.await.map_err(|_| QueueError::Stopped)??;
        Ok(Self {
            commands,
            events,
            finished: completion,
            network,
        })
    }

    pub async fn preview_metadata(&self, raw: &str) -> Result<(String, String, Option<u64>)> {
        check_input(raw, None)?;
        let mut source = url(raw)?;
        let client = self.network.client()?;
        let lookup = async {
            let mut size = None;
            for attempt in 0..=5 {
                self.network.validate(&source)?;
                let response = client
                    .head(source.clone())
                    .send()
                    .await
                    .map_err(DownloadError::from)?;
                if response.status().is_redirection() {
                    if attempt == 5 {
                        break;
                    }
                    let Some(location) = response.headers().get(reqwest::header::LOCATION) else {
                        break;
                    };
                    source = source
                        .join(location.to_str().map_err(|_| QueueError::Link)?)
                        .map_err(|_| QueueError::Link)?;
                    if !matches!(source.scheme(), "http" | "https") {
                        return Err(QueueError::Link);
                    }
                    continue;
                }
                size = response
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|header| header.to_str().ok())
                    .and_then(|text| text.parse::<u64>().ok());
                break;
            }
            Ok::<_, QueueError>(size)
        };
        let size = tokio::time::timeout(Duration::from_secs(6), lookup)
            .await
            .map_err(|_| QueueError::Stopped)??;
        Ok((
            crate::url_filename(&source),
            source.host_str().unwrap_or_default().to_owned(),
            size,
        ))
    }

    /// Command IDs increase for a given engine session. Identical recent replays return the same acknowledgment.
    pub async fn execute(&self, request_id: u64, command: EngineCommand) -> Result<CommandAck> {
        let (answer, response) = oneshot::channel();
        self.commands
            .send(Request {
                id: request_id,
                command,
                answer,
            })
            .await
            .map_err(|_| QueueError::Stopped)?;
        response.await.map_err(|_| QueueError::Stopped)
    }

    /// Subscribe before requesting a snapshot. Reconcile on lag or reconnect using the page's sequence.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub async fn shutdown(self) {
        let mut finished = self.finished.clone();
        drop(self);
        let _ = finished.wait_for(|value| *value).await;
    }

    pub async fn closed(&self) {
        self.commands.closed().await;
    }
}

impl EngineCommand {
    fn key(&self) -> String {
        match self {
            Self::Submit {
                url,
                destination,
                sha256,
            } => format!(
                "submit:{destination}:{}:{}",
                fingerprint(url),
                fingerprint(sha256.as_deref().unwrap_or(""))
            ),
            Self::SubmitDownload {
                url,
                destination,
                filename,
                token,
                deferred,
            } => format!(
                "submit-v3:{destination}:{deferred}:{}:{}:{}",
                fingerprint(url),
                fingerprint(filename.as_deref().unwrap_or("")),
                fingerprint(token)
            ),
            Self::Query {
                after,
                limit,
                filter,
            } => format!("query:{after:?}:{limit}:{filter:?}"),
            Self::PauseAll => "pause-all".into(),
            Self::SetTransferMode {
                adaptive_ranges,
                save_data,
            } => {
                format!("transfer-mode:{adaptive_ranges}:{save_data}")
            }
            Self::ClearCompleted => "clear-completed".into(),
            Self::Reveal { id } => format!("reveal:{id}"),
            Self::Preview { url } => format!("preview:{}", fingerprint(url)),
            Self::Status { id } => format!("status:{id}"),
            Self::List { after, limit } => format!("list:{after:?}:{limit}"),
            Self::Act {
                id,
                generation,
                action,
            } => format!("act:{id}:{generation}:{action:?}"),
            Self::ReplaceLink {
                id,
                generation,
                url,
                sha256,
            } => format!(
                "link:{id}:{generation}:{}:{}",
                fingerprint(url),
                fingerprint(sha256.as_deref().unwrap_or(""))
            ),
        }
    }
}

impl Session {
    fn new(options: &EngineOptions, events: broadcast::Sender<EngineEvent>) -> Result<Self> {
        if options.approved_destinations.len() > 32 {
            return Err(QueueError::UnapprovedDestination);
        }
        let mut approvals = BTreeMap::new();
        for (id, path) in &options.approved_destinations {
            Queue::validate_layout(&options.state_directory, path)?;
            let path = std::path::absolute(path)?;
            let identity = match crate::anchor_existing(&path) {
                Ok(directory) => Some(identity(directory.last().ok_or(QueueError::Destination)?)?),
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || matches!(error.raw_os_error(), Some(21 | 55 | 1167)) =>
                {
                    None
                }
                Err(error) => return Err(error.into()),
            };
            approvals.insert(*id, Approval { path, identity });
        }
        Ok(Self {
            approvals,
            events,
            remembered: VecDeque::new(),
            latest_id: None,
            last: HashMap::new(),
            sequence: 0,
            network: if options.loopback_fixtures {
                Network::Fixture
            } else {
                Network::Public
            },
        })
    }

    pub(super) fn allows(&self, job: &Job) -> bool {
        job.network == self.network
            && self.approvals.values().any(|approval| {
                approval
                    .identity
                    .as_deref()
                    .is_none_or(|id| id == job.root_id)
                    && approval.path == job.root
            })
    }

    pub(super) fn emit(&mut self, job: &Job) {
        if !self.allows(job) {
            return;
        }
        let status = (job.state, job.generation);
        let now = Instant::now();
        if self.last.get(&job.id).is_some_and(|(prior, time)| {
            status == *prior && now.duration_since(*time) < Duration::from_millis(250)
        }) {
            return;
        }
        if matches!(
            job.state,
            State::Resolving | State::Transferring | State::Checking | State::Publishing
        ) {
            self.last.insert(job.id, (status, now));
        } else {
            self.last.remove(&job.id);
        }
        self.broadcast(job.id, Some(job.report()));
    }

    fn broadcast(&mut self, id: u64, job: Option<JobReport>) {
        self.sequence += 1;
        let _ = self.events.send(EngineEvent {
            sequence: self.sequence,
            id,
            job,
        });
    }

    pub(super) fn handle(
        &mut self,
        queue: &mut Queue,
        workers: &HashMap<u64, watch::Sender<Stop>>,
        request: Request,
    ) {
        let key = request.command.key();
        let result = if let Some((_, ack)) = self
            .remembered
            .iter()
            .find(|(previous, ack)| ack.request_id == request.id && previous == &key)
        {
            ack.result.clone()
        } else if self.latest_id.is_some_and(|latest| request.id <= latest) {
            Err(QueueError::StaleCommand.into())
        } else {
            self.latest_id = Some(request.id);
            let result = self
                .apply(queue, workers, request.command)
                .map_err(Into::into);
            if self.remembered.len() == REPLAY_LIMIT {
                self.remembered.pop_front();
            }
            self.remembered.push_back((
                key,
                CommandAck {
                    request_id: request.id,
                    result: result.clone(),
                },
            ));
            result
        };
        let _ = request.answer.send(CommandAck {
            request_id: request.id,
            result,
        });
    }

    fn apply(
        &mut self,
        queue: &mut Queue,
        workers: &HashMap<u64, watch::Sender<Stop>>,
        command: EngineCommand,
    ) -> Result<EngineResponse> {
        match command {
            EngineCommand::Submit {
                url,
                destination,
                sha256,
            } => self.submit(
                queue,
                &url,
                destination,
                sha256.as_deref(),
                Submission::default(),
            ),
            EngineCommand::SubmitDownload {
                url,
                destination,
                filename,
                token,
                deferred,
            } => self.submit(
                queue,
                &url,
                destination,
                None,
                Submission {
                    filename: filename.as_deref(),
                    token: Some(&token),
                    deferred,
                },
            ),
            EngineCommand::Query {
                after,
                limit,
                filter,
            } => Ok(EngineResponse::Page(
                self.page(queue, after, limit, &filter),
            )),
            EngineCommand::Preview { url: raw } => {
                check_input(&raw, None)?;
                let source = url(&raw)?;
                self.network.validate(&source)?;
                Ok(EngineResponse::Preview {
                    name: crate::url_filename(&source),
                    host: source.host_str().unwrap_or_default().to_owned(),
                })
            }
            EngineCommand::PauseAll => {
                let ids: Vec<_> = workers
                    .keys()
                    .copied()
                    .filter(|id| {
                        queue.jobs.get(id).is_some_and(|job| {
                            self.allows(job)
                                && matches!(
                                    job.state,
                                    State::Resolving
                                        | State::Transferring
                                        | State::Checking
                                        | State::Publishing
                                )
                        })
                    })
                    .collect();
                let mut accepted = 0;
                for id in &ids {
                    if queue.control(workers, *id, Action::Pause).is_ok() {
                        accepted += 1;
                        self.emit(&queue.jobs[id]);
                    }
                }
                Ok(EngineResponse::Changed {
                    accepted,
                    rejected: ids.len() - accepted,
                })
            }
            EngineCommand::SetTransferMode {
                adaptive_ranges,
                save_data,
            } => {
                queue.set_transfer_mode(adaptive_ranges, save_data);
                Ok(EngineResponse::Changed {
                    accepted: 1,
                    rejected: 0,
                })
            }
            EngineCommand::ClearCompleted => {
                let ids: Vec<_> = queue
                    .jobs
                    .values()
                    .filter(|job| job.state == State::Complete && self.allows(job))
                    .map(|job| job.id)
                    .collect();
                queue.clear_completed(&ids)?;
                for id in &ids {
                    self.broadcast(*id, None);
                }
                Ok(EngineResponse::Changed {
                    accepted: ids.len(),
                    rejected: 0,
                })
            }
            EngineCommand::Reveal { id } => {
                let job = self.job(queue, id, None)?;
                queue.reveal(job)?;
                Ok(EngineResponse::Revealed)
            }
            EngineCommand::Status { id } => Ok(EngineResponse::Job(Box::new(
                self.job(queue, id, None)?.report(),
            ))),
            EngineCommand::List { after, limit } => Ok(EngineResponse::Page(self.page(
                queue,
                after,
                limit,
                &JobFilter::default(),
            ))),
            EngineCommand::Act {
                id,
                generation,
                action,
            } => {
                self.job(queue, id, Some(generation))?;
                if matches!(action, Action::Shutdown) {
                    return Err(QueueError::State);
                }
                queue.control(workers, id, action)?;
                if let Some(job) = queue.jobs.get(&id) {
                    self.emit(job);
                    Ok(EngineResponse::Job(Box::new(job.report())))
                } else {
                    self.last.remove(&id);
                    self.broadcast(id, None);
                    Ok(EngineResponse::Removed { id })
                }
            }
            EngineCommand::ReplaceLink {
                id,
                generation,
                url,
                sha256,
            } => {
                check_input(&url, sha256.as_deref())?;
                self.job(queue, id, Some(generation))?;
                queue.replace_link(id, &url, sha256.as_deref())?;
                let job = &queue.jobs[&id];
                self.emit(job);
                Ok(EngineResponse::Job(Box::new(job.report())))
            }
        }
    }

    fn submit(
        &mut self,
        queue: &mut Queue,
        raw: &str,
        destination: u32,
        sha256: Option<&str>,
        submission: Submission<'_>,
    ) -> Result<EngineResponse> {
        check_input(raw, sha256)?;
        let approval = self
            .approvals
            .get(&destination)
            .ok_or(QueueError::UnapprovedDestination)?;
        let anchored = crate::anchor_existing(&approval.path)?;
        if Some(identity(anchored.last().ok_or(QueueError::Destination)?)?.as_str())
            != approval.identity.as_deref()
        {
            return Err(QueueError::Destination);
        }
        let id = queue.add_with_network(raw, &approval.path, sha256, self.network, submission)?;
        let Some(job) = queue.jobs.get(&id) else {
            return Ok(EngineResponse::Removed { id });
        };
        if !self.allows(job) {
            return Err(QueueError::Missing);
        }
        self.emit(job);
        Ok(EngineResponse::Job(Box::new(job.report())))
    }

    fn job<'a>(&self, queue: &'a Queue, id: u64, generation: Option<u64>) -> Result<&'a Job> {
        let job = queue
            .jobs
            .get(&id)
            .filter(|job| self.allows(job))
            .ok_or(QueueError::Missing)?;
        if generation.is_some_and(|value| value != job.generation) {
            return Err(QueueError::StaleCommand);
        }
        Ok(job)
    }

    fn page(
        &self,
        queue: &Queue,
        after: Option<u64>,
        limit: usize,
        filter: &JobFilter,
    ) -> QueuePage {
        use std::ops::Bound::{Excluded, Unbounded};
        let limit = limit.clamp(1, PAGE_LIMIT);
        let needle = filter.search.to_lowercase();
        let matches = |job: &Job| self.allows(job) && filter.matches(job, &needle);
        let total = queue.jobs.values().filter(|job| matches(job)).count();
        let mut jobs = queue
            .jobs
            .range((after.map_or(Unbounded, Excluded), Unbounded))
            .map(|(_, job)| job)
            .filter(|job| matches(job))
            .take(limit + 1)
            .map(Job::report)
            .collect::<Vec<_>>();
        let next_after = if jobs.len() > limit {
            jobs.pop();
            jobs.last().map(|job| job.id)
        } else {
            None
        };
        let mut aggregate = Aggregate::default();
        let mut active_jobs = Vec::new();
        for job in queue.jobs.values().filter(|job| {
            self.allows(job)
                && matches!(
                    job.state,
                    State::Resolving
                        | State::Transferring
                        | State::Checking
                        | State::Publishing
                        | State::Pausing
                        | State::Canceling
                )
        }) {
            aggregate.active += 1;
            if matches(job) {
                active_jobs.push(job.report());
            }
            aggregate.received_bytes = aggregate.received_bytes.saturating_add(job.received);
            aggregate.durable_bytes = aggregate.durable_bytes.saturating_add(job.coverage());
            if job.state == State::Transferring {
                aggregate.bytes_per_second += job.live_rate;
            }
        }
        aggregate.pending = queue
            .jobs
            .values()
            .filter(|job| self.allows(job) && matches!(job.state, State::Queued | State::Waiting))
            .count();
        for job in queue.jobs.values().filter(|job| matches(job)) {
            match job.state {
                State::Paused => aggregate.paused += 1,
                State::Queued | State::Deferred | State::Waiting => aggregate.queued += 1,
                State::Attention | State::Failed | State::Canceled => aggregate.attention += 1,
                _ => {}
            }
        }
        QueuePage {
            jobs,
            active_jobs,
            total,
            next_after,
            sequence: self.sequence,
            aggregate,
        }
    }
}

fn check_input(url: &str, digest: Option<&str>) -> Result<()> {
    if url.len() > URL_LIMIT {
        return Err(QueueError::Link);
    }
    if digest.is_some_and(|hash| !is_hash(hash)) {
        return Err(DownloadError::InvalidHash.into());
    }
    Ok(())
}

impl JobFilter {
    fn matches(&self, job: &Job, needle: &str) -> bool {
        let scope = match self.scope.as_str() {
            "transfers" => job.state != State::Complete,
            "complete" => job.state == State::Complete,
            "attention" => matches!(job.state, State::Attention | State::Failed),
            "paused" => job.state == State::Paused,
            _ => true,
        };
        scope
            && self.from.is_none_or(|from| job.updated >= from)
            && self.until.is_none_or(|until| job.updated < until)
            && (self.kind.is_empty() || self.kind == file_category(&job.name))
            && (needle.is_empty()
                || job.name.to_lowercase().contains(needle)
                || job.display_host.to_lowercase().contains(needle))
    }
}

pub fn file_category(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4" | "webm" | "mkv" | "avi" | "mov" | "m4v") => "Videos",
        Some("mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus") => "Audio",
        Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "avif" | "bmp") => "Images",
        Some("pdf" | "txt" | "md" | "doc" | "docx" | "xlsx" | "csv" | "pptx" | "epub") => {
            "Documents"
        }
        Some("zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz") => "Archives",
        Some("exe" | "msi" | "msix" | "appx") => "Programs",
        _ => "Other",
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    #[tokio::test]
    async fn preview_uses_head_and_revalidates_each_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let count = stream.read(&mut request).unwrap();
            assert!(
                String::from_utf8_lossy(&request[..count]).starts_with("HEAD /movie.mp4 HTTP/1.1")
            );
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1234\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let (_, finished) = watch::channel(false);
        let (events, _) = broadcast::channel(1);
        let (commands, _) = mpsc::channel(1);
        let engine = Engine {
            commands,
            finished,
            events,
            network: Network::Fixture,
        };
        let (name, host, size) = engine
            .preview_metadata(&format!("http://{address}/movie.mp4"))
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(name, "movie.mp4");
        assert_eq!(host, "127.0.0.1");
        assert_eq!(size, Some(1234));
    }

    #[tokio::test]
    async fn preview_blocks_a_redirect_to_a_non_fixture_destination() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://10.0.0.1/private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let (_, finished) = watch::channel(false);
        let (events, _) = broadcast::channel(1);
        let (commands, _) = mpsc::channel(1);
        let engine = Engine {
            commands,
            finished,
            events,
            network: Network::Fixture,
        };
        assert!(matches!(
            engine
                .preview_metadata(&format!("http://{address}/go"))
                .await,
            Err(QueueError::NetworkPolicy)
        ));
        server.join().unwrap();
    }
}
