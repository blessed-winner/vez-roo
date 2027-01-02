use super::*;
use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const TOTAL: usize = 10 * transfer::BLOCK;
const CUT: usize = 7 * transfer::BLOCK;
const ADAPTIVE_TOTAL: usize = 40 * transfer::BLOCK;
const ADAPTIVE_WINDOW: u64 = (transfer::BLOCK * 8) as u64;
const ADAPTIVE_INTERRUPTED_DURABLE: u64 = (transfer::BLOCK * 12) as u64;
static STORAGE_FAULT_TEST_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn accounting_job() -> Job {
    Job {
        id: 7,
        state: State::Queued,
        root: std::env::temp_dir(),
        root_id: "0123456789abcdef".into(),
        stage: ".vezru-queue-accounting".into(),
        stage_id: "fedcba9876543210".into(),
        secret: Vec::new(),
        origin: String::new(),
        resource: String::new(),
        etag: String::new(),
        total: None,
        expected: String::new(),
        blocks: Coverage::default(),
        name: "accounting.bin".into(),
        attempts: 0,
        generation: 0,
        created: 0,
        updated: 0,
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
        stage_root: None,
        migration_root: None,
        link_requires_restart: false,
        work: WorkMetrics::default(),
        network: Network::Local,
        failure: None,
        received: 0,
        duplicate_bytes: 0,
        network_received_bytes: 0,
        retried_bytes: 0,
        discarded_bytes: 0,
        retry_pending_bytes: 0,
        live_rate: 0.0,
        requested_name: "accounting.bin".into(),
        display_host: String::new(),
    }
}

async fn storage_fault_test_guard() -> tokio::sync::MutexGuard<'static, ()> {
    STORAGE_FAULT_TEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

#[derive(Clone, Copy)]
enum Server {
    Stable,
    CompleteResponse,
    Changed,
    IgnoresRange,
    InvalidRange,
    WeakEtag,
    UnknownLength,
}

struct Fixture {
    url: String,
    expected: Vec<u8>,
    ranges: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(mode: Server) -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/queue.bin?private=never-persist-plain",
        listener.local_addr().unwrap()
    );
    let expected = (0..TOTAL)
        .map(|i| ((i + usize::from(matches!(mode, Server::Changed))) % 251) as u8)
        .collect();
    let ranges = Arc::new(AtomicUsize::new(0));
    let range_bytes = ranges.clone();
    let task = tokio::spawn(async move {
        let mut requests = 0;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            let request = std::str::from_utf8(&buffer[..count]).unwrap();
            let range = request
                .lines()
                .map(str::to_ascii_lowercase)
                .find_map(|line| {
                    line.strip_prefix("range: bytes=").and_then(|value| {
                        let (start, end) = value.split_once('-')?;
                        Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()))
                    })
                });
            if let Some((offset, _)) = range {
                range_bytes.store(offset, Ordering::SeqCst);
                let replacement_link = request.to_ascii_lowercase().contains("/replacement.bin");
                let expects_validator = offset > 0 && !replacement_link;
                assert_eq!(
                    request
                        .to_ascii_lowercase()
                        .contains("if-range: \"original\""),
                    expects_validator,
                    "old validator must not be sent to a replacement URL"
                );
            }
            let version = usize::from(requests > 0 && matches!(mode, Server::Changed));
            let tag = if matches!(mode, Server::WeakEtag) {
                "W/\"weak\""
            } else if version == 0 {
                "\"original\""
            } else {
                "\"new\""
            };
            let start = match (mode, range) {
                (Server::Stable, Some((offset, _))) => offset,
                (Server::InvalidRange, Some((offset, _))) => offset + 1,
                _ => 0,
            };
            let response_end = if start > 0 || matches!(mode, Server::WeakEtag) && range.is_some() {
                range.and_then(|(_, end)| end).unwrap_or(TOTAL - 1)
            } else {
                TOTAL - 1
            };
            let ranged = matches!(mode, Server::WeakEtag) && range.is_some();
            let (status, content_range) = if start == 0 && !ranged {
                ("200 OK", String::new())
            } else {
                (
                    "206 Partial Content",
                    format!("Content-Range: bytes {start}-{response_end}/{TOTAL}\r\n"),
                )
            };
            let (body_end, response_length) = if start > 0 || ranged {
                (response_end + 1, response_end + 1 - start)
            } else {
                let body_end = if matches!(mode, Server::CompleteResponse) || requests > 0 {
                    TOTAL
                } else {
                    CUT
                };
                (body_end, TOTAL)
            };
            requests += 1;
            let framing = if matches!(mode, Server::UnknownLength) {
                String::new()
            } else {
                format!("Content-Length: {response_length}\r\n")
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{framing}{content_range}ETag: {tag}\r\nConnection: close\r\n\r\n"
            );
            let body = (start..body_end)
                .map(|i| ((i + version) % 251) as u8)
                .collect::<Vec<_>>();
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.write_all(&body).await;
        }
    });
    Fixture {
        url,
        expected,
        ranges,
        task,
    }
}

#[tokio::test]
async fn weak_validator_probe_is_closed_without_consuming_unusable_range() {
    let temporary = tempfile::tempdir().unwrap();
    let fixture = fixture(Server::WeakEtag).await;
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    let destination = temporary.path().join("files");
    let id = queue.add(&fixture.url, &destination, None).unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.duplicate_bytes, 0);
    assert_eq!(
        fs::read(report.saved_path.unwrap()).unwrap(),
        fixture.expected
    );
}

#[tokio::test]
async fn explicit_payload_budget_rejects_oversized_response_before_writing_it() {
    let temporary = tempfile::tempdir().unwrap();
    let fixture = fixture(Server::CompleteResponse).await;
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    queue.set_performance_options(
        PerformanceOptions::default().with_max_payload_bytes(Some(1024 * 1024)),
    );
    let id = queue.add(&fixture.url, &destination, None).unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Attention, "{report:?}");
    assert!(!destination.join("queue.bin").exists());
    assert_eq!(report.durable_bytes, 0);
    assert!(report.reason.contains("budget"), "{report:?}");
    assert!(
        !report
            .available_actions
            .iter()
            .any(|action| matches!(action, Action::Retry | Action::Resume | Action::Restart))
    );
}

#[tokio::test]
async fn explicit_payload_budget_allows_exact_complete_payload() {
    let temporary = tempfile::tempdir().unwrap();
    let fixture = fixture(Server::CompleteResponse).await;
    let expected = hex::encode(Sha256::digest(&fixture.expected));
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    queue.set_performance_options(
        PerformanceOptions::default().with_max_payload_bytes(Some(TOTAL as u64)),
    );
    let id = queue
        .add(&fixture.url, &destination, Some(&expected))
        .unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.durable_bytes, TOTAL as u64);
    assert_eq!(report.sha256.as_deref(), Some(expected.as_str()));
    assert_eq!(
        fs::metadata(report.saved_path.unwrap()).unwrap().len(),
        TOTAL as u64
    );
}

#[tokio::test]
async fn unknown_length_payload_budget_stops_without_publishing_over_limit_data() {
    let temporary = tempfile::tempdir().unwrap();
    let fixture = fixture(Server::UnknownLength).await;
    let expected = hex::encode(Sha256::digest(&fixture.expected));
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    let budget = 1024 * 1024;
    queue.set_performance_options(
        PerformanceOptions::default().with_max_payload_bytes(Some(budget)),
    );
    let id = queue
        .add(&fixture.url, &destination, Some(&expected))
        .unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Attention, "{report:?}");
    assert!(report.durable_bytes <= budget, "{report:?}");
    assert!(!destination.join("queue.bin").exists());
}

#[test]
fn duplicate_payload_counter_round_trips_and_older_records_default_to_zero() {
    let mut job = accounting_job();
    job.duplicate_bytes = 8 * 1024 * 1024;
    job.network_received_bytes = 19 * 1024 * 1024;
    job.retried_bytes = 2 * 1024 * 1024;
    job.discarded_bytes = 3 * 1024 * 1024;
    job.retry_pending_bytes = 1024 * 1024;
    assert_eq!(
        Job::decode(&job.encode()).unwrap().network_received_bytes,
        job.network_received_bytes
    );

    let mut fields = job
        .encode()
        .split('.')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    fields.truncate(38);
    fields[0] = hex::encode("6");
    let migrated = Job::decode(&fields.join(".")).unwrap();
    assert_eq!(migrated.duplicate_bytes, job.duplicate_bytes);
    assert_eq!(migrated.network_received_bytes, 0);
    assert_eq!(migrated.retried_bytes, 0);
    assert_eq!(migrated.discarded_bytes, 0);
    assert_eq!(migrated.retry_pending_bytes, 0);
}

#[test]
fn payload_accounting_tracks_received_discarded_and_recovered_retry_bytes() {
    let mut job = accounting_job();
    transfer::finish_payload_attempt(&mut job, 12, 0, false);
    assert_eq!(job.network_received_bytes, 12);
    assert_eq!(job.discarded_bytes, 0);

    transfer::finish_payload_attempt(&mut job, 20, 0, false);
    assert_eq!(job.network_received_bytes, 32);
    assert_eq!(job.discarded_bytes, 0);

    let mut failed = accounting_job();
    transfer::finish_payload_attempt(&mut failed, 12, 0, true);
    assert_eq!(failed.network_received_bytes, 12);
    assert_eq!(failed.discarded_bytes, 12);
    assert_eq!(failed.retry_pending_bytes, 12);
    transfer::record_retried_durable(&mut failed, 8);
    assert_eq!(failed.retried_bytes, 8);
    assert_eq!(failed.retry_pending_bytes, 4);
    assert_eq!(
        Job::decode(&failed.encode()).unwrap().retried_bytes,
        failed.retried_bytes
    );
}

struct RangeFixture {
    url: String,
    expected: Vec<u8>,
    ranges: Arc<Mutex<Vec<(u64, u64)>>>,
    cut_remaining: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RangeFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn range_fixture(cut_once: bool) -> RangeFixture {
    range_fixture_with_size(cut_once, ADAPTIVE_TOTAL).await
}

async fn range_fixture_with_size(cut_once: bool, total: usize) -> RangeFixture {
    range_fixture_with_size_and_response_rate(cut_once, total, None).await
}

async fn range_fixture_with_size_and_response_rate(
    cut_once: bool,
    total: usize,
    response_rate_bytes_per_second: Option<u64>,
) -> RangeFixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/adaptive.bin", listener.local_addr().unwrap());
    let expected: Vec<_> = (0..total).map(|index| (index % 251) as u8).collect();
    let payload = Arc::new(expected.clone());
    let ranges = Arc::new(Mutex::new(Vec::new()));
    let recorded = ranges.clone();
    let cut_remaining = Arc::new(AtomicUsize::new(usize::from(cut_once)));
    let cut = cut_remaining.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let payload = payload.clone();
            let recorded = recorded.clone();
            let cut = cut.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                let Ok(count) = socket.read(&mut buffer).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buffer[..count]).to_ascii_lowercase();
                let Some(range) = request
                    .lines()
                    .find_map(|line| line.strip_prefix("range: bytes="))
                else {
                    return;
                };
                let Some((start, end)) = range.split_once('-') else {
                    return;
                };
                let Ok(start) = start.parse::<u64>() else {
                    return;
                };
                let Ok(mut end) = end.parse::<u64>() else {
                    return;
                };
                if start >= payload.len() as u64 {
                    return;
                }
                end = end.min(payload.len() as u64 - 1);
                if start > 0 && !request.contains("if-range: \"stable\"") {
                    return;
                }
                recorded.lock().unwrap().push((start, end));
                let length = end - start + 1;
                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {length}\r\nContent-Range: bytes {start}-{end}/{}\r\nETag: \"stable\"\r\nAccept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                if socket.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                let should_cut = start == ADAPTIVE_WINDOW
                    && cut
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                            if value > 0 { Some(value - 1) } else { None }
                        })
                        .is_ok();
                if should_cut {
                    // Let the preceding range reach its durable checkpoints
                    // before cutting this later range. Under a loaded Debug
                    // workspace test run, 500 ms was not a stable barrier.
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let partial = (length / 2) as usize;
                    let _ = socket
                        .write_all(&payload[start as usize..start as usize + partial])
                        .await;
                    return;
                }
                let body = &payload[start as usize..=end as usize];
                if let Some(rate) = response_rate_bytes_per_second {
                    // Keep the controlled response limit independent for each
                    // response so parallel ranges have a repeatable, real
                    // throughput benefit after storage recovers.
                    for chunk in body.chunks(128 * 1024) {
                        if socket.write_all(chunk).await.is_err() {
                            return;
                        }
                        let delay = Duration::from_secs_f64(chunk.len() as f64 / rate as f64);
                        tokio::time::sleep(delay).await;
                    }
                } else {
                    let _ = socket.write_all(body).await;
                }
            });
        }
    });
    RangeFixture {
        url,
        expected,
        ranges,
        cut_remaining,
        task,
    }
}

async fn run_once(queue: &mut Queue) {
    let (_, controls) = mpsc::channel(1);
    tokio::time::timeout(Duration::from_secs(20), queue.run(true, controls))
        .await
        .unwrap()
        .unwrap();
}

async fn run_adaptive_once(queue: &mut Queue) {
    let (_, controls) = mpsc::channel(1);
    tokio::time::timeout(Duration::from_secs(90), queue.run(true, controls))
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn stale_worker_generation_cannot_finish_or_publish_a_newer_job() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    let id = queue
        .add("http://127.0.0.1:1/stale.bin", &destination, None)
        .unwrap();
    let stale_generation = queue.jobs[&id].generation;
    let mut current = queue.jobs[&id].clone();
    current.generation = stale_generation.checked_add(1).unwrap();
    current.state = State::Queued;
    queue.store(current.clone()).unwrap();

    queue
        .finish(
            id,
            stale_generation,
            transfer::Outcome::Published(WorkMetrics::default()),
            transfer::PayloadAccounting::default(),
            false,
            &Cooldowns::default(),
        )
        .unwrap();

    let after = queue.jobs.get(&id).unwrap();
    assert_eq!(after.generation, current.generation);
    assert_eq!(after.state, State::Queued);
    assert_eq!(after.coverage(), 0);
    assert_eq!(queue.report(id).unwrap().state, State::Queued);
}

#[tokio::test]
async fn resume_and_refetch_match_hashes_after_reopen() {
    for mode in [
        Server::Stable,
        Server::Changed,
        Server::IgnoresRange,
        Server::InvalidRange,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let dest = temp.path().join("download");
        let server = fixture(mode).await;
        let digest = hex::encode(Sha256::digest(&server.expected));
        let mut queue = Queue::open(&state).unwrap();
        let id = queue.add(&server.url, &dest, Some(&digest)).unwrap();
        assert_eq!(queue.add(&server.url, &dest, Some(&digest)).unwrap(), id);
        assert!(matches!(Queue::open(&state), Err(QueueError::Owned)));
        run_once(&mut queue).await;
        let report = queue.reports().pop().unwrap();
        assert_eq!(report.state, State::Attention, "{report:?}");
        assert_eq!(report.durable_bytes, CUT as u64, "{report:?}");
        assert!(!dest.join("queue.bin").exists());
        let db = fs::read(state.join("queue.sqlite3")).unwrap();
        assert!(
            !db.windows(b"never-persist-plain".len())
                .any(|window| window == b"never-persist-plain")
        );
        let encoded_url = hex::encode(&server.url);
        assert!(
            !db.windows(encoded_url.len())
                .any(|window| window == encoded_url.as_bytes())
        );

        drop(queue);
        let mut queue = Queue::open(&state).unwrap();
        queue.action(id, Action::Resume).unwrap();
        queue.action(id, Action::Resume).unwrap();
        run_once(&mut queue).await;
        let report = queue.reports().pop().unwrap();
        assert_eq!(report.state, State::Complete, "{report:?}");
        let reuse = if matches!(mode, Server::Stable) {
            CUT
        } else {
            0
        };
        assert_eq!(report.reused_bytes, reuse as u64);
        assert_eq!(report.fetched_bytes, (TOTAL - reuse) as u64);
        assert_eq!(server.ranges.load(Ordering::SeqCst), CUT);
        assert_eq!(report.sha256.as_deref(), Some(digest.as_str()));
        let saved = report.saved_path.unwrap();
        assert_eq!(fs::read(&saved).unwrap(), server.expected);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
        assert!(queue.jobs.get(&id).unwrap().secret.is_empty());
        queue.clear_history().unwrap();
        assert!(queue.reports().is_empty());
        assert_eq!(fs::read(saved).unwrap(), server.expected);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_ranges_verify_and_publish_one_staged_payload() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("downloads");
    let fixture = range_fixture(false).await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let mut queue = Queue::open(&state).unwrap();
    queue.set_performance_options(PerformanceOptions::default().with_transfer_mode(true, false));
    let id = queue
        .add_with_network(
            &fixture.url,
            &destination,
            Some(&expected_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();
    run_adaptive_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.durable_bytes, ADAPTIVE_TOTAL as u64);
    assert_eq!(report.fetched_bytes, ADAPTIVE_TOTAL as u64);
    assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
    let saved = report.saved_path.unwrap();
    assert_eq!(fs::read(saved).unwrap(), fixture.expected);
    let mut ranges = fixture.ranges.lock().unwrap().clone();
    ranges.sort_unstable();
    assert_eq!(ranges.len(), 5);
    let mut cursor = 0;
    for (start, end) in ranges {
        assert_eq!(start, cursor, "range gap or overlap at {cursor}");
        cursor = end + 1;
    }
    assert_eq!(cursor, ADAPTIVE_TOTAL as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_small_file_uses_initial_range_without_range_scheduler() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("downloads");
    let total = 3 * transfer::BLOCK;
    let fixture = range_fixture_with_size(false, total).await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let mut queue = Queue::open(&state).unwrap();
    queue.set_performance_options(PerformanceOptions::default().with_transfer_mode(true, false));
    let id = queue
        .add_with_network(
            &fixture.url,
            &destination,
            Some(&expected_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();

    run_adaptive_once(&mut queue).await;

    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.fetched_bytes, total as u64);
    assert_eq!(report.durable_bytes, total as u64);
    assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
    let saved = report.saved_path.unwrap();
    assert_eq!(fs::read(saved).unwrap(), fixture.expected);
    assert_eq!(*fixture.ranges.lock().unwrap(), vec![(0, total as u64 - 1)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_queue_handles_parallel_small_and_safe_serial_fallback_jobs_together() {
    let temporary = tempfile::tempdir().unwrap();
    let large = range_fixture_with_size(false, 16 * transfer::BLOCK).await;
    let weak = fixture(Server::WeakEtag).await;
    let small = range_fixture_with_size(false, 3 * transfer::BLOCK).await;
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    let specifications = [
        ("large", &large.url, &large.expected),
        ("weak", &weak.url, &weak.expected),
        ("small", &small.url, &small.expected),
    ];
    let mut ids = Vec::new();
    for (name, url, expected) in specifications {
        let destination = temporary.path().join(name);
        let digest = hex::encode(Sha256::digest(expected));
        ids.push((
            name,
            queue.add(url, &destination, Some(&digest)).unwrap(),
            digest,
        ));
    }
    run_adaptive_once(&mut queue).await;
    for (name, id, expected) in &ids {
        let report = queue.report(*id).unwrap();
        assert_eq!(report.state, State::Complete, "{name}: {report:?}");
        assert_eq!(report.sha256.as_deref(), Some(expected.as_str()));
        assert_eq!(
            fs::read(report.saved_path.unwrap()).unwrap(),
            match *name {
                "large" => large.expected.as_slice(),
                "weak" => weak.expected.as_slice(),
                "small" => small.expected.as_slice(),
                _ => unreachable!(),
            }
        );
    }
    assert!(
        large.ranges.lock().unwrap().len() > 1,
        "large job did not use rolling ranges"
    );
    assert_eq!(
        small.ranges.lock().unwrap().len(),
        1,
        "small job should remain single-range"
    );
    println!(
        "VEZRU_MIXED_EFFECTIVE large=parallel weak_validator=safe_fallback small=single_range hashes_verified=true"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn healthy_storage_keeps_early_acceleration_without_false_pressure() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let fixture = range_fixture(false).await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let fault = Arc::new(transfer::StorageTestFault::new(
        Duration::ZERO,
        Duration::ZERO,
        usize::MAX,
    ));
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    queue.storage_test_fault = Some(fault.clone());
    let id = queue
        .add_with_network(
            &fixture.url,
            &temporary.path().join("files"),
            Some(&expected_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();

    run_adaptive_once(&mut queue).await;

    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
    assert!(fixture.ranges.lock().unwrap().len() > 1);
    assert!(
        fault
            .recorded_pressure_levels()
            .iter()
            .all(|level| *level == 0)
    );
    assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
    assert!(fault.peak_buffer_bytes() <= (4 * transfer::BLOCK) as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heterogeneous_queued_sizes_all_progress_and_verify_independently() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    let mut cases = Vec::new();
    for (index, mib) in [256usize, 32, 5, 1].into_iter().enumerate() {
        let fixture = range_fixture_with_size(false, mib * transfer::BLOCK).await;
        let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
        let id = queue
            .add_with_network(
                &fixture.url,
                &temporary.path().join(format!("files-{index}")),
                Some(&expected_hash),
                Network::Fixture,
                Submission::default(),
            )
            .unwrap();
        cases.push((mib, id, expected_hash, fixture));
    }

    run_adaptive_once(&mut queue).await;

    for (mib, id, expected_hash, fixture) in &cases {
        let report = queue.report(*id).unwrap();
        assert_eq!(report.state, State::Complete, "{report:?}");
        assert_eq!(report.fetched_bytes, (*mib * transfer::BLOCK) as u64);
        let saved = report.saved_path.unwrap();
        let actual = hex::encode(Sha256::digest(fs::read(saved).unwrap()));
        assert_eq!(actual, *expected_hash);
        println!(
            "VEZRU_HETEROGENEOUS size_mib={mib} request_count={} sha256_verified=true",
            fixture.ranges.lock().unwrap().len()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_storage_pressure_is_bounded_suppresses_work_and_recovers() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let destination = temporary.path().join("files");
    // Keep substantial useful work after the injected 32-operation pressure
    // period so recovery can be followed by a meaningful fresh probe.
    let fixture = range_fixture_with_size_and_response_rate(
        false,
        128 * transfer::BLOCK,
        Some(8 * 1024 * 1024),
    )
    .await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let fault = Arc::new(transfer::StorageTestFault::new(
        Duration::ZERO,
        Duration::from_millis(150),
        16,
    ));
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    queue.storage_test_fault = Some(fault.clone());
    let id = queue
        .add_with_network(
            &fixture.url,
            &destination,
            Some(&expected_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();

    run_adaptive_once(&mut queue).await;

    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
    assert_eq!(
        fs::read(report.saved_path.unwrap()).unwrap(),
        fixture.expected
    );
    assert!(fault.recorded_pressure_levels().contains(&1));
    let decisions = fault.recorded_controller_events();
    assert!(
        decisions.contains(&"StoragePressureDetected"),
        "{decisions:?}"
    );
    assert!(
        decisions.contains(&"StorageRecoveryDetected"),
        "{decisions:?}"
    );
    assert!(
        decisions.iter().any(|event| {
            matches!(
                *event,
                "AccelerationSuppressed" | "ConcurrencyReducedForStorage"
            )
        }),
        "{decisions:?}"
    );
    let recovered = decisions
        .iter()
        .position(|event| *event == "StorageRecoveryDetected");
    let confirmed = decisions
        .iter()
        .rposition(|event| *event == "StorageAccelerationConfirmed");
    assert!(recovered.is_some(), "{decisions:?}");
    // The controller's observed Healthy transition is the authoritative
    // recovery signal. Checkpoint pressure samples are emitted only on a
    // worker-side level transition and can miss the final healthy observation
    // when the queue reaches publication before another checkpoint sample.
    assert!(
        recovered
            .zip(confirmed)
            .is_some_and(|(recovered, confirmed)| recovered < confirmed),
        "storage recovery did not produce a later improving rate sample: {decisions:?}"
    );
    // `StorageAccelerationConfirmed` is emitted only after a fresh two-rate
    // sample improves while storage is healthy. A global cohort acceptance is
    // only available when this job has competing peers; this single-job test
    // verifies the locally attributable recovery path.
    assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
    assert!(fault.peak_buffer_bytes() <= (4 * transfer::BLOCK) as u64);
    println!("{}", fault.controller_timeline().join("\n"));
}

#[tokio::test(flavor = "current_thread")]
async fn gated_writer_stall_keeps_payload_bounded_and_drains_after_release() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let _storage_guard = storage_fault_test_guard().await;
            let temporary = tempfile::tempdir().unwrap();
            let destination = temporary.path().join("files");
            let fixture = range_fixture(false).await;
            let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
            let fault = Arc::new(transfer::StorageTestFault::gated());
            let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
            queue.set_transfer_mode(true, false);
            queue.storage_test_fault = Some(fault.clone());
            let id = queue
                .add_with_network(
                    &fixture.url,
                    &destination,
                    Some(&expected_hash),
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap();

            let run = tokio::task::spawn_local(async move {
                run_adaptive_once(&mut queue).await;
                queue
            });
            tokio::time::timeout(Duration::from_secs(5), fault.wait_for_gate_entry())
                .await
                .expect("writer never reached the controlled stall");
            tokio::task::yield_now().await;
            assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
            assert!(fault.peak_buffer_bytes() <= (4 * transfer::BLOCK) as u64);
            fault.release_gate();

            let queue = tokio::time::timeout(Duration::from_secs(30), run)
                .await
                .expect("writer did not drain after release")
                .unwrap();
            let report = queue.report(id).unwrap();
            assert_eq!(report.state, State::Complete, "{report:?}");
            assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
            assert_eq!(
                fs::read(report.saved_path.unwrap()).unwrap(),
                fixture.expected
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn pause_during_sustained_storage_pressure_resumes_safely() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let _storage_guard = storage_fault_test_guard().await;
            let temporary = tempfile::tempdir().unwrap();
            let fixture = range_fixture_with_size(false, 64 * transfer::BLOCK).await;
            let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
            let fault = Arc::new(
                transfer::StorageTestFault::new(Duration::from_millis(150), Duration::ZERO, 64)
                    .gated_after_operations(12),
            );
            let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
            queue.set_transfer_mode(true, false);
            queue.storage_test_fault = Some(fault.clone());
            let id = queue
                .add_with_network(
                    &fixture.url,
                    &temporary.path().join("files"),
                    Some(&expected_hash),
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap();
            let (commands, controls) = mpsc::channel(8);
            let run = tokio::task::spawn_local(async move {
                queue.run(true, controls).await.unwrap();
                queue
            });
            tokio::time::timeout(Duration::from_secs(20), fault.wait_for_gate_entry())
                .await
                .expect("writer did not enter the post-pressure gate");
            assert!(fault.recorded_pressure_levels().contains(&1));
            assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
            commands.send((id, Action::Pause)).await.unwrap();
            let mut queue = tokio::time::timeout(Duration::from_secs(10), run)
                .await
                .expect("pause did not drain or abort the gated work")
                .unwrap();
            assert_eq!(queue.report(id).unwrap().state, State::Paused);
            assert!(!temporary.path().join("files/adaptive.bin").exists());
            fault.release_gate();
            queue.storage_test_fault = None;
            queue.action(id, Action::Resume).unwrap();
            run_adaptive_once(&mut queue).await;
            let report = queue.report(id).unwrap();
            assert_eq!(report.state, State::Complete, "{report:?}");
            assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
            assert_eq!(
                fs::read(report.saved_path.unwrap()).unwrap(),
                fixture.expected
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn cancellation_during_sustained_storage_pressure_releases_work() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let _storage_guard = storage_fault_test_guard().await;
            let temporary = tempfile::tempdir().unwrap();
            let fixture = range_fixture_with_size(false, 64 * transfer::BLOCK).await;
            let fault = Arc::new(
                transfer::StorageTestFault::new(Duration::from_millis(150), Duration::ZERO, 64)
                    .gated_after_operations(12),
            );
            let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
            queue.set_transfer_mode(true, false);
            queue.storage_test_fault = Some(fault.clone());
            let id = queue
                .add_with_network(
                    &fixture.url,
                    &temporary.path().join("files"),
                    None,
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap();
            let (commands, controls) = mpsc::channel(8);
            let run = tokio::task::spawn_local(async move {
                queue.run(true, controls).await.unwrap();
                queue
            });
            tokio::time::timeout(Duration::from_secs(20), fault.wait_for_gate_entry())
                .await
                .expect("writer did not enter the post-pressure gate");
            assert!(fault.recorded_pressure_levels().contains(&1));
            commands.send((id, Action::Cancel)).await.unwrap();
            let queue = tokio::time::timeout(Duration::from_secs(10), run)
                .await
                .expect("cancellation did not release the gated worker")
                .unwrap();
            assert_eq!(queue.report(id).unwrap().state, State::Canceled);
            assert!(!temporary.path().join("files/adaptive.bin").exists());
            assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
            println!("VEZRU_CANCEL_DURING_PRESSURE canceled=true published=false");
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn storage_pressure_runner_abort_reopens_from_durable_state() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let _storage_guard = storage_fault_test_guard().await;
            let temporary = tempfile::tempdir().unwrap();
            let state = temporary.path().join("state");
            let destination = temporary.path().join("files");
            let fixture = range_fixture_with_size(false, 64 * transfer::BLOCK).await;
            let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
            let fault = Arc::new(
                transfer::StorageTestFault::new(Duration::from_millis(150), Duration::ZERO, 64)
                    .gated_after_operations(12),
            );
            let mut queue = Queue::open(&state).unwrap();
            queue.set_transfer_mode(true, false);
            queue.storage_test_fault = Some(fault.clone());
            let id = queue
                .add_with_network(
                    &fixture.url,
                    &destination,
                    Some(&expected_hash),
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap();
            let (_commands, controls) = mpsc::channel(8);
            let run = tokio::task::spawn_local(async move {
                queue.run(true, controls).await.unwrap();
                queue
            });
            tokio::time::timeout(Duration::from_secs(20), fault.wait_for_gate_entry())
                .await
                .expect("writer did not enter the post-pressure gate");
            assert!(fault.recorded_pressure_levels().contains(&1));
            run.abort();
            assert!(matches!(run.await, Err(error) if error.is_cancelled()));
            fault.release_gate();

            let mut recovered = Queue::open(&state).unwrap();
            let interrupted = recovered.report(id).unwrap();
            assert_ne!(interrupted.state, State::Complete, "{interrupted:?}");
            assert!(!destination.join("adaptive.bin").exists());
            assert!(interrupted.durable_bytes <= fixture.expected.len() as u64);
            recovered.storage_test_fault = None;
            recovered.action(id, Action::Resume).unwrap();
            run_adaptive_once(&mut recovered).await;
            let report = recovered.report(id).unwrap();
            assert_eq!(report.state, State::Complete, "{report:?}");
            assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
            assert_eq!(
                fs::read(report.saved_path.unwrap()).unwrap(),
                fixture.expected
            );
            println!(
                "VEZRU_PRESSURE_RECOVERY durable_before_restart={} final_sha256_verified=true",
                interrupted.durable_bytes
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn multiple_active_jobs_abort_reopen_without_stale_workers_or_permits() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let _storage_guard = storage_fault_test_guard().await;
            let temporary = tempfile::tempdir().unwrap();
            let state = temporary.path().join("state");
            let destination = temporary.path().join("files");
            let first = range_fixture_with_size(false, 16 * transfer::BLOCK).await;
            let second = range_fixture_with_size(false, 16 * transfer::BLOCK).await;
            let expected = [
                hex::encode(Sha256::digest(&first.expected)),
                hex::encode(Sha256::digest(&second.expected)),
            ];
            let fault = Arc::new(
                transfer::StorageTestFault::new(Duration::ZERO, Duration::ZERO, 64)
                    .gated_after_operations(12),
            );
            let mut queue = Queue::open(&state).unwrap();
            queue.set_transfer_mode(true, false);
            queue.storage_test_fault = Some(fault.clone());
            let first_id = queue
                .add_with_network(
                    &first.url,
                    &destination,
                    Some(&expected[0]),
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap();
            let second_id = queue
                .add_with_network(
                    &second.url,
                    &destination,
                    Some(&expected[1]),
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap();
            let run = tokio::task::spawn_local(async move {
                let (_, controls) = mpsc::channel(8);
                queue.run(false, controls).await.unwrap();
            });
            tokio::time::timeout(Duration::from_secs(20), fault.wait_for_gate_entry())
                .await
                .expect("both-job writer gate was not reached");
            assert!(!first.ranges.lock().unwrap().is_empty());
            assert!(!second.ranges.lock().unwrap().is_empty());
            assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
            run.abort();
            assert!(matches!(run.await, Err(error) if error.is_cancelled()));
            fault.release_gate();

            let mut recovered = Queue::open(&state).unwrap();
            let interrupted = [recovered.report(first_id).unwrap(), recovered.report(second_id).unwrap()];
            assert!(interrupted.iter().all(|job| job.state == State::Queued));
            recovered.storage_test_fault = None;
            recovered.set_transfer_mode(true, false);
            run_adaptive_once(&mut recovered).await;
            for (id, digest) in [(first_id, &expected[0]), (second_id, &expected[1])] {
                let report = recovered.report(id).unwrap();
                assert_eq!(report.state, State::Complete, "{report:?}");
                assert_eq!(report.sha256.as_deref(), Some(digest.as_str()));
                assert_eq!(fs::read(report.saved_path.unwrap()).unwrap(),
                    if id == first_id { first.expected.clone() } else { second.expected.clone() });
            }
            println!(
                "VEZRU_MULTI_JOB_RECOVERY jobs=2 durable_before_restart={},{} pending_peak={} final_hashes_verified=true",
                interrupted[0].durable_bytes,
                interrupted[1].durable_bytes,
                fault.peak_pending_bytes()
            );
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_slow_storage_operation_does_not_trigger_concurrency_reduction() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let destination = temporary.path().join("files");
    let fixture = range_fixture(false).await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let fault = Arc::new(transfer::StorageTestFault::new(
        Duration::from_millis(300),
        Duration::ZERO,
        1,
    ));
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    queue.storage_test_fault = Some(fault.clone());
    let id = queue
        .add_with_network(
            &fixture.url,
            &destination,
            Some(&expected_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();

    run_adaptive_once(&mut queue).await;

    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
    assert!(
        !fault
            .recorded_controller_events()
            .contains(&"ConcurrencyReducedForStorage")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_jobs_make_progress_through_shared_checkpoint_pressure() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let fixture = range_fixture(false).await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let fault = Arc::new(transfer::StorageTestFault::new(
        Duration::ZERO,
        Duration::from_millis(150),
        24,
    ));
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    queue.storage_test_fault = Some(fault.clone());
    let mut ids = Vec::new();
    for number in 0..2 {
        ids.push(
            queue
                .add_with_network(
                    &fixture.url,
                    &temporary.path().join(format!("files-{number}")),
                    Some(&expected_hash),
                    Network::Fixture,
                    Submission::default(),
                )
                .unwrap(),
        );
    }

    run_adaptive_once(&mut queue).await;

    for id in ids {
        let report = queue.report(id).unwrap();
        assert_eq!(report.state, State::Complete, "{report:?}");
        assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
        assert_eq!(
            fs::read(report.saved_path.unwrap()).unwrap(),
            fixture.expected
        );
    }
    assert!(fault.peak_buffer_bytes() <= (4 * transfer::BLOCK) as u64);
    assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn job_specific_storage_pressure_does_not_suppress_healthy_peer() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let slow_fixture = range_fixture(false).await;
    let healthy_fixture = range_fixture(false).await;
    let slow_hash = hex::encode(Sha256::digest(&slow_fixture.expected));
    let healthy_hash = hex::encode(Sha256::digest(&healthy_fixture.expected));
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    let slow = queue
        .add_with_network(
            &slow_fixture.url,
            &temporary.path().join("slow"),
            Some(&slow_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();
    let healthy = queue
        .add_with_network(
            &healthy_fixture.url,
            &temporary.path().join("healthy"),
            Some(&healthy_hash),
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();
    let slow_fault = Arc::new(transfer::StorageTestFault::new(
        Duration::from_millis(150),
        Duration::ZERO,
        32,
    ));
    let healthy_fault = Arc::new(transfer::StorageTestFault::new(
        Duration::ZERO,
        Duration::ZERO,
        usize::MAX,
    ));
    queue
        .storage_test_faults_by_job
        .insert(slow, slow_fault.clone());
    queue
        .storage_test_faults_by_job
        .insert(healthy, healthy_fault.clone());

    run_adaptive_once(&mut queue).await;

    for (id, expected_hash) in [(slow, slow_hash), (healthy, healthy_hash)] {
        let report = queue.report(id).unwrap();
        assert_eq!(report.state, State::Complete, "{report:?}");
        assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
    }
    assert!(slow_fault.recorded_pressure_levels().contains(&1));
    assert!(
        healthy_fault
            .recorded_pressure_levels()
            .iter()
            .all(|pressure| *pressure == 0),
        "healthy peer was classified as storage pressured"
    );
    println!(
        "VEZRU_JOB_STORAGE_PRESSURE slow_job={slow} healthy_job={healthy} healthy_pressure=false hashes_verified=true"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heterogeneous_jobs_make_progress_under_shared_storage_pressure() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    let fault = Arc::new(transfer::StorageTestFault::new(
        Duration::from_millis(200),
        Duration::ZERO,
        64,
    ));
    queue.storage_test_fault = Some(fault.clone());
    let mut cases = Vec::new();
    for (index, mib) in [256usize, 32, 5, 1].into_iter().enumerate() {
        let fixture = range_fixture_with_size(false, mib * transfer::BLOCK).await;
        let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
        let id = queue
            .add_with_network(
                &fixture.url,
                &temporary.path().join(format!("pressured-{index}")),
                Some(&expected_hash),
                Network::Fixture,
                Submission::default(),
            )
            .unwrap();
        cases.push((mib, id, expected_hash, fixture));
    }

    run_adaptive_once(&mut queue).await;

    for (mib, id, expected_hash, fixture) in &cases {
        let report = queue.report(*id).unwrap();
        assert_eq!(report.state, State::Complete, "{report:?}");
        assert_eq!(report.sha256.as_deref(), Some(expected_hash.as_str()));
        assert_eq!(
            fs::read(report.saved_path.unwrap()).unwrap(),
            fixture.expected
        );
        println!("VEZRU_PRESSURED_SIZE size_mib={mib} job={id} sha256_verified=true");
    }
    assert!(fault.recorded_pressure_levels().contains(&1));
    assert!(fault.peak_pending_bytes() <= (4 * transfer::BLOCK) as u64);
    assert!(fault.peak_buffer_bytes() <= (4 * transfer::BLOCK) as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn storage_write_failure_during_pressure_never_publishes_unverified_output() {
    let _storage_guard = storage_fault_test_guard().await;
    let temporary = tempfile::tempdir().unwrap();
    let fixture = range_fixture_with_size(false, 40 * transfer::BLOCK).await;
    let destination = temporary.path().join("files");
    let fault = Arc::new(
        transfer::StorageTestFault::new(Duration::from_millis(150), Duration::ZERO, 32)
            .fail_at_operation(20),
    );
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_transfer_mode(true, false);
    queue.storage_test_fault = Some(fault.clone());
    let id = queue
        .add_with_network(
            &fixture.url,
            &destination,
            None,
            Network::Fixture,
            Submission::default(),
        )
        .unwrap();
    run_adaptive_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_ne!(report.state, State::Complete, "{report:?}");
    assert!(
        report.durable_bytes < fixture.expected.len() as u64,
        "{report:?}"
    );
    assert!(!destination.join("adaptive.bin").exists());
    assert!(fault.recorded_pressure_levels().contains(&1));
    println!(
        "VEZRU_STORAGE_FAILURE pressure_detected=true durable_bytes={} published=false",
        report.durable_bytes
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_range_interruption_keeps_completed_intervals_for_recovery() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("downloads");
    let fixture = range_fixture(true).await;
    let expected_hash = hex::encode(Sha256::digest(&fixture.expected));
    let mut queue = Queue::open(&state).unwrap();
    queue.set_performance_options(PerformanceOptions::default().with_transfer_mode(true, false));
    let id = queue
        .add(&fixture.url, &destination, Some(&expected_hash))
        .unwrap();
    run_adaptive_once(&mut queue).await;
    let interrupted = queue.report(id).unwrap();
    assert_eq!(interrupted.state, State::Attention, "{interrupted:?}");
    assert!(interrupted.durable_bytes >= ADAPTIVE_INTERRUPTED_DURABLE);
    let preserved_durable = interrupted.durable_bytes;
    assert!(!destination.join("adaptive.bin").exists());
    drop(queue);

    let mut queue = Queue::open(&state).unwrap();
    queue.set_performance_options(PerformanceOptions::default().with_transfer_mode(false, true));
    queue.action(id, Action::Resume).unwrap();
    run_adaptive_once(&mut queue).await;
    let completed = queue.report(id).unwrap();
    assert_eq!(completed.state, State::Complete, "{completed:?}");
    assert!(completed.reused_bytes >= preserved_durable);
    assert_eq!(
        completed.fetched_bytes,
        (ADAPTIVE_TOTAL as u64) - completed.reused_bytes
    );
    assert_eq!(completed.sha256.as_deref(), Some(expected_hash.as_str()));
    assert_eq!(
        fs::read(completed.saved_path.unwrap()).unwrap(),
        fixture.expected
    );
    assert_eq!(fixture.cut_remaining.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn corrupt_checkpoint_and_uncommitted_tail_are_not_reused() {
    use std::io::{Seek, Write};
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let server = fixture(Server::Stable).await;
    let mut queue = Queue::open(&state).unwrap();
    let id = queue
        .add(&server.url, &temp.path().join("files"), None)
        .unwrap();
    run_once(&mut queue).await;
    let mut job = queue.jobs[&id].clone();
    let payload = job.stage_path().join("payload.part");
    {
        let mut file = OpenOptions::new().write(true).open(payload).unwrap();
        file.seek(io::SeekFrom::Start((3 * transfer::BLOCK) as u64))
            .unwrap();
        file.write_all(b"tampered").unwrap();
        file.seek(io::SeekFrom::End(0)).unwrap();
        file.write_all(b"bytes written without a checkpoint")
            .unwrap();
        file.sync_all().unwrap();
    }
    job.state = State::Transferring;
    queue.store(job).unwrap();
    drop(queue);
    let mut queue = Queue::open(&state).unwrap();
    assert_eq!(queue.reports()[0].state, State::Queued);
    run_once(&mut queue).await;
    let report = &queue.reports()[0];
    assert_eq!(report.state, State::Complete, "{report:?}");
    // The corrupted block is refetched, while independently verified blocks
    // after the gap remain reusable through disjoint range requests.
    assert_eq!(report.reused_bytes, (6 * transfer::BLOCK) as u64);
    assert_eq!(
        fs::read(report.saved_path.as_ref().unwrap()).unwrap(),
        server.expected
    );
}

#[tokio::test]
async fn paused_and_canceled_survive_restart_and_discard_is_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let dest = temp.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    let id = queue.add("http://127.0.0.1:1/file", &dest, None).unwrap();
    queue.action(id, Action::Pause).unwrap();
    drop(queue);
    let mut queue = Queue::open(&state).unwrap();
    run_once(&mut queue).await;
    assert_eq!(queue.reports()[0].state, State::Paused);
    queue.action(id, Action::Cancel).unwrap();
    queue.action(id, Action::Cancel).unwrap();
    drop(queue);
    let mut queue = Queue::open(&state).unwrap();
    run_once(&mut queue).await;
    assert_eq!(queue.reports()[0].state, State::Canceled);
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    assert!(queue.jobs[&id].stage_path().is_dir());
    queue.action(id, Action::Discard).unwrap();
    assert!(queue.reports().is_empty());
    assert_eq!(fs::read_dir(dest).unwrap().count(), 0);
}

#[test]
fn publishing_recovery_checks_identity_and_never_overwrites_or_publishes_corrupt_stage() {
    for scenario in 0..4 {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let dest = temp.path().join("files");
        let mut queue = Queue::open(&state).unwrap();
        let id = queue.add("http://127.0.0.1:1/file", &dest, None).unwrap();
        let mut job = queue.jobs[&id].clone();
        job.name = "example.bin".into();
        job.target = "example.bin".into();
        job.sha256 = fingerprint("example");
        job.bytes = 7;
        job.state = State::Publishing;
        let attachment = job.stage_path().join("attachment");
        fs::create_dir(&attachment).unwrap();
        let ready = attachment.join(&job.name);
        fs::write(&ready, b"example").unwrap();
        job.file_id = identity(&File::open(&ready).unwrap()).unwrap();
        let target = dest.join(&job.target);
        if scenario == 1 {
            fs::hard_link(&ready, &target).unwrap();
        }
        if scenario == 2 {
            // Same length as the verified payload, but an unrelated file.
            fs::write(&target, b"changed").unwrap();
        }
        if scenario == 3 {
            fs::write(&ready, b"corrupt").unwrap();
        }
        queue.store(job).unwrap();
        drop(queue);
        let queue = Queue::open(&state).unwrap();
        assert_eq!(
            queue.reports()[0].state,
            if scenario >= 2 {
                State::Attention
            } else {
                State::Complete
            }
        );
        if scenario == 0 || scenario == 1 {
            assert_eq!(fs::read(target).unwrap(), b"example");
        } else if scenario == 2 {
            assert_eq!(fs::read(target).unwrap(), b"changed");
        } else {
            assert!(
                !target.exists(),
                "corrupt ready payload must not be published"
            );
        }
    }
}

#[tokio::test]
async fn missing_destination_is_not_recreated() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let dest = temp.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    let id = queue.add("http://127.0.0.1:1/file", &dest, None).unwrap();
    fs::rename(&dest, temp.path().join("moved")).unwrap();
    run_once(&mut queue).await;
    assert_eq!(queue.jobs[&id].state, State::Attention);
    assert!(!dest.exists());
}

#[tokio::test]
async fn scheduler_starts_two_streams_and_drains_a_live_pause() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = format!("http://{}/file.bin", listener.local_addr().unwrap());
    let mut queue = Queue::open(&state).unwrap();
    let first = queue
        .add(&source, &temp.path().join("first"), None)
        .unwrap();
    let second = queue
        .add(&source, &temp.path().join("second"), None)
        .unwrap();
    let third = queue
        .add(&source, &temp.path().join("third"), None)
        .unwrap();
    let (commands, controls) = mpsc::channel(8);
    let first_destination = temp.path().join("first");
    let second_destination = temp.path().join("second");
    let drive_fixture = async move {
        let mut held = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nETag: \"stable\"\r\nConnection: close\r\n\r\npart").await.unwrap();
            held.push(socket);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
        assert_eq!(fs::read_dir(&first_destination).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&second_destination).unwrap().count(), 0);
        commands.send((first, Action::Pause)).await.unwrap();
        commands.send((second, Action::Pause)).await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
        for mut socket in held {
            let mut probe = [0];
            assert!(matches!(socket.read(&mut probe).await, Ok(0) | Err(_)));
        }
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        let (result, ()) = tokio::join!(queue.run(true, controls), drive_fixture);
        result.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(queue.jobs[&first].state, State::Paused);
    assert_eq!(queue.jobs[&second].state, State::Paused);
    assert_eq!(queue.jobs[&first].coverage(), 4);
    assert_eq!(queue.jobs[&second].coverage(), 4);
    assert_eq!(queue.jobs[&third].state, State::Complete);
    drop(queue);
    let reopened = Queue::open(&state).unwrap();
    assert_eq!(reopened.jobs[&first].state, State::Paused);
    assert_eq!(reopened.jobs[&second].state, State::Paused);
}

#[test]
fn retry_after_accepts_seconds_and_http_date() {
    assert_eq!(platform::retry_after("20"), Some(20));
    assert_eq!(
        platform::retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some(0)
    );
    assert_eq!(platform::retry_after("no"), None);
}

#[tokio::test]
async fn simulated_disk_full_keeps_only_committed_coverage_and_never_publishes() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let dest = temp.path().join("files");
    let server = fixture(Server::Stable).await;
    let mut queue = Queue::open(&state).unwrap();
    let id = queue.add(&server.url, &dest, None).unwrap();
    run_once(&mut queue).await;
    let mut job = queue.jobs[&id].clone();
    job.state = State::Transferring;
    let stage = job.stage_path();
    queue.store(job.clone()).unwrap();
    let file = OpenOptions::new()
        .write(true)
        .open(stage.join("payload.part"))
        .unwrap();
    file.set_len(CUT as u64 + 128).unwrap();
    file.sync_all().unwrap();
    drop(file);
    queue
        .finish(
            id,
            job.generation,
            transfer::Outcome::Bad(io::Error::from(io::ErrorKind::StorageFull).into()),
            transfer::PayloadAccounting::default(),
            false,
            &Cooldowns::default(),
        )
        .unwrap();
    let report = &queue.reports()[0];
    assert_eq!(report.state, State::Attention);
    assert_eq!(report.durable_bytes, CUT as u64);
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    assert!(report.saved_path.is_none());
    assert!(!queue.jobs[&id].secret.is_empty());
}

#[tokio::test]
async fn durable_complete_body_finishes_with_source_offline() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    let source = "http://127.0.0.1:1/offline.bin";
    let bytes = b"complete before the crash";
    let digest = hex::encode(Sha256::digest(bytes));
    let id = queue.add(source, &destination, Some(&digest)).unwrap();
    let mut job = queue.jobs[&id].clone();
    let payload = job.stage_path().join("payload.part");
    fs::write(&payload, bytes).unwrap();
    let file = File::open(payload).unwrap();
    job.body_id = identity(&file).unwrap();
    drop(file);
    job.body_digest = digest.clone();
    job.body_source = protect(source.as_bytes()).unwrap();
    job.bytes = bytes.len() as u64;
    job.blocks.push(Block {
        offset: 0,
        size: job.bytes,
        hash: digest,
    });
    job.name = "offline.bin".into();
    job.state = State::Checking;
    queue.store(job).unwrap();
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    drop(queue);
    let mut queue = Queue::open(&state).unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(fs::read(report.saved_path.unwrap()).unwrap(), bytes);
}

#[tokio::test]
async fn full_coverage_without_end_evidence_requires_an_independent_digest() {
    for with_digest in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary.path().join("state");
        let destination = temporary.path().join("files");
        let source = "http://127.0.0.1:1/proven.bin";
        let bytes = b"written before the clean-end transaction";
        let digest = hex::encode(Sha256::digest(bytes));
        let mut queue = Queue::open(&state).unwrap();
        let id = queue
            .add(source, &destination, with_digest.then_some(&digest))
            .unwrap();
        let mut job = queue.jobs[&id].clone();
        let payload = job.stage_path().join("payload.part");
        fs::write(&payload, bytes).unwrap();
        job.blocks.push(Block {
            offset: 0,
            size: bytes.len() as u64,
            hash: digest,
        });
        job.total = Some(bytes.len() as u64);
        job.resource = fingerprint(source);
        job.name = "proven.bin".into();
        job.state = State::Transferring;
        queue.store(job).unwrap();
        drop(queue);
        let mut queue = Queue::open(&state).unwrap();
        run_once(&mut queue).await;
        let report = queue.report(id).unwrap();
        if with_digest {
            assert_eq!(report.state, State::Complete, "{report:?}");
            assert_eq!(fs::read(report.saved_path.unwrap()).unwrap(), bytes);
        } else {
            assert_eq!(report.state, State::Attention, "{report:?}");
            assert_eq!(report.durable_bytes, bytes.len() as u64);
            assert_eq!(fs::read(payload).unwrap(), bytes);
            assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
        }
    }
}

#[test]
fn reopens_a_v2_job_and_isolates_an_invalid_record() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let mut queue = Queue::open(&state).unwrap();
    let id = queue
        .add("http://127.0.0.1:1/legacy", &destination, None)
        .unwrap();
    let mut job = queue.jobs[&id].clone();
    fs::rename(job.stage_path(), destination.join(&job.stage)).unwrap();
    job.stage_root = None;
    let mut fields: Vec<_> = job
        .encode()
        .split('.')
        .take(26)
        .map(str::to_owned)
        .collect();
    fields[0] = hex::encode("2");
    queue.db.exec(&format!("UPDATE jobs SET record='{}' WHERE id={id}; INSERT INTO jobs(record) VALUES('damaged');", fields.join("."))).unwrap();
    drop(queue);
    let queue = Queue::open(&state).unwrap();
    assert_eq!(queue.report(id).unwrap().state, State::Queued);
    assert_eq!(queue.damaged_job_ids().collect::<Vec<_>>(), vec![id + 1]);
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    assert!(queue.jobs[&id].stage_path().is_dir());
}

#[tokio::test]
async fn failed_checkpoint_transaction_never_claims_written_bytes() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let destination = temporary.path().join("files");
    let server = fixture(Server::Stable).await;
    let mut queue = Queue::open(&state).unwrap();
    let id = queue.add(&server.url, &destination, None).unwrap();
    queue.db.exec("CREATE TRIGGER reject_block BEFORE INSERT ON blocks BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;").unwrap();
    let (_, controls) = mpsc::channel(1);
    assert!(matches!(
        queue.run(true, controls).await,
        Err(QueueError::Database(_))
    ));
    assert_eq!(queue.report(id).unwrap().durable_bytes, 0);
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    drop(queue);
    let queue = Queue::open(&state).unwrap();
    assert_eq!(queue.report(id).unwrap().durable_bytes, 0);
    assert_eq!(queue.report(id).unwrap().state, State::Queued);
}

#[tokio::test]
async fn timed_batch_checkpoints_during_a_network_stall() {
    let temporary = tempfile::tempdir().unwrap();
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    queue.set_performance_options(PerformanceOptions::new(8, Some(100), false).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = format!("http://{}/timed.bin", listener.local_addr().unwrap());
    let id = queue
        .add(&source, &temporary.path().join("files"), None)
        .unwrap();
    let (_, controls) = mpsc::channel(1);
    let (checkpoint, released) = oneshot::channel();
    let mut checkpoint = Some(checkpoint);
    let fixture = async move {
        let (mut connection, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        assert!(connection.read(&mut request).await.unwrap() > 0);
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\npart")
            .await
            .unwrap();
        released.await.unwrap();
        connection.write_all(b"done").await.unwrap();
    };
    let transfer = queue.run_job(id, true, controls, |report| {
        if report.state == State::Transferring
            && report.durable_bytes == 4
            && let Some(checkpoint) = checkpoint.take()
        {
            checkpoint.send(()).unwrap();
        }
    });
    let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(transfer, fixture)
    })
    .await
    .unwrap();
    let report = result.unwrap();
    assert_eq!(report.state, State::Complete);
    assert_eq!(report.work.checkpoint_commits, 2);
    assert_eq!(report.work.payload_syncs, 3);
    assert_eq!(fs::read(report.saved_path.unwrap()).unwrap(), b"partdone");
}

#[tokio::test(flavor = "multi_thread")]
async fn engine_acknowledges_pause_replay_and_reconnects_to_a_live_job() {
    let temporary = tempfile::tempdir().unwrap();
    let destination = temporary.path().join("files");
    fs::create_dir(&destination).unwrap();
    let state = temporary.path().join("state");
    let options = EngineOptions {
        state_directory: state.clone(),
        staging_root: None,
        approved_destinations: BTreeMap::from([(1, destination.clone())]),
        loopback_fixtures: true,
    };
    let engine = Engine::open(options).await.unwrap();
    assert!(matches!(Queue::open(&state), Err(QueueError::Owned)));
    let mut events = engine.subscribe();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = format!("http://{}/service.bin", listener.local_addr().unwrap());
    let fixture = tokio::spawn(async move {
        let (mut connection, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        assert!(connection.read(&mut request).await.unwrap() > 0);
        connection.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nETag: \"stable\"\r\nConnection: close\r\n\r\npa").await.unwrap();
        tokio::time::sleep(Duration::from_millis(450)).await;
        connection.write_all(b"rt").await.unwrap();
        let _ = connection.read(&mut request).await;
        let (mut second, _) = listener.accept().await.unwrap();
        let count = second.read(&mut request).await.unwrap();
        assert!(
            String::from_utf8_lossy(&request[..count])
                .to_ascii_lowercase()
                .contains("range: bytes=4-")
        );
        second.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-7/8\r\nETag: \"stable\"\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone").await.unwrap();
    });
    let add = |destination| EngineCommand::Submit {
        url: source.clone(),
        destination,
        sha256: Some(fingerprint("partdone")),
    };
    let denied = engine.execute(1, add(2)).await.unwrap().result.unwrap_err();
    assert_eq!(denied.kind, CommandFailureKind::Destination);
    let EngineResponse::Job(added) = engine.execute(2, add(1)).await.unwrap().result.unwrap()
    else {
        panic!("expected job");
    };
    let id = added.id;
    let live = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let item = events.recv().await.unwrap().job.unwrap();
            if item.state == State::Transferring && item.received_bytes == 4 {
                break item;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(live.durable_bytes, 0);
    assert!(live.bytes_per_second > 0.0);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    let pause = || EngineCommand::Act {
        id,
        generation: live.generation,
        action: Action::Pause,
    };
    let first = engine.execute(3, pause()).await.unwrap();
    let replay = engine.execute(3, pause()).await.unwrap();
    for ack in [first, replay] {
        let EngineResponse::Job(job) = ack.result.unwrap() else {
            panic!("expected job");
        };
        assert_eq!(job.state, State::Pausing);
    }
    let stale = engine
        .execute(
            4,
            EngineCommand::Act {
                id,
                generation: 0,
                action: Action::Cancel,
            },
        )
        .await
        .unwrap()
        .result
        .unwrap_err();
    assert_eq!(stale.kind, CommandFailureKind::Stale);
    tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.unwrap().job.unwrap().state != State::Paused {}
    })
    .await
    .unwrap();
    drop(events);
    let mut events = engine.subscribe();
    let EngineResponse::Page(page) = engine
        .execute(
            5,
            EngineCommand::List {
                after: None,
                limit: 1,
            },
        )
        .await
        .unwrap()
        .result
        .unwrap()
    else {
        panic!("expected page");
    };
    assert_eq!(page.jobs[0].state, State::Paused);
    assert_eq!(page.jobs[0].durable_bytes, 4);
    assert_eq!(page.aggregate.active, 0);
    engine
        .execute(
            6,
            EngineCommand::Act {
                id,
                generation: page.jobs[0].generation,
                action: Action::Resume,
            },
        )
        .await
        .unwrap()
        .result
        .unwrap();
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            let job = event.job.unwrap();
            if job.state == State::Complete {
                assert!(event.sequence > page.sequence);
                break job;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(completed.integrity, Integrity::ChecksumMatched);
    assert_eq!(completed.reused_bytes, 4);
    assert_eq!(completed.received_bytes, 4);
    assert_eq!(
        fs::read(completed.saved_path.unwrap()).unwrap(),
        b"partdone"
    );
    fixture.await.unwrap();
    drop(engine);
    tokio::time::timeout(Duration::from_secs(5), async {
        while matches!(Queue::open(&state), Err(QueueError::Owned)) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn retry_after_delays_other_jobs_on_the_same_origin() {
    let temporary = tempfile::tempdir().unwrap();
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    let destination = temporary.path().join("files");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (sent, observed) = oneshot::channel();
    let fixture = tokio::spawn(async move {
        let mut request = [0; 1024];
        let (mut first, _) = listener.accept().await.unwrap();
        assert!(first.read(&mut request).await.unwrap() > 0);
        first.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        let instant = std::time::Instant::now();
        let (mut second, _) = listener.accept().await.unwrap();
        sent.send(instant.elapsed()).unwrap();
        assert!(second.read(&mut request).await.unwrap() > 0);
        second
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let first = queue
        .add(&format!("http://{addr}/first"), &destination, None)
        .unwrap();
    run_once(&mut queue).await;
    assert_eq!(
        queue.report(first).unwrap().failure,
        Some(FailureKind::ServerCooldown)
    );
    let second = queue
        .add(&format!("http://{addr}/second"), &destination, None)
        .unwrap();
    run_once(&mut queue).await;
    assert_eq!(queue.report(second).unwrap().state, State::Queued);
    let (_, controls) = mpsc::channel(1);
    tokio::time::timeout(Duration::from_secs(12), queue.run(false, controls))
        .await
        .unwrap()
        .unwrap();
    assert!(observed.await.unwrap() >= Duration::from_secs(1));
    assert_eq!(queue.report(second).unwrap().state, State::Complete);
    fixture.await.unwrap();
}

#[tokio::test]
async fn replacing_a_url_preserves_the_partial_until_safe_reuse_or_restart() {
    let temporary = tempfile::tempdir().unwrap();
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    let destination = temporary.path().join("files");
    let server = fixture(Server::Stable).await;
    let id = queue.add(&server.url, &destination, None).unwrap();
    run_once(&mut queue).await;
    let payload = queue.jobs[&id].stage_path().join("payload.part");
    let before = fs::read(&payload).unwrap();
    let mut replacement = url(&server.url).unwrap();
    replacement.set_path("/replacement.bin");
    queue.replace_link(id, replacement.as_str(), None).unwrap();
    queue.action(id, Action::Resume).unwrap();
    run_once(&mut queue).await;
    assert_eq!(queue.report(id).unwrap().state, State::Attention);
    assert_eq!(queue.report(id).unwrap().durable_bytes, CUT as u64);
    assert_eq!(fs::read(payload).unwrap(), before);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    queue.action(id, Action::Restart).unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.reused_bytes, 0);
    assert_eq!(
        fs::read(report.saved_path.unwrap()).unwrap(),
        server.expected
    );
}

#[tokio::test]
async fn worker_write_failure_preserves_only_synced_coverage() {
    let temporary = tempfile::tempdir().unwrap();
    let mut queue = Queue::open(&temporary.path().join("state")).unwrap();
    let destination = temporary.path().join("files");
    let server = fixture(Server::Stable).await;
    let digest = hex::encode(Sha256::digest(&server.expected));
    let id = queue.add(&server.url, &destination, Some(&digest)).unwrap();
    let durable = 2 * transfer::BLOCK;
    queue.write_fault_after = Some(durable as u64 + 128);
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.failure, Some(FailureKind::Space));
    assert_eq!(report.durable_bytes, durable as u64);
    assert_eq!(
        fs::metadata(queue.jobs[&id].stage_path().join("payload.part"))
            .unwrap()
            .len(),
        durable as u64 + 128
    );
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    queue.write_fault_after = None;
    queue.action(id, Action::Resume).unwrap();
    run_once(&mut queue).await;
    let report = queue.report(id).unwrap();
    assert_eq!(report.state, State::Complete, "{report:?}");
    assert_eq!(report.reused_bytes, durable as u64);
    assert_eq!(
        fs::read(report.saved_path.unwrap()).unwrap(),
        server.expected
    );
}

#[test]
fn native_handle_rename_is_no_replace_on_local_windows_storage() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("stage.bin");
    let occupied = temporary.path().join("occupied.bin");
    let vacant = temporary.path().join("vacant.bin");
    fs::write(&source, b"payload").unwrap();
    fs::write(&occupied, b"original").unwrap();
    let file = crate::open_staged_file(&source, true).unwrap();
    assert_eq!(
        platform::rename_open_file(&file, &occupied)
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    platform::rename_open_file(&file, &vacant).unwrap();
    drop(file);
    assert!(!source.exists());
    assert_eq!(fs::read(occupied).unwrap(), b"original");
    assert_eq!(fs::read(vacant).unwrap(), b"payload");
}
