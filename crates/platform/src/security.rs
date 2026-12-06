//! Windows access control: which user a process runs as, and security descriptors that let
//! in only this user and SYSTEM, in place of Unix's `0600`/`0700` modes.

use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::{
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WIN32_ERROR,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// The SID this process runs as.
pub(crate) fn current_user() -> &'static str {
    static USER: LazyLock<String> = LazyLock::new(|| {
        // SAFETY: the pseudo-handle for this process needs no closing.
        token_user(unsafe { GetCurrentProcess() }).expect("a process can read its own token")
    });

    &USER
}

/// The SID process `pid` runs as.
pub(crate) fn process_user(pid: u32) -> io::Result<String> {
    // SAFETY: plain call; a null result is checked.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle this function owns.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };

    token_user(process.as_raw_handle())
}

/// Gives an existing file or folder a DACL letting in only this user and SYSTEM, without
/// inherited entries. A folder's entries are inherited by everything inside it.
pub(crate) fn make_private(path: &Path, folder: bool) -> io::Result<()> {
    let descriptor = Descriptor::private(folder)?;
    let (mut present, mut defaulted, mut dacl) = (0, 0, null_mut::<ACL>());
    // SAFETY: `descriptor` is a valid descriptor; the out-pointers are live locals.
    if unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `path` is NUL-terminated and `dacl` points into `descriptor`, alive here.
    let error: WIN32_ERROR = unsafe {
        SetNamedSecurityInfoW(
            wide(path.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            dacl,
            null(),
        )
    };

    match error {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

/// Creates a new file for writing that only this user and SYSTEM can open, from its first
/// moment. Fails if it exists.
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    let descriptor = Descriptor::private(false)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };

    // SAFETY: `path` is NUL-terminated and `attributes` and its descriptor outlive the call.
    let handle = unsafe {
        CreateFileW(
            wide(path.as_os_str()).as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: a fresh file handle, owned from here on.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// The SDDL string of a DACL letting in only this user and SYSTEM, protected from
/// inheritance; a folder's entries are passed on to what's inside.
pub(crate) fn private_sddl(folder: bool) -> String {
    let inherit = if folder { "OICI" } else { "" };

    format!(
        "D:P(A;{inherit};FA;;;SY)(A;{inherit};FA;;;{})",
        current_user()
    )
}

/// A security descriptor allocated by Windows.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn private(folder: bool) -> io::Result<Self> {
        let mut descriptor = null_mut();
        // SAFETY: the string is NUL-terminated; the result is freed on drop.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(std::ffi::OsStr::new(&private_sddl(folder))).as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0) };
    }
}

/// The SID string of the user a process's token belongs to.
fn token_user(process: HANDLE) -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: `process` is a valid process handle; a zero result is checked.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle this function owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    let mut len = 0;
    // SAFETY: a size query: it fails with the size it needs written to `len`.
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut len) };
    // u64s, so the buffer is aligned for TOKEN_USER.
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buffer` holds `len` bytes.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            len,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: filled in as a TOKEN_USER by the call above, and aligned.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };

    let mut sid = null_mut();
    // SAFETY: the SID points into `buffer`; the string is freed below.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a NUL-terminated string from ConvertSidToStringSidW, freed right after.
    let string = unsafe {
        let len = (0..).take_while(|&i| *sid.add(i) != 0).count();
        let string = String::from_utf16_lossy(std::slice::from_raw_parts(sid, len));
        LocalFree(sid.cast());
        string
    };

    Ok(string)
}

/// A NUL-terminated UTF-16 copy of `text`.
fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}
