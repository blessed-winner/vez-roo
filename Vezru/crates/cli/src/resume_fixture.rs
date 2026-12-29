use sha2::{Digest, Sha256};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const FULL: usize = 10 * 1024 * 1024;
const DROP_AT: usize = 7 * 1024 * 1024;

pub(super) async fn serve(hold_after_cut: bool) -> io::Result<()> {
    let server = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = server.local_addr()?;
    let first = bytes(0);
    let changed = bytes(1);
    println!("Stable URL: http://{address}/stable.bin");
    println!("Stable SHA-256: {}", hex::encode(Sha256::digest(&first)));
    println!("Changed URL: http://{address}/changed.bin");
    println!(
        "Changed final SHA-256: {}",
        hex::encode(Sha256::digest(&changed))
    );
    let behavior = if hold_after_cut { "holds" } else { "drops" };
    println!(
        "Total bytes: {FULL}. First response on each URL {behavior} at {DROP_AT} bytes (70%)."
    );
    let stable_started = AtomicBool::new(false);
    let changed_started = AtomicBool::new(false);
    loop {
        let (socket, _) = server.accept().await?;
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(if hold_after_cut { 120 } else { 10 }),
            respond(
                socket,
                &first,
                &changed,
                &stable_started,
                &changed_started,
                hold_after_cut,
            ),
        )
        .await;
    }
}

fn bytes(version: usize) -> Vec<u8> {
    (0..FULL)
        .map(|i| ((i * 31 + 7 + version) % 251) as u8)
        .collect()
}

async fn respond(
    socket: TcpStream,
    first: &[u8],
    changed: &[u8],
    stable_started: &AtomicBool,
    changed_started: &AtomicBool,
    hold_after_cut: bool,
) -> io::Result<()> {
    let mut socket = BufReader::new(socket);
    let mut headers = Vec::new();
    while headers.len() < 8192 {
        let Some(byte) = socket.fill_buf().await?.first().copied() else {
            return Ok(());
        };
        socket.consume(1);
        headers.push(byte);
        if headers.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let Ok(request) = std::str::from_utf8(&headers) else {
        return Ok(());
    };
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1));
    let (body, tag, filename, drop) = match path {
        Some("/stable.bin") => (
            first,
            "\"stable-v1\"",
            "stable.bin",
            !stable_started.swap(true, Ordering::SeqCst),
        ),
        Some("/changed.bin") if !changed_started.swap(true, Ordering::SeqCst) => {
            (first, "\"changed-v1\"", "changed.bin", true)
        }
        Some("/changed.bin") => (changed, "\"changed-v2\"", "changed.bin", false),
        _ => {
            return socket
                .get_mut()
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    };
    let header = |name: &str| {
        request
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    let start = header("Range")
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.strip_suffix('-'))
        .and_then(|range| range.parse::<usize>().ok())
        .filter(|offset| *offset < FULL && header("If-Range") == Some(tag) && !drop);
    let (status, range, start, end) = match start {
        Some(start) => (
            "206 Partial Content",
            format!("Content-Range: bytes {start}-{}/{FULL}\r\n", FULL - 1),
            start,
            FULL,
        ),
        None => (
            "200 OK",
            String::new(),
            0,
            if drop { DROP_AT } else { FULL },
        ),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\n{range}Content-Length: {}\r\nETag: {tag}\r\nContent-Disposition: attachment; filename={filename}\r\nConnection: close\r\n\r\n",
        FULL - start
    );
    let socket = socket.get_mut();
    socket.write_all(response.as_bytes()).await?;
    socket.write_all(&body[start..end]).await?;
    if drop && hold_after_cut {
        let mut probe = [0];
        let _ = socket.read(&mut probe).await?;
    }
    socket.shutdown().await
}
