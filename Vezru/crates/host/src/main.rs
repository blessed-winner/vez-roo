#[cfg(windows)]
mod windows;

#[cfg(windows)]
#[tokio::main(worker_threads = 2)]
async fn main() {
    if windows::run().await.is_err() {
        eprintln!("Vezru host stopped. Check the local configuration and Chrome extension ID.");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Vezru Native Messaging requires Windows.");
}
