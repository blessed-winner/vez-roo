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
