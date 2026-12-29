use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const TOTAL: usize = 10 * transfer::BLOCK;
const CUT: usize = 7 * transfer::BLOCK;

#[derive(Clone, Copy)]
enum Server {
    Stable,
    Changed,
    IgnoresRange,
    InvalidRange,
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
            let offset = request
                .lines()
                .map(str::to_ascii_lowercase)
                .find_map(|line| {
                    line.strip_prefix("range: bytes=")
                        .and_then(|s| s.strip_suffix('-'))
                        .and_then(|s| s.parse::<usize>().ok())
                });
            if let Some(offset) = offset {
                range_bytes.store(offset, Ordering::SeqCst);
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("if-range: \"original\"")
                );
            }
            let version = usize::from(requests > 0 && matches!(mode, Server::Changed));
            let tag = if version == 0 {
                "\"original\""
            } else {
                "\"new\""
            };
            let start = match (mode, offset) {
                (Server::Stable, Some(offset)) => offset,
                (Server::InvalidRange, Some(offset)) => offset + 1,
                _ => 0,
            };
            let (status, range) = if start == 0 {
                ("200 OK", String::new())
            } else {
                (
                    "206 Partial Content",
                    format!("Content-Range: bytes {start}-{}/{TOTAL}\r\n", TOTAL - 1),
                )
            };
            let end = if requests == 0 { CUT } else { TOTAL };
            requests += 1;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{range}ETag: {tag}\r\nConnection: close\r\n\r\n",
                TOTAL - start
            );
            let body = (start..end)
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

async fn run_once(queue: &mut Queue) {
    let (_, controls) = mpsc::channel(1);
    tokio::time::timeout(Duration::from_secs(20), queue.run(true, controls))
        .await
        .unwrap()
        .unwrap();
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
    assert_eq!(report.reused_bytes, (3 * transfer::BLOCK) as u64);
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
fn publishing_recovery_checks_identity_even_when_unrelated_bytes_match() {
    for scenario in 0..3 {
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
            fs::hard_link(ready, &target).unwrap();
        }
        if scenario == 2 {
            fs::write(&target, b"example").unwrap();
        }
        queue.store(job).unwrap();
        drop(queue);
        let queue = Queue::open(&state).unwrap();
        assert_eq!(
            queue.reports()[0].state,
            if scenario == 2 {
                State::Attention
            } else {
                State::Complete
            }
        );
        assert_eq!(fs::read(target).unwrap(), b"example");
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
