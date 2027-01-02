use super::*;
use reqwest::{Response, StatusCode, header};
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::SeekFrom,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Instant,
};
use storage::{FileSystem, Reservations};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{Mutex as AsyncMutex, Notify, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};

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

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PayloadAccounting {
    pub network_received_bytes: u64,
    pub retried_bytes: u64,
    pub discarded_bytes: u64,
    pub retry_pending_bytes: u64,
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
    pub(super) origin_slots: OriginSlots,
    pub(super) global_slots: GlobalSlots,
    pub(super) active_jobs: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    pub(super) write_fault_after: Option<u64>,
    #[cfg(test)]
    pub(super) storage_test_fault: Option<Arc<StorageTestFault>>,
}

const MAX_GLOBAL_REQUESTS: usize = 4;
const MAX_REQUESTS_PER_ORIGIN: usize = 4;
const MAX_REQUESTS_PER_JOB_WHEN_COMPETING: usize = 2;
const GLOBAL_RATE_MAX_AGE: Duration = Duration::from_secs(2);
const GLOBAL_PROBE_MIN_GAIN: f64 = 0.05;

#[derive(Clone, Default)]
pub(super) struct OriginSlots(Arc<Mutex<HashMap<String, std::sync::Weak<Semaphore>>>>);

impl OriginSlots {
    fn get(&self, origin: &str) -> Result<Arc<Semaphore>> {
        let mut slots = self.0.lock().map_err(|_| QueueError::Stopped)?;
        slots.retain(|_, slot| slot.strong_count() > 0);
        if let Some(slot) = slots.get(origin).and_then(std::sync::Weak::upgrade) {
            return Ok(slot);
        }
        let slot = Arc::new(Semaphore::new(MAX_REQUESTS_PER_ORIGIN));
        slots.insert(origin.to_owned(), Arc::downgrade(&slot));
        Ok(slot)
    }
}

#[derive(Clone)]
pub(super) struct GlobalSlots(Arc<CoordinatorInner>);

struct CoordinatorInner {
    state: StdMutex<CoordinatorState>,
    changed: Notify,
    next_waiter: AtomicU64,
    started: Instant,
    trace_events: AtomicU64,
}

#[derive(Default)]
struct CoordinatorState {
    registered: HashSet<u64>,
    registered_at: HashMap<u64, Instant>,
    waiters: VecDeque<CapacityWaiter>,
    active_by_job: HashMap<u64, usize>,
    active_by_origin: HashMap<String, usize>,
    rates: HashMap<u64, RateObservation>,
    useful_bytes: HashMap<u64, u64>,
    active: usize,
    membership_epoch: u64,
    probe_owners: HashSet<u64>,
    probe_baseline: Option<ProbeBaseline>,
}

#[derive(Clone, Copy)]
struct ProbeBaseline {
    epoch: u64,
    total_rate: f64,
    started_at: Instant,
    total_bytes: u64,
}

struct CapacityWaiter {
    ticket: u64,
    job: u64,
    origin: String,
}

#[derive(Clone, Copy)]
struct RateObservation {
    bytes_per_second: f64,
    at: Instant,
}

pub(super) struct JobRegistration {
    coordinator: GlobalSlots,
    job: u64,
}

struct CapacityWaitGuard {
    coordinator: GlobalSlots,
    ticket: u64,
    active: bool,
}

pub(super) struct RequestPermit {
    coordinator: GlobalSlots,
    job: u64,
    origin: String,
}

pub(super) struct GlobalProbe {
    coordinator: GlobalSlots,
    owner: u64,
    epoch: u64,
    baseline_total_rate: f64,
    baseline_owner_rate: f64,
    started_at: Instant,
    started_total_bytes: u64,
    finished: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProbeOutcome {
    Accepted,
    Rejected,
    Marginal,
    Inconclusive,
}

impl Default for GlobalSlots {
    fn default() -> Self {
        Self(Arc::new(CoordinatorInner {
            state: StdMutex::new(CoordinatorState::default()),
            changed: Notify::new(),
            next_waiter: AtomicU64::new(1),
            started: Instant::now(),
            trace_events: AtomicU64::new(0),
        }))
    }
}

impl GlobalSlots {
    pub(super) fn register(&self, job: u64) -> Result<JobRegistration> {
        let mut state = self.0.state.lock().map_err(|_| QueueError::Stopped)?;
        if state.registered.insert(job) {
            state.membership_epoch = state.membership_epoch.wrapping_add(1);
            state.registered_at.insert(job, Instant::now());
        }
        drop(state);
        self.trace("JobRegistered", job, "", None);
        self.changed();
        Ok(JobRegistration {
            coordinator: self.clone(),
            job,
        })
    }

    pub(super) async fn acquire(
        &self,
        job: u64,
        origin: &str,
        stop: &mut watch::Receiver<Stop>,
    ) -> Result<RequestPermit> {
        let ticket = self.0.next_waiter.fetch_add(1, Ordering::Relaxed);
        {
            let mut state = self.0.state.lock().map_err(|_| QueueError::Stopped)?;
            state.waiters.push_back(CapacityWaiter {
                ticket,
                job,
                origin: origin.to_owned(),
            });
        }
        self.trace("CapacityWait", job, origin, None);
        let mut guard = CapacityWaitGuard {
            coordinator: self.clone(),
            ticket,
            active: true,
        };
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let granted = {
                let mut state = self.0.state.lock().map_err(|_| QueueError::Stopped)?;
                let competing = state.registered.len() > 1;
                let per_job_limit = if competing {
                    MAX_REQUESTS_PER_JOB_WHEN_COMPETING
                } else {
                    MAX_GLOBAL_REQUESTS
                };
                let eligible = state.waiters.iter().position(|waiter| {
                    state.active < MAX_GLOBAL_REQUESTS
                        && state
                            .active_by_origin
                            .get(&waiter.origin)
                            .copied()
                            .unwrap_or(0)
                            < MAX_REQUESTS_PER_ORIGIN
                        && state.active_by_job.get(&waiter.job).copied().unwrap_or(0)
                            < per_job_limit
                });
                if eligible.is_some_and(|index| state.waiters[index].ticket == ticket) {
                    let waiter = state
                        .waiters
                        .remove(eligible.unwrap())
                        .ok_or(QueueError::Stopped)?;
                    state.active += 1;
                    *state.active_by_job.entry(waiter.job).or_default() += 1;
                    *state
                        .active_by_origin
                        .entry(waiter.origin.clone())
                        .or_default() += 1;
                    Some(waiter.origin)
                } else {
                    None
                }
            };
            if let Some(origin) = granted {
                guard.active = false;
                self.trace("RequestPermitGranted", job, &origin, None);
                return Ok(RequestPermit {
                    coordinator: self.clone(),
                    job,
                    origin,
                });
            }
            tokio::select! {
                biased;
                _ = stop.changed() => return Err(QueueError::Stopped),
                _ = changed => {}
            }
        }
    }

    pub(super) fn in_use(&self) -> usize {
        self.0
            .state
            .lock()
            .map_or(MAX_GLOBAL_REQUESTS, |state| state.active)
    }

    pub(super) fn publish_rate(&self, job: u64, bytes_per_second: f64) {
        if !bytes_per_second.is_finite() || bytes_per_second <= 0.0 {
            return;
        }
        if let Ok(mut state) = self.0.state.lock()
            && state.registered.contains(&job)
        {
            state.rates.insert(
                job,
                RateObservation {
                    bytes_per_second,
                    at: Instant::now(),
                },
            );
        }
    }

    pub(super) fn begin_probe(&self, owner: u64, own_rate: f64) -> Option<GlobalProbe> {
        let mut state = self.0.state.lock().ok()?;
        if state.probe_owners.contains(&owner)
            || state.probe_owners.len() >= MAX_GLOBAL_REQUESTS
            || !own_rate.is_finite()
            || own_rate <= 0.0
        {
            return None;
        }
        let baseline = if let Some(baseline) = state.probe_baseline {
            // Overlapping probes form one explicit cohort. Reuse a common
            // pre-probe aggregate rate, byte counter and clock for every
            // owner so their results use the same measurement interval.
            baseline
        } else {
            let now = Instant::now();
            let mut total = own_rate;
            for job in state.registered.iter().copied().filter(|job| *job != owner) {
                let observed_rate = state.rates.get(&job).and_then(|observed| {
                    (now.duration_since(observed.at) <= GLOBAL_RATE_MAX_AGE)
                        .then_some(observed.bytes_per_second)
                });
                // A competing transfer may have useful progress before its first
                // 250 ms rate publication. Estimate its baseline from progress
                // since registration so one job does not wait for another full
                // controller window before an attributable global probe.
                let initial_rate = state.registered_at.get(&job).and_then(|started| {
                    let elapsed = now.saturating_duration_since(*started);
                    (elapsed >= Duration::from_millis(250))
                        .then(|| {
                            let bytes = state.useful_bytes.get(&job).copied().unwrap_or(0);
                            estimated_initial_rate(bytes, elapsed)
                        })
                        .flatten()
                });
                total += observed_rate.or(initial_rate)?;
            }
            if !total.is_finite() || total <= 0.0 {
                return None;
            }
            let baseline = ProbeBaseline {
                epoch: state.membership_epoch,
                total_rate: total,
                started_at: now,
                total_bytes: state
                    .useful_bytes
                    .values()
                    .fold(0u64, |sum, bytes| sum.saturating_add(*bytes)),
            };
            state.probe_baseline = Some(baseline);
            baseline
        };
        state.probe_owners.insert(owner);
        drop(state);
        self.trace("GlobalProbeStarted", owner, "", Some(baseline.total_rate));
        Some(GlobalProbe {
            coordinator: self.clone(),
            owner,
            epoch: baseline.epoch,
            baseline_total_rate: baseline.total_rate,
            baseline_owner_rate: own_rate,
            started_at: baseline.started_at,
            started_total_bytes: baseline.total_bytes,
            finished: false,
        })
    }

    fn invalidate_probes(&self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.membership_epoch = state.membership_epoch.wrapping_add(1);
            state.probe_baseline = None;
        }
        self.changed();
    }

    pub(super) fn record_useful(&self, job: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Ok(mut state) = self.0.state.lock()
            && state.registered.contains(&job)
        {
            let count = state.useful_bytes.entry(job).or_default();
            *count = count.saturating_add(bytes);
        }
    }

    fn changed(&self) {
        self.0.changed.notify_waiters();
    }

    fn trace(&self, event: &str, job: u64, origin: &str, rate: Option<f64>) {
        if std::env::var_os("VEZRU_ADAPTIVE_TRACE").is_none() {
            return;
        }
        if self.0.trace_events.fetch_add(1, Ordering::Relaxed) >= 1024 {
            return;
        }
        let (active, waiting, jobs, probe, probes) =
            self.0.state.lock().map_or((0, 0, 0, None, 0), |state| {
                (
                    state.active,
                    state.waiters.len(),
                    state.registered.len(),
                    state.probe_owners.iter().next().copied(),
                    state.probe_owners.len(),
                )
            });
        let origin = if origin.is_empty() {
            "none".to_owned()
        } else {
            fingerprint(origin)
        };
        eprintln!(
            "VEZRU_COORD_EVENT {{\"elapsed_ms\":{},\"event\":\"{event}\",\"job\":{job},\"origin\":\"{origin}\",\"active_requests\":{active},\"eligible_waiters\":{waiting},\"active_jobs\":{jobs},\"probe_owner\":{},\"active_probes\":{probes},\"aggregate_rate_bps\":{}}}",
            self.0.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            probe.map_or_else(|| "null".to_owned(), |owner| owner.to_string()),
            rate.map_or_else(|| "null".to_owned(), |value| format!("{value:.3}")),
        );
    }
}

impl Drop for JobRegistration {
    fn drop(&mut self) {
        if let Ok(mut state) = self.coordinator.0.state.lock() {
            if state.registered.remove(&self.job) {
                state.membership_epoch = state.membership_epoch.wrapping_add(1);
            }
            state.rates.remove(&self.job);
            state.registered_at.remove(&self.job);
            state.useful_bytes.remove(&self.job);
            state.waiters.retain(|waiter| waiter.job != self.job);
            state.probe_owners.remove(&self.job);
            if state.probe_owners.is_empty() {
                state.probe_baseline = None;
            }
        }
        self.coordinator
            .trace("JobUnregistered", self.job, "", None);
        self.coordinator.changed();
    }
}

impl JobRegistration {
    pub(super) fn finish(self, event: &'static str) {
        self.coordinator.trace(event, self.job, "", None);
    }
}

impl Drop for CapacityWaitGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(mut state) = self.coordinator.0.state.lock() {
            state.waiters.retain(|waiter| waiter.ticket != self.ticket);
        }
        self.coordinator.changed();
    }
}

impl Drop for RequestPermit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.coordinator.0.state.lock() {
            state.active = state.active.saturating_sub(1);
            decrement_count(&mut state.active_by_job, self.job);
            if let Some(count) = state.active_by_origin.get_mut(&self.origin) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.active_by_origin.remove(&self.origin);
                }
            }
        }
        self.coordinator
            .trace("RequestPermitReleased", self.job, &self.origin, None);
        self.coordinator.changed();
    }
}

fn decrement_count(counts: &mut HashMap<u64, usize>, job: u64) {
    if let Some(count) = counts.get_mut(&job) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(&job);
        }
    }
}

fn estimated_initial_rate(bytes: u64, elapsed: Duration) -> Option<f64> {
    if bytes < BLOCK as u64 || elapsed.is_zero() {
        return None;
    }
    let rate = bytes as f64 / elapsed.as_secs_f64();
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

impl GlobalProbe {
    pub(super) fn finish(mut self, owner_rate: f64) -> ProbeOutcome {
        let now = Instant::now();
        let outcome = if !owner_rate.is_finite() || owner_rate <= 0.0 {
            ProbeOutcome::Inconclusive
        } else if let Ok(mut state) = self.coordinator.0.state.lock() {
            state.rates.insert(
                self.owner,
                RateObservation {
                    bytes_per_second: owner_rate,
                    at: now,
                },
            );
            let stable =
                state.membership_epoch == self.epoch && state.registered.contains(&self.owner);
            if !stable {
                ProbeOutcome::Inconclusive
            } else if state.registered.len() < 2 {
                // A global aggregate comparison has no peer workload when
                // only its owner is registered. Do not call ordinary startup
                // variance shared saturation; the per-job controller remains
                // responsible for deciding whether the new request level is
                // useful.
                ProbeOutcome::Inconclusive
            } else {
                let total_bytes = state
                    .useful_bytes
                    .values()
                    .fold(0u64, |total, bytes| total.saturating_add(*bytes));
                let elapsed = now.saturating_duration_since(self.started_at).as_secs_f64();
                let candidate_total = total_bytes.saturating_sub(self.started_total_bytes) as f64
                    / elapsed.max(f64::MIN_POSITIVE);
                evaluate_global_probe(
                    self.baseline_total_rate,
                    self.baseline_owner_rate,
                    candidate_total,
                    owner_rate,
                    elapsed,
                )
            }
        } else {
            ProbeOutcome::Inconclusive
        };
        self.release(outcome);
        outcome
    }

    fn release(&mut self, outcome: ProbeOutcome) {
        if self.finished {
            return;
        }
        if let Ok(mut state) = self.coordinator.0.state.lock() {
            state.probe_owners.remove(&self.owner);
            if state.probe_owners.is_empty() {
                state.probe_baseline = None;
            }
        }
        let event = match outcome {
            ProbeOutcome::Accepted => "GlobalProbeAccepted",
            ProbeOutcome::Rejected => "GlobalProbeRejected",
            ProbeOutcome::Marginal => "GlobalProbeMarginal",
            ProbeOutcome::Inconclusive => "GlobalProbeInconclusive",
        };
        let gain = (self.baseline_total_rate > 0.0).then_some(self.baseline_total_rate);
        self.coordinator.trace(event, self.owner, "", gain);
        self.coordinator.changed();
        self.finished = true;
    }
}

fn evaluate_global_probe(
    baseline_total_rate: f64,
    baseline_owner_rate: f64,
    candidate_total_rate: f64,
    candidate_owner_rate: f64,
    elapsed: f64,
) -> ProbeOutcome {
    if !baseline_total_rate.is_finite()
        || !baseline_owner_rate.is_finite()
        || !candidate_total_rate.is_finite()
        || !candidate_owner_rate.is_finite()
        || baseline_total_rate <= 0.0
        || baseline_owner_rate <= 0.0
        || candidate_total_rate <= 0.0
        || candidate_owner_rate <= 0.0
        || elapsed < 0.25
    {
        return ProbeOutcome::Inconclusive;
    }
    if candidate_total_rate >= baseline_total_rate * (1.0 + GLOBAL_PROBE_MIN_GAIN)
        && candidate_owner_rate >= baseline_owner_rate * (1.0 + GLOBAL_PROBE_MIN_GAIN)
    {
        ProbeOutcome::Accepted
    } else if candidate_total_rate < baseline_total_rate * 0.95
        || candidate_owner_rate < baseline_owner_rate * 0.95
    {
        ProbeOutcome::Rejected
    } else {
        ProbeOutcome::Marginal
    }
}

impl Drop for GlobalProbe {
    fn drop(&mut self) {
        self.release(ProbeOutcome::Inconclusive);
    }
}

struct LimitedResponse {
    response: Response,
    headers_elapsed: Duration,
    _permit: RequestPermit,
    _origin_permit: OwnedSemaphorePermit,
}

struct RangeCheckpoint {
    id: u64,
    generation: u64,
    block: Block,
    accepted: oneshot::Sender<bool>,
    #[cfg(test)]
    acknowledgement_delay: Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum StoragePressure {
    Healthy = 0,
    Moderate = 1,
    Severe = 2,
}

fn storage_pressure_observation_required(total_bytes: u64) -> bool {
    total_bytes > BLOCK as u64
}

impl StoragePressure {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Moderate,
            2 => Self::Severe,
            _ => Self::Healthy,
        }
    }
}

/// Bounded per-transfer feedback from existing range write and checkpoint
/// acknowledgements. One sample is recorded per durable block, not per byte.
struct StorageFeedback {
    pending_writer_bytes: AtomicU64,
    peak_pending_writer_bytes: AtomicU64,
    active_buffer_bytes: AtomicU64,
    peak_buffer_bytes: AtomicU64,
    pressure: AtomicU8,
    samples: StdMutex<VecDeque<StorageObservation>>,
}

#[derive(Clone, Copy)]
struct StorageObservation {
    at: Duration,
    latency: Duration,
}

impl Default for StorageFeedback {
    fn default() -> Self {
        Self {
            pending_writer_bytes: AtomicU64::new(0),
            peak_pending_writer_bytes: AtomicU64::new(0),
            active_buffer_bytes: AtomicU64::new(0),
            peak_buffer_bytes: AtomicU64::new(0),
            pressure: AtomicU8::new(StoragePressure::Healthy as u8),
            samples: StdMutex::new(VecDeque::with_capacity(5)),
        }
    }
}

impl StorageFeedback {
    fn pending_bytes(&self) -> u64 {
        self.pending_writer_bytes.load(Ordering::Acquire)
    }

    fn pressure(&self) -> StoragePressure {
        StoragePressure::from_u8(self.pressure.load(Ordering::Acquire))
    }

    fn track_buffer(self: &Arc<Self>) -> StorageBufferGuard {
        let bytes = BLOCK as u64;
        let current = self.active_buffer_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
        self.peak_buffer_bytes.fetch_max(current, Ordering::AcqRel);
        StorageBufferGuard {
            feedback: self.clone(),
            bytes,
            pending_writer: false,
        }
    }

    fn track_pending(self: &Arc<Self>, bytes: u64) -> StorageBufferGuard {
        let current = self.pending_writer_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
        self.peak_pending_writer_bytes
            .fetch_max(current, Ordering::AcqRel);
        StorageBufferGuard {
            feedback: self.clone(),
            bytes,
            pending_writer: true,
        }
    }

    fn observe_checkpoint(
        &self,
        at: Duration,
        latency: Duration,
    ) -> (StoragePressure, StoragePressure) {
        let mut samples = self
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if samples.len() == 5 {
            samples.pop_front();
        }
        samples.push_back(StorageObservation { at, latency });
        let old = self.pressure();
        let mut moderate_count = 0;
        let mut moderate_first = None;
        let mut moderate_last = None;
        let mut severe_count = 0;
        let mut severe_first = None;
        let mut severe_last = None;
        for sample in samples.iter() {
            if sample.latency >= Duration::from_millis(100) {
                moderate_count += 1;
                moderate_first.get_or_insert(sample.at);
                moderate_last = Some(sample.at);
            }
            if sample.latency >= Duration::from_millis(300) {
                severe_count += 1;
                severe_first.get_or_insert(sample.at);
                severe_last = Some(sample.at);
            }
        }
        let moderate_span = moderate_first
            .zip(moderate_last)
            .map_or(Duration::ZERO, |(first, last)| last.saturating_sub(first));
        let severe_span = severe_first
            .zip(severe_last)
            .map_or(Duration::ZERO, |(first, last)| last.saturating_sub(first));
        let next = if severe_count >= 3 && severe_span >= Duration::from_millis(600) {
            StoragePressure::Severe
        } else if moderate_count >= 3 && moderate_span >= Duration::from_millis(400) {
            StoragePressure::Moderate
        } else if samples.len() == 5
            && samples
                .iter()
                .all(|sample| sample.latency < Duration::from_millis(50))
        {
            StoragePressure::Healthy
        } else {
            old
        };
        self.pressure.store(next as u8, Ordering::Release);
        (old, next)
    }
}

struct StorageBufferGuard {
    feedback: Arc<StorageFeedback>,
    bytes: u64,
    pending_writer: bool,
}

impl Drop for StorageBufferGuard {
    fn drop(&mut self) {
        let counter = if self.pending_writer {
            &self.feedback.pending_writer_bytes
        } else {
            &self.feedback.active_buffer_bytes
        };
        counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[cfg(test)]
pub(super) struct StorageTestFault {
    write_delay: Duration,
    acknowledgement_delay: Duration,
    delayed_operations: usize,
    operation: AtomicU64,
    pressure_events: StdMutex<Vec<StoragePressure>>,
    controller_events: StdMutex<Vec<StorageControllerEvent>>,
    peak_pending_bytes: AtomicU64,
    peak_buffer_bytes: AtomicU64,
    gate: Option<Arc<StorageTestGate>>,
    gate_after_operations: usize,
    fail_operation: Option<usize>,
}

#[cfg(test)]
struct StorageTestGate {
    open: AtomicBool,
    entered: AtomicU64,
    changed: tokio::sync::Notify,
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct StorageControllerEvent {
    name: &'static str,
    elapsed_ms: u64,
    pressure: StoragePressure,
    pending_bytes: u64,
    active_requests: usize,
    target_concurrency: usize,
}

#[cfg(test)]
impl StorageTestFault {
    pub(super) fn new(
        write_delay: Duration,
        acknowledgement_delay: Duration,
        delayed_operations: usize,
    ) -> Self {
        Self {
            write_delay,
            acknowledgement_delay,
            delayed_operations,
            operation: AtomicU64::new(0),
            pressure_events: StdMutex::new(Vec::new()),
            controller_events: StdMutex::new(Vec::new()),
            peak_pending_bytes: AtomicU64::new(0),
            peak_buffer_bytes: AtomicU64::new(0),
            gate: None,
            gate_after_operations: 0,
            fail_operation: None,
        }
    }

    pub(super) fn gated() -> Self {
        let mut fault = Self::new(Duration::ZERO, Duration::ZERO, usize::MAX);
        fault.gate = Some(Arc::new(StorageTestGate {
            open: AtomicBool::new(false),
            entered: AtomicU64::new(0),
            changed: tokio::sync::Notify::new(),
        }));
        fault
    }

    pub(super) fn gated_after_operations(mut self, operations: usize) -> Self {
        self.gate = Some(Arc::new(StorageTestGate {
            open: AtomicBool::new(false),
            entered: AtomicU64::new(0),
            changed: tokio::sync::Notify::new(),
        }));
        self.gate_after_operations = operations;
        self
    }

    pub(super) async fn wait_for_gate_entry(&self) {
        let Some(gate) = &self.gate else { return };
        loop {
            let notified = gate.changed.notified();
            if gate.entered.load(Ordering::Acquire) > 0 {
                return;
            }
            notified.await;
        }
    }

    pub(super) fn release_gate(&self) {
        if let Some(gate) = &self.gate {
            gate.open.store(true, Ordering::Release);
            gate.changed.notify_waiters();
        }
    }

    pub(super) fn fail_at_operation(mut self, operation: usize) -> Self {
        self.fail_operation = Some(operation);
        self
    }

    async fn wait_at_gate(&self) {
        let Some(gate) = &self.gate else { return };
        if self.operation.load(Ordering::Acquire) as usize <= self.gate_after_operations {
            return;
        }
        gate.entered.fetch_add(1, Ordering::AcqRel);
        gate.changed.notify_waiters();
        loop {
            let notified = gate.changed.notified();
            if gate.open.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    fn delays(&self) -> (Duration, Duration, bool) {
        let operation = self.operation.fetch_add(1, Ordering::Relaxed) as usize;
        if operation < self.delayed_operations {
            (
                self.write_delay,
                self.acknowledgement_delay,
                self.fail_operation == Some(operation),
            )
        } else {
            (
                Duration::ZERO,
                Duration::ZERO,
                self.fail_operation == Some(operation),
            )
        }
    }

    fn record_pressure(&self, pressure: StoragePressure) {
        self.pressure_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(pressure);
    }

    fn record_pending_bytes(&self, bytes: u64) {
        self.peak_pending_bytes.fetch_max(bytes, Ordering::AcqRel);
    }

    fn record_buffer_bytes(&self, bytes: u64) {
        self.peak_buffer_bytes.fetch_max(bytes, Ordering::AcqRel);
    }

    fn record_controller(&self, event: StorageControllerEvent) {
        self.controller_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(event);
    }

    pub(super) fn recorded_pressure_levels(&self) -> Vec<u8> {
        self.pressure_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|pressure| *pressure as u8)
            .collect()
    }

    pub(super) fn recorded_controller_events(&self) -> Vec<&'static str> {
        self.controller_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .into_iter()
            .map(|event| event.name)
            .collect()
    }

    pub(super) fn controller_timeline(&self) -> Vec<String> {
        self.controller_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|event| {
                format!(
                    "STORAGE_TEST_EVENT elapsed_ms={} event={} pressure={:?} pending_writer_bytes={} active_requests={} desired_concurrency={}",
                    event.elapsed_ms,
                    event.name,
                    event.pressure,
                    event.pending_bytes,
                    event.active_requests,
                    event.target_concurrency,
                )
            })
            .collect()
    }

    pub(super) fn peak_pending_bytes(&self) -> u64 {
        self.peak_pending_bytes.load(Ordering::Acquire)
    }

    pub(super) fn peak_buffer_bytes(&self) -> u64 {
        self.peak_buffer_bytes.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
struct StorageRuntime {
    feedback: Arc<StorageFeedback>,
    #[cfg(test)]
    fault: Option<Arc<StorageTestFault>>,
}

#[cfg(test)]
impl StorageRuntime {
    fn record_controller(
        &self,
        event: &'static str,
        at: Duration,
        active_requests: usize,
        target_concurrency: usize,
    ) {
        if let Some(fault) = &self.fault {
            fault.record_controller(StorageControllerEvent {
                name: event,
                elapsed_ms: at.as_millis().min(u64::MAX as u128) as u64,
                pressure: self.feedback.pressure(),
                pending_bytes: self.feedback.pending_bytes(),
                active_requests,
                target_concurrency,
            });
        }
    }
}

impl std::ops::Deref for LimitedResponse {
    type Target = Response;
    fn deref(&self) -> &Self::Target {
        &self.response
    }
}

impl std::ops::DerefMut for LimitedResponse {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.response
    }
}

pub(super) async fn run(
    mut job: Job,
    mut stop: watch::Receiver<Stop>,
    resources: WorkerResources,
) -> (u64, u64, Outcome, u64, PayloadAccounting) {
    let durable_before = job.coverage();
    job.received = 0;
    let result = attempt(&mut job, &mut stop, &resources).await;
    let received = job.received;
    let newly_durable = job.coverage().saturating_sub(durable_before);
    finish_payload_attempt(&mut job, received, durable_before, result.is_err());
    trace_payload_accounting(
        trace_enabled(resources.performance),
        job.id,
        received,
        newly_durable,
        job.network_received_bytes,
        job.retried_bytes,
        job.discarded_bytes,
        job.retry_pending_bytes,
        job.duplicate_bytes,
    );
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
    let accounting = PayloadAccounting {
        network_received_bytes: job.network_received_bytes,
        retried_bytes: job.retried_bytes,
        discarded_bytes: job.discarded_bytes,
        retry_pending_bytes: job.retry_pending_bytes,
    };
    (job.id, job.generation, result, job.received, accounting)
}

pub(super) fn finish_payload_attempt(
    job: &mut Job,
    received: u64,
    durable_before: u64,
    failed: bool,
) {
    let newly_durable = job.coverage().saturating_sub(durable_before);
    job.network_received_bytes = job.network_received_bytes.saturating_add(received);
    if failed {
        let discarded = received.saturating_sub(newly_durable);
        job.discarded_bytes = job.discarded_bytes.saturating_add(discarded);
        job.retry_pending_bytes = job.retry_pending_bytes.saturating_add(discarded);
    }
}

pub(super) fn record_retried_durable(job: &mut Job, newly_durable: u64) {
    let recovered = job.retry_pending_bytes.min(newly_durable);
    job.retried_bytes = job.retried_bytes.saturating_add(recovered);
    job.retry_pending_bytes = job.retry_pending_bytes.saturating_sub(recovered);
}

const RANGE_WINDOW: u64 = (BLOCK * 8) as u64;
const FOUR_RANGE_MIN_GAIN: f64 = 0.05;
const TWO_RANGE_MIN_GAIN: f64 = 0.10;
const TWO_RANGE_HARMFUL_REGRESSION: f64 = 0.10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TwoRateOutcome {
    Improving,
    Inconclusive,
    Saturated,
    Harmful,
}

#[derive(Default)]
struct TwoRateAssessment {
    non_beneficial_windows: u8,
}

impl TwoRateAssessment {
    fn observe(&mut self, serial: Option<f64>, two: f64) -> TwoRateOutcome {
        let Some(serial) = serial.filter(|rate| rate.is_finite() && *rate > 0.0) else {
            return TwoRateOutcome::Inconclusive;
        };
        if !two.is_finite() || two <= 0.0 {
            return TwoRateOutcome::Inconclusive;
        }
        let gain = two / serial - 1.0;
        if gain >= TWO_RANGE_MIN_GAIN {
            self.non_beneficial_windows = 0;
            TwoRateOutcome::Improving
        } else if gain <= -TWO_RANGE_HARMFUL_REGRESSION {
            self.non_beneficial_windows = 0;
            TwoRateOutcome::Harmful
        } else {
            self.non_beneficial_windows = self.non_beneficial_windows.saturating_add(1);
            if self.non_beneficial_windows >= 2 {
                TwoRateOutcome::Saturated
            } else {
                TwoRateOutcome::Inconclusive
            }
        }
    }
}

#[derive(Clone, Copy)]
struct RateSample {
    concurrency: usize,
    bytes_per_second: f64,
}

/// A small, time-independent window of completed useful-throughput samples.
/// It is reset whenever concurrency changes so rates from different regimes
/// cannot contaminate a comparison.
struct ThroughputWindow {
    concurrency: Option<usize>,
    samples: VecDeque<RateSample>,
}

#[derive(Clone, Copy)]
struct TimedRatePoint {
    at: Duration,
    useful_bytes: u64,
}

#[derive(Clone, Copy)]
struct ThroughputEstimate {
    recent_bytes_per_second: f64,
    stable_bytes_per_second: f64,
    span: Duration,
    samples: usize,
}

/// Bounded monotonic window over unique range bytes observed while requests
/// are still running. The batch median remains a fallback for transfers too
/// short to produce three 250 ms samples.
struct TimedThroughputWindow {
    concurrency: Option<usize>,
    points: VecDeque<TimedRatePoint>,
}

impl Default for TimedThroughputWindow {
    fn default() -> Self {
        Self {
            concurrency: None,
            points: VecDeque::with_capacity(9),
        }
    }
}

impl TimedThroughputWindow {
    fn observe(
        &mut self,
        concurrency: usize,
        at: Duration,
        unique_bytes: u64,
    ) -> Option<ThroughputEstimate> {
        if self.concurrency != Some(concurrency) {
            self.points.clear();
            self.concurrency = Some(concurrency);
        }
        if let Some(last) = self.points.back()
            && (at <= last.at || unique_bytes < last.useful_bytes)
        {
            return None;
        }
        self.points.push_back(TimedRatePoint {
            at,
            useful_bytes: unique_bytes,
        });
        while self.points.len() > 9
            || (self.points.len() > 3
                && self.points.back().is_some_and(|last| {
                    self.points.front().is_some_and(|first| {
                        last.at.saturating_sub(first.at) > Duration::from_millis(1500)
                    })
                }))
        {
            self.points.pop_front();
        }
        self.estimate()
    }

    fn estimate(&self) -> Option<ThroughputEstimate> {
        if self.points.len() < 3 {
            return None;
        }
        let first = self.points.front()?;
        let last = self.points.back()?;
        let span = last.at.checked_sub(first.at)?;
        if span < Duration::from_millis(500) {
            return None;
        }
        let stable_bytes_per_second =
            last.useful_bytes.saturating_sub(first.useful_bytes) as f64 / span.as_secs_f64();
        let mut recent = self.points.iter().rev();
        let last_recent = recent.next()?;
        let previous_recent = recent.next()?;
        let recent_bytes = last_recent
            .useful_bytes
            .saturating_sub(previous_recent.useful_bytes);
        let recent_span = last_recent.at.checked_sub(previous_recent.at)?;
        if recent_span.is_zero() || !stable_bytes_per_second.is_finite() {
            return None;
        }
        Some(ThroughputEstimate {
            recent_bytes_per_second: recent_bytes as f64 / recent_span.as_secs_f64(),
            stable_bytes_per_second,
            span,
            samples: self.points.len(),
        })
    }
}

#[derive(Default)]
struct FourProbeCooldown {
    batches_left: usize,
    failed_two_rate: Option<f64>,
    until: Duration,
    useful_bytes_until: u64,
}

impl FourProbeCooldown {
    fn reject(&mut self, two_rate: Option<f64>, harmful: bool, at: Duration, useful_bytes: u64) {
        self.failed_two_rate = two_rate;
        self.batches_left = if harmful { 8 } else { 5 };
        self.until = at
            + if harmful {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(2)
            };
        self.useful_bytes_until = useful_bytes.saturating_add(if harmful {
            16 * 1024 * 1024
        } else {
            8 * 1024 * 1024
        });
    }

    fn observe(
        &mut self,
        rate: f64,
        storage_pressure: bool,
        at: Duration,
        useful_bytes: u64,
    ) -> bool {
        if self.batches_left == 0 {
            return false;
        }
        let conditions_improved = self
            .failed_two_rate
            .is_some_and(|baseline| rate.is_finite() && rate >= baseline * 1.20);
        if conditions_improved && !storage_pressure {
            self.batches_left = 0;
            self.failed_two_rate = None;
            false
        } else {
            self.batches_left = self.batches_left.saturating_sub(1);
            if self.batches_left == 0 && at >= self.until && useful_bytes >= self.useful_bytes_until
            {
                self.failed_two_rate = None;
                false
            } else {
                true
            }
        }
    }
}

fn per_job_request_target(active_jobs: usize) -> usize {
    if active_jobs > 1 {
        2
    } else {
        MAX_GLOBAL_REQUESTS
    }
}

impl ThroughputWindow {
    fn new() -> Self {
        Self {
            concurrency: None,
            samples: VecDeque::with_capacity(3),
        }
    }

    fn push(&mut self, concurrency: usize, rate: f64) -> Option<f64> {
        if !rate.is_finite() || rate <= 0.0 {
            return None;
        }
        if self.concurrency != Some(concurrency) {
            self.samples.clear();
            self.concurrency = Some(concurrency);
        }
        if self.samples.len() == 3 {
            self.samples.pop_front();
        }
        self.samples.push_back(RateSample {
            concurrency,
            bytes_per_second: rate,
        });
        let mut rates = self
            .samples
            .iter()
            .filter(|sample| sample.concurrency == concurrency)
            .map(|sample| sample.bytes_per_second)
            .collect::<Vec<_>>();
        rates.sort_by(f64::total_cmp);
        let middle = rates.len() / 2;
        Some(if rates.len() % 2 == 0 {
            (rates[middle - 1] + rates[middle]) / 2.0
        } else {
            rates[middle]
        })
    }
}

fn should_probe_four(
    remaining_bytes: u64,
    two_rate: Option<f64>,
    serial_rate: Option<f64>,
    startup: Duration,
) -> bool {
    let (Some(two), Some(serial)) = (two_rate, serial_rate) else {
        return false;
    };
    if !two.is_finite() || two <= 0.0 || !serial.is_finite() || serial <= 0.0 {
        return false;
    }
    let current_seconds = remaining_bytes as f64 / two;
    // Extrapolate only half of the already-observed 1 -> 2 gain. This is a
    // conservative scheduling bound, not a claim that 4 streams will double it.
    let observed_gain = (two / serial - 1.0).max(0.0);
    let candidate_rate = two * (1.0 + observed_gain * 0.5);
    let candidate_seconds = startup.as_secs_f64() + remaining_bytes as f64 / candidate_rate;
    let expected_saving = current_seconds - candidate_seconds;
    expected_saving >= current_seconds * 0.05 && expected_saving >= 0.100
}

fn should_probe_two(remaining_bytes: u64, serial_rate: Option<f64>, startup: Duration) -> bool {
    let Some(rate) = serial_rate.filter(|rate| rate.is_finite() && *rate > 0.0) else {
        return false;
    };
    remaining_bytes >= 2 * BLOCK as u64
        && (startup.is_zero() || remaining_bytes as f64 / rate > startup.as_secs_f64() * 1.5)
}

fn trace_enabled(performance: PerformanceOptions) -> bool {
    performance.adaptive_ranges
        && !performance.save_data
        && std::env::var_os("VEZRU_ADAPTIVE_TRACE").is_some_and(|value| value == "1")
}

struct DecisionSnapshot {
    transfer: u64,
    elapsed_ms: u64,
    previous: usize,
    observed: usize,
    next: usize,
    reason: &'static str,
    remaining_bytes: u64,
    remaining_ranges: usize,
    useful_bps: f64,
    stable_bps: Option<f64>,
    startup_ms: u64,
    estimated_remaining_ms: Option<u64>,
    active_jobs: usize,
    global_in_use: usize,
    backpressure_ms: u64,
    cooldown: usize,
    useful_bytes: u64,
    duplicate_bytes: u64,
    durable_bytes: u64,
    active_requests: usize,
    measurement_span_ms: u64,
    measurement_samples: usize,
    uncheckpointed_bytes: u64,
    network_received_bytes: u64,
    retried_bytes: u64,
    discarded_bytes: u64,
    retry_pending_bytes: u64,
}

fn trace_decision(enabled: bool, emitted: &mut usize, event: DecisionSnapshot) {
    if !enabled || *emitted >= 512 {
        return;
    }
    *emitted += 1;
    let DecisionSnapshot {
        transfer,
        elapsed_ms,
        previous,
        observed,
        next,
        reason,
        remaining_bytes,
        remaining_ranges,
        useful_bps,
        stable_bps,
        startup_ms,
        estimated_remaining_ms,
        active_jobs,
        global_in_use,
        backpressure_ms,
        cooldown,
        useful_bytes,
        duplicate_bytes,
        durable_bytes,
        active_requests,
        measurement_span_ms,
        measurement_samples,
        uncheckpointed_bytes,
        network_received_bytes,
        retried_bytes,
        discarded_bytes,
        retry_pending_bytes,
    } = event;
    eprintln!(
        "VEZRU_ADAPTIVE_EVENT {{\"transfer\":{transfer},\"elapsed_ms\":{elapsed_ms},\"previous_concurrency\":{previous},\"observed_concurrency\":{observed},\"active_requests\":{active_requests},\"concurrency\":{next},\"reason\":\"{reason}\",\"remaining_bytes\":{remaining_bytes},\"remaining_ranges\":{remaining_ranges},\"useful_bytes_per_second\":{useful_bps:.3},\"stable_bytes_per_second\":{},\"startup_ms\":{startup_ms},\"estimated_remaining_ms\":{},\"measurement_span_ms\":{measurement_span_ms},\"measurement_samples\":{measurement_samples},\"active_jobs\":{active_jobs},\"global_in_flight\":{global_in_use},\"backpressure_ms\":{backpressure_ms},\"cooldown_batches\":{cooldown},\"useful_bytes\":{useful_bytes},\"network_received_bytes\":{network_received_bytes},\"uncheckpointed_bytes\":{uncheckpointed_bytes},\"duplicate_bytes\":{duplicate_bytes},\"discarded_bytes\":{discarded_bytes},\"retried_bytes\":{retried_bytes},\"retry_pending_bytes\":{retry_pending_bytes},\"durable_bytes\":{durable_bytes}}}",
        stable_bps.map_or_else(|| "null".to_owned(), |value| format!("{value:.3}")),
        estimated_remaining_ms.map_or_else(|| "null".to_owned(), |value| value.to_string()),
        network_received_bytes = network_received_bytes,
        discarded_bytes = discarded_bytes,
        retried_bytes = retried_bytes,
        retry_pending_bytes = retry_pending_bytes,
    );
}

#[allow(clippy::too_many_arguments)]
fn trace_payload_accounting(
    enabled: bool,
    transfer: u64,
    response_body_bytes: u64,
    newly_durable_bytes: u64,
    network_received_bytes: u64,
    retried_bytes: u64,
    discarded_bytes: u64,
    retry_pending_bytes: u64,
    duplicate_bytes: u64,
) {
    if !enabled {
        return;
    }
    eprintln!(
        "VEZRU_ADAPTIVE_EVENT {{\"transfer\":{transfer},\"event\":\"PayloadAccounting\",\"response_body_bytes\":{response_body_bytes},\"network_received_bytes\":{network_received_bytes},\"useful_unique_bytes\":{newly_durable_bytes},\"uncheckpointed_bytes\":{},\"retried_bytes\":{retried_bytes},\"discarded_bytes\":{discarded_bytes},\"retry_pending_bytes\":{retry_pending_bytes},\"duplicate_bytes\":{duplicate_bytes}}}",
        response_body_bytes.saturating_sub(newly_durable_bytes),
    );
}

#[allow(clippy::too_many_arguments)]
fn trace_range_event(
    enabled: bool,
    emitted: &mut usize,
    transfer: u64,
    at: Duration,
    event: &'static str,
    start: u64,
    end: u64,
    active_requests: usize,
    unclaimed_ranges: usize,
) {
    if !enabled || *emitted >= 512 {
        return;
    }
    *emitted += 1;
    eprintln!(
        "VEZRU_ADAPTIVE_EVENT {{\"transfer\":{transfer},\"elapsed_ms\":{},\"event\":\"{event}\",\"range_start\":{start},\"range_end\":{end},\"active_requests\":{active_requests},\"unclaimed_ranges\":{unclaimed_ranges}}}",
        at.as_millis().min(u64::MAX as u128) as u64,
    );
}

struct StorageTraceSnapshot {
    transfer: u64,
    at: Duration,
    event: &'static str,
    pressure: StoragePressure,
    pending_writer_bytes: u64,
    active_requests: usize,
    target_concurrency: usize,
}

fn trace_storage_event(enabled: bool, emitted: &mut usize, snapshot: StorageTraceSnapshot) {
    if !enabled || *emitted >= 512 {
        return;
    }
    *emitted += 1;
    let state = match snapshot.pressure {
        StoragePressure::Healthy => "healthy",
        StoragePressure::Moderate => "moderate",
        StoragePressure::Severe => "severe",
    };
    eprintln!(
        "VEZRU_ADAPTIVE_EVENT {{\"transfer\":{transfer},\"elapsed_ms\":{},\"event\":\"{event}\",\"storage_pressure\":\"{state}\",\"pending_writer_bytes\":{pending_writer_bytes},\"active_requests\":{active_requests},\"desired_concurrency\":{target_concurrency}}}",
        snapshot.at.as_millis().min(u64::MAX as u128) as u64,
        transfer = snapshot.transfer,
        event = snapshot.event,
        pending_writer_bytes = snapshot.pending_writer_bytes,
        active_requests = snapshot.active_requests,
        target_concurrency = snapshot.target_concurrency,
    );
}

fn four_ranges_worthwhile(two_rate: Option<f64>, four_rate: f64) -> bool {
    let Some(two_rate) = two_rate.filter(|rate| rate.is_finite() && *rate > 0.0) else {
        return false;
    };
    four_rate.is_finite() && four_rate >= two_rate * (1.0 + FOUR_RANGE_MIN_GAIN)
}

fn enough_work_for_four(remaining_ranges: usize) -> bool {
    // A four-stream trial needs room for two complete comparable batches.
    // Otherwise there is too little follow-on work to distinguish a lasting
    // gain from a brief burst, and no opportunity to scale back before EOF.
    remaining_ranges >= 8
}
const SAVE_DATA_THRESHOLD: u64 = 32 * 1024 * 1024;

fn partial_range(response: &Response) -> Option<(u64, u64, u64)> {
    let values = response.headers().get_all(header::CONTENT_RANGE);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let range = value.strip_prefix("bytes ")?;
    let (span, total) = range.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let start = start.parse().ok()?;
    let end = end.parse().ok()?;
    let total = total.parse().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}

fn missing_ranges(total: u64, coverage: &Coverage) -> Vec<(u64, u64)> {
    let mut missing = Vec::new();
    let mut cursor = 0u64;
    for block in coverage.ordered() {
        let start = block.offset.min(total);
        if start > cursor {
            push_missing_range_chunks(&mut missing, cursor, start - 1);
        }
        cursor = cursor.max(block.offset.saturating_add(block.size).min(total));
        if cursor == total {
            break;
        }
    }
    if cursor < total {
        push_missing_range_chunks(&mut missing, cursor, total - 1);
    }
    missing
}

fn push_missing_range_chunks(ranges: &mut Vec<(u64, u64)>, mut start: u64, end: u64) {
    while start <= end {
        let chunk_end = end.min(start.saturating_add(RANGE_WINDOW - 1));
        ranges.push((start, chunk_end));
        start = chunk_end.saturating_add(1);
    }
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
        origin_slots,
        global_slots,
        ..
    } = resources;
    let performance = *performance;
    if performance
        .max_payload_bytes
        .is_some_and(|limit| job.total.is_some_and(|total| total > limit))
    {
        return Err(QueueError::DataBudget.into());
    }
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
    job.received = 0;
    let source = url(&source)?;
    let opened = open_payload(&payload)?;
    let payload_id = identity(&opened)?;
    let mut file = tokio::fs::File::from_std(opened);
    let mut ordered = Sha256::new();
    let mut offset = reconcile(job, &mut file, stop, &mut ordered).await?;
    if offset > 0
        && job.total == Some(job.coverage())
        && job.contiguous_coverage() == job.coverage()
        && (!job.body_source.is_empty() || !job.expected.is_empty())
        && (job.expected.is_empty() || hex::encode(ordered.clone().finalize()) == job.expected)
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
            job.body_digest = hex::encode(ordered.finalize());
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
    if (performance.adaptive_ranges || performance.save_data || job.coverage() > offset)
        && !job.reason.contains("Falling back to one stream")
        && job.coverage() < job.total.unwrap_or(0)
        && !job.etag.is_empty()
        && fingerprint(source.as_str()) == job.resource
    {
        let total = job.total.ok_or(QueueError::Representation)?;
        let mut effective = source.clone();
        effective.set_fragment(None);
        job.state = State::Transferring;
        job.reused = job.coverage();
        job.fetched = 0;
        commit(updates, job).await?;
        return transfer_ranges(
            job, file, None, total, &effective, stop, resources, filesystem, payload_id,
        )
        .await;
    }
    if job.coverage() > offset
        && (fingerprint(source.as_str()) != job.resource
            || job.reason.contains("Falling back to one stream"))
    {
        return Err(QueueError::SavedProgressWouldBeLost(job.coverage() - offset).into());
    }
    if !job.link_requires_restart {
        // Commit any reduced coverage before truncating disk bytes.
        job.blocks.retain_contiguous(offset);
        commit(updates, job).await?;
        file.set_len(offset).await?;
        file.seek(SeekFrom::Start(offset)).await?;
    }
    check_stop(stop)?;

    let adaptive_probe =
        performance.adaptive_ranges && !performance.save_data && offset == 0 && job.total.is_none();
    let requested_range = if adaptive_probe {
        Some((0, Some((BLOCK * 8 - 1) as u64)))
    } else if offset != 0 {
        Some((offset, None))
    } else {
        None
    };
    let mut response = request(
        client,
        &source,
        job,
        requested_range,
        stop,
        cooldowns,
        filesystem,
        origin_slots,
        global_slots,
    )
    .await?;
    let mut small_range_complete = false;
    if adaptive_probe && response.status() == StatusCode::PARTIAL_CONTENT {
        let effective = response.url().clone();
        let range = partial_range(&response);
        if range.is_some_and(|(_, _, total)| {
            performance
                .max_payload_bytes
                .is_some_and(|limit| total > limit)
        }) {
            return Err(QueueError::DataBudget.into());
        }
        let validator = strong_etag(&response).map(str::to_owned);
        let identity_encoding = response
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_none_or(|value| value.as_bytes().eq_ignore_ascii_case(b"identity"));
        if let Some((start, end, total)) = range
            && start == 0
            && end.checked_add(1) == Some(total.min(RANGE_WINDOW))
            && identity_encoding
            && (total <= RANGE_WINDOW || validator.is_some())
        {
            if performance
                .max_payload_bytes
                .is_some_and(|limit| total > limit)
            {
                return Err(QueueError::DataBudget.into());
            }
            let (length, ambiguous) = crate::response_framing(&response)?;
            if !ambiguous && length == Some(end - start + 1) {
                job.total = Some(total);
                filesystem.check_size(total)?;
                job.resource = fingerprint(effective.as_str());
                job.origin = fingerprint(&effective.origin().ascii_serialization());
                job.etag = validator.unwrap_or_default();
                let received_name = crate::response_filename(&response);
                job.name = if job.requested_name.is_empty() {
                    received_name
                } else {
                    let extension = |name: &str| {
                        name.rsplit_once('.')
                            .map(|(_, ext)| ext.to_ascii_lowercase())
                    };
                    if received_name != "download.bin"
                        && extension(&received_name).is_some()
                        && extension(&received_name) != extension(&job.requested_name)
                    {
                        return Err(QueueError::Filename.into());
                    }
                    job.requested_name.clone()
                };
                let mut policy_source = effective.clone();
                policy_source.set_fragment(None);
                policy_source.set_query(None);
                job.body_source = protect(policy_source.as_str().as_bytes())?;
                job.state = State::Transferring;
                job.reused = 0;
                job.fetched = 0;
                if total <= RANGE_WINDOW {
                    // The useful initial response already contains the whole
                    // small file. Stream it through the ordinary serial writer
                    // and avoid creating range workers for a one-request job.
                    small_range_complete = true;
                    job.reason = "Using one stream because the initial response contains the whole small file.".into();
                } else {
                    // Persist the validated representation before handing work
                    // to range workers. The small-file path commits once below,
                    // after its reservation is established.
                    commit(updates, job).await?;
                    return transfer_ranges(
                        job,
                        file,
                        Some((response, start, end)),
                        total,
                        &effective,
                        stop,
                        resources,
                        filesystem,
                        payload_id,
                    )
                    .await;
                }
            }
        }
        if !small_range_complete {
            // The server proved that ranges exist but did not prove the stable,
            // identity representation required for parallel writes. If the first
            // range is not the complete small file, close it immediately instead
            // of draining bytes which cannot be safely reused.
            drop(response);
            response = request(
                client,
                &source,
                job,
                None,
                stop,
                cooldowns,
                filesystem,
                origin_slots,
                global_slots,
            )
            .await?;
        }
    }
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
        if job.coverage() >= SAVE_DATA_THRESHOLD
            || job.reason.contains("Falling back to one stream")
        {
            return Err(QueueError::SavedProgressWouldBeLost(job.coverage()).into());
        }
        job.reason = "The server changed the file or did not honor the requested range. Restarting from byte zero.".into();
        job.clear_representation();
        ordered = Sha256::new();
        commit(updates, job).await?;
        file.set_len(0).await?;
        file.seek(SeekFrom::Start(0)).await?;
        offset = 0;
        if response.status() != StatusCode::OK {
            response = request(
                client,
                &source,
                job,
                None,
                stop,
                cooldowns,
                filesystem,
                origin_slots,
                global_slots,
            )
            .await?;
        }
    }
    let valid_complete_range = small_range_complete
        && job.total.is_some_and(|total| {
            response.status() == StatusCode::PARTIAL_CONTENT
                && total
                    .checked_sub(1)
                    .is_some_and(|last| partial_range(&response) == Some((0, last, total)))
        });
    if offset == 0 && response.status() != StatusCode::OK && !valid_complete_range {
        return Err(http_error(&response));
    }
    let (length, ambiguous) = crate::response_framing(&response)?;
    if job.link_requires_restart {
        job.link_requires_restart = false;
        commit(updates, job).await?;
        file.set_len(offset).await?;
        file.seek(SeekFrom::Start(offset)).await?;
    }
    if offset == 0
        && response.headers().contains_key(header::CONTENT_RANGE)
        && !small_range_complete
    {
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
        let received_name = crate::response_filename(&response);
        job.name = if job.requested_name.is_empty() {
            received_name
        } else {
            // A custom leaf must not hide a file type declared by the response.
            let extension = |name: &str| {
                name.rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_lowercase())
            };
            if received_name != "download.bin"
                && extension(&received_name).is_some()
                && extension(&received_name) != extension(&job.requested_name)
            {
                return Err(QueueError::Filename.into());
            }
            job.requested_name.clone()
        };
        job.resource = resource;
        job.etag = strong_etag(&response).unwrap_or_default().to_owned();
        job.total = length;
    }
    filesystem.check_size(job.total.unwrap_or(0))?;
    if performance
        .max_payload_bytes
        .is_some_and(|limit| job.total.is_some_and(|total| total > limit))
    {
        return Err(QueueError::DataBudget.into());
    }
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
    let mut pending = Pending::new(performance, offset);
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
            global_slots.publish_rate(job.id, bytes_per_second);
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
        if performance
            .max_payload_bytes
            .is_some_and(|limit| offset.saturating_add(received) > limit)
        {
            return Err(QueueError::DataBudget.into());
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

// These arguments are deliberately explicit: they are independent safety and
// lifecycle inputs, and grouping them would obscure which resources each
// range task shares with the queue worker.
#[allow(clippy::too_many_arguments)]
async fn transfer_ranges(
    job: &mut Job,
    file: tokio::fs::File,
    initial: Option<(LimitedResponse, u64, u64)>,
    total: u64,
    source: &Url,
    stop: &watch::Receiver<Stop>,
    resources: &WorkerResources,
    filesystem: FileSystem,
    payload_id: String,
) -> AttemptResult<()> {
    let WorkerResources {
        client,
        updates,
        live,
        cooldowns,
        reservations,
        origin_slots,
        global_slots,
        active_jobs,
        performance,
        ..
    } = resources;
    let started = std::time::Instant::now();
    if performance
        .max_payload_bytes
        .is_some_and(|limit| total > limit)
    {
        return Err(QueueError::DataBudget.into());
    }
    let stage = job.stage_path();
    let reservation = Arc::new(reservations.reserve(
        job.id,
        &job.root_id[..8],
        &stage,
        total.saturating_sub(job.coverage()),
    )?);
    let file = file;
    file.set_len(total).await?;
    let file = Arc::new(AsyncMutex::new(file));
    let received = Arc::new(AtomicU64::new(0));
    let last_live = Arc::new(AtomicU64::new(0));
    let durable_start = job.coverage();
    let (checkpoint_tx, mut checkpoint_rx) = mpsc::channel(4);
    let storage = StorageRuntime {
        feedback: Arc::new(StorageFeedback::default()),
        #[cfg(test)]
        fault: resources.storage_test_fault.clone(),
    };
    let mut reported_storage_pressure = StoragePressure::Healthy;
    let mut initial_headers_elapsed = None;
    let mut ranges = missing_ranges(total, &job.blocks)
        .into_iter()
        .map(|(start, end)| (None, start, end))
        .collect::<Vec<_>>();
    if let Some((response, start, end)) = initial {
        initial_headers_elapsed = Some(response.headers_elapsed);
        if start != 0 || end.checked_add(1) != Some(total.min(RANGE_WINDOW)) || total <= end {
            return Err(QueueError::Representation.into());
        }
        ranges
            .retain(|(_, missing_start, missing_end)| *missing_end < start || *missing_start > end);
        ranges.insert(0, (Some(response), start, end));
    }
    if ranges.is_empty() && job.coverage() != total {
        return Err(QueueError::Stage.into());
    }
    let mut next = VecDeque::from(ranges);
    let mut concurrency = 1usize;
    let mut serial_rate = None::<f64>;
    let mut two_rate = None::<f64>;
    let mut two_assessment = TwoRateAssessment::default();
    let mut improvements = 0u8;
    let mut serial_cooldown = 0u8;
    let mut ineffective_four_batches = 0u8;
    let mut four_cooldown = FourProbeCooldown::default();
    let mut startup_window = VecDeque::<Duration>::with_capacity(5);
    let mut rates = ThroughputWindow::new();
    let mut timed_rates = TimedThroughputWindow::default();
    timed_rates.observe(1, Duration::ZERO, 0);
    let mut first_batch = true;
    let trace = trace_enabled(*performance);
    let mut trace_events = 0usize;
    let mut last_sample_trace = Duration::ZERO;
    let mut global_probe = None::<GlobalProbe>;
    let mut probe_from_concurrency = None::<usize>;
    static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);
    let trace_id = NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed);
    let mut tasks = JoinSet::new();
    while !next.is_empty() || !tasks.is_empty() {
        if let Err(error) = check_stop(stop) {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
            }
            return Err(error.into());
        }
        match storage.feedback.pressure() {
            StoragePressure::Healthy => {}
            StoragePressure::Moderate if concurrency > 2 => concurrency = 2,
            StoragePressure::Severe if concurrency > 1 => concurrency = 1,
            _ => {}
        }
        while tasks.len() < concurrency
            && let Some(range) = next.pop_front()
        {
            let (start, end) = (range.1, range.2);
            spawn_range_task(
                &mut tasks,
                range,
                client,
                source,
                job,
                stop,
                cooldowns,
                origin_slots,
                filesystem,
                &file,
                live,
                &reservation,
                &received,
                &last_live,
                &checkpoint_tx,
                started,
                total,
                global_slots,
                storage.clone(),
            );
            trace_range_event(
                trace,
                &mut trace_events,
                trace_id,
                started.elapsed(),
                "RangeDispatched",
                start,
                end,
                tasks.len(),
                next.len(),
            );
        }
        if tasks.is_empty() {
            break;
        }
        let mut stop_notifications = stop.clone();
        // A scale-down never cancels useful in-flight ranges. Let enough of
        // them finish to reach the new target before measuring that regime;
        // otherwise old-concurrency completions could contaminate its sample.
        while tasks.len() > concurrency {
            tokio::select! {
                biased;
                _ = stop_notifications.changed() => {
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                        commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
                    }
                    job.received = received.load(Ordering::Acquire);
                    job.fetched = job.received;
                    return Err(QueueError::Stopped.into());
                }
                Some(checkpoint) = checkpoint_rx.recv() => {
                    if let Err(error) = commit_range_checkpoint(job, checkpoint, &file, &received, updates).await {
                        tasks.abort_all();
                        while tasks.join_next().await.is_some() {}
                        return Err(error);
                    }
                }
                result = tasks.join_next() => {
                    match result.ok_or(QueueError::Stopped)? {
                        Ok(Ok(sample)) => trace_range_event(
                            trace, &mut trace_events, trace_id, started.elapsed(),
                            "RangeWorkerCompleted", sample.start, sample.end,
                            tasks.len(), next.len(),
                        ),
                        Ok(Err(error)) => {
                            tasks.abort_all();
                            while tasks.join_next().await.is_some() {}
                            while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                                commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
                            }
                            job.received = received.load(Ordering::Acquire);
                            job.fetched = job.received;
                            return Err(error);
                        }
                        Err(_) => {
                            tasks.abort_all();
                            while tasks.join_next().await.is_some() {}
                            while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                                commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
                            }
                            job.received = received.load(Ordering::Acquire);
                            job.fetched = job.received;
                            return Err(QueueError::Stopped.into());
                        }
                    }
                }
            }
        }
        let batch_started = std::time::Instant::now();
        let mut sample_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_millis(250),
            Duration::from_millis(250),
        );
        sample_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut expected = concurrency.min(tasks.len());
        let mut initial_probe_started = false;
        let mut samples = Vec::with_capacity(expected);
        while samples.len() < expected {
            tokio::select! {
                biased;
                _ = stop_notifications.changed() => {
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                        commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
                    }
                    job.received = received.load(Ordering::Acquire);
                    job.fetched = job.received;
                    return Err(QueueError::Stopped.into());
                }
                Some(checkpoint) = checkpoint_rx.recv() => {
                    if let Err(error) = commit_range_checkpoint(job, checkpoint, &file, &received, updates).await {
                        tasks.abort_all();
                        while tasks.join_next().await.is_some() {}
                        return Err(error);
                    }
                }
                _ = sample_tick.tick() => {
                    let at = started.elapsed();
                    let pressure = storage.feedback.pressure();
                    if pressure != reported_storage_pressure {
                        let event = if pressure == StoragePressure::Healthy {
                            "StorageRecoveryDetected"
                        } else {
                            "StoragePressureDetected"
                        };
                        #[cfg(test)]
                        storage.record_controller(event, at, tasks.len(), concurrency);
                        global_slots.invalidate_probes();
                        trace_storage_event(
                            trace,
                            &mut trace_events,
                            StorageTraceSnapshot {
                                transfer: trace_id,
                                at,
                                event,
                                pressure,
                                pending_writer_bytes: storage.feedback.pending_bytes(),
                                active_requests: tasks.len(),
                                target_concurrency: concurrency,
                            },
                        );
                        reported_storage_pressure = pressure;
                    }
                    let raw_received = received.load(Ordering::Acquire);
                    let unique_bytes = job.coverage().saturating_sub(durable_start);
                    if let Some(estimate) = timed_rates.observe(concurrency, at, unique_bytes)
                        && trace
                        && at.saturating_sub(last_sample_trace) >= Duration::from_secs(1)
                    {
                        last_sample_trace = at;
                        let remaining_bytes = next.iter().fold(0u64, |sum, (_, start, end)| {
                            sum.saturating_add(end.saturating_sub(*start).saturating_add(1))
                        });
                        let durable = job.coverage();
                        let uncheckpointed = raw_received.saturating_sub(unique_bytes);
                        let jobs = active_jobs.load(Ordering::Acquire);
                        trace_decision(
                            trace,
                            &mut trace_events,
                            DecisionSnapshot {
                                transfer: trace_id,
                                elapsed_ms: at.as_millis().min(u64::MAX as u128) as u64,
                                previous: concurrency,
                                observed: tasks.len(),
                                next: concurrency,
                                reason: "ThroughputSample",
                                remaining_bytes,
                                remaining_ranges: next.len(),
                                useful_bps: estimate.recent_bytes_per_second,
                                stable_bps: Some(estimate.stable_bytes_per_second),
                                startup_ms: startup_window.back().copied().unwrap_or_default().as_millis().min(u64::MAX as u128) as u64,
                                estimated_remaining_ms: (estimate.stable_bytes_per_second > 0.0)
                                    .then(|| (remaining_bytes as f64 / estimate.stable_bytes_per_second * 1000.0).min(u64::MAX as f64) as u64),
                                active_jobs: jobs,
                global_in_use: global_slots.in_use(),
                                backpressure_ms: 0,
                                cooldown: (serial_cooldown as usize).max(four_cooldown.batches_left),
                                useful_bytes: unique_bytes,
                                duplicate_bytes: job.duplicate_bytes,
                                durable_bytes: durable,
                                active_requests: tasks.len(),
                                measurement_span_ms: estimate.span.as_millis().min(u64::MAX as u128) as u64,
                                measurement_samples: estimate.samples,
                                uncheckpointed_bytes: uncheckpointed,
                                network_received_bytes: job.network_received_bytes.saturating_add(raw_received),
                                retried_bytes: job.retried_bytes,
                                discarded_bytes: job.discarded_bytes,
                                retry_pending_bytes: job.retry_pending_bytes,
                            },
                        );
                    }
                    if let Some(estimate) = timed_rates.estimate() {
                        global_slots.publish_rate(job.id, estimate.stable_bytes_per_second);
                    }
                    let initial_estimate = timed_rates.estimate().or_else(|| {
                        (unique_bytes >= BLOCK as u64 && at >= Duration::from_millis(250))
                            .then(|| {
                                let rate = unique_bytes as f64 / at.as_secs_f64();
                                ThroughputEstimate {
                                    recent_bytes_per_second: rate,
                                    stable_bytes_per_second: rate,
                                    span: at,
                                    samples: 1,
                                }
                            })
                    });
                    if first_batch
                        && !initial_probe_started
                        && storage.feedback.pressure() == StoragePressure::Healthy
                        && initial_headers_elapsed.is_some()
                        && !next.is_empty()
                        && next.iter().fold(0u64, |sum, (_, start, end)| {
                            sum.saturating_add(end.saturating_sub(*start).saturating_add(1))
                        }) >= 2 * BLOCK as u64
                        && let Some(estimate) = initial_estimate
                        && should_probe_two(
                            next.iter().fold(0u64, |sum, (_, start, end)| {
                                sum.saturating_add(end.saturating_sub(*start).saturating_add(1))
                            }),
                            Some(estimate.stable_bytes_per_second),
                            initial_headers_elapsed.unwrap_or_default(),
                        )
                        && let Some(probe) = global_slots.begin_probe(
                            job.id,
                            estimate.stable_bytes_per_second,
                        )
                        && let Some(range) = next.pop_front()
                    {
                            let (range_start, range_end) = (range.1, range.2);
                            global_probe = Some(probe);
                            probe_from_concurrency = Some(1);
                            serial_rate = Some(estimate.stable_bytes_per_second);
                            concurrency = 2;
                            expected += 1;
                            initial_probe_started = true;
                            timed_rates = TimedThroughputWindow::default();
                            timed_rates.observe(2, at, unique_bytes);
                            let jobs = active_jobs.load(Ordering::Acquire);
                            trace_decision(
                                trace,
                                &mut trace_events,
                                DecisionSnapshot {
                                    transfer: trace_id,
                                    elapsed_ms: at.as_millis().min(u64::MAX as u128) as u64,
                                    previous: 1,
                                    observed: 1,
                                    next: 2,
                                    reason: "TwoRequestProbe",
                                    remaining_bytes: next.iter().fold(0u64, |sum, (_, start, end)| {
                                        sum.saturating_add(end.saturating_sub(*start).saturating_add(1))
                                    }),
                                    remaining_ranges: next.len() + 1,
                                    useful_bps: estimate.recent_bytes_per_second,
                                    stable_bps: Some(estimate.stable_bytes_per_second),
                                    startup_ms: initial_headers_elapsed.unwrap_or_default().as_millis().min(u64::MAX as u128) as u64,
                                    estimated_remaining_ms: (estimate.stable_bytes_per_second > 0.0)
                                        .then(|| (next.iter().fold(0u64, |sum, (_, start, end)| sum.saturating_add(end.saturating_sub(*start).saturating_add(1))) as f64 / estimate.stable_bytes_per_second * 1000.0).min(u64::MAX as f64) as u64),
                                    active_jobs: jobs,
                                    global_in_use: global_slots.in_use(),
                                    backpressure_ms: 0,
                                    cooldown: serial_cooldown as usize,
                                    useful_bytes: unique_bytes,
                                    duplicate_bytes: job.duplicate_bytes,
                                    durable_bytes: job.coverage(),
                                    active_requests: tasks.len() + 1,
                                    measurement_span_ms: estimate.span.as_millis().min(u64::MAX as u128) as u64,
                                    measurement_samples: estimate.samples,
                                    uncheckpointed_bytes: raw_received.saturating_sub(unique_bytes),
                                    network_received_bytes: job.network_received_bytes.saturating_add(raw_received),
                                    retried_bytes: job.retried_bytes,
                                    discarded_bytes: job.discarded_bytes,
                                    retry_pending_bytes: job.retry_pending_bytes,
                                },
                            );
                            spawn_range_task(
                                &mut tasks,
                                range,
                                client,
                                source,
                                job,
                                stop,
                                cooldowns,
                                origin_slots,
                                filesystem,
                                &file,
                                live,
                                &reservation,
                                &received,
                                &last_live,
                                &checkpoint_tx,
                                started,
                                total,
                                global_slots,
                storage.clone(),
                            );
                            trace_range_event(
                                trace,
                                &mut trace_events,
                                trace_id,
                                started.elapsed(),
                                "RangeDispatched",
                                range_start,
                                range_end,
                                tasks.len(),
                                next.len(),
                            );
                    }
                }
                result = tasks.join_next() => {
                    let result = result.ok_or(QueueError::Stopped)?;
                    match result {
                        Ok(Ok(sample)) => {
                            trace_range_event(
                                trace,
                                &mut trace_events,
                                trace_id,
                                started.elapsed(),
                                "RangeWorkerCompleted",
                                sample.start,
                                sample.end,
                                tasks.len(),
                                next.len(),
                            );
                            samples.push(sample);
                            if tasks.len() < concurrency
                                && (storage.feedback.pressure() == StoragePressure::Healthy
                                    || (storage.feedback.pressure() == StoragePressure::Moderate
                                        && concurrency <= 2))
                                && let Some(range) = next.pop_front()
                            {
                                let (start, end) = (range.1, range.2);
                                spawn_range_task(
                                    &mut tasks,
                                    range,
                                    client,
                                    source,
                                    job,
                                    stop,
                                    cooldowns,
                                    origin_slots,
                                    filesystem,
                                    &file,
                                    live,
                                    &reservation,
                                    &received,
                                    &last_live,
                                    &checkpoint_tx,
                                    started,
                                    total,
                                    global_slots,
                                    storage.clone(),
                                );
                                trace_range_event(
                                    trace,
                                    &mut trace_events,
                                    trace_id,
                                    started.elapsed(),
                                    "ReplacementRangeDispatched",
                                    start,
                                    end,
                                    tasks.len(),
                                    next.len(),
                                );
                            }
                        }
                        Ok(Err(error)) => {
                            tasks.abort_all();
                            while tasks.join_next().await.is_some() {}
                            while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                                commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
                            }
                            job.received = received.load(Ordering::Acquire);
                            job.fetched = job.received;
                            return Err(error);
                        }
                        Err(_) => {
                            tasks.abort_all();
                            while tasks.join_next().await.is_some() {}
                            while let Ok(checkpoint) = checkpoint_rx.try_recv() {
                                commit_range_checkpoint(job, checkpoint, &file, &received, updates).await?;
                            }
                            job.received = received.load(Ordering::Acquire);
                            job.fetched = job.received;
                            return Err(QueueError::Stopped.into());
                        }
                    }
                }
            }
        }
        let useful = samples.iter().map(|sample| sample.bytes).sum::<u64>();
        let elapsed = batch_started.elapsed().as_secs_f64();
        let batch_rate = if elapsed > 0.0 {
            useful as f64 / elapsed
        } else {
            0.0
        };
        let batch_stable_rate = rates.push(concurrency, batch_rate).unwrap_or(batch_rate);
        let timed_estimate = timed_rates.estimate();
        let stable_rate = timed_estimate
            .map(|estimate| estimate.stable_bytes_per_second)
            .unwrap_or(batch_stable_rate);
        global_slots.publish_rate(job.id, stable_rate);
        let pressure = storage.feedback.pressure();
        if pressure != reported_storage_pressure {
            let event = if pressure == StoragePressure::Healthy {
                "StorageRecoveryDetected"
            } else {
                "StoragePressureDetected"
            };
            #[cfg(test)]
            storage.record_controller(event, started.elapsed(), tasks.len(), concurrency);
            global_slots.invalidate_probes();
            trace_storage_event(
                trace,
                &mut trace_events,
                StorageTraceSnapshot {
                    transfer: trace_id,
                    at: started.elapsed(),
                    event,
                    pressure,
                    pending_writer_bytes: storage.feedback.pending_bytes(),
                    active_requests: tasks.len(),
                    target_concurrency: concurrency,
                },
            );
            reported_storage_pressure = pressure;
        }
        let probe_result = global_probe.take().map(|probe| probe.finish(stable_rate));
        for sample in &samples {
            if startup_window.len() == 5 {
                startup_window.pop_front();
            }
            startup_window.push_back(sample.headers_elapsed);
        }
        let mut startup_values = startup_window.iter().copied().collect::<Vec<_>>();
        startup_values.sort_unstable();
        let startup = startup_values
            .get(startup_values.len() / 2)
            .copied()
            .unwrap_or_default();
        let remaining_bytes = next.iter().fold(0u64, |sum, (_, start, end)| {
            sum.saturating_add(end.saturating_sub(*start).saturating_add(1))
        });
        let batch_wait = samples.iter().fold(Duration::ZERO, |sum, sample| {
            sum.saturating_add(sample.downstream_wait)
        });
        let storage_pressure = pressure != StoragePressure::Healthy;
        let jobs = active_jobs.load(Ordering::Acquire);
        let global_in_flight = global_slots.in_use();
        let previous_concurrency = concurrency;
        let mut reason = "ThroughputObserved";
        if first_batch {
            first_batch = false;
            if storage_pressure {
                improvements = 0;
                if storage.feedback.pressure() == StoragePressure::Severe {
                    concurrency = 1;
                    reason = "SevereStoragePressure";
                    #[cfg(test)]
                    storage.record_controller(
                        "ConcurrencyReducedForStorage",
                        started.elapsed(),
                        tasks.len(),
                        concurrency,
                    );
                } else {
                    reason = "StoragePressure";
                    #[cfg(test)]
                    storage.record_controller(
                        "AccelerationSuppressed",
                        started.elapsed(),
                        tasks.len(),
                        concurrency,
                    );
                }
            } else if initial_probe_started {
                two_rate = Some(stable_rate);
                reason = "InitialUsefulRange";
            } else {
                serial_rate = Some(stable_rate);
            }
            if !initial_probe_started
                && next.len() >= 2
                && should_probe_two(remaining_bytes, serial_rate, startup)
                && let Some(probe) = global_slots.begin_probe(job.id, stable_rate)
            {
                global_probe = Some(probe);
                probe_from_concurrency = Some(1);
                concurrency = 2;
                reason = "TwoRequestProbe";
            } else if !initial_probe_started
                && next.len() >= 2
                && should_probe_two(remaining_bytes, serial_rate, startup)
            {
                reason = "GlobalProbeBusy";
            } else if !initial_probe_started {
                reason = "InitialSerial";
            }
        } else if concurrency == 1 {
            serial_rate = Some(stable_rate);
            serial_cooldown = serial_cooldown.saturating_sub(1);
            if !storage_pressure
                && serial_cooldown == 0
                && next.len() >= 2
                && should_probe_two(remaining_bytes, serial_rate, startup)
            {
                concurrency = 2;
                reason = "TwoRequestProbe";
                #[cfg(test)]
                if storage.fault.is_some() {
                    storage.record_controller(
                        "AccelerationReconsidered",
                        started.elapsed(),
                        tasks.len(),
                        concurrency,
                    );
                }
            } else if storage_pressure {
                reason = "StoragePressure";
                #[cfg(test)]
                storage.record_controller(
                    "AccelerationSuppressed",
                    started.elapsed(),
                    tasks.len(),
                    concurrency,
                );
            } else if serial_cooldown > 0 {
                reason = "ProbeCooldown";
            } else if remaining_bytes < 2 * BLOCK as u64 {
                reason = "InsufficientRemainingWork";
            } else if startup.as_millis() > 0
                && remaining_bytes as f64 / stable_rate <= startup.as_secs_f64() * 1.5
            {
                reason = "StartupCostTooHigh";
            }
        } else if concurrency == 2 {
            let remaining_range_work = next.len().saturating_add(tasks.len());
            if four_cooldown.batches_left > 0 {
                if !four_cooldown.observe(
                    stable_rate,
                    storage_pressure,
                    started.elapsed(),
                    received.load(Ordering::Acquire),
                ) {
                    reason = "NetworkConditionsImproved";
                } else {
                    reason = "ProbeCooldown";
                }
            }
            two_rate = Some(stable_rate);
            if storage_pressure {
                improvements = 0;
                if storage.feedback.pressure() == StoragePressure::Severe {
                    concurrency = 1;
                    reason = "SevereStoragePressure";
                    #[cfg(test)]
                    storage.record_controller(
                        "ConcurrencyReducedForStorage",
                        started.elapsed(),
                        tasks.len(),
                        concurrency,
                    );
                } else {
                    reason = "StoragePressure";
                    #[cfg(test)]
                    storage.record_controller(
                        "AccelerationSuppressed",
                        started.elapsed(),
                        tasks.len(),
                        concurrency,
                    );
                }
            } else {
                match two_assessment.observe(serial_rate, stable_rate) {
                    TwoRateOutcome::Improving => {
                        improvements = improvements.saturating_add(1);
                        #[cfg(test)]
                        if storage.fault.is_some()
                            && storage.feedback.pressure() == StoragePressure::Healthy
                        {
                            storage.record_controller(
                                "StorageAccelerationConfirmed",
                                started.elapsed(),
                                tasks.len(),
                                concurrency,
                            );
                        }
                        if improvements >= 2
                            && enough_work_for_four(remaining_range_work)
                            && jobs == 1
                            && four_cooldown.batches_left == 0
                            && should_probe_four(remaining_bytes, two_rate, serial_rate, startup)
                            && let Some(probe) = global_slots.begin_probe(job.id, stable_rate)
                        {
                            global_probe = Some(probe);
                            probe_from_concurrency = Some(2);
                            concurrency = 4;
                            ineffective_four_batches = 0;
                            reason = "FourRequestProbe";
                        } else if jobs > 1 {
                            reason = "CompetingJobs";
                        } else if global_probe.is_none() && improvements >= 2 {
                            reason = "GlobalProbeBusy";
                        } else if four_cooldown.batches_left > 0 {
                            reason = "ProbeCooldown";
                        } else if !enough_work_for_four(remaining_range_work) {
                            reason = "InsufficientRemainingWork";
                        } else if !should_probe_four(
                            remaining_bytes,
                            two_rate,
                            serial_rate,
                            startup,
                        ) {
                            reason = "RemainingTimeTooShort";
                        }
                    }
                    TwoRateOutcome::Inconclusive => {
                        improvements = 0;
                        reason = "InsufficientMeasurement";
                    }
                    outcome @ (TwoRateOutcome::Saturated | TwoRateOutcome::Harmful) => {
                        improvements = 0;
                        concurrency = 1;
                        serial_cooldown = 3;
                        rates = ThroughputWindow::new();
                        two_assessment = TwoRateAssessment::default();
                        job.reason = "Using one stream because additional requests stopped improving useful throughput.".into();
                        reason = if outcome == TwoRateOutcome::Harmful {
                            "ThroughputRegressed"
                        } else {
                            "BandwidthSaturated"
                        };
                    }
                }
            }
        } else if jobs > 1 && concurrency > per_job_request_target(jobs) {
            concurrency = per_job_request_target(jobs);
            improvements = 0;
            ineffective_four_batches = 0;
            rates = ThroughputWindow::new();
            reason = "CompetingJobs";
        } else if storage_pressure {
            concurrency = if storage.feedback.pressure() == StoragePressure::Severe {
                1
            } else {
                2
            };
            improvements = 0;
            ineffective_four_batches = 0;
            four_cooldown.reject(
                two_rate,
                true,
                started.elapsed(),
                received.load(Ordering::Acquire),
            );
            rates = ThroughputWindow::new();
            reason = if storage.feedback.pressure() == StoragePressure::Severe {
                "SevereStoragePressure"
            } else {
                "StoragePressure"
            };
            #[cfg(test)]
            storage.record_controller(
                "ConcurrencyReducedForStorage",
                started.elapsed(),
                tasks.len(),
                concurrency,
            );
        } else if !four_ranges_worthwhile(two_rate, stable_rate) {
            ineffective_four_batches = ineffective_four_batches.saturating_add(1);
            let harmful = two_rate.is_some_and(|rate| stable_rate < rate * 0.95);
            if harmful || ineffective_four_batches >= 2 {
                concurrency = 2;
                improvements = 0;
                ineffective_four_batches = 0;
                four_cooldown.reject(
                    two_rate,
                    harmful,
                    started.elapsed(),
                    received.load(Ordering::Acquire),
                );
                rates = ThroughputWindow::new();
                job.reason =
                    "Using two streams because four did not improve useful throughput enough."
                        .into();
                reason = if harmful {
                    "ThroughputRegressed"
                } else {
                    "DiminishingReturns"
                };
            }
        } else {
            ineffective_four_batches = 0;
            reason = "ThroughputImproved";
        }
        if probe_result == Some(ProbeOutcome::Rejected) {
            let previous_probe_level = probe_from_concurrency
                .take()
                .unwrap_or(previous_concurrency);
            concurrency = previous_probe_level;
            improvements = 0;
            if previous_probe_level == 1 {
                serial_cooldown = 3;
                two_assessment = TwoRateAssessment::default();
            } else {
                four_cooldown.reject(
                    two_rate,
                    false,
                    started.elapsed(),
                    received.load(Ordering::Acquire),
                );
                ineffective_four_batches = 0;
            }
            reason = "SharedSaturationObserved";
        } else if probe_result == Some(ProbeOutcome::Marginal) {
            // A small noisy loss is not proof that the added request is
            // harmful. Keep the current level for the normal two-window
            // saturation assessment; this also lets rolling work continue
            // while one response has unusually high latency.
            probe_from_concurrency = None;
            improvements = 0;
            reason = "DiminishingReturns";
        } else if probe_result == Some(ProbeOutcome::Inconclusive) {
            probe_from_concurrency = None;
            reason = "GlobalProbeInconclusive";
        } else if probe_result == Some(ProbeOutcome::Accepted) {
            probe_from_concurrency = None;
            #[cfg(test)]
            if storage.fault.is_some() && storage.feedback.pressure() == StoragePressure::Healthy {
                storage.record_controller(
                    "AccelerationProbeAccepted",
                    started.elapsed(),
                    tasks.len(),
                    concurrency,
                );
            }
        }
        if concurrency != previous_concurrency {
            rates = ThroughputWindow::new();
            timed_rates = TimedThroughputWindow::default();
            if concurrency == 2 {
                two_assessment = TwoRateAssessment::default();
            }
            timed_rates.observe(
                concurrency,
                started.elapsed(),
                job.coverage().saturating_sub(durable_start),
            );
        }
        let estimated_remaining_ms = (stable_rate > 0.0)
            .then(|| (remaining_bytes as f64 / stable_rate * 1000.0).min(u64::MAX as f64) as u64);
        trace_decision(
            trace,
            &mut trace_events,
            DecisionSnapshot {
                transfer: trace_id,
                elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                previous: previous_concurrency,
                observed: expected,
                next: concurrency,
                reason,
                remaining_bytes,
                remaining_ranges: next.len(),
                useful_bps: batch_rate,
                stable_bps: Some(stable_rate),
                startup_ms: startup.as_millis().min(u64::MAX as u128) as u64,
                estimated_remaining_ms,
                active_jobs: jobs,
                global_in_use: global_in_flight,
                backpressure_ms: batch_wait.as_millis().min(u64::MAX as u128) as u64,
                cooldown: (serial_cooldown as usize).max(four_cooldown.batches_left),
                useful_bytes: useful,
                duplicate_bytes: job.duplicate_bytes,
                durable_bytes: job.coverage(),
                active_requests: expected,
                measurement_span_ms: timed_estimate.map_or(0, |estimate| {
                    estimate.span.as_millis().min(u64::MAX as u128) as u64
                }),
                measurement_samples: timed_estimate.map_or(0, |estimate| estimate.samples),
                uncheckpointed_bytes: received
                    .load(Ordering::Acquire)
                    .saturating_sub(job.coverage().saturating_sub(durable_start)),
                network_received_bytes: job
                    .network_received_bytes
                    .saturating_add(received.load(Ordering::Acquire)),
                retried_bytes: job.retried_bytes,
                discarded_bytes: job.discarded_bytes,
                retry_pending_bytes: job.retry_pending_bytes,
            },
        );
    }
    job.received = received.load(Ordering::Acquire);
    job.fetched = job.received;
    if job.coverage() != total || job.contiguous_coverage() != total {
        return Err(QueueError::Stage.into());
    }
    {
        let mut payload = file.lock().await;
        payload.flush().await?;
        payload.sync_all().await?;
    }
    let payload_file = Arc::try_unwrap(file)
        .map_err(|_| QueueError::Stopped)?
        .into_inner()
        .into_std()
        .await;
    // On NTFS the final ordered post-policy read validates every durable
    // block hash and calculates the whole-file digest in the same pass. A
    // pre-policy full read would duplicate that I/O. Other filesystems rename
    // the payload before policy processing, so retain the durable digest used
    // by their existing interrupted-publication recovery path.
    let body_digest = if filesystem == FileSystem::Ntfs {
        drop(payload_file);
        String::new()
    } else {
        let stop_hash = stop.clone();
        let expected_id = payload_id.clone();
        tokio::task::spawn_blocking(move || {
            hash_payload_file(payload_file, &expected_id, &stop_hash)
        })
        .await
        .map_err(|_| QueueError::Stopped)??
    };
    if !job.expected.is_empty() && !body_digest.is_empty() && body_digest != job.expected {
        return Err(QueueError::Checksum.into());
    }
    job.work.transfer = started.elapsed();
    job.body_id = payload_id;
    job.body_digest = body_digest;
    job.bytes = total;
    job.state = State::Checking;
    commit(updates, job).await?;
    finalize(
        job,
        updates,
        stop,
        &job.stage_path().join("payload.part"),
        filesystem,
        false,
    )
    .await
}

async fn commit_range_checkpoint(
    job: &mut Job,
    checkpoint: RangeCheckpoint,
    file: &Arc<AsyncMutex<tokio::fs::File>>,
    received: &AtomicU64,
    updates: &mpsc::Sender<Update>,
) -> AttemptResult<()> {
    let RangeCheckpoint {
        id,
        generation,
        block,
        accepted,
        #[cfg(test)]
        acknowledgement_delay,
    } = checkpoint;
    if id != job.id || generation != job.generation {
        let _ = accepted.send(false);
        return Err(QueueError::StaleCommand.into());
    }
    let result = async {
        {
            let mut payload = file.lock().await;
            payload.flush().await?;
            payload.sync_data().await?;
        }
        #[cfg(test)]
        if !acknowledgement_delay.is_zero() {
            tokio::time::sleep(acknowledgement_delay).await;
        }
        let size = block.size;
        job.blocks.push(block);
        record_retried_durable(job, size);
        job.received = received.load(Ordering::Acquire);
        job.fetched = job.received;
        job.work.checkpoint_commits += 1;
        job.work.payload_syncs += 1;
        commit(updates, job).await?;
        Ok::<_, QueueError>(())
    }
    .await;
    let _ = accepted.send(result.is_ok());
    result.map_err(Into::into)
}

#[allow(clippy::too_many_arguments)]
fn spawn_range_task(
    tasks: &mut JoinSet<AttemptResult<RangeSampleResult>>,
    range: (Option<LimitedResponse>, u64, u64),
    client: &reqwest::Client,
    source: &Url,
    job: &Job,
    stop: &watch::Receiver<Stop>,
    cooldowns: &Cooldowns,
    origin_slots: &OriginSlots,
    filesystem: FileSystem,
    file: &Arc<AsyncMutex<tokio::fs::File>>,
    live: &mpsc::Sender<LiveUpdate>,
    reservation: &Arc<storage::Reservation>,
    received: &Arc<AtomicU64>,
    last_live: &Arc<AtomicU64>,
    checkpoints: &mpsc::Sender<RangeCheckpoint>,
    batch_started: std::time::Instant,
    total: u64,
    global_slots: &GlobalSlots,
    storage: StorageRuntime,
) {
    let (response, start, end) = range;
    let client = client.clone();
    let source = source.clone();
    let job = job.clone();
    let mut stop = stop.clone();
    let file = file.clone();
    let live = live.clone();
    let cooldowns = cooldowns.clone();
    let origin_slots = origin_slots.clone();
    let reservation = reservation.clone();
    let received = received.clone();
    let last_live = last_live.clone();
    let checkpoints = checkpoints.clone();
    let global_slots = global_slots.clone();
    tasks.spawn(async move {
        fetch_range(
            response,
            start,
            end,
            total,
            source,
            job,
            &client,
            &mut stop,
            &cooldowns,
            &origin_slots,
            filesystem,
            file,
            live,
            reservation,
            received,
            last_live,
            checkpoints,
            batch_started,
            &global_slots,
            storage,
        )
        .await
    });
}

#[allow(clippy::too_many_arguments)]
async fn fetch_range(
    mut response: Option<LimitedResponse>,
    start: u64,
    end: u64,
    total: u64,
    source: Url,
    job: Job,
    client: &reqwest::Client,
    stop: &mut watch::Receiver<Stop>,
    cooldowns: &Cooldowns,
    origin_slots: &OriginSlots,
    filesystem: FileSystem,
    file: Arc<AsyncMutex<tokio::fs::File>>,
    live: mpsc::Sender<LiveUpdate>,
    reservation: Arc<storage::Reservation>,
    received: Arc<AtomicU64>,
    last_live: Arc<AtomicU64>,
    checkpoints: mpsc::Sender<RangeCheckpoint>,
    batch_started: std::time::Instant,
    global_slots: &GlobalSlots,
    storage: StorageRuntime,
) -> AttemptResult<RangeSampleResult> {
    if response.is_none() {
        response = Some(
            request(
                client,
                &source,
                &job,
                Some((start, Some(end))),
                stop,
                cooldowns,
                filesystem,
                origin_slots,
                global_slots,
            )
            .await?,
        );
    }
    let mut response = response.ok_or(QueueError::Stopped)?;
    let headers_elapsed = response.headers_elapsed;
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(http_error(&response));
    }
    if partial_range(&response) != Some((start, end, total))
        || fingerprint(response.url().as_str()) != job.resource
        || strong_etag(&response) != Some(job.etag.as_str())
        || response
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(AttemptError::Transient {
            reason: "The server did not honor the verified range representation. Falling back to one stream.",
            retry_after: 0,
            origin: job.origin,
        });
    }
    let expected = end
        .checked_sub(start)
        .and_then(|size| size.checked_add(1))
        .ok_or(QueueError::Record)?;
    let (framed, ambiguous) = crate::response_framing(&response)?;
    if ambiguous || framed.is_some_and(|length| length != expected) {
        return Err(QueueError::Representation.into());
    }
    let mut position = start;
    let mut block = Vec::with_capacity(BLOCK);
    let _buffer_guard = storage.feedback.track_buffer();
    #[cfg(test)]
    if let Some(fault) = &storage.fault {
        fault.record_buffer_bytes(storage.feedback.active_buffer_bytes.load(Ordering::Acquire));
    }
    let mut bytes = 0u64;
    let mut downstream_wait = Duration::ZERO;
    let mut prefix = Vec::with_capacity(512);
    loop {
        let read = tokio::select! {
            biased;
            _ = stop.changed() => return Err(QueueError::Stopped.into()),
            result = response.chunk() => result,
        };
        let chunk = match read {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                return Err(AttemptError::Transient {
                    reason: "A byte-range connection ended early. Completed ranges remain recoverable.",
                    retry_after: 0,
                    origin: job.origin,
                });
            }
        };
        bytes = bytes
            .checked_add(chunk.len() as u64)
            .ok_or(QueueError::Record)?;
        if bytes > expected {
            return Err(QueueError::Representation.into());
        }
        global_slots.record_useful(job.id, chunk.len() as u64);
        if start == 0 && prefix.len() < 512 {
            prefix.extend_from_slice(&chunk[..chunk.len().min(512 - prefix.len())]);
            if crate::looks_like_html(&prefix) {
                return Err(DownloadError::HtmlPage.into());
            }
        }
        received.fetch_add(chunk.len() as u64, Ordering::AcqRel);
        let elapsed_ms = batch_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let previous_sample = last_live.load(Ordering::Acquire);
        if elapsed_ms >= previous_sample.saturating_add(250)
            && last_live
                .compare_exchange(
                    previous_sample,
                    elapsed_ms,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
        {
            let now_received = received.load(Ordering::Acquire);
            let rate = now_received as f64 / (elapsed_ms as f64 / 1000.0);
            let _ = live.try_send(LiveUpdate {
                id: job.id,
                generation: job.generation,
                received: now_received,
                bytes_per_second: rate,
            });
        }
        let mut left = chunk.as_ref();
        while !left.is_empty() {
            let block_size = (total - position).min(BLOCK as u64) as usize;
            let take = left.len().min(block_size.saturating_sub(block.len()));
            block.extend_from_slice(&left[..take]);
            left = &left[take..];
            if block.len() == block_size {
                let _pending_writer = storage.feedback.track_pending(block.len() as u64);
                #[cfg(test)]
                if let Some(fault) = &storage.fault {
                    fault.record_pending_bytes(storage.feedback.pending_bytes());
                }
                #[cfg(test)]
                let (write_delay, acknowledgement_delay, fail_write) = storage
                    .fault
                    .as_ref()
                    .map_or((Duration::ZERO, Duration::ZERO, false), |fault| {
                        fault.delays()
                    });
                #[cfg(not(test))]
                let (write_delay, acknowledgement_delay) = (Duration::ZERO, Duration::ZERO);
                #[cfg(not(test))]
                let _ = acknowledgement_delay;
                let write_started = std::time::Instant::now();
                if !write_delay.is_zero() {
                    tokio::time::sleep(write_delay).await;
                }
                #[cfg(test)]
                if let Some(fault) = &storage.fault {
                    fault.wait_at_gate().await;
                }
                #[cfg(test)]
                if fail_write {
                    return Err(io::Error::other("injected storage write failure").into());
                }
                let mut payload = file.lock().await;
                payload.seek(SeekFrom::Start(position)).await?;
                payload.write_all(&block).await?;
                let write_elapsed = write_started.elapsed();
                downstream_wait += write_elapsed;
                reservation.written(block.len() as u64)?;
                drop(payload);
                let (accepted, reply) = oneshot::channel();
                let checkpoint = RangeCheckpoint {
                    id: job.id,
                    generation: job.generation,
                    block: Block {
                        offset: position,
                        size: block.len() as u64,
                        hash: hex::encode(Sha256::digest(&block)),
                    },
                    accepted,
                    #[cfg(test)]
                    acknowledgement_delay,
                };
                let checkpoint_wait_started = std::time::Instant::now();
                checkpoints
                    .send(checkpoint)
                    .await
                    .map_err(|_| QueueError::Stopped)?;
                let accepted = tokio::select! {
                    biased;
                    _ = stop.changed() => return Err(QueueError::Stopped.into()),
                    accepted = reply => accepted.unwrap_or(false),
                };
                if !accepted {
                    return Err(QueueError::Stopped.into());
                }
                let acknowledgement_wait = checkpoint_wait_started.elapsed();
                downstream_wait += acknowledgement_wait;
                // A single-block representation cannot produce the three
                // sustained observations required for pressure classification,
                // and it has no later range work to throttle. Keep byte and
                // buffer accounting active, but skip the bounded sample lock
                // and scan on this common small-file path.
                let (previous_pressure, pressure) = if storage_pressure_observation_required(total)
                {
                    storage.feedback.observe_checkpoint(
                        batch_started.elapsed(),
                        write_elapsed.saturating_add(acknowledgement_wait),
                    )
                } else {
                    (StoragePressure::Healthy, StoragePressure::Healthy)
                };
                #[cfg(test)]
                if pressure != previous_pressure {
                    #[cfg(test)]
                    if let Some(fault) = &storage.fault {
                        fault.record_pressure(pressure);
                    }
                }
                #[cfg(not(test))]
                let _ = (previous_pressure, pressure);
                position += block.len() as u64;
                block.clear();
            }
        }
    }
    if bytes != expected || !block.is_empty() || position != end.saturating_add(1) {
        return Err(AttemptError::Transient {
            reason: "A byte-range response had an incomplete body. Completed ranges remain recoverable.",
            retry_after: 0,
            origin: job.origin,
        });
    }
    Ok(RangeSampleResult {
        start,
        end,
        bytes,
        headers_elapsed,
        downstream_wait,
    })
}

#[derive(Clone, Copy)]
struct RangeSampleResult {
    start: u64,
    end: u64,
    bytes: u64,
    headers_elapsed: Duration,
    downstream_wait: Duration,
}

fn hash_payload_file(
    mut file: File,
    expected_id: &str,
    stop: &watch::Receiver<Stop>,
) -> Result<String> {
    use std::io::{Read, Seek};
    if identity(&file)? != expected_id {
        return Err(QueueError::Stage);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; BLOCK];
    loop {
        check_stop(stop)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    if identity(&file)? != expected_id {
        return Err(QueueError::Stage);
    }
    Ok(hex::encode(hasher.finalize()))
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
    if job.coverage() != job.bytes
        || job.contiguous_coverage() != job.bytes
        || (!job.body_digest.is_empty()
            && !job.expected.is_empty()
            && job.expected != job.body_digest)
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
    if !job.body_digest.is_empty() && (conservative || filesystem != FileSystem::Ntfs) {
        let expected = hash.clone();
        let blocks = job.blocks.clone();
        let stop_disk = stop.clone();
        tokio::task::spawn_blocking(move || {
            verify_open_file(opened, Some(&expected), &blocks, &stop_disk)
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
        let payload = if hash.is_empty() {
            crate::open_staged_file(payload, true)?
        } else {
            crate::verify_staged_file_with(payload, &hash, true)?
        };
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
            (!policy_hash.is_empty()).then_some(policy_hash.as_str()),
            filesystem,
            &blocks,
            &stop_policy,
        )
    })
    .await
    .map_err(|_| QueueError::Stopped)??;
    let (checked, verified_digest) = checked;
    if !job.expected.is_empty() && job.expected != verified_digest {
        return Err(QueueError::Checksum.into());
    }
    job.work.verification = verification.elapsed();
    let publication = std::time::Instant::now();
    job.file_id = identity(&checked)?;
    if filesystem == FileSystem::Ntfs && job.file_id != job.body_id {
        return Err(QueueError::Stage.into());
    }
    job.body_digest = verified_digest.clone();
    job.sha256 = verified_digest;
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
        use std::io::Seek;
        file.seek(SeekFrom::Start(block.offset))?;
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
    let mut validated = Coverage::default();
    for block in job.blocks.ordered() {
        check_stop(stop)?;
        file.seek(SeekFrom::Start(block.offset)).await?;
        let bytes = &mut buffer[..block.size as usize];
        match file.read_exact(bytes).await {
            Ok(_) if hex::encode(Sha256::digest(&*bytes)) == block.hash => validated.push(block),
            Ok(_) => {
                job.reason =
                    "A saved checkpoint changed. Only verified ranges can be reused.".into();
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                job.reason =
                    "The staging file was truncated. Only verified ranges can be reused.".into();
            }
            Err(error) => return Err(error.into()),
        }
    }
    job.blocks = validated;
    let offset = job.blocks.contiguous_bytes();
    for block in job
        .blocks
        .ordered()
        .into_iter()
        .take_while(|block| block.offset < offset)
    {
        file.seek(SeekFrom::Start(block.offset)).await?;
        let bytes = &mut buffer[..block.size as usize];
        file.read_exact(bytes).await?;
        ordered.update(bytes);
    }
    Ok(offset)
}

struct Pending {
    block: Vec<u8>,
    blocks: Vec<Block>,
    bytes: usize,
    deadline: Option<tokio::time::Instant>,
    policy: PerformanceOptions,
    next_offset: u64,
}

impl Pending {
    fn new(policy: PerformanceOptions, offset: u64) -> Self {
        Self {
            block: Vec::with_capacity(BLOCK),
            blocks: Vec::with_capacity(policy.batch_bytes / BLOCK),
            bytes: 0,
            deadline: None,
            policy,
            next_offset: offset,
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
                offset: self.next_offset,
                size: self.block.len() as u64,
                hash: hex::encode(Sha256::digest(&self.block)),
            });
            self.next_offset = self.next_offset.saturating_add(self.block.len() as u64);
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
            record_retried_durable(job, block.size);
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
    digest: Option<&str>,
    filesystem: FileSystem,
    blocks: &Coverage,
    stop: &watch::Receiver<Stop>,
) -> Result<(File, String)> {
    let file = crate::open_staged_file(path, filesystem != FileSystem::Ntfs)?;
    verify_open_file(file, digest, blocks, stop)
}

fn verify_open_file(
    mut file: File,
    digest: Option<&str>,
    blocks: &Coverage,
    stop: &watch::Receiver<Stop>,
) -> Result<(File, String)> {
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; BLOCK];
    for block in blocks.ordered() {
        check_stop(stop)?;
        use std::io::Seek;
        file.seek(SeekFrom::Start(block.offset))?;
        let bytes = &mut buffer[..block.size as usize];
        file.read_exact(bytes)?;
        if hex::encode(Sha256::digest(&*bytes)) != block.hash {
            return Err(QueueError::Stage);
        }
        hash.update(bytes);
    }
    let actual = hex::encode(hash.finalize());
    if file.read(&mut buffer[..1])? != 0 || digest.is_some_and(|expected| expected != actual) {
        return Err(QueueError::Stage);
    }
    Ok((file, actual))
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

// Keep the request policy inputs explicit so every redirect and range request
// visibly receives the same stop, origin, and filesystem checks.
#[allow(clippy::too_many_arguments)]
async fn request(
    client: &reqwest::Client,
    source: &Url,
    job: &Job,
    range: Option<(u64, Option<u64>)>,
    stop: &mut watch::Receiver<Stop>,
    cooldowns: &Cooldowns,
    filesystem: FileSystem,
    origin_slots: &OriginSlots,
    global_slots: &GlobalSlots,
) -> AttemptResult<LimitedResponse> {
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
        if let Some((start, end)) = range {
            request = request.header(
                header::RANGE,
                end.map_or_else(
                    || format!("bytes={start}-"),
                    |end| format!("bytes={start}-{end}"),
                ),
            );
            if start > 0 && fingerprint(source.as_str()) == job.resource {
                request = request.header(header::IF_RANGE, &job.etag);
            }
        }
        let slots = origin_slots.get(&origin)?;
        let origin_key = source.origin().ascii_serialization();
        // The coordinator atomically checks and reserves the global and origin
        // budgets before this compatibility guard is acquired. This keeps
        // same-origin waiters visible to the fair broker instead of allowing
        // one job to reserve local semaphore slots while waiting globally.
        // The origin permit is immediate whenever coordinator accounting is
        // correct; cancellation while acquiring still drops the global RAII
        // permit and cannot leak capacity.
        let permit = global_slots.acquire(job.id, &origin_key, stop).await?;
        let origin_permit = tokio::select! {
            biased;
            _ = stop.changed() => return Err(QueueError::Stopped.into()),
            permit = slots.acquire_owned() => permit.map_err(|_| QueueError::Stopped)?,
        };
        let request_started = std::time::Instant::now();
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
            return Ok(LimitedResponse {
                response,
                headers_elapsed: request_started.elapsed(),
                _permit: permit,
                _origin_permit: origin_permit,
            });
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
        drop(response);
        drop(permit);
        drop(origin_permit);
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

#[cfg(test)]
mod verification_tests {
    use super::*;

    #[test]
    fn recovery_missing_ranges_respects_sub_mebibyte_checkpoints() {
        let mut coverage = Coverage::default();
        coverage.push(Block {
            offset: 0,
            size: 64 * 1024,
            hash: "a".repeat(64),
        });
        coverage.push(Block {
            offset: 128 * 1024,
            size: 64 * 1024,
            hash: "b".repeat(64),
        });
        assert_eq!(
            missing_ranges(256 * 1024, &coverage),
            vec![(64 * 1024, 128 * 1024 - 1), (192 * 1024, 256 * 1024 - 1)]
        );
    }

    #[test]
    fn ordered_verifier_checks_durable_blocks_and_returns_whole_file_digest() {
        use std::io::Write;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("payload.part");
        let first = vec![0x31; BLOCK];
        let last = b"final partial block";
        let mut file = File::create(&path).unwrap();
        file.write_all(&first).unwrap();
        file.write_all(last).unwrap();
        drop(file);

        let mut blocks = Coverage::default();
        blocks.push(Block {
            offset: 0,
            size: BLOCK as u64,
            hash: hex::encode(Sha256::digest(&first)),
        });
        blocks.push(Block {
            offset: BLOCK as u64,
            size: last.len() as u64,
            hash: hex::encode(Sha256::digest(last)),
        });
        let (_sender, stop) = watch::channel(Stop::No);
        let (opened, digest) = verify_open_file(File::open(&path).unwrap(), None, &blocks, &stop)
            .expect("matching durable blocks should verify");
        drop(opened);
        let mut expected = Sha256::new();
        expected.update(&first);
        expected.update(last);
        assert_eq!(digest, hex::encode(expected.finalize()));

        let mut altered = File::options().write(true).open(&path).unwrap();
        altered.write_all(b"tamper").unwrap();
        drop(altered);
        assert!(verify_open_file(File::open(&path).unwrap(), None, &blocks, &stop).is_err());
    }
}

#[cfg(test)]
mod adaptive_controller_tests {
    use super::{
        BLOCK, FourProbeCooldown, GlobalSlots, ProbeOutcome, ThroughputWindow,
        TimedThroughputWindow, TwoRateAssessment, TwoRateOutcome, enough_work_for_four,
        estimated_initial_rate, evaluate_global_probe, four_ranges_worthwhile,
        per_job_request_target, should_probe_four, should_probe_two,
        storage_pressure_observation_required,
    };
    use crate::queue::{QueueError, Stop};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    use tokio::sync::watch;

    #[test]
    fn four_requests_are_kept_only_for_a_reliable_material_gain_over_two() {
        // Saturated connection: four delivers no more than two.
        assert!(!four_ranges_worthwhile(Some(5.0), 5.0));
        // Harmful parallelism: four is slower than the stable two-request rate.
        assert!(!four_ranges_worthwhile(Some(4.7), 3.9));
        // Additional work materially increases useful aggregate throughput.
        assert!(four_ranges_worthwhile(Some(2.5), 5.0));
        // Diminishing returns: four is within the 5% measurement margin.
        assert!(!four_ranges_worthwhile(Some(4.95), 5.0));
    }

    #[test]
    fn missing_or_invalid_two_request_baseline_never_justifies_four() {
        assert!(!four_ranges_worthwhile(None, 8.0));
        assert!(!four_ranges_worthwhile(Some(0.0), 8.0));
        assert!(!four_ranges_worthwhile(Some(f64::NAN), 8.0));
        assert!(!four_ranges_worthwhile(Some(4.0), f64::INFINITY));
    }

    #[test]
    fn one_marginal_two_request_window_does_not_trigger_scale_down() {
        let mut assessment = TwoRateAssessment::default();
        assert_eq!(
            assessment.observe(Some(10.0), 9.5),
            TwoRateOutcome::Inconclusive
        );
        assert_eq!(assessment.non_beneficial_windows, 1);
        assert_eq!(
            assessment.observe(Some(10.0), 9.5),
            TwoRateOutcome::Saturated
        );
        assert_eq!(
            assessment.observe(Some(10.0), 12.0),
            TwoRateOutcome::Improving
        );
        assert_eq!(assessment.non_beneficial_windows, 0);
    }

    #[test]
    fn clearly_harmful_two_request_window_can_step_down_immediately() {
        let mut assessment = TwoRateAssessment::default();
        assert_eq!(assessment.observe(Some(10.0), 8.9), TwoRateOutcome::Harmful);
    }

    #[test]
    fn four_request_probe_is_not_started_without_enough_remaining_ranges() {
        assert!(!enough_work_for_four(0));
        assert!(!enough_work_for_four(3));
        assert!(!enough_work_for_four(7));
        assert!(enough_work_for_four(8));
    }

    #[test]
    fn single_block_payload_skips_unusable_storage_pressure_sampling() {
        assert!(!storage_pressure_observation_required(BLOCK as u64));
        assert!(!storage_pressure_observation_required((BLOCK - 1) as u64));
        assert!(storage_pressure_observation_required(BLOCK as u64 + 1));
    }

    #[test]
    fn short_remaining_time_and_request_startup_suppress_four_probe() {
        assert!(!should_probe_four(
            2 * 1024 * 1024,
            Some(5.0 * 1024.0 * 1024.0),
            Some(4.8 * 1024.0 * 1024.0),
            Duration::from_millis(300),
        ));
        assert!(should_probe_four(
            1024 * 1024 * 1024,
            Some(2.5 * 1024.0 * 1024.0),
            Some(1.25 * 1024.0 * 1024.0),
            Duration::from_millis(150),
        ));
        assert!(!should_probe_two(
            1024 * 1024,
            Some(5.0 * 1024.0 * 1024.0),
            Duration::from_millis(200),
        ));
        assert!(should_probe_two(
            64 * 1024 * 1024,
            Some(5.0 * 1024.0 * 1024.0),
            Duration::from_millis(200),
        ));
    }

    #[test]
    fn throughput_window_is_bounded_and_separates_concurrency_regimes() {
        let mut window = ThroughputWindow::new();
        assert_eq!(window.push(1, 10.0), Some(10.0));
        assert_eq!(window.push(1, 100.0), Some(55.0));
        assert_eq!(window.push(1, 11.0), Some(11.0));
        assert_eq!(window.push(2, 20.0), Some(20.0));
        assert_eq!(window.samples.len(), 1);
        for _ in 0..32 {
            window.push(2, 20.0).unwrap();
        }
        assert_eq!(window.samples.len(), 3);
        assert_eq!(window.push(2, 0.0), None);
        assert_eq!(window.push(2, f64::NAN), None);
    }

    #[test]
    fn timestamped_window_observes_useful_progress_before_a_range_finishes() {
        let mut window = TimedThroughputWindow::default();
        assert!(window.observe(1, Duration::ZERO, 0).is_none());
        assert!(
            window
                .observe(1, Duration::from_millis(250), 2_500_000)
                .is_none()
        );
        let estimate = window
            .observe(1, Duration::from_millis(500), 5_000_000)
            .expect("three timestamped points establish a 500 ms sample");
        assert!((estimate.stable_bytes_per_second - 10_000_000.0).abs() < 0.1);
        assert_eq!(estimate.samples, 3);
        assert_eq!(estimate.span, Duration::from_millis(500));
    }

    #[test]
    fn timestamped_window_tracks_irregular_intervals_and_stalls() {
        let mut window = TimedThroughputWindow::default();
        window.observe(1, Duration::ZERO, 0);
        window.observe(1, Duration::from_millis(200), 2_000_000);
        let initial = window
            .observe(1, Duration::from_millis(600), 6_000_000)
            .unwrap();
        assert!((initial.stable_bytes_per_second - 10_000_000.0).abs() < 0.1);
        window.observe(1, Duration::from_millis(900), 6_000_000);
        let stalled = window
            .observe(1, Duration::from_millis(1200), 6_000_000)
            .unwrap();
        assert!(stalled.recent_bytes_per_second == 0.0);
        assert!(stalled.stable_bytes_per_second < initial.stable_bytes_per_second);
    }

    #[test]
    fn timestamped_window_resets_at_concurrency_changes_and_ignores_zero_time() {
        let mut window = TimedThroughputWindow::default();
        window.observe(1, Duration::ZERO, u64::MAX - 100);
        assert!(window.observe(1, Duration::ZERO, u64::MAX - 50).is_none());
        window.observe(1, Duration::from_millis(250), u64::MAX - 50);
        assert!(
            window
                .observe(1, Duration::from_millis(500), u64::MAX)
                .is_some()
        );
        assert!(
            window
                .observe(2, Duration::from_millis(750), u64::MAX)
                .is_none()
        );
        window.observe(2, Duration::from_millis(1000), u64::MAX);
        let estimate = window
            .observe(2, Duration::from_millis(1250), u64::MAX)
            .unwrap();
        assert_eq!(estimate.stable_bytes_per_second, 0.0);
    }

    #[test]
    fn timestamped_window_is_bounded_for_long_transfers() {
        let mut window = TimedThroughputWindow::default();
        for sample in 0..10_000u64 {
            window.observe(
                2,
                Duration::from_millis(sample * 250),
                sample.saturating_mul(1024 * 1024),
            );
        }
        assert!(window.points.len() <= 9);
        assert!(
            window
                .points
                .back()
                .unwrap()
                .at
                .saturating_sub(window.points.front().unwrap().at)
                <= Duration::from_millis(1500)
        );
    }

    #[test]
    fn failed_four_request_probe_cools_down_until_better_conditions() {
        let mut cooldown = FourProbeCooldown::default();
        cooldown.reject(Some(10.0), true, Duration::from_secs(1), 0);
        assert_eq!(cooldown.batches_left, 8);
        for _ in 0..3 {
            assert!(cooldown.observe(10.1, false, Duration::from_secs(2), 1024));
        }
        assert_eq!(cooldown.batches_left, 5);
        // A sustained, material improvement permits an earlier reassessment.
        assert!(!cooldown.observe(12.1, false, Duration::from_secs(3), 1024));
        assert_eq!(cooldown.batches_left, 0);
    }

    #[test]
    fn storage_pressure_does_not_reset_a_failed_probe_cooldown() {
        let mut cooldown = FourProbeCooldown::default();
        cooldown.reject(Some(10.0), false, Duration::from_secs(1), 0);
        assert!(cooldown.observe(13.0, true, Duration::from_secs(2), 1024));
        assert_eq!(cooldown.batches_left, 4);
    }

    #[test]
    fn failed_probe_cooldown_expires_after_time_and_useful_work() {
        let mut cooldown = FourProbeCooldown::default();
        cooldown.reject(Some(10.0), false, Duration::from_secs(1), 0);
        for batch in 0..4 {
            let at = Duration::from_secs(2 + batch as u64);
            let bytes = (batch as u64 + 1) * 2 * 1024 * 1024;
            assert!(cooldown.observe(10.1, false, at, bytes));
        }
        assert!(!cooldown.observe(10.1, false, Duration::from_secs(8), 10 * 1024 * 1024,));
    }

    #[test]
    fn improved_conditions_release_failed_probe_cooldown_early() {
        let mut cooldown = FourProbeCooldown::default();
        cooldown.reject(Some(10.0), true, Duration::from_secs(1), 0);
        assert!(!cooldown.observe(12.0, false, Duration::from_secs(2), 1024));
    }

    #[test]
    fn competing_jobs_limit_each_job_to_two_requests() {
        assert_eq!(per_job_request_target(1), 4);
        assert_eq!(per_job_request_target(2), 2);
        assert_eq!(per_job_request_target(4), 2);
    }

    #[tokio::test]
    async fn global_request_budget_is_shared_and_released() {
        let slots = GlobalSlots::default();
        let _registration = slots.register(1).unwrap();
        let (_stop_tx, mut stop) = watch::channel(Stop::No);
        let mut permits = Vec::new();
        for _ in 0..4 {
            permits.push(
                slots
                    .acquire(1, "http://127.0.0.1:4100", &mut stop)
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(slots.in_use(), 4);
        drop(permits.pop());
        assert_eq!(slots.in_use(), 3);
        drop(permits);
        assert_eq!(slots.in_use(), 0);
    }

    #[tokio::test]
    async fn request_coordinator_serves_eligible_job_before_rolling_reacquisition() {
        let slots = GlobalSlots::default();
        let _first = slots.register(1).unwrap();
        let _second = slots.register(2).unwrap();
        let (_stop_tx, mut stop_first) = watch::channel(Stop::No);
        let (_other_tx, mut stop_second) = watch::channel(Stop::No);
        let held_a = slots
            .acquire(1, "http://127.0.0.1:4100", &mut stop_first)
            .await
            .unwrap();
        let held_b = slots
            .acquire(1, "http://127.0.0.1:4100", &mut stop_first)
            .await
            .unwrap();

        let waiting_slots = slots.clone();
        let (_cancel_tx, mut cancel_rx) = watch::channel(Stop::No);
        let rolling = tokio::spawn(async move {
            waiting_slots
                .acquire(1, "http://127.0.0.1:4100", &mut cancel_rx)
                .await
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let fair = slots
            .acquire(2, "http://127.0.0.1:4100", &mut stop_second)
            .await
            .unwrap();
        assert_eq!(slots.in_use(), 3);
        assert!(
            !rolling.is_finished(),
            "job 1 already holds its two-job share"
        );
        drop(fair);
        drop(held_a);
        let released = rolling.await.unwrap().unwrap();
        assert_eq!(slots.in_use(), 2);
        drop(released);
        drop(held_b);
        assert_eq!(slots.in_use(), 0);
    }

    #[tokio::test]
    async fn rolling_reacquisition_cannot_bypass_four_waiting_jobs() {
        let slots = GlobalSlots::default();
        let _registrations = (1..=6)
            .map(|job| slots.register(job).unwrap())
            .collect::<Vec<_>>();
        let (_stop1_tx, mut stop1) = watch::channel(Stop::No);
        let (_stop2_tx, mut stop2) = watch::channel(Stop::No);
        let held1 = slots
            .acquire(1, "http://127.0.0.1:4101", &mut stop1)
            .await
            .unwrap();
        let held2 = slots
            .acquire(1, "http://127.0.0.1:4101", &mut stop1)
            .await
            .unwrap();
        let held3 = slots
            .acquire(2, "http://127.0.0.1:4101", &mut stop2)
            .await
            .unwrap();
        let held4 = slots
            .acquire(2, "http://127.0.0.1:4101", &mut stop2)
            .await
            .unwrap();

        let (granted_tx, mut granted_rx) = tokio::sync::mpsc::unbounded_channel();
        let rolling_slots = slots.clone();
        let (_rolling_stop_tx, mut rolling_stop) = watch::channel(Stop::No);
        let rolling_events = granted_tx.clone();
        let rolling = tokio::spawn(async move {
            for _ in 0..8 {
                let permit = rolling_slots
                    .acquire(1, "http://127.0.0.1:4101", &mut rolling_stop)
                    .await
                    .unwrap();
                let _ = rolling_events.send(1);
                drop(permit);
                tokio::task::yield_now().await;
            }
        });
        let mut waiters = Vec::new();
        let mut waiter_stop_senders = Vec::new();
        for job in 3..=6 {
            let slots = slots.clone();
            let events = granted_tx.clone();
            let (stop_tx, mut stop) = watch::channel(Stop::No);
            waiter_stop_senders.push(stop_tx);
            waiters.push(tokio::spawn(async move {
                let permit = slots
                    .acquire(job, "http://127.0.0.1:4101", &mut stop)
                    .await
                    .unwrap();
                let _ = events.send(job);
                drop(permit);
            }));
        }
        drop(granted_tx);
        for _ in 0..64 {
            if slots.0.state.lock().unwrap().waiters.len() == 5 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(slots.0.state.lock().unwrap().waiters.len(), 5);

        // One released slot lets the old rolling job reacquire once. Its next
        // request joins the tail, behind the four already eligible downloads.
        drop(held1);
        let mut grants = Vec::new();
        for _ in 0..5 {
            grants.push(granted_rx.recv().await.unwrap());
        }
        assert_eq!(grants, vec![1, 3, 4, 5, 6]);

        rolling.abort();
        let _ = rolling.await;
        for waiter in waiters {
            waiter.await.unwrap();
        }
        drop((held2, held3, held4));
        drop(waiter_stop_senders);
        assert_eq!(slots.in_use(), 0);
        assert!(slots.0.state.lock().unwrap().waiters.is_empty());
        assert_eq!(slots.0.state.lock().unwrap().registered.len(), 6);
    }

    #[tokio::test]
    async fn three_and_four_eligible_jobs_use_the_shared_budget_concurrently() {
        for job_count in [3u64, 4] {
            let slots = GlobalSlots::default();
            let _registrations = (1..=job_count)
                .map(|job| slots.register(job).unwrap())
                .collect::<Vec<_>>();
            let (granted_tx, mut granted_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut releases = Vec::new();
            let mut tasks = Vec::new();
            for job in 1..=job_count {
                let slots = slots.clone();
                let events = granted_tx.clone();
                let (release_tx, release_rx) = tokio::sync::oneshot::channel();
                releases.push(release_tx);
                let (_stop_tx, mut stop) = watch::channel(Stop::No);
                tasks.push(tokio::spawn(async move {
                    let permit = slots
                        .acquire(job, "http://127.0.0.1:4110", &mut stop)
                        .await
                        .unwrap();
                    let _ = events.send(job);
                    let _ = release_rx.await;
                    drop(permit);
                }));
            }
            drop(granted_tx);
            let mut grants = HashMap::<u64, usize>::new();
            for _ in 0..job_count {
                *grants.entry(granted_rx.recv().await.unwrap()).or_default() += 1;
            }
            assert_eq!(grants.len(), job_count as usize);
            let rates = (1..=job_count)
                .map(|job| *grants.get(&job).unwrap_or(&0) as f64)
                .collect::<Vec<_>>();
            let sum = rates.iter().sum::<f64>();
            let squares = rates.iter().map(|rate| rate * rate).sum::<f64>();
            let jain = sum * sum / (job_count as f64 * squares);
            assert!(jain >= 0.90, "permit-grant Jain fairness was {jain}");
            println!(
                "VEZRU_FAIRNESS jobs={job_count} metric=simultaneous_initial_permit_grants grants_per_job={rates:?} jain={jain:.6}"
            );
            assert_eq!(slots.in_use(), job_count as usize);
            for release in releases {
                let _ = release.send(());
            }
            for task in tasks {
                task.await.unwrap();
            }
            assert_eq!(slots.in_use(), 0);
            assert!(slots.0.state.lock().unwrap().active_by_job.is_empty());
        }
    }

    #[tokio::test]
    async fn late_arriving_job_receives_capacity_before_rolling_reacquisition() {
        let slots = GlobalSlots::default();
        let _first_registration = slots.register(1).unwrap();
        let mut stop1a = watch::channel(Stop::No).1;
        let mut stop1b = watch::channel(Stop::No).1;
        let held1 = slots
            .acquire(1, "http://127.0.0.1:4120", &mut stop1a)
            .await
            .unwrap();
        let held2 = slots
            .acquire(1, "http://127.0.0.1:4120", &mut stop1b)
            .await
            .unwrap();

        let _late_registration = slots.register(2).unwrap();
        let (granted_tx, mut granted_rx) = tokio::sync::mpsc::unbounded_channel();
        let rolling_slots = slots.clone();
        let rolling_events = granted_tx.clone();
        let (_rolling_stop_tx, mut rolling_stop) = watch::channel(Stop::No);
        let rolling = tokio::spawn(async move {
            let permit = rolling_slots
                .acquire(1, "http://127.0.0.1:4120", &mut rolling_stop)
                .await
                .unwrap();
            let _ = rolling_events.send((1, "rolling"));
            permit
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let late_slots = slots.clone();
        let late_events = granted_tx.clone();
        let (_late_stop_tx, mut late_stop) = watch::channel(Stop::No);
        let late = tokio::spawn(async move {
            let permit = late_slots
                .acquire(2, "http://127.0.0.1:4121", &mut late_stop)
                .await
                .unwrap();
            let _ = late_events.send((2, "late"));
            permit
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        drop(held1);
        let first = tokio::time::timeout(Duration::from_secs(1), granted_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, (2, "late"));
        println!(
            "VEZRU_LATE_ARRIVAL eligible_job=2 completed_request_opportunity=1 permit_granted_before_rolling_reacquisition=true"
        );

        drop(held2);
        drop(late.await.unwrap());
        drop(rolling.await.unwrap());
        assert_eq!(slots.in_use(), 0);
    }

    #[tokio::test]
    async fn job_limit_blocked_waiter_does_not_block_healthy_origin() {
        let slots = GlobalSlots::default();
        let _registrations = (1..=4)
            .map(|job| slots.register(job).unwrap())
            .collect::<Vec<_>>();
        let mut owner_stop_senders = Vec::new();
        let mut held = Vec::new();
        for (job, origin) in [
            (1, "http://127.0.0.1:4102"),
            (1, "http://127.0.0.1:4102"),
            (2, "http://127.0.0.1:4104"),
            (2, "http://127.0.0.1:4104"),
        ] {
            let (tx, mut stop) = watch::channel(Stop::No);
            held.push(slots.acquire(job, origin, &mut stop).await.unwrap());
            owner_stop_senders.push(tx);
        }
        let (granted_tx, mut granted_rx) = tokio::sync::mpsc::unbounded_channel();
        let blocked_slots = slots.clone();
        let (_blocked_stop_tx, mut blocked_stop) = watch::channel(Stop::No);
        let blocked = tokio::spawn(async move {
            let permit = blocked_slots
                .acquire(1, "http://127.0.0.1:4102", &mut blocked_stop)
                .await
                .unwrap();
            let _ = granted_tx.send(2);
            permit
        });
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        let healthy_slots = slots.clone();
        let (healthy_tx, mut healthy_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_healthy_stop_tx, mut healthy_stop) = watch::channel(Stop::No);
        let healthy = tokio::spawn(async move {
            let permit = healthy_slots
                .acquire(3, "http://127.0.0.1:4103", &mut healthy_stop)
                .await
                .unwrap();
            let _ = healthy_tx.send(3);
            permit
        });
        drop(held.pop());
        assert_eq!(healthy_rx.recv().await, Some(3));
        assert!(granted_rx.try_recv().is_err());
        drop(healthy.await.unwrap());
        drop(held);
        drop(blocked.await.unwrap());
        assert_eq!(slots.in_use(), 0);
        assert!(slots.0.state.lock().unwrap().active_by_origin.is_empty());
        drop(owner_stop_senders);
    }

    #[tokio::test]
    async fn coordinator_reclaims_completed_job_and_origin_state() {
        let slots = GlobalSlots::default();
        for job in 1..=1_000 {
            let registration = slots.register(job).unwrap();
            slots.publish_rate(job, 1_000_000.0);
            slots.record_useful(job, 4096);
            let (_stop_tx, mut stop) = watch::channel(Stop::No);
            let permit = slots
                .acquire(job, &format!("http://127.0.0.1:{}", 10000 + job), &mut stop)
                .await
                .unwrap();
            drop(permit);
            drop(registration);
        }
        let state = slots.0.state.lock().unwrap();
        assert!(state.registered.is_empty());
        assert!(state.registered_at.is_empty());
        assert!(state.waiters.is_empty());
        assert!(state.active_by_job.is_empty());
        assert!(state.active_by_origin.is_empty());
        assert!(state.rates.is_empty());
        assert!(state.useful_bytes.is_empty());
        assert_eq!(state.active, 0);
        assert!(state.probe_owners.is_empty());
        assert!(state.probe_baseline.is_none());
    }

    #[test]
    fn dropping_probe_owner_releases_probe_and_baseline_state() {
        let slots = GlobalSlots::default();
        let _registration = slots.register(1).unwrap();
        let probe = slots.begin_probe(1, 5.0).unwrap();
        assert_eq!(slots.0.state.lock().unwrap().probe_owners.len(), 1);
        drop(probe);
        let state = slots.0.state.lock().unwrap();
        assert!(state.probe_owners.is_empty());
        assert!(state.probe_baseline.is_none());
    }

    #[test]
    fn solo_job_probe_is_inconclusive_and_releases_global_probe_state() {
        let slots = GlobalSlots::default();
        let _registration = slots.register(1).unwrap();
        slots.record_useful(1, (8 * BLOCK) as u64);
        let probe = slots.begin_probe(1, 8.0).unwrap();

        // A single job's own rate variation cannot establish shared
        // saturation. Its per-job controller evaluates the probe instead.
        assert_eq!(probe.finish(5.0), ProbeOutcome::Inconclusive);
        let state = slots.0.state.lock().unwrap();
        assert!(state.probe_owners.is_empty());
        assert!(state.probe_baseline.is_none());
        assert!(state.registered.contains(&1));
    }

    #[test]
    fn sustained_flat_aggregate_after_an_early_gain_is_not_reaccepted() {
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 11.0, 6.0, 1.0),
            ProbeOutcome::Accepted
        );
        for _ in 0..4 {
            assert_eq!(
                evaluate_global_probe(11.0, 6.0, 11.0, 6.0, 1.0),
                ProbeOutcome::Marginal
            );
        }
    }

    #[tokio::test]
    async fn cancelled_capacity_waiter_is_removed_without_a_permit_leak() {
        let slots = GlobalSlots::default();
        let _first = slots.register(1).unwrap();
        let _second = slots.register(2).unwrap();
        let (_owner_tx, mut owner_stop) = watch::channel(Stop::No);
        let held_a = slots
            .acquire(1, "http://127.0.0.1:4300", &mut owner_stop)
            .await
            .unwrap();
        let held_b = slots
            .acquire(1, "http://127.0.0.1:4300", &mut owner_stop)
            .await
            .unwrap();
        let (cancel_tx, mut cancel_rx) = watch::channel(Stop::No);
        let waiting_slots = slots.clone();
        let waiter = tokio::spawn(async move {
            waiting_slots
                .acquire(1, "http://127.0.0.1:4300", &mut cancel_rx)
                .await
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        cancel_tx.send(Stop::Cancel).unwrap();
        assert!(matches!(waiter.await.unwrap(), Err(QueueError::Stopped)));
        drop(held_a);
        drop(held_b);
        assert_eq!(slots.in_use(), 0);
        assert!(slots.0.state.lock().unwrap().waiters.is_empty());
    }

    #[test]
    fn aggregate_probe_does_not_accept_individual_gain_that_only_steals_shared_capacity() {
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 10.0, 7.0, 1.0),
            ProbeOutcome::Marginal
        );
    }

    #[test]
    fn aggregate_probe_accepts_useful_independent_origin_gain() {
        assert_eq!(
            evaluate_global_probe(8.0, 4.0, 11.0, 6.0, 1.0),
            ProbeOutcome::Accepted
        );
    }

    #[test]
    fn overlapping_probe_cohort_does_not_accept_flat_aggregate_gain() {
        // Job A becomes faster, but the common aggregate interval stays flat.
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 10.0, 7.0, 1.0),
            ProbeOutcome::Marginal
        );
        // Job B also improves individually only by consuming A's former share.
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 10.0, 6.0, 1.0),
            ProbeOutcome::Marginal
        );
    }

    #[test]
    fn global_probe_marginal_dips_do_not_count_as_harmful() {
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 9.8, 4.95, 1.0),
            ProbeOutcome::Marginal
        );
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 9.4, 4.8, 1.0),
            ProbeOutcome::Rejected
        );
    }

    #[test]
    fn overlapping_probe_cohort_accepts_only_when_job_and_aggregate_improve() {
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 11.0, 6.0, 1.0),
            ProbeOutcome::Accepted
        );
        // Even if the cohort aggregate improves, a harmed owner does not claim
        // the gain produced by another job.
        assert_eq!(
            evaluate_global_probe(10.0, 5.0, 11.0, 4.7, 1.0),
            ProbeOutcome::Rejected
        );
    }

    #[test]
    fn overlapping_global_probes_share_one_attributable_cohort_baseline() {
        let slots = GlobalSlots::default();
        let _first = slots.register(1).unwrap();
        let _second = slots.register(2).unwrap();
        slots.publish_rate(1, 4.0);
        slots.publish_rate(2, 4.0);
        let first = slots.begin_probe(1, 4.0).unwrap();
        let second = slots.begin_probe(2, 4.0);
        assert!(
            second.is_some(),
            "the second job joins the aggregate cohort"
        );
        assert!(
            slots.begin_probe(1, 4.0).is_none(),
            "one job cannot join twice"
        );
        assert_eq!(slots.0.state.lock().unwrap().probe_owners.len(), 2);
        let second = second.unwrap();
        assert_eq!(first.baseline_total_rate, second.baseline_total_rate);
        assert_eq!(first.started_at, second.started_at);
        drop(first);
        drop(second);
        assert!(slots.0.state.lock().unwrap().probe_owners.is_empty());
    }

    #[test]
    fn global_probe_can_use_competing_job_progress_before_its_first_rate_publish() {
        let slots = GlobalSlots::default();
        let _first = slots.register(1).unwrap();
        let _second = slots.register(2).unwrap();
        slots.record_useful(2, (2 * BLOCK) as u64);
        {
            let mut state = slots.0.state.lock().unwrap();
            state
                .registered_at
                .insert(2, Instant::now() - Duration::from_millis(250));
        }
        let probe = slots
            .begin_probe(1, 8.0)
            .expect("peer progress is a usable baseline");
        assert!(probe.baseline_total_rate >= 8.0);
    }

    #[test]
    fn initial_peer_rate_estimate_requires_a_full_block_and_elapsed_time() {
        assert!(estimated_initial_rate((BLOCK - 1) as u64, Duration::from_secs(1)).is_none());
        assert!(estimated_initial_rate(BLOCK as u64, Duration::ZERO).is_none());
        assert_eq!(
            estimated_initial_rate((2 * BLOCK) as u64, Duration::from_secs(2)),
            Some(BLOCK as f64)
        );
    }

    #[test]
    fn active_job_set_change_makes_probe_inconclusive_and_releases_ownership() {
        let slots = GlobalSlots::default();
        let _first = slots.register(1).unwrap();
        let probe = slots.begin_probe(1, 5.0).unwrap();
        let second = slots.register(2).unwrap();
        assert_eq!(probe.finish(8.0), ProbeOutcome::Inconclusive);
        drop(second);
        slots.publish_rate(1, 5.0);
        assert!(slots.begin_probe(1, 5.0).is_some());
    }

    #[test]
    fn peer_completion_during_probe_invalidates_cohort_and_releases_owner() {
        let slots = GlobalSlots::default();
        let _first = slots.register(1).unwrap();
        let second = slots.register(2).unwrap();
        slots.publish_rate(1, 5.0);
        slots.publish_rate(2, 5.0);
        let probe = slots.begin_probe(1, 5.0).unwrap();
        drop(second);
        assert_eq!(probe.finish(8.0), ProbeOutcome::Inconclusive);
        assert!(slots.0.state.lock().unwrap().probe_owners.is_empty());
        assert!(slots.0.state.lock().unwrap().probe_baseline.is_none());
    }
}

#[cfg(test)]
mod storage_pressure_tests {
    use super::{BLOCK, StorageFeedback, StoragePressure};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn one_slow_checkpoint_does_not_create_sustained_pressure() {
        let feedback = StorageFeedback::default();
        feedback.observe_checkpoint(Duration::from_millis(300), Duration::from_millis(300));
        for index in 1..=5 {
            feedback.observe_checkpoint(
                Duration::from_millis(300 + index * 100),
                Duration::from_millis(5),
            );
        }
        assert_eq!(feedback.pressure(), StoragePressure::Healthy);
    }

    #[test]
    fn sustained_moderate_pressure_is_detected_and_clears_after_hysteresis() {
        let feedback = StorageFeedback::default();
        for index in 0..4 {
            feedback.observe_checkpoint(
                Duration::from_millis(index * 150),
                Duration::from_millis(120),
            );
        }
        assert_eq!(feedback.pressure(), StoragePressure::Moderate);
        for index in 0..4 {
            feedback.observe_checkpoint(
                Duration::from_millis(600 + index * 50),
                Duration::from_millis(10),
            );
            assert_eq!(feedback.pressure(), StoragePressure::Moderate);
        }
        feedback.observe_checkpoint(Duration::from_millis(800), Duration::from_millis(10));
        assert_eq!(feedback.pressure(), StoragePressure::Healthy);
    }

    #[test]
    fn severe_pressure_is_detected_and_history_remains_bounded() {
        let feedback = StorageFeedback::default();
        for index in 0..3 {
            feedback.observe_checkpoint(
                Duration::from_millis(index * 350),
                Duration::from_millis(350),
            );
        }
        assert_eq!(feedback.pressure(), StoragePressure::Severe);
        assert_eq!(
            feedback
                .samples
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len(),
            3
        );
        for index in 3..23 {
            feedback.observe_checkpoint(
                Duration::from_millis(index * 350),
                Duration::from_millis(350),
            );
        }
        assert_eq!(
            feedback
                .samples
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len(),
            5
        );
    }

    #[test]
    fn intermittent_writer_delays_do_not_latch_pressure_but_sustained_delays_do() {
        let feedback = StorageFeedback::default();
        for (at, latency) in [
            (0, 120),
            (200, 120),
            (400, 10),
            (600, 10),
            (800, 10),
            (1_000, 10),
            (1_200, 10),
        ] {
            feedback.observe_checkpoint(Duration::from_millis(at), Duration::from_millis(latency));
        }
        assert_eq!(feedback.pressure(), StoragePressure::Healthy);
        for (at, latency) in [(1_400, 120), (1_600, 120), (1_800, 120), (2_000, 120)] {
            feedback.observe_checkpoint(Duration::from_millis(at), Duration::from_millis(latency));
        }
        assert_eq!(feedback.pressure(), StoragePressure::Moderate);
    }

    #[test]
    fn worsening_writer_capacity_escalates_moderate_pressure_to_severe() {
        let feedback = StorageFeedback::default();
        for at in [0, 150, 300, 450] {
            feedback.observe_checkpoint(Duration::from_millis(at), Duration::from_millis(120));
        }
        assert_eq!(feedback.pressure(), StoragePressure::Moderate);
        for at in [500, 800, 1_100] {
            feedback.observe_checkpoint(Duration::from_millis(at), Duration::from_millis(350));
        }
        assert_eq!(feedback.pressure(), StoragePressure::Severe);
    }

    #[test]
    fn network_buffer_ownership_is_bounded_and_released_on_drop() {
        let feedback = Arc::new(StorageFeedback::default());
        let guards: Vec<_> = (0..4).map(|_| feedback.track_buffer()).collect();
        assert_eq!(
            feedback
                .active_buffer_bytes
                .load(std::sync::atomic::Ordering::Acquire),
            (4 * BLOCK) as u64
        );
        drop(guards);
        assert_eq!(feedback.pending_bytes(), 0);
        assert_eq!(
            feedback
                .active_buffer_bytes
                .load(std::sync::atomic::Ordering::Acquire),
            0
        );
        let pending = feedback.track_pending(BLOCK as u64);
        assert_eq!(feedback.pending_bytes(), BLOCK as u64);
        drop(pending);
        assert_eq!(feedback.pending_bytes(), 0);
    }
}
