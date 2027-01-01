use clap::{Parser, Subcommand, ValueEnum, error::ErrorKind};
#[cfg(windows)]
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "vezru",
    version,
    about = "Vezru download manager development CLI"
)]
struct Args {
    #[cfg(windows)]
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[cfg(windows)]
    #[arg(long, global = true)]
    staging_root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Serve deterministic local files for manual checks.
    Fixture,
    #[cfg(windows)]
    /// Serve two resumable downloads that disconnect at 70%.
    ResumeFixture {
        /// Keep the interrupted response open for a process-kill exercise.
        #[arg(long)]
        hold_after_cut: bool,
    },
    #[cfg(windows)]
    /// Manage the persistent download queue.
    Queue {
        #[command(subcommand)]
        command: QueueCommand,
    },
    #[cfg(windows)]
    #[command(flatten)]
    Direct(QueueCommand),
}

#[cfg(windows)]
mod resume_fixture;

#[cfg(windows)]
mod console {
    use std::sync::atomic::{AtomicBool, Ordering};

    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }

    extern "system" fn interrupt(event: u32) -> i32 {
        if event == 0 {
            INTERRUPTED.store(true, Ordering::Release);
            1
        } else {
            0
        }
    }

    pub struct PauseHandler;

    impl PauseHandler {
        pub fn install() -> Option<Self> {
            INTERRUPTED.store(false, Ordering::Release);
            // SAFETY: The function pointer is static and the handler only sets an atomic flag.
            (unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } != 0).then_some(Self)
        }

        pub async fn wait() {
            while !INTERRUPTED.swap(false, Ordering::AcqRel) {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }

    impl Drop for PauseHandler {
        fn drop(&mut self) {
            // SAFETY: This removes the same static handler installed by the guard.
            unsafe { SetConsoleCtrlHandler(Some(interrupt), 0) };
        }
    }
}

#[cfg(windows)]
#[derive(Subcommand)]
enum QueueCommand {
    /// Download one direct HTTP(S) file.
    Get {
        url: String,
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        sha256: Option<String>,
        #[arg(long)]
        once: bool,
        /// Refuse a response larger than this payload budget.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        max_bytes: Option<u64>,
        /// Use the serial control or the validated adaptive range experiment.
        #[arg(long, value_enum, default_value_t = TransferModeArg::Serial)]
        transfer_mode: TransferModeArg,
    },

    Add {
        url: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
    },
    List,
    Status {
        id: u64,
    },
    Orphans,
    Cleanup {
        id: u64,
    },
    Run {
        #[arg(long)]
        once: bool,
        #[arg(long)]
        interactive: bool,
        #[arg(long, default_value_t = 1)]
        checkpoint_mib: usize,
        #[arg(long)]
        checkpoint_max_ms: Option<u64>,
        #[arg(long)]
        verify_before_policy: bool,
        /// Transfer policy. Adaptive ranges are experimental and remain opt-in.
        #[arg(long, value_enum, default_value_t = TransferModeArg::Serial)]
        transfer_mode: TransferModeArg,
        /// Prefer one stream and preserve validated progress over speculative requests.
        #[arg(long)]
        save_data: bool,
    },
    Pause {
        id: u64,
    },
    Resume {
        id: u64,
    },
    Retry {
        id: u64,
    },
    Restart {
        id: u64,
    },
    Cancel {
        id: u64,
    },
    Discard {
        id: u64,
    },
    ReplaceLink {
        id: u64,
        url: String,
        #[arg(long)]
        sha256: Option<String>,
    },
    ClearHistory,
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum TransferModeArg {
    #[default]
    Serial,
    Adaptive,
}
#[tokio::main]
async fn main() {
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            error.exit()
        }
        Err(_) => {
            eprintln!("Invalid arguments. Use vezru get --help for the expected URL and options.");
            std::process::exit(2);
        }
    };
    let result = match args.command {
        Command::Fixture => fixture().await.map_err(|e| e.to_string()),
        #[cfg(windows)]
        Command::ResumeFixture { hold_after_cut } => resume_fixture::serve(hold_after_cut)
            .await
            .map_err(|e| e.to_string()),
        #[cfg(windows)]
        Command::Queue { command } | Command::Direct(command) => {
            run_queue(args.state_dir, args.staging_root, command)
                .await
                .map_err(|error| error.to_string())
        }
    };
    if let Err(error) = result {
        eprintln!("vezru: {error}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
async fn run_queue(
    state_dir: Option<PathBuf>,
    staging_root: Option<PathBuf>,
    command: QueueCommand,
) -> Result<(), vezru_engine::queue::QueueError> {
    use vezru_engine::queue::{Action, Queue, State, default_path};
    let state = state_dir.map_or_else(default_path, Ok)?;
    let (command, default_output) = match command {
        QueueCommand::Get {
            url,
            dir: None,
            sha256,
            once,
            max_bytes,
            transfer_mode,
        } => {
            let output = vezru_engine::queue::default_destination()?;
            (
                QueueCommand::Get {
                    url,
                    dir: Some(output.clone()),
                    sha256,
                    once,
                    max_bytes,
                    transfer_mode,
                },
                Some(output),
            )
        }
        command => (command, None),
    };
    if let QueueCommand::Add { dir, .. } | QueueCommand::Get { dir: Some(dir), .. } = &command {
        Queue::validate_layout(&state, dir)?;
    }
    let mut queue = Queue::open_with_staging(&state, staging_root.as_deref())?;
    for id in queue.damaged_job_ids() {
        eprintln!("Job {id} has a damaged record and was preserved for review.");
    }
    match command {
        QueueCommand::Get {
            url,
            dir,
            sha256,
            once,
            max_bytes,
            transfer_mode,
        } => {
            let dir = dir
                .or(default_output)
                .ok_or(vezru_engine::queue::QueueError::Destination)?;
            let id = queue.add(&url, &dir, sha256.as_deref())?;
            queue.set_performance_options(
                vezru_engine::queue::PerformanceOptions::default()
                    .with_transfer_mode(matches!(transfer_mode, TransferModeArg::Adaptive), false)
                    .with_max_payload_bytes(max_bytes),
            );
            println!("Job {id}");
            let (signals, controls) = tokio::sync::mpsc::channel(1);
            let handler = console::PauseHandler::install();
            let pause = handler.as_ref().map(|_| {
                tokio::spawn(async move {
                    console::PauseHandler::wait().await;
                    let _ = signals.send((id, Action::Pause)).await;
                })
            });
            let mut last = std::time::Instant::now();
            let mut last_bytes = 0;
            let mut last_state = None;
            let report = queue
                .run_job(id, once, controls, |event| {
                    if last_state != Some(event.state) {
                        match event.state {
                            State::Checking => eprintln!("Verifying"),
                            State::Publishing => eprintln!("Saving"),
                            _ => {}
                        }
                        last_state = Some(event.state);
                    }
                    let elapsed = last.elapsed();
                    if event.state == State::Transferring && elapsed.as_millis() >= 500 {
                        let rate = event.durable_bytes.saturating_sub(last_bytes) as f64
                            / elapsed.as_secs_f64();
                        let total = event
                            .total
                            .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
                        if let Some(eta) = event
                            .total
                            .filter(|_| rate > 0.0)
                            .map(|total| total.saturating_sub(event.durable_bytes) as f64 / rate)
                        {
                            eprintln!(
                                "{} / {total} durable bytes ? {:.1} KiB/s ? about {eta:.0} s left",
                                event.durable_bytes,
                                rate / 1024.0
                            );
                        } else {
                            eprintln!(
                                "{} / {total} durable bytes ? {:.1} KiB/s",
                                event.durable_bytes,
                                rate / 1024.0
                            );
                        }
                        last = std::time::Instant::now();
                        last_bytes = event.durable_bytes;
                    }
                })
                .await;
            if let Some(pause) = pause {
                pause.abort();
            }
            let report = report?;
            print_report(&report);
            if report.state != State::Complete {
                return Err(vezru_engine::queue::QueueError::Incomplete(id));
            }
            return Ok(());
        }
        QueueCommand::Status { id } => {
            print_report(&queue.report(id)?);
            return Ok(());
        }
        QueueCommand::Orphans => {
            for stage in queue.abandoned_stages()? {
                let bytes = stage.payload_bytes.map_or_else(
                    || "size unknown".to_owned(),
                    |bytes| format!("{bytes} payload bytes"),
                );
                println!("{} ({bytes})", stage.path.display());
            }
            return Ok(());
        }
        QueueCommand::Cleanup { id } => queue.retry_cleanup(id)?,
        QueueCommand::Add { url, dir, sha256 } => {
            let id = queue.add(&url, &dir, sha256.as_deref())?;
            println!("Job {id} queued");
        }
        QueueCommand::List => {}
        QueueCommand::Run {
            once,
            interactive,
            checkpoint_mib,
            checkpoint_max_ms,
            verify_before_policy,
            transfer_mode,
            save_data,
        } => {
            queue.set_performance_options(
                vezru_engine::queue::PerformanceOptions::new(
                    checkpoint_mib,
                    checkpoint_max_ms,
                    verify_before_policy,
                )?
                .with_transfer_mode(
                    matches!(transfer_mode, TransferModeArg::Adaptive),
                    save_data,
                ),
            );
            let (commands, controls) = tokio::sync::mpsc::channel(8);
            let handler = console::PauseHandler::install();
            let shutdown = handler.as_ref().map(|_| {
                let commands = commands.clone();
                tokio::spawn(async move {
                    console::PauseHandler::wait().await;
                    let _ = commands.send((0, Action::Shutdown)).await;
                })
            });
            if interactive {
                println!("During transfers enter pause ID or cancel ID, then press Enter.");
                std::thread::spawn(move || {
                    for line in std::io::stdin().lines().map_while(Result::ok) {
                        let mut words = line.split_whitespace();
                        let action = match words.next() {
                            Some("pause") => Action::Pause,
                            Some("cancel") => Action::Cancel,
                            _ => continue,
                        };
                        if let Some(id) = words.next().and_then(|word| word.parse().ok())
                            && commands.blocking_send((id, action)).is_err()
                        {
                            break;
                        }
                    }
                });
            }
            let result = queue.run(once, controls).await;
            if let Some(shutdown) = shutdown {
                shutdown.abort();
            }
            result?;
        }
        QueueCommand::Pause { id } => queue.action(id, Action::Pause)?,
        QueueCommand::Resume { id } => queue.action(id, Action::Resume)?,
        QueueCommand::Retry { id } => queue.action(id, Action::Retry)?,
        QueueCommand::Restart { id } => {
            let job = queue.report(id)?;
            eprintln!(
                "Restart releases {} durable bytes for job {id}.",
                job.durable_bytes
            );
            queue.action(id, Action::Restart)?;
        }
        QueueCommand::Cancel { id } => queue.action(id, Action::Cancel)?,
        QueueCommand::Discard { id } => queue.action(id, Action::Discard)?,
        QueueCommand::ReplaceLink { id, url, sha256 } => {
            queue.replace_link(id, &url, sha256.as_deref())?
        }
        QueueCommand::ClearHistory => queue.clear_history()?,
    }
    for job in queue.reports() {
        print_report(&job);
    }
    Ok(())
}

#[cfg(windows)]
fn print_report(job: &vezru_engine::queue::JobReport) {
    use vezru_engine::queue::State;
    let total = job
        .total
        .map_or_else(|| "unknown".into(), |total| total.to_string());
    println!(
        "Job {} {:?} | Durable: {} / {} | Reused: {} | Fetched this attempt: {}",
        job.id, job.state, job.durable_bytes, total, job.reused_bytes, job.fetched_bytes
    );
    if !job.reason.is_empty() {
        println!("  {}", job.reason);
    }
    if !job.available_actions.is_empty() {
        println!("  Actions: {:?}", job.available_actions);
    }
    if let Some(path) = &job.saved_path {
        println!("  Saved to: {}", path.display());
    }
    if let Some(hash) = &job.sha256 {
        println!("  SHA-256: {hash}");
    }
    if job.state == State::Complete && job.checksum_matched {
        println!("  Checksum matched");
    }
    if job.work.payload_syncs != 0 {
        println!(
            "  Work: checkpoints={} syncs={} transfer_ms={} verify_ms={} publish_ms={}",
            job.work.checkpoint_commits,
            job.work.payload_syncs,
            job.work.transfer.as_millis(),
            job.work.verification.as_millis(),
            job.work.publication.as_millis()
        );
    }
}

async fn fixture() -> std::io::Result<()> {
    use sha2::{Digest, Sha256};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let body: std::sync::Arc<Vec<u8>> = (0..1_048_576)
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect::<Vec<_>>()
        .into();
    println!("Fixture URL: http://{addr}/vezru-fixture.bin");
    println!("Expected bytes: {}", body.len());
    println!(
        "Expected SHA-256: {}",
        hex::encode(Sha256::digest(body.as_slice()))
    );
    println!("Bound to loopback only. Press Ctrl+C to stop.");
    loop {
        let (mut socket, _) = listener.accept().await?;
        let body = body.clone();
        tokio::spawn(async move {
            let mut req = [0; 4096];
            let _ = socket.read(&mut req).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=vezru-fixture.bin\r\nConnection: close\r\n\r\n",
                body.len()
            );
            if socket.write_all(header.as_bytes()).await.is_ok() {
                let _ = socket.write_all(&body).await;
            }
        });
    }
}
