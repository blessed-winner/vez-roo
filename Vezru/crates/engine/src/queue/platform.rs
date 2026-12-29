use super::{QueueError, Result};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr,
};

#[repr(C)]
struct Blob {
    size: u32,
    data: *mut u8,
}

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        input: *const Blob,
        description: *const u16,
        entropy: *const Blob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
    fn CryptUnprotectData(
        input: *const Blob,
        description: *mut *mut u16,
        entropy: *const Blob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn GetFileInformationByHandle(file: *mut c_void, information: *mut FileInformation) -> i32;
    fn SystemTimeToFileTime(system: *const [u16; 8], file: *mut [u32; 2]) -> i32;
}

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpTimeToSystemTime(text: *const u16, output: *mut [u16; 8]) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHGetKnownFolderPath(
        folder: *const Guid,
        flags: u32,
        token: *mut c_void,
        path: *mut *mut u16,
    ) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(address: *mut c_void);
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

pub(super) fn downloads_folder() -> Result<PathBuf> {
    const DOWNLOADS: Guid = Guid(
        0x374de290,
        0x123f,
        0x4565,
        [0x91, 0x64, 0x39, 0xc4, 0x92, 0x5e, 0x46, 0x7b],
    );
    let mut path = ptr::null_mut();
    // SAFETY: The known-folder API supplies a NUL-terminated COM allocation on success.
    unsafe {
        let status = SHGetKnownFolderPath(&DOWNLOADS, 0x4000, ptr::null_mut(), &mut path);
        let result = if status >= 0 && !path.is_null() {
            let mut length = 0;
            while *path.add(length) != 0 {
                length += 1;
            }
            Ok(std::ffi::OsString::from_wide(std::slice::from_raw_parts(path, length)).into())
        } else {
            Err(QueueError::Destination)
        };
        CoTaskMemFree(path.cast());
        result
    }
}

pub(super) fn retry_after(value: &str) -> Option<u64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value
            .parse::<u64>()
            .ok()
            .or(Some(i64::MAX as u64 / 2))
            .map(|seconds| seconds.min(i64::MAX as u64 / 2));
    }
    if value.len() < 20 || !value.contains(':') {
        return None;
    }
    let mut system = [0; 8];
    let mut file = [0; 2];
    let value = value.encode_utf16().chain([0]).collect::<Vec<_>>();
    // SAFETY: The input is terminated and the output arrays match SYSTEMTIME and FILETIME.
    unsafe {
        if WinHttpTimeToSystemTime(value.as_ptr(), &mut system) == 0
            || SystemTimeToFileTime(&system, &mut file) == 0
        {
            return None;
        }
    }
    let seconds = ((u64::from(file[1]) << 32) | u64::from(file[0])) / 10_000_000;
    Some(
        seconds
            .saturating_sub(11_644_473_600)
            .saturating_sub(super::now()),
    )
}

#[repr(C)]
#[derive(Default)]
struct FileInformation {
    attributes: u32,
    times: [[u32; 2]; 3],
    volume: u32,
    size: [u32; 2],
    links: u32,
    index: [u32; 2],
}

pub(super) fn identity(file: &File) -> io::Result<String> {
    let mut info = FileInformation::default();
    // SAFETY: The live File owns the handle, and the output matches BY_HANDLE_FILE_INFORMATION.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(format!(
        "{:08x}{:08x}{:08x}",
        info.volume, info.index[0], info.index[1]
    ))
}

pub(super) fn protect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, true)
}

pub(super) fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, false)
}

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let mut data = data.to_vec();
    let input = Blob {
        size: data.len().try_into().map_err(|_| QueueError::Link)?,
        data: data.as_mut_ptr(),
    };
    let mut output = Blob {
        size: 0,
        data: ptr::null_mut(),
    };
    // SAFETY: Buffers live for the calls. No machine-wide flag is supplied, and
    // CRYPTPROTECT_UI_FORBIDDEN prevents prompts. DPAPI allocates its output.
    unsafe {
        let status = if protect {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                &mut output,
            )
        };
        if status == 0 || output.data.is_null() {
            return Err(QueueError::Link);
        }
        let bytes = std::slice::from_raw_parts(output.data, output.size as usize).to_vec();
        LocalFree(output.data.cast());
        Ok(bytes)
    }
}

pub(super) fn encode_path(path: &Path) -> String {
    hex::encode(
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

pub(super) fn decode_path(value: &str) -> Result<PathBuf> {
    let data = hex::decode(value).map_err(|_| QueueError::Record)?;
    if data.len() % 2 != 0 {
        return Err(QueueError::Record);
    }
    let units = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|x| u16::from_le_bytes(*x))
        .collect::<Vec<_>>();
    Ok(std::ffi::OsString::from_wide(&units).into())
}

type RowCallback =
    unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int;

#[link(name = "winsqlite3")]
unsafe extern "C" {
    fn sqlite3_open16(path: *const u16, db: *mut *mut c_void) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_exec(
        db: *mut c_void,
        sql: *const c_char,
        callback: Option<RowCallback>,
        data: *mut c_void,
        error: *mut *mut c_char,
    ) -> c_int;
}

pub(super) struct Database(*mut c_void);

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let path = path
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let mut pointer = ptr::null_mut();
        // SAFETY: Path is NUL-terminated UTF-16. The pointer is owned by Self
        // even when SQLite opens an error handle for a failed operation.
        let status = unsafe { sqlite3_open16(path.as_ptr(), &mut pointer) };
        let db = Self(pointer);
        if status != 0 || pointer.is_null() {
            return Err(QueueError::Database(status));
        }
        db.exec("PRAGMA synchronous=FULL; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS jobs(id INTEGER PRIMARY KEY AUTOINCREMENT, record TEXT NOT NULL); CREATE TABLE IF NOT EXISTS cooldowns(origin TEXT PRIMARY KEY, until INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS blocks(job INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE, pos INTEGER NOT NULL, size INTEGER NOT NULL, hash TEXT NOT NULL, PRIMARY KEY(job, pos));")?;
        Ok(db)
    }

    pub fn exec(&self, sql: &str) -> Result<Vec<String>> {
        let sql = CString::new(sql).map_err(|_| QueueError::Record)?;
        let mut rows = Vec::<String>::new();
        // SAFETY: SQLite calls collect synchronously with the supplied context.
        // All queries return a single non-NULL ASCII text column.
        let status = unsafe {
            sqlite3_exec(
                self.0,
                sql.as_ptr(),
                Some(collect),
                (&mut rows as *mut Vec<String>).cast(),
                ptr::null_mut(),
            )
        };
        if status == 0 {
            Ok(rows)
        } else {
            Err(QueueError::Database(status))
        }
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: This is the only owner and all exec callbacks have finished.
            unsafe {
                sqlite3_close(self.0);
            }
        }
    }
}

unsafe extern "C" fn collect(
    context: *mut c_void,
    count: c_int,
    values: *mut *mut c_char,
    _: *mut *mut c_char,
) -> c_int {
    if count != 1 || values.is_null() {
        return 1;
    }
    // SAFETY: SQLite provides count entries for this callback. The caller
    // passed an exclusive pointer to a live Vec<String>.
    unsafe {
        let item = *values;
        if item.is_null() {
            return 1;
        }
        let Ok(value) = CStr::from_ptr(item).to_str() else {
            return 1;
        };
        (*context.cast::<Vec<String>>()).push(value.to_owned());
    }
    0
}
