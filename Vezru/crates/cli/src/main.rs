use clap::{Parser, Subcommand, error::ErrorKind};
use std::path::PathBuf;
use vezru_engine::{DownloadEngine, Progress};

#[derive(Parser)]
#[command(
    name = "vezru",
    version,
    about = "Vezru download manager development CLI"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Download one direct HTTP(S) file.
    Get {
        url: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
    },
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
        #[arg(long, global = true)]
        state_dir: Option<PathBuf>,
        #[command(subcommand)]
        command: QueueCommand,
    },
}

#[cfg(windows)]
mod resume_fixture;

#[cfg(windows)]
#[derive(Subcommand)]
enum QueueCommand {
    Add {
        url: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
    },
    List,
    Run {
        #[arg(long)]
        once: bool,
        #[arg(long)]
        interactive: bool,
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
        Command::Get { url, dir, sha256 } => match DownloadEngine::new() {
            Ok(engine) => match engine
                .download_with_progress(&url, &dir, sha256.as_deref(), report_progress)
                .await
            {
                Ok(done) => {
                    println!("Saved {} bytes to {}", done.bytes, done.path.display());
                    println!("SHA-256: {}", done.sha256);
                    if sha256.is_some() {
                        println!("Checksum matched");
                    } else if done.expected_bytes.is_some() {
                        println!("Size checked");
                    } else {
                        println!("Transfer finished · size unknown");
                    }
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            },
            Err(e) => Err(e.to_string()),
        },
        Command::Fixture => fixture().await.map_err(|e| e.to_string()),
        #[cfg(windows)]
        Command::ResumeFixture { hold_after_cut } => resume_fixture::serve(hold_after_cut)
            .await
            .map_err(|e| e.to_string()),
        #[cfg(windows)]
        Command::Queue { state_dir, command } => run_queue(state_dir, command)
            .await
            .map_err(|error| error.to_string()),
    };
    if let Err(error) = result {
        eprintln!("vezru: {error}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
async fn run_queue(
    state_dir: Option<PathBuf>,
    command: QueueCommand,
) -> Result<(), vezru_engine::queue::QueueError> {
    use vezru_engine::queue::{Action, Queue, State, default_path};
    let dir = state_dir.map_or_else(default_path, Ok)?;
    let mut queue = Queue::open(&dir)?;
    match command {
        QueueCommand::Add { url, dir, sha256 } => {
            let id = queue.add(&url, &dir, sha256.as_deref())?;
            println!("Job {id} queued");
        }
        QueueCommand::List => {}
        QueueCommand::Run { once, interactive } => {
            let (commands, controls) = tokio::sync::mpsc::channel(8);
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
            queue.run(once, controls).await?;
        }
        QueueCommand::Pause { id } => queue.action(id, Action::Pause)?,
        QueueCommand::Resume { id } => queue.action(id, Action::Resume)?,
        QueueCommand::Retry { id } => queue.action(id, Action::Retry)?,
        QueueCommand::Cancel { id } => queue.action(id, Action::Cancel)?,
        QueueCommand::Discard { id } => queue.action(id, Action::Discard)?,
        QueueCommand::ReplaceLink { id, url, sha256 } => {
            queue.replace_link(id, &url, sha256.as_deref())?
        }
        QueueCommand::ClearHistory => queue.clear_history()?,
    }
    for job in queue.reports() {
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
        if let Some(path) = job.saved_path {
            println!("  Saved to: {}", path.display());
        }
        if let Some(hash) = job.sha256 {
            println!("  SHA-256: {hash}");
        }
        if job.state == State::Complete && job.checksum_matched {
            println!("  Checksum matched");
        }
    }
    Ok(())
}

fn report_progress(progress: Progress) {
    let size = match progress.total {
        Some(total) => format!("{} / {} bytes", progress.bytes, total),
        None => format!("{} bytes (total unknown)", progress.bytes),
    };
    if let Some(eta) = progress.eta {
        eprintln!(
            "{size} · {:.1} KiB/s · about {} s left",
            progress.bytes_per_second / 1024.0,
            eta.as_secs()
        );
    } else if progress.bytes_per_second > 0.0 {
        eprintln!("{size} · {:.1} KiB/s", progress.bytes_per_second / 1024.0);
    } else {
        eprintln!("{size}");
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
