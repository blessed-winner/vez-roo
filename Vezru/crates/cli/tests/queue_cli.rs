#![cfg(windows)]

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Command, Output},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct FixtureDirectory(PathBuf);

impl FixtureDirectory {
    fn new() -> Self {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "vezru-cli-{}-{}",
            std::process::id(),
            time.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_vezru"))
            .arg(format!("--state-dir={}", self.0.join("queue").display()))
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn add_alias_and_get_follow_the_same_persistent_job() {
    let temporary = FixtureDirectory::new();
    let target = temporary.0.join("files");
    let directory = format!("--dir={}", target.display());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/parity.bin", listener.local_addr().unwrap());
    let output = temporary.run(&["queue", "add", &url, &directory]);
    assert!(output.status.success(), "{output:?}");
    let output = temporary.run(&["add", &url, &directory]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Job 1 queued"));
    let output = temporary.run(&["pause", "1"]);
    assert!(output.status.success(), "{output:?}");
    let output = temporary.run(&["get", &url, &directory, "--once"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Job 1 Paused"));
    let output = temporary.run(&["resume", "1"]);
    assert!(output.status.success(), "{output:?}");
    let fixture = std::thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut buffer = [0; 2048];
        assert!(connection.read(&mut buffer).unwrap() > 0);
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
    });
    let output = temporary.run(&["get", &url, &directory, "--once"]);
    assert!(output.status.success(), "{output:?}");
    fixture.join().unwrap();
    assert_eq!(fs::read(target.join("parity.bin")).unwrap(), b"ok");
    let output = temporary.run(&["status", "1"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Job 1 Complete"));
}
