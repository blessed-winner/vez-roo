//! A disposable idle-owner workload for process memory and CPU measurements.
#[cfg(windows)]
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::{collections::BTreeMap, path::PathBuf, time::Duration};
    use vezru_engine::queue::{Engine, EngineOptions};

    let state_directory = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("supply a new disposable benchmark directory")?,
    );
    std::fs::create_dir(&state_directory)?;
    let engine = Engine::open(EngineOptions {
        state_directory,
        staging_root: None,
        approved_destinations: BTreeMap::new(),
        loopback_fixtures: true,
    })
    .await?;
    println!("Idle owner ready");
    tokio::time::sleep(Duration::from_secs(4)).await;
    drop(engine);
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The persistent queue benchmark requires Windows.");
}
