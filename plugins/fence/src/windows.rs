//! The way of Windows: an AppContainer. A program in one has rights of its own instead of the user's. It reaches a file only
//! if the file's list of rights names the container, and has no network without a capability for it, this computer included.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::Isolation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

fn done(ok: i32) -> io::Result<()> {
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// What a container may do with a folder and all that is in it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reach {
    /// Only see that this folder is there, not what is in it. Many programs look at the folders above the one they work in.
    Pass,
    Read,
    Write,
}

/// Who the container is.
pub struct Container {
    sid: PSID,
    name: Vec<u16>,
}

impl Container {
    pub fn new(name: &str) -> io::Result<Container> {
        let name = wide(name);
        let mut sid: PSID = null_mut();
        // SAFETY: the texts end with a zero and outlive the calls, and `sid` is written by them.
        unsafe {
            let made = CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid);
            if made == HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS) {
                let derived = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
                if derived < 0 {
                    return Err(io::Error::from_raw_os_error(derived));
                }
            } else if made < 0 {
                return Err(io::Error::from_raw_os_error(made));
            }
        }
        Ok(Container { sid, name })
    }

    /// Lets it reach a folder, or with `None` takes that back.
    pub fn grant(&self, path: &Path, reach: Option<Reach>) -> io::Result<()> {
        let path = wide(path);
        let mut old: *mut ACL = null_mut();
        let mut new: *mut ACL = null_mut();
        let mut all: PSECURITY_DESCRIPTOR = null_mut();
        let rights = match reach {
            Some(Reach::Write) => FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE | FILE_DELETE_CHILD,
            Some(Reach::Pass) => FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE,
            _ => FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
        };
        // SAFETY: the pointers come from the calls before, and are freed once at the end.
        unsafe {
            check(GetNamedSecurityInfoW(path.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut old, null_mut(), &mut all))?;
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: rights,
                grfAccessMode: if reach.is_some() { SET_ACCESS } else { REVOKE_ACCESS },
                grfInheritance: if reach == Some(Reach::Pass) { NO_INHERITANCE } else { SUB_CONTAINERS_AND_OBJECTS_INHERIT },
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: self.sid.cast(),
                },
            };
            let mut result = check(SetEntriesInAclW(1, &entry, old, &mut new));
            if result.is_ok() {
                result = check(SetNamedSecurityInfoW(path.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), new, null()));
            }
            LocalFree(new.cast());
            LocalFree(all);
            result
        }
    }

    /// Runs a command line in it with the input and output of this program, and gives its exit code. Everything that it started
    /// ends with it.
    pub fn run(&self, line: &OsStr, folder: &Path) -> io::Result<u32> {
        let caps = SECURITY_CAPABILITIES { AppContainerSid: self.sid, Capabilities: null_mut(), CapabilityCount: 0, Reserved: 0 };
        let (mut line, folder) = (wide(line), wide(folder));
        // SAFETY: everything that the attributes point to outlives the start of the process, and each handle is closed once.
        unsafe {
            let std = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|h| GetStdHandle(h));
            let mut handles: Vec<HANDLE> = vec![];
            for h in std {
                if !h.is_null() && h != INVALID_HANDLE_VALUE && !handles.contains(&h) {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                    handles.push(h);
                }
            }
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            let mut room = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = room.as_mut_ptr().cast();
            done(InitializeProcThreadAttributeList(list, 2, 0, &mut size))?;
            done(UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize, (&raw const caps).cast(), size_of_val(&caps), null_mut(), null()))?;
            if !handles.is_empty() {
                done(UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, handles.as_ptr().cast(), size_of_val(&handles[..]), null_mut(), null()))?;
            }
            let mut start: STARTUPINFOEXW = std::mem::zeroed();
            start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            (start.StartupInfo.hStdInput, start.StartupInfo.hStdOutput, start.StartupInfo.hStdError) = (std[0], std[1], std[2]);
            start.lpAttributeList = list;
            let job = CreateJobObjectW(null(), null());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            done(SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32))?;
            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW;
            let ok = CreateProcessW(null(), line.as_mut_ptr(), null(), null(), 1, flags, null(), folder.as_ptr(), (&raw const start).cast(), &mut made);
            let failed = io::Error::last_os_error();
            DeleteProcThreadAttributeList(list);
            if ok == 0 {
                CloseHandle(job);
                return Err(failed);
            }
            let mut code = 1;
            let held = done(AssignProcessToJobObject(job, made.hProcess));
            if held.is_ok() {
                ResumeThread(made.hThread);
                WaitForSingleObject(made.hProcess, INFINITE);
                GetExitCodeProcess(made.hProcess, &mut code);
            } else {
                TerminateProcess(made.hProcess, 1);
            }
            CloseHandle(made.hThread);
            CloseHandle(made.hProcess);
            CloseHandle(job);
            held.map(|()| code)
        }
    }

    /// Takes all that Windows keeps for it away. What was granted to it on disk stays until it is taken back.
    pub fn forget(self) {
        // SAFETY: the name ends with a zero.
        unsafe { DeleteAppContainerProfile(self.name.as_ptr()) };
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the id came from Windows and is freed once.
        unsafe { FreeSid(self.sid) };
    }
}

#[allow(non_snake_case)]
const fn HRESULT_FROM_WIN32(code: u32) -> i32 {
    (code & 0xffff | 0x8007_0000) as i32
}
