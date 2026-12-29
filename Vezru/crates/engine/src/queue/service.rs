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
    events: broadcast::Sender<EngineEvent>,
}

pub enum EngineCommand {
    Submit {
        url: String,
        destination: u32,
        sha256: Option<String>,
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
            QueueError::Link | QueueError::Download(DownloadError::InvalidHash) => {
                CommandFailureKind::InvalidLink
            }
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
}

#[derive(Clone, Debug)]
pub struct QueuePage {
    pub jobs: Vec<JobReport>,
    pub next_after: Option<u64>,
    pub sequence: u64,
    pub aggregate: Aggregate,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Aggregate {
    pub active: usize,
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
    identity: String,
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
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| QueueError::Stopped)?;
        let (commands, requests) = mpsc::channel(16);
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
            })?;
        ready.await.map_err(|_| QueueError::Stopped)??;
        Ok(Self { commands, events })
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
            let directory = crate::anchor_existing(&path)?;
            let identity = identity(directory.last().ok_or(QueueError::Destination)?)?;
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
            && self
                .approvals
                .values()
                .any(|approval| approval.identity == job.root_id && approval.path == job.root)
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
            } => {
                check_input(&url, sha256.as_deref())?;
                let approval = self
                    .approvals
                    .get(&destination)
                    .ok_or(QueueError::UnapprovedDestination)?;
                let anchored = crate::anchor_existing(&approval.path)?;
                if identity(anchored.last().ok_or(QueueError::Destination)?)? != approval.identity {
                    return Err(QueueError::Destination);
                }
                let id = queue.add_with_network(
                    &url,
                    &approval.path,
                    sha256.as_deref(),
                    self.network,
                )?;
                let job = &queue.jobs[&id];
                self.emit(job);
                Ok(EngineResponse::Job(Box::new(job.report())))
            }
            EngineCommand::Status { id } => Ok(EngineResponse::Job(Box::new(
                self.job(queue, id, None)?.report(),
            ))),
            EngineCommand::List { after, limit } => {
                Ok(EngineResponse::Page(self.page(queue, after, limit)))
            }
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

    fn page(&self, queue: &Queue, after: Option<u64>, limit: usize) -> QueuePage {
        use std::ops::Bound::{Excluded, Unbounded};
        let limit = limit.clamp(1, PAGE_LIMIT);
        let mut jobs = queue
            .jobs
            .range((after.map_or(Unbounded, Excluded), Unbounded))
            .map(|(_, job)| job)
            .filter(|job| self.allows(job))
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
            aggregate.received_bytes = aggregate.received_bytes.saturating_add(job.received);
            aggregate.durable_bytes = aggregate.durable_bytes.saturating_add(job.coverage());
            if job.state == State::Transferring {
                aggregate.bytes_per_second += job.live_rate;
            }
        }
        QueuePage {
            jobs,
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
