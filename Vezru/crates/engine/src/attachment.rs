//! Narrow binding to the Windows Attachment Execution Service.
use std::{
    ffi::{OsStr, c_void},
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
};

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const ATTACHMENT_SERVICES: Guid = Guid(
    0x4125dd96,
    0xe03a,
    0x4103,
    [0x8f, 0x70, 0xe0, 0x59, 0x7d, 0x80, 0x3b, 0x9c],
);
const ATTACHMENT_EXECUTE: Guid = Guid(
    0x73db1241,
    0x1e85,
    0x4581,
    [0x8e, 0x4f, 0xa8, 0x1e, 0x1d, 0x0f, 0x8c, 0x57],
);

#[repr(C)]
struct Interface {
    vtable: *const Vtable,
}

type StringMethod = unsafe extern "system" fn(*mut Interface, *const u16) -> i32;
type SimpleMethod = unsafe extern "system" fn(*mut Interface) -> i32;

// Order matches IAttachmentExecuteVtbl in the Windows SDK. Unused entries
// are represented as function pointers and are never called.
#[repr(C)]
struct Vtable {
    query_interface: unsafe extern "system" fn(),
    add_ref: unsafe extern "system" fn(),
    release: unsafe extern "system" fn(*mut Interface) -> u32,
    set_client_title: unsafe extern "system" fn(),
    set_client_guid: unsafe extern "system" fn(),
    set_local_path: StringMethod,
    set_file_name: StringMethod,
    set_source: StringMethod,
    set_referrer: unsafe extern "system" fn(),
    check_policy: unsafe extern "system" fn(),
    prompt: unsafe extern "system" fn(),
    save: SimpleMethod,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, apartment: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: *mut c_void,
        context: u32,
        iid: *const Guid,
        object: *mut *mut c_void,
    ) -> i32;
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This guard exists only after successful initialization on this thread.
        unsafe { CoUninitialize() }
    }
}

struct Attachment(*mut Interface);
impl Drop for Attachment {
    fn drop(&mut self) {
        // SAFETY: The guard owns one reference obtained from CoCreateInstance.
        unsafe {
            ((*(*self.0).vtable).release)(self.0);
        }
    }
}

fn check(status: i32, operation: &str) -> io::Result<()> {
    if status < 0 {
        Err(io::Error::other(format!(
            "{operation} returned HRESULT 0x{:08X}",
            status as u32
        )))
    } else {
        Ok(())
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

pub(super) fn save(path: &Path, source: &reqwest::Url) -> io::Result<()> {
    let source = wide(OsStr::new(source.as_str()));
    let name = wide(
        path.file_name()
            .ok_or_else(|| io::Error::other("attachment has no name"))?,
    );
    let path = wide(path.as_os_str());
    // SAFETY: Calls are synchronous on the initializing thread. The GUIDs,
    // vtable and UTF-16 buffers match the SDK ABI and are valid for each call.
    // Drop order releases the interface before uninitializing the apartment.
    unsafe {
        check(CoInitializeEx(ptr::null_mut(), 2), "COM initialization")?;
        let _apartment = Apartment;
        let mut object = ptr::null_mut();
        check(
            CoCreateInstance(
                &ATTACHMENT_SERVICES,
                ptr::null_mut(),
                1,
                &ATTACHMENT_EXECUTE,
                &mut object,
            ),
            "attachment service creation",
        )?;
        if object.is_null() {
            return Err(io::Error::other("attachment service returned no interface"));
        }
        let attachment = Attachment(object.cast());
        let methods = &*(*attachment.0).vtable;
        check(
            (methods.set_file_name)(attachment.0, name.as_ptr()),
            "setting attachment name",
        )?;
        check(
            (methods.set_source)(attachment.0, source.as_ptr()),
            "setting attachment source",
        )?;
        check(
            (methods.set_local_path)(attachment.0, path.as_ptr()),
            "setting attachment path",
        )?;
        // Save applies the attachment policy for storing the file.
        // CheckPolicy and Execute deal with opening the attachment.
        let saved = (methods.save)(attachment.0);
        check(saved, "Windows attachment save")?;
        if saved != 0 {
            return Err(io::Error::other(
                "Windows did not confirm the attachment was saved",
            ));
        }
        Ok(())
    }
}
