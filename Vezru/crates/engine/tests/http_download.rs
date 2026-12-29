use std::sync::Arc;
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
    let body = Arc::new(body);
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut request = [0; 2048];
            let _ = s.read(&mut request).await;
            let framing = if chunked {
                "Transfer-Encoding: chunked\r\n".to_owned()
            } else {
                String::new()
            };
            let connection = if chunked { "keep-alive" } else { "close" };
            let h =
                format!("HTTP/1.1 {status}\r\n{headers}{framing}Connection: {connection}\r\n\r\n");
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
