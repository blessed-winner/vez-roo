use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use vezru_engine::{DownloadEngine, DownloadError};

async fn serve(status: &str, headers: &str, body: Vec<u8>, chunked: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let status = status.to_owned();
    let headers = headers.to_owned();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut request = [0; 2048];
            let _ = s.read(&mut request).await;
            let framing = if chunked {
                "Transfer-Encoding: chunked\r\n".to_owned()
            } else {
                String::new()
            };
            let h = format!("HTTP/1.1 {status}\r\n{headers}{framing}\r\n");
            let _ = s.write_all(h.as_bytes()).await;
            if chunked {
                let _ = s
                    .write_all(format!("{:X}\r\n", body.len()).as_bytes())
                    .await;
                let _ = s.write_all(&body).await;
                let _ = s.write_all(b"\r\n0\r\n\r\n").await;
            } else {
                let _ = s.write_all(&body).await;
            }
        }
    });
    format!("http://{addr}/file.bin")
}

#[tokio::test]
async fn ambiguous_response_is_retained_or_verified_by_expected_checksum() {
    let body = b"close delimited".to_vec();
    // HTTP/1.1 without an explicit Connection: close is still close-delimited
    // when there is neither a Content-Length nor a Transfer-Encoding.
    let url = serve("200 OK", "", body.clone(), false).await;
    let temp = dir();
    let engine = DownloadEngine::new().unwrap();
    let err = engine.download(&url, temp.path(), None).await.unwrap_err();
    let DownloadError::AmbiguousLength(path) = err else {
        panic!("{err}")
    };
    assert_eq!(path.file_name().unwrap(), "payload.part");
    assert_eq!(std::fs::read(path).unwrap(), body);
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    assert!(!temp.path().join("file.bin").exists());

    let url = serve("200 OK", "", body.clone(), false).await;
    let checksum = hex::encode(Sha256::digest(&body));
    let result = engine
        .download(&url, temp.path(), Some(&checksum))
        .await
        .unwrap();
    assert_eq!(std::fs::read(result.path).unwrap(), body);
}

#[tokio::test]
async fn redirects_use_final_filename_and_stop_after_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let final_url = format!(
        "http://{}/redirected.bin?secret=local-token",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 2048];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let url = serve(
        "302 Found",
        &format!("Location: {final_url}\r\nContent-Length: 0\r\n"),
        vec![],
        false,
    )
    .await;
    let temp = dir();
    let engine = DownloadEngine::new().unwrap();
    let result = engine.download(&url, temp.path(), None).await.unwrap();
    server.await.unwrap();
    assert_eq!(result.path.file_name().unwrap(), "redirected.bin");
    assert_eq!(std::fs::read(result.path).unwrap(), b"ok");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/loop?secret=do-not-log",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        for accepted in 1..=12 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 2048];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            let reply = format!(
                "HTTP/1.1 302 Found\r\nLocation: /loop{accepted}?secret=do-not-log\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            if accepted == 12 {
                panic!("redirect limit was not applied");
            }
        }
    });
    let temp = dir();
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        engine.download(&url, temp.path(), None),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(error, DownloadError::Request(message) if message.contains("redirect")));
    assert!(!format!("{error:?} {error}").contains("do-not-log"));
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    assert!(!server.is_finished());
    server.abort();
}

#[tokio::test]
async fn unsupported_codings_and_incomplete_chunks_do_not_publish() {
    for (headers, body) in [
        (
            "Content-Length: 3\r\nContent-Encoding: gzip\r\n",
            b"bad".as_slice(),
        ),
        ("Transfer-Encoding: chunked\r\n", b"3\r\nbad\r\n".as_slice()),
        (
            "Content-Length: 3\r\nContent-Length: 5\r\n",
            b"bad".as_slice(),
        ),
    ] {
        let url = serve("200 OK", headers, body.to_vec(), false).await;
        let temp = dir();
        assert!(
            DownloadEngine::new()
                .unwrap()
                .download(&url, temp.path(), None)
                .await
                .is_err(),
            "incorrectly accepted {headers:?}"
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test]
async fn success_and_zero_bytes_publish_exact_content() {
    for body in [b"correct bytes".to_vec(), vec![]] {
        let url = serve(
            "200 OK",
            &format!("Content-Length: {}\r\n", body.len()),
            body.clone(),
            false,
        )
        .await;
        let temp = dir();
        let result = DownloadEngine::new()
            .unwrap()
            .download(&url, temp.path(), None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(result.path).unwrap(), body);
    }
}
#[tokio::test]
async fn chunked_download_succeeds() {
    let body = b"chunked data".to_vec();
    let url = serve("200 OK", "", body.clone(), true).await;
    let temp = dir();
    let got = DownloadEngine::new()
        .unwrap()
        .download(&url, temp.path(), None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(got.path).unwrap(), body);
}

#[tokio::test]
async fn unknown_length_progress_reports_bytes_and_rate_without_eta() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 2048];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(650)).await;
        socket.write_all(b"1\r\nb\r\n0\r\n\r\n").await.unwrap();
    });
    let temp = dir();
    let mut updates = Vec::new();
    let result = DownloadEngine::new()
        .unwrap()
        .download_with_progress(
            &format!("http://{address}/progress.bin"),
            temp.path(),
            None,
            |event| updates.push(event),
        )
        .await
        .unwrap();
    server.await.unwrap();
    assert_eq!(std::fs::read(result.path).unwrap(), b"ab");
    assert_eq!(updates[0].bytes, 0);
    assert!(
        updates
            .iter()
            .all(|event| event.total.is_none() && event.eta.is_none())
    );
    assert!(
        updates
            .iter()
            .any(|event| event.bytes == 2 && event.bytes_per_second > 0.0)
    );
}

#[tokio::test]
async fn unsafe_header_filename_falls_back_to_the_url_filename() {
    let url = serve(
        "200 OK",
        "Content-Length: 2\r\nContent-Disposition: attachment; filename=\"..\\CON.txt\"\r\n",
        b"ok".to_vec(),
        false,
    )
    .await;
    let temp = dir();
    let result = DownloadEngine::new()
        .unwrap()
        .download(&url, temp.path(), None)
        .await
        .unwrap();
    assert_eq!(result.path.file_name().unwrap(), "file.bin");
    assert_eq!(std::fs::read(result.path).unwrap(), b"ok");
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
}
#[tokio::test]
async fn errors_never_publish_files() {
    let cases = [
        ("206 Partial Content", vec![1]),
        ("404 Not Found", b"bad".to_vec()),
        ("200 OK", b"<html>oops</html>".to_vec()),
    ];
    for (status, body) in cases {
        let headers = format!("Content-Length: {}\r\n", body.len());
        let url = serve(status, &headers, body, false).await;
        let temp = dir();
        assert!(
            DownloadEngine::new()
                .unwrap()
                .download(&url, temp.path(), None)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
#[tokio::test]
async fn wrong_hash_and_short_body_are_not_published() {
    let body = b"actual".to_vec();
    let url = serve("200 OK", "Content-Length: 6\r\n", body.clone(), false).await;
    let temp = dir();
    let err = DownloadEngine::new()
        .unwrap()
        .download(&url, temp.path(), Some(&"0".repeat(64)))
        .await
        .unwrap_err();
    assert!(matches!(err, DownloadError::HashMismatch { .. }));
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    let url = serve("200 OK", "Content-Length: 99\r\n", body, false).await;
    let temp = dir();
    assert!(
        DownloadEngine::new()
            .unwrap()
            .download(&url, temp.path(), None)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
}
#[tokio::test]
async fn collision_and_concurrent_names_are_preserved() {
    let url1 = serve("200 OK", "Content-Length: 1\r\n", vec![1], false).await;
    let url2 = serve("200 OK", "Content-Length: 1\r\n", vec![2], false).await;
    let temp = dir();
    std::fs::write(temp.path().join("file.bin"), b"keep").unwrap();
    let engine = DownloadEngine::new().unwrap();
    let (a, b) = tokio::join!(
        engine.download(&url1, temp.path(), None),
        engine.download(&url2, temp.path(), None)
    );
    assert!(a.is_ok() && b.is_ok());
    assert_eq!(
        std::fs::read(temp.path().join("file.bin")).unwrap(),
        b"keep"
    );
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 3);
    let mut received = [
        std::fs::read(a.unwrap().path).unwrap(),
        std::fs::read(b.unwrap().path).unwrap(),
    ];
    received.sort();
    assert_eq!(received, [vec![1], vec![2]]);
}
#[tokio::test]
async fn path_with_spaces_and_unicode_works() {
    let temp = dir();
    let nested = temp.path().join("space folder").join("Māori");
    let url = serve(
        "200 OK",
        "Content-Length: 2\r\nContent-Disposition: attachment; filename=report.txt\r\n",
        b"ok".to_vec(),
        false,
    )
    .await;
    let got = DownloadEngine::new()
        .unwrap()
        .download(&url, &nested, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(got.path).unwrap(), b"ok");
}
