use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::{self, Read, Write},
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use tokio::sync::{broadcast, mpsc};
use vezru_engine::queue::{
    Action, Engine, EngineCommand, EngineOptions, EngineResponse, JobFilter, JobReport, Queue,
    QueueError, default_destination, default_path,
};

const MAX_FRAME: usize = 256 * 1024;
const CATEGORIES: [&str; 7] = [
    "Videos",
    "Audio",
    "Images",
    "Documents",
    "Archives",
    "Programs",
    "Other",
];
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    extension_id: String,
    state_directory: Option<PathBuf>,
    staging_root: Option<PathBuf>,
    destination_root: Option<PathBuf>,
    #[serde(default)]
    overrides: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    custom_destinations: Vec<PathBuf>,
}

struct Request {
    id: String,
    command: Command,
}

#[derive(Deserialize)]
#[serde(
    tag = "command",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Command {
    Hello {
        version: u16,
    },
    Folders,
    PickFolder,
    OpenFolder {
        folder: u32,
    },
    SetFolder {
        category: String,
        folder: u32,
    },
    ResetFolder {
        category: String,
    },
    SetTransferMode {
        adaptive_ranges: bool,
        save_data: bool,
    },
    Preview {
        url: String,
    },
    Submit {
        url: String,
        filename: Option<String>,
        destination: u32,
        token: String,
        deferred: bool,
    },
    List {
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        scope: String,
        #[serde(default)]
        search: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        from: Option<u64>,
        #[serde(default)]
        until: Option<u64>,
    },
    Details {
        job: String,
    },
    Act {
        job: String,
        generation: String,
        action: String,
    },
    ReplaceLink {
        job: String,
        generation: String,
        url: String,
    },
    PauseAll,
    ClearHistory,
    Reveal {
        job: String,
    },
}

pub(super) async fn run() -> Result<()> {
    let (mut configuration, origin, fixtures) = launch()?;
    let mut output = io::stdout().lock();
    let (sender, mut frames) = mpsc::channel(8);
    std::thread::Builder::new()
        .name("vezru-stdin".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                match read_frame(&mut input) {
                    Ok(Some(frame)) if !sender.is_closed() => {
                        if sender.blocking_send(Ok(frame)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = sender.blocking_send(Err(()));
                        break;
                    }
                    _ => break,
                }
            }
        })?;

    let Some(Ok(bytes)) = frames.recv().await else {
        return Ok(());
    };
    let request = match parse(&bytes) {
        Ok(request) => request,
        Err(_) => {
            send(
                &mut output,
                &failure("", "InvalidMessage", "The bridge request is invalid."),
            )?;
            return Ok(());
        }
    };
    if !matches!(request.command, Command::Hello { version: 1 }) {
        send(
            &mut output,
            &failure(
                &request.id,
                "Protocol",
                "Reload the extension and update the Vezru host.",
            ),
        )?;
        return Ok(());
    }
    let (engine, folders) = match open(configuration.clone(), fixtures).await {
        Ok(result) => result,
        Err(error) => {
            let (kind, message) = if matches!(
                error.downcast_ref::<QueueError>(),
                Some(QueueError::Owned)
            ) {
                (
                    "Owned",
                    "Another Vezru process owns this queue. Close that process and reconnect.",
                )
            } else {
                (
                    "Setup",
                    "The local queue or approved folders could not be opened. Check the Windows setup.",
                )
            };
            send(&mut output, &failure(&request.id, kind, message))?;
            return Ok(());
        }
    };
    let mut events = engine.subscribe();
    send(
        &mut output,
        &ack(
            &request.id,
            json!({"protocol":1,"engineVersion":env!("CARGO_PKG_VERSION"),"origin":origin,"folders":folders,"capabilities":["deferred","history","reveal","recovery"]}),
        ),
    )?;
    let mut counter = 0u64;
    loop {
        tokio::select! {
            frame = frames.recv() => match frame {
                Some(Ok(bytes)) => {
                    let message = match parse(&bytes) {
                        Ok(request) => {
                            counter = counter.checked_add(1).ok_or("request counter exhausted")?;
                            if matches!(&request.command, Command::PickFolder) {
                                let id=request.id;
                                match choose_and_save_folder(&mut configuration) {
                                    Ok(Some(folder)) => { let index=configuration.custom_destinations.iter().position(|path|path==&folder).ok_or("approved folder missing")?;send(&mut output,&ack(&id,json!({"added":true,"id":8+index,"label":folder.display().to_string(),"reconnect":true})))?;break; }
                                    Ok(None) => ack(&id,json!({"added":false,"cancelled":true})),
                                    Err(_) => failure(&id,"Folder","The selected folder could not be safely approved."),
                                }
                            } else if matches!(&request.command,Command::SetFolder{..}|Command::ResetFolder{..}) {
                                let id=request.id;
                                let result=match request.command {
                                    Command::SetFolder{category,folder}=>set_folder_mapping(&mut configuration,&folders,&category,folder),
                                    Command::ResetFolder{category}=>reset_folder_mapping(&mut configuration,&category),
                                    _=>unreachable!(),
                                };
                                match result { Ok(())=>{send(&mut output,&ack(&id,json!({"changed":true,"reconnect":true})))?;break;},Err(_)=>failure(&id,"Folder","The folder mapping could not be changed. The previous destination is still active.") }
                            } else {
                                dispatch(&engine, &folders, counter, request).await
                            }
                        }
                        Err(_) => failure("", "InvalidMessage", "The bridge request is invalid."),
                    };
                    send(&mut output, &message)?;
                }
                Some(Err(())) => {
                    send(&mut output, &failure("", "Framing", "The bridge frame is invalid."))?;
                    break;
                }
                None => break,
            },
            event = events.recv() => match event {
                Ok(event) => send(&mut output, &json!({"type":"event","sequence":event.sequence.to_string(),"jobId":event.id.to_string(),"job":event.job.as_ref().map(job_values)}))?,
                Err(broadcast::error::RecvError::Lagged(_)) => send(&mut output, &json!({"type":"resync"}))?,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = engine.closed() => break,
        }
    }
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), engine.shutdown()).await;
    Ok(())
}

fn launch() -> Result<(Config, String, bool)> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or("missing extension origin")?;
    let (path, argument, fixtures) = if cfg!(feature = "fixture-harness") && first == "--fixture" {
        (
            PathBuf::from(args.next().ok_or("missing fixture configuration")?),
            args.next().ok_or("missing fixture origin")?,
            true,
        )
    } else {
        (
            std::env::current_exe()?.with_file_name("vezru-host.json"),
            first,
            false,
        )
    };
    let origin = argument
        .into_string()
        .map_err(|_| "invalid extension origin")?;
    let config: Config = serde_json::from_slice(&read_config(&path)?)?;
    if !valid_extension_id(&config.extension_id)
        || (origin != format!("chrome-extension://{}/", config.extension_id)
            && origin != format!("chrome-extension://{}", config.extension_id))
    {
        return Err("extension origin is not approved".into());
    }
    if let Some(window) = args.next()
        && !window
            .to_str()
            .and_then(|text| text.strip_prefix("--parent-window="))
            .is_some_and(|value| value.parse::<usize>().is_ok())
    {
        return Err("invalid Chrome parent window".into());
    }
    if args.next().is_some() {
        return Err("unexpected arguments".into());
    }
    Ok((config, origin, fixtures))
}

fn valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'a'..=b'p'))
}

fn read_config(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?.take(32769).read_to_end(&mut data)?;
    if data.len() > 32768 {
        return Err("configuration too large".into());
    }
    Ok(data)
}

#[repr(C)]
struct BrowseInfo {
    owner: *mut std::ffi::c_void,
    root: *mut std::ffi::c_void,
    display: *mut u16,
    title: *const u16,
    flags: u32,
    callback: Option<unsafe extern "system" fn(*mut std::ffi::c_void, u32, isize, isize) -> i32>,
    parameter: isize,
    image: i32,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHBrowseForFolderW(info: *mut BrowseInfo) -> *mut std::ffi::c_void;
    fn SHGetPathFromIDListW(item: *const std::ffi::c_void, path: *mut u16) -> i32;
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(address: *mut std::ffi::c_void);
    fn CoInitializeEx(reserved: *mut std::ffi::c_void, co_init: u32) -> i32;
    fn CoUninitialize();
}

fn pick_folder() -> Option<PathBuf> {
    // SAFETY: The shell dialog runs on a dedicated thread with its own STA apartment.
    if unsafe { CoInitializeEx(std::ptr::null_mut(), 0x2) } < 0 {
        return None;
    }
    let title = "Choose an approved Vezru download folder"
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let mut display = [0u16; 260];
    let mut info = BrowseInfo {
        owner: std::ptr::null_mut(),
        root: std::ptr::null_mut(),
        display: display.as_mut_ptr(),
        title: title.as_ptr(),
        flags: 0x0001 | 0x0040 | 0x0200,
        callback: None,
        parameter: 0,
        image: 0,
    };
    // SAFETY: The structure and buffers remain alive through the synchronous shell dialog. The returned PIDL is freed below.
    let result = unsafe {
        let item = SHBrowseForFolderW(&mut info);
        if item.is_null() {
            None
        } else {
            let mut path = [0u16; 32768];
            let result = if SHGetPathFromIDListW(item, path.as_mut_ptr()) != 0 {
                let length = path
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(path.len());
                Some(PathBuf::from(std::ffi::OsString::from_wide(
                    &path[..length],
                )))
            } else {
                None
            };
            CoTaskMemFree(item);
            result
        }
    };
    // SAFETY: CoInitializeEx succeeded above on this same dedicated thread.
    unsafe {
        CoUninitialize();
    }
    result
}

fn choose_and_save_folder(config: &mut Config) -> Result<Option<PathBuf>> {
    if config.custom_destinations.len() >= 16 {
        return Err("too many custom folders".into());
    }
    let Some(selected) = std::thread::Builder::new()
        .name("vezru-folder-picker".into())
        .spawn(pick_folder)?
        .join()
        .map_err(|_| "folder picker stopped")?
    else {
        return Ok(None);
    };
    let path = selected.canonicalize()?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
        return Err("unsafe folder".into());
    }
    if config
        .custom_destinations
        .iter()
        .any(|existing| existing == &path)
        || config.overrides.values().any(|existing| existing == &path)
    {
        return Ok(Some(path));
    }
    let state = config
        .state_directory
        .clone()
        .map_or_else(default_path, Ok)?;
    Queue::validate_layout(&state, &path)?;
    Queue::prepare_approved_folder(&path)?;
    config.custom_destinations.push(path.clone());
    save_config(config)?;
    Ok(Some(path))
}

fn save_config(config: &Config) -> Result<()> {
    let config_path = std::env::current_exe()?.with_file_name("vezru-host.json");
    if fs::symlink_metadata(&config_path)?.file_attributes() & 0x400 != 0 {
        return Err("unsafe configuration".into());
    }
    let encoded = serde_json::to_vec_pretty(config)?;
    let temporary = config_path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(&encoded)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, &config_path)?;
    Ok(())
}

fn set_folder_mapping(config: &mut Config, folders: &Value, category: &str, id: u32) -> Result<()> {
    let index = CATEGORIES
        .iter()
        .position(|name| *name == category)
        .ok_or("unknown category")?;
    let folder = folders
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_u64) == Some(u64::from(id)))
        })
        .ok_or("unapproved folder")?;
    let path = folder
        .get("path")
        .and_then(Value::as_str)
        .ok_or("invalid folder")?;
    let path = PathBuf::from(path).canonicalize()?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
        return Err("unsafe folder".into());
    }
    let state = config
        .state_directory
        .clone()
        .map_or_else(default_path, Ok)?;
    Queue::validate_layout(&state, &path)?;
    let default_id = index as u32 + 1;
    let previous = config.overrides.get(category).cloned();
    if id == default_id {
        config.overrides.remove(category);
    } else {
        config.overrides.insert(category.to_owned(), path);
    }
    if let Err(error) = save_config(config) {
        if let Some(path) = previous {
            config.overrides.insert(category.to_owned(), path);
        } else {
            config.overrides.remove(category);
        }
        return Err(error);
    }
    Ok(())
}

fn reset_folder_mapping(config: &mut Config, category: &str) -> Result<()> {
    if !CATEGORIES.contains(&category) {
        return Err("unknown category".into());
    }
    let previous = config.overrides.remove(category);
    if let Err(error) = save_config(config) {
        if let Some(path) = previous {
            config.overrides.insert(category.to_owned(), path);
        }
        return Err(error);
    }
    Ok(())
}

fn open_approved_folder(folders: &Value, id: u32) -> Result<()> {
    let folder = folders
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_u64) == Some(u64::from(id)))
        })
        .ok_or("unapproved folder")?;
    if folder.get("available").and_then(Value::as_bool) == Some(false) {
        return Err("folder unavailable".into());
    }
    let path = folder
        .get("path")
        .and_then(Value::as_str)
        .ok_or("invalid folder")?;
    let path = PathBuf::from(path).canonicalize()?;
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err("invalid folder".into());
    }
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()?;
    Ok(())
}

async fn open(config: Config, fixtures: bool) -> Result<(Engine, Value)> {
    let state = config.state_directory.map_or_else(default_path, Ok)?;
    let root = config
        .destination_root
        .map_or_else(default_destination, Ok)?;
    if !root.is_absolute()
        || !state.is_absolute()
        || config
            .staging_root
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
    {
        return Err("configuration paths must be absolute".into());
    }
    if config
        .overrides
        .keys()
        .any(|name| !CATEGORIES.contains(&name.as_str()))
    {
        return Err("unknown destination category".into());
    }
    let mut approved = BTreeMap::new();
    let mut folders = Vec::new();
    for (index, name) in CATEGORIES.iter().enumerate() {
        let id = index as u32 + 1;
        let override_path = config.overrides.get(*name);
        let path = override_path.cloned().unwrap_or_else(|| root.join(name));
        if !path.is_absolute() || path.as_os_str().len() > 640 {
            return Err("invalid destination path".into());
        }
        Queue::validate_layout(&state, &path)?;
        let available = if override_path.is_some() && !path.try_exists().unwrap_or(false) {
            false
        } else {
            Queue::prepare_approved_folder(&path)?;
            true
        };
        folders.push(json!({"id":id,"name":name,"path":path,"available":available,"label":if override_path.is_some() { path.display().to_string() } else { format!("Vezru / {name}") }}));
        approved.insert(id, path);
    }
    for (index, path) in config.custom_destinations.iter().enumerate() {
        let id = 8u32
            .checked_add(index as u32)
            .ok_or("too many approved folders")?;
        if !path.is_absolute() {
            return Err("custom folder is not absolute".into());
        }
        Queue::validate_layout(&state, path)?;
        Queue::prepare_approved_folder(path)?;
        folders.push(json!({"id":id,"name":format!("Custom {}",index+1),"path":path,"available":true,"label":path.display().to_string()}));
        approved.insert(id, path.clone());
    }
    let engine = Engine::open(EngineOptions {
        state_directory: state,
        staging_root: config.staging_root,
        approved_destinations: approved,
        loopback_fixtures: fixtures,
    })
    .await?;
    Ok((engine, Value::Array(folders)))
}

fn parse(bytes: &[u8]) -> Result<Request> {
    let mut payload: Value = serde_json::from_slice(bytes)?;
    let id = payload
        .as_object_mut()
        .and_then(|fields| fields.remove("id"))
        .and_then(|id| id.as_str().map(str::to_owned))
        .ok_or("invalid request id")?;
    let request = Request {
        id,
        command: serde_json::from_value(payload)?,
    };
    if request.id.is_empty()
        || request.id.len() > 64
        || !request
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err("invalid request id".into());
    }
    Ok(request)
}

fn read_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    loop {
        match input.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    input.read_exact(&mut header[1..])?;
    let length = u32::from_ne_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame exceeds bounds",
        ));
    }
    let mut message = vec![0; length];
    input.read_exact(&mut message)?;
    Ok(Some(message))
}

fn send(output: &mut impl Write, message: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    if bytes.len() > MAX_FRAME {
        let id = message.get("id").and_then(Value::as_str).unwrap_or("");
        return send(
            output,
            &failure(id, "FrameTooLarge", "The result exceeded the bridge limit."),
        );
    }
    output.write_all(&(bytes.len() as u32).to_ne_bytes())?;
    output.write_all(&bytes)?;
    output.flush()?;
    Ok(())
}

fn ack(id: &str, data: Value) -> Value {
    json!({"type":"ack","id":id,"ok":true,"data":data})
}
fn failure(id: &str, code: &str, message: &str) -> Value {
    json!({"type":"ack","id":id,"ok":false,"error":{"code":code,"message":message}})
}

fn engine_command(command: Command) -> Option<EngineCommand> {
    Some(match command {
        Command::Hello { .. }
        | Command::Folders
        | Command::PickFolder
        | Command::OpenFolder { .. }
        | Command::SetFolder { .. }
        | Command::ResetFolder { .. } => return None,
        Command::SetTransferMode {
            adaptive_ranges,
            save_data,
        } => EngineCommand::SetTransferMode {
            adaptive_ranges,
            save_data,
        },
        Command::Preview { url } => EngineCommand::Preview { url },
        Command::Submit {
            url,
            filename,
            destination,
            token,
            deferred,
        } => EngineCommand::SubmitDownload {
            url,
            filename,
            destination,
            token,
            deferred,
        },
        Command::List {
            cursor,
            scope,
            search,
            kind,
            from,
            until,
        } => {
            if search.len() > 256
                || !matches!(
                    scope.as_str(),
                    "" | "transfers" | "complete" | "attention" | "paused"
                )
                || (!kind.is_empty() && !CATEGORIES.contains(&kind.as_str()))
            {
                return None;
            }
            let after = cursor.map(|text| text.parse()).transpose().ok()?;
            EngineCommand::Query {
                after,
                limit: 24,
                filter: JobFilter {
                    scope,
                    search,
                    kind,
                    from,
                    until,
                },
            }
        }
        Command::Details { job } => EngineCommand::Status {
            id: job.parse().ok()?,
        },
        Command::Act {
            job,
            generation,
            action,
        } => EngineCommand::Act {
            id: job.parse().ok()?,
            generation: generation.parse().ok()?,
            action: match action.as_str() {
                "Start" => Action::Start,
                "Pause" => Action::Pause,
                "Resume" => Action::Resume,
                "Retry" => Action::Retry,
                "Restart" => Action::Restart,
                "Cancel" => Action::Cancel,
                "Discard" => Action::Discard,
                _ => return None,
            },
        },
        Command::ReplaceLink {
            job,
            generation,
            url,
        } => EngineCommand::ReplaceLink {
            id: job.parse().ok()?,
            generation: generation.parse().ok()?,
            url,
            sha256: None,
        },
        Command::PauseAll => EngineCommand::PauseAll,
        Command::ClearHistory => EngineCommand::ClearCompleted,
        Command::Reveal { job } => EngineCommand::Reveal {
            id: job.parse().ok()?,
        },
    })
}

async fn dispatch(engine: &Engine, folders: &Value, number: u64, request: Request) -> Value {
    let Request { id, command } = request;
    let command = match command {
        Command::OpenFolder { folder } => {
            return match open_approved_folder(folders, folder) {
                Ok(()) => ack(&id, json!({"opened":true})),
                Err(_) => failure(
                    &id,
                    "FolderUnavailable",
                    "That approved folder is unavailable. Check the drive and try again.",
                ),
            };
        }
        command => command,
    };
    let command = match command {
        Command::Preview { url } => {
            return match engine.preview_metadata(&url).await {
                Ok((name, host, size)) => ack(&id, json!({"name":name,"host":host,"size":size})),
                Err(error) => failure(&id, "Preview", &error.to_string()),
            };
        }
        command => command,
    };
    if matches!(command, Command::Folders) {
        return ack(&id, folders.clone());
    }
    let Some(command) = engine_command(command) else {
        return failure(
            &id,
            "InvalidCommand",
            "The requested operation or argument is invalid.",
        );
    };
    match engine.execute(number, command).await {
        Ok(response) => match response.result {
            Ok(data) => ack(
                &id,
                match data {
                    EngineResponse::Job(job) => job_values(&job),
                    EngineResponse::Page(page) => {
                        json!({"jobs":page.jobs.iter().map(job_values).collect::<Vec<_>>(),"activeJobs":page.active_jobs.iter().map(job_values).collect::<Vec<_>>(),"cursor":page.next_after.map(|id|id.to_string()),"sequence":page.sequence.to_string(),"total":page.total,"aggregate":{"active":page.aggregate.active,"rate":page.aggregate.bytes_per_second,"pending":page.aggregate.pending,"paused":page.aggregate.paused,"queued":page.aggregate.queued,"attention":page.aggregate.attention}})
                    }
                    EngineResponse::Removed { id } => json!({"removed":id.to_string()}),
                    EngineResponse::Changed { accepted, rejected } => {
                        json!({"accepted":accepted,"rejected":rejected})
                    }
                    EngineResponse::Preview { name, host } => {
                        json!({"name":name,"host":host,"size":null})
                    }
                    EngineResponse::Revealed => json!({"revealed":true}),
                },
            ),
            Err(error) => failure(&id, &format!("{:?}", error.kind), &error.message),
        },
        Err(_) => failure(
            &id,
            "Disconnected",
            "The queue owner disconnected. Reconnect before sending another action.",
        ),
    }
}

fn file_kind(name: &str) -> &'static str {
    if name.to_ascii_lowercase().ends_with(".pdf") {
        return "pdf";
    }
    match vezru_engine::queue::file_category(name) {
        "Videos" => "video",
        "Audio" => "audio",
        "Archives" => "archive",
        "Images" => "image",
        _ => "document",
    }
}

fn job_values(job: &JobReport) -> Value {
    let rate = job.bytes_per_second;
    let name = job.filename.as_deref().unwrap_or("Download");
    let received = if job.state != vezru_engine::queue::State::Transferring {
        job.durable_bytes
    } else {
        job.reused_bytes
            .saturating_add(job.received_bytes)
            .max(job.durable_bytes)
    };
    json!({
        "id":job.id.to_string(),"generation":job.generation.to_string(),"name":name,"kind":file_kind(name),"state":format!("{:?}",job.state),
        "networkFetched":job.received_bytes.to_string(),"duplicateBytes":job.duplicate_bytes.to_string(),"total":job.total.map(|n|n.to_string()),"received":received.to_string(),"durable":job.durable_bytes.to_string(),"reused":job.reused_bytes.to_string(),
        "rate":rate,"etaSeconds":job.eta.map(|time|time.as_secs()),"retryAt":job.retry_at_unix_seconds,
        "updatedAt":job.updated_at,"origin":job.display_host,"retries":job.attempts.saturating_sub(1),"destination":job.destination,
        "bodyComplete":job.body_complete,"integrity":format!("{:?}",job.integrity),"sha256":job.sha256,"failure":job.failure.map(|kind|format!("{kind:?}")),"reason":job.reason,
        "actions":job.available_actions.iter().map(|action|format!("{action:?}")).collect::<Vec<_>>(),"canReplaceLink":job.can_replace_link
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    #[test]
    fn native_config_migration_defaults_custom_destinations_and_round_trips_them() {
        let old=br#"{"extensionId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","stateDirectory":null,"stagingRoot":null,"destinationRoot":null,"overrides":{}}"#;
        let mut config: Config = serde_json::from_slice(old).unwrap();
        assert!(config.custom_destinations.is_empty());
        config
            .custom_destinations
            .push(PathBuf::from("D:\\Vezru custom"));
        let restored: Config =
            serde_json::from_slice(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert_eq!(restored.custom_destinations, config.custom_destinations);
    }
    #[test]
    fn framing_rejects_oversize_and_partial_without_allocating_payload() {
        assert!(read_frame(&mut Cursor::new(((MAX_FRAME + 1) as u32).to_ne_bytes())).is_err());
        assert!(read_frame(&mut Cursor::new(vec![2, 0, 0, 0, 1])).is_err());
        assert!(
            read_frame(&mut Cursor::new(Vec::<u8>::new()))
                .unwrap()
                .is_none()
        );
        let mut bytes = Vec::new();
        send(&mut bytes, &json!({"id":"ab"})).unwrap();
        assert_eq!(
            read_frame(&mut Cursor::new(bytes)).unwrap().unwrap(),
            br#"{"id":"ab"}"#
        );
    }

    #[test]
    fn accepts_version_envelope_and_rejects_untrusted_controls() {
        assert!(parse(br#"{"id":"a","command":"hello","version":1}"#).is_ok());
        assert!(
            parse(
                br#"{"id":"b","command":"setTransferMode","adaptiveRanges":true,"saveData":false}"#
            )
            .is_ok()
        );
        assert!(parse(br#"{"id":"a","command":"shell","path":"example"}"#).is_err());
        assert!(parse(br#"{"id":"a","command":"submit","url":"https://example.org","destination":1,"token":"abcd","deferred":false,"path":"x"}"#).is_err());
    }
}
