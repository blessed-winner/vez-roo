use clap::{Parser, Subcommand};
use std::path::PathBuf;
use vezru_engine::DownloadEngine;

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
}
#[tokio::main]
async fn main() {
    let args = Args::parse();
    let result = match args.command {
        Command::Get { url, dir, sha256 } => match DownloadEngine::new() {
            Ok(engine) => match engine.download(&url, &dir, sha256.as_deref()).await {
                Ok(done) => {
                    println!("Saved {} bytes to {}", done.bytes, done.path.display());
                    println!("SHA-256: {}", done.sha256);
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            },
            Err(e) => Err(e.to_string()),
        },
        Command::Fixture => fixture().await.map_err(|e| e.to_string()),
    };
    if let Err(error) = result {
        eprintln!("vezru: {error}");
        std::process::exit(1);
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
