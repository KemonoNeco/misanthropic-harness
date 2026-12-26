//! The way of Windows: an AppContainer. A program in one has rights of its own instead of the user's. It reaches a file only
//! if the file's list of rights names the container, and has no network without a capability for it, this computer included.
//!
//! The rights are given to each file by itself. So files that the script must not have are just not named, and the lists of the
//! user's files are never worked out anew from the folders above them.

use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Isolation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn done(ok: i32) -> io::Result<()> {
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

const READ: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
const WRITE: u32 = READ | FILE_GENERIC_WRITE;

/// What a container may do with a file or folder.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reach {
    Read,
    /// The same, for a folder with all that is made in it later.
    ReadAll,
    /// Move or delete a file, but not write into it.
    Move,
    /// A file, or a folder with all that is made in it later.
    All,
    /// The same, but the folder can't be moved or deleted itself.
    Stays,
}

impl Reach {
    /// The rights, and what gets them.
    fn entries(self) -> &'static [(u32, u32)] {
        match self {
            Reach::Read => &[(READ, NO_INHERITANCE)],
            Reach::ReadAll => &[(READ, SUB_CONTAINERS_AND_OBJECTS_INHERIT)],
            Reach::Move => &[(READ | DELETE, NO_INHERITANCE)],
            Reach::All => &[(WRITE | DELETE, SUB_CONTAINERS_AND_OBJECTS_INHERIT)],
            Reach::Stays => &[(WRITE, NO_INHERITANCE), (WRITE | DELETE, SUB_CONTAINERS_AND_OBJECTS_INHERIT | INHERIT_ONLY_ACE)],
        }
    }
}

/// Who a container is.
pub struct Container {
    sid: PSID,
    name: Vec<u16>,
}

// SAFETY: the id is only read once it was made.
unsafe impl Send for Container {}
unsafe impl Sync for Container {}

impl Container {
    /// Makes one, or finds the one with this name.
    pub fn new(name: &str) -> io::Result<Container> {
        let name = wide(name);
        let mut sid: PSID = null_mut();
        // SAFETY: the texts end with a zero and outlive the calls, and `sid` is written by them.
        let failed = unsafe {
            match CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid) {
                e if e as u32 == 0x8007_0000 | ERROR_ALREADY_EXISTS => DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid),
                e => e,
            }
        };
        if failed < 0 { Err(io::Error::from_raw_os_error(failed)) } else { Ok(Container { sid, name }) }
    }

    /// All containers there are, for what each of them may read.
    pub fn any() -> io::Result<Container> {
        let mut sid: PSID = null_mut();
        // SAFETY: `sid` is written by the call, and freed as such an id has to be.
        done(unsafe { AllocateAndInitializeSid(&SECURITY_APP_PACKAGE_AUTHORITY, 2, 2, 1, 0, 0, 0, 0, 0, 0, &mut sid) })?;
        Ok(Container { sid, name: vec![0] })
    }

    /// Gives it rights to this one file or folder. What is there already is not touched below a folder.
    pub fn grant(&self, path: &Path, reach: Reach) -> io::Result<()> {
        let to_all = if path.is_dir() { u32::MAX } else { 0 };
        change(path, |old| {
            // SAFETY: the new list has room for the old entries and one more, and all sizes are those that Windows gives.
            unsafe {
                let size = old.map_or(size_of::<ACL>(), |o| (*o).AclSize as usize) + 2 * (size_of::<ACCESS_ALLOWED_ACE>() + GetLengthSid(self.sid) as usize);
                let mut room = vec![0u32; size.div_ceil(4)];
                let new: *mut ACL = room.as_mut_ptr().cast();
                done(InitializeAcl(new, (room.len() * 4) as u32, ACL_REVISION_DS))?;
                // Before the entries that came from the folder above, as Windows wants it, and after those that refuse something.
                let all: Vec<_> = old.map(|o| entries(o)).unwrap_or_default();
                let first = all.iter().take_while(|a| (***a).AceFlags as u32 & INHERITED_ACE == 0 && (***a).AceType as u32 == 1).count();
                let copy = |part: &[*const ACE_HEADER]| {
                    part.iter().try_for_each(|a| done(AddAce(new, ACL_REVISION_DS, u32::MAX, (*a).cast(), (**a).AceSize as u32)))
                };
                copy(&all[..first])?;
                for (rights, inherit) in reach.entries() {
                    done(AddAccessAllowedAceEx(new, ACL_REVISION_DS, inherit & to_all, *rights, self.sid))?;
                }
                copy(&all[first..])?;
                Ok(Some(room))
            }
        })
    }

    /// Takes all rights to this one file or folder back, also those that came from the folder that it was made in.
    pub fn revoke(&self, path: &Path) -> io::Result<()> {
        change(path, |old| {
            // SAFETY: as in `grant`. An entry of the two kinds that are looked at ends with an id.
            unsafe {
                let Some(old) = old else { return Ok(None) };
                let ours = |a: &*const ACE_HEADER| {
                    (**a).AceType as u32 <= 1 && EqualSid((&raw const (*(*a).cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast_mut().cast(), self.sid) != 0
                };
                let all = entries(old);
                if !all.iter().any(ours) {
                    return Ok(None);
                }
                let mut room = vec![0u32; ((*old).AclSize as usize).div_ceil(4)];
                let new: *mut ACL = room.as_mut_ptr().cast();
                done(InitializeAcl(new, (room.len() * 4) as u32, ACL_REVISION_DS))?;
                for a in all.iter().filter(|a| !ours(a)) {
                    done(AddAce(new, ACL_REVISION_DS, u32::MAX, a.cast(), (**a).AceSize as u32))?;
                }
                Ok(Some(room))
            }
        })
    }

    /// Takes all that Windows keeps for it away, its folder too.
    pub fn forget(&self) {
        // SAFETY: the name ends with a zero.
        unsafe { DeleteAppContainerProfile(self.name.as_ptr()) };
    }

    /// Starts a command line in it. `env` is all that it gets of variables. What it writes goes to `out`.
    pub fn start(&self, line: &OsStr, folder: &Path, env: &[(OsString, OsString)], input: &File, out: &File) -> io::Result<Running> {
        let caps = SECURITY_CAPABILITIES { AppContainerSid: self.sid, Capabilities: null_mut(), CapabilityCount: 0, Reserved: 0 };
        let (mut line, folder) = (wide(line), wide(folder));
        let mut env: Vec<_> = env.iter().collect();
        env.sort_by_key(|(n, _)| n.to_ascii_uppercase());
        let mut block: Vec<u16> = env.iter().flat_map(|(n, v)| n.encode_wide().chain([u16::from(b'=')]).chain(v.encode_wide()).chain([0])).collect();
        block.push(0);
        // SAFETY: everything that the attributes point to outlives the start of the process, and each handle is closed once.
        unsafe {
            let handles: [HANDLE; 2] = [input.as_raw_handle(), out.as_raw_handle()];
            for h in handles {
                done(SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))?;
            }
            let job = Arc::new(Job(CreateJobObjectW(null(), null())));
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            done(SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32))?;
            // It can't reach the clipboard or the windows of the user.
            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: 0xff };
            done(SetInformationJobObject(job.0, JobObjectBasicUIRestrictions, (&raw const ui).cast(), size_of_val(&ui) as u32))?;
            let jobs = [job.0];
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 3, 0, &mut size);
            let mut room = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list: LPPROC_THREAD_ATTRIBUTE_LIST = room.as_mut_ptr().cast();
            done(InitializeProcThreadAttributeList(list, 3, 0, &mut size))?;
            let set = |which: u32, value: *const c_void, size: usize| done(UpdateProcThreadAttribute(list, 0, which as usize, value, size, null_mut(), null()));
            // In its job from the start, so that nothing of it is ever outside.
            let ready = set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, (&raw const caps).cast(), size_of_val(&caps))
                .and_then(|()| set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_ptr().cast(), size_of_val(&handles)))
                .and_then(|()| set(PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_ptr().cast(), size_of_val(&jobs)));
            let mut start: STARTUPINFOEXW = std::mem::zeroed();
            start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            (start.StartupInfo.hStdInput, start.StartupInfo.hStdOutput, start.StartupInfo.hStdError) = (handles[0], handles[1], handles[1]);
            start.lpAttributeList = list;
            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
            let started = ready.and_then(|()| {
                done(CreateProcessW(null(), line.as_mut_ptr(), null(), null(), 1, flags, block.as_ptr().cast(), folder.as_ptr(), (&raw const start).cast(), &mut made))
            });
            DeleteProcThreadAttributeList(list);
            for h in handles {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
            started?;
            CloseHandle(made.hThread);
            Ok(Running { process: made.hProcess, job })
        }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the id came from Windows and is freed once.
        unsafe { FreeSid(self.sid) };
    }
}

/// The entries of a list of rights.
unsafe fn entries(list: *const ACL) -> Vec<*const ACE_HEADER> {
    // SAFETY: the caller gives a list that Windows made, and the numbers are those that it has.
    unsafe {
        let one = |i| {
            let mut a: *mut c_void = null_mut();
            (GetAce(list, i, &mut a) != 0).then_some(a.cast_const().cast())
        };
        (0..(*list).AceCount as u32).filter_map(one).collect()
    }
}

/// Gives a file another list of rights, if `f` makes one from its present list. All else about it stays.
fn change(path: &Path, f: impl FnOnce(Option<*const ACL>) -> io::Result<Option<Vec<u32>>>) -> io::Result<()> {
    let path = wide(path);
    // SAFETY: the sizes are asked for first, and the pointers lead into `room`, which outlives them.
    unsafe {
        let mut size = 0;
        GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, null_mut(), 0, &mut size);
        let mut room = vec![0u64; (size as usize).div_ceil(8)];
        let old: PSECURITY_DESCRIPTOR = room.as_mut_ptr().cast();
        done(GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, old, size, &mut size))?;
        let (mut there, mut list, mut by_default) = (0, null_mut(), 0);
        done(GetSecurityDescriptorDacl(old, &mut there, &mut list, &mut by_default))?;
        if there == 0 || list.is_null() {
            // Everyone may do everything, and a new list would take that away.
            return Err(io::Error::other("it has no list of rights"));
        }
        let Some(new) = f(Some(list))? else { return Ok(()) };
        let (mut control, mut revision) = (0, 0);
        done(GetSecurityDescriptorControl(old, &mut control, &mut revision))?;
        let mut to: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let to: PSECURITY_DESCRIPTOR = (&raw mut to).cast();
        done(InitializeSecurityDescriptor(to, 1))?;
        done(SetSecurityDescriptorDacl(to, 1, new.as_ptr().cast(), 0))?;
        // Windows only keeps the second mark if it is asked to.
        let marks = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ;
        let asked = if control & SE_DACL_AUTO_INHERITED != 0 { SE_DACL_AUTO_INHERIT_REQ } else { 0 };
        done(SetSecurityDescriptorControl(to, marks, (control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED)) | asked))?;
        done(SetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, to))
    }
}

struct Job(HANDLE);

// SAFETY: a handle can be used from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: it is closed once. That ends all that is in it.
        unsafe { CloseHandle(self.0) };
    }
}

/// Ends a script with everything that it started.
#[derive(Clone)]
pub struct Stop(Arc<Job>);

impl Stop {
    pub fn stop(&self) {
        // SAFETY: the handle is open as long as this is there.
        unsafe { TerminateJobObject(self.0 .0, 1) };
    }
}

/// A script that runs. When this is dropped, everything that it started is ended.
pub struct Running {
    process: HANDLE,
    job: Arc<Job>,
}

// SAFETY: a handle can be used from any thread.
unsafe impl Send for Running {}

impl Running {
    pub fn stop(&self) -> Stop {
        Stop(self.job.clone())
    }

    /// Its exit code, or nothing if the time is up.
    pub fn wait(&self, most: Duration) -> io::Result<Option<u32>> {
        // SAFETY: the handle is open.
        unsafe {
            match WaitForSingleObject(self.process, most.as_millis().min(u32::MAX as u128 - 1) as u32) {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    done(GetExitCodeProcess(self.process, &mut code)).map(|()| Some(code))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop().stop();
        // SAFETY: it is closed once. The script is gone after this, so that nobody changes files any more.
        unsafe {
            WaitForSingleObject(self.process, 10_000);
            CloseHandle(self.process);
        }
    }
}

/// A drive letter that leads to a folder for a while. Many programs look at the root of the drive that they work on, which a
/// container can't reach, unless the root is the folder itself.
pub struct Letter(char, Vec<u16>);

impl Letter {
    pub fn new(folder: &Path) -> io::Result<Letter> {
        let target = wide(misan_harness::settings::native(folder));
        // Another program could take the same one at the same moment, and then covers it.
        let one = File::options().create(true).truncate(false).write(true).open(std::env::temp_dir().join("misan-letters.lock"))?;
        one.lock()?;
        for letter in ('G'..='Z').rev() {
            let name = wide(format!("{letter}:"));
            // SAFETY: the texts end with a zero, and `room` is as long as is said.
            unsafe {
                let mut room = [0u16; 1024];
                if GetLogicalDrives() & 1 << (letter as u32 - 'A' as u32) != 0 || QueryDosDeviceW(name.as_ptr(), room.as_mut_ptr(), 1024) != 0 {
                    continue;
                }
                done(DefineDosDeviceW(DDD_NO_BROADCAST_SYSTEM, name.as_ptr(), target.as_ptr()))?;
                return Ok(Letter(letter, target));
            }
        }
        Err(io::Error::other("no drive letter is free"))
    }

    pub fn root(&self) -> PathBuf {
        format!("{}:\\", self.0).into()
    }

    pub fn letter(&self) -> char {
        self.0
    }

    /// Takes one away that a program left when it was cut off, if it still leads to this folder.
    pub fn clear(letter: char, folder: &Path) {
        drop(Letter(letter, wide(misan_harness::settings::native(folder))));
    }
}

impl Drop for Letter {
    fn drop(&mut self) {
        let name = wide(format!("{}:", self.0));
        let flags = DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE | DDD_NO_BROADCAST_SYSTEM;
        // SAFETY: both texts end with a zero.
        unsafe { DefineDosDeviceW(flags, name.as_ptr(), self.1.as_ptr()) };
    }
}

/// All names of a file, this one included. Writing into it changes it under all of them.
pub fn names(path: &Path) -> io::Result<Vec<PathBuf>> {
    let drive: PathBuf = path.components().take_while(|c| !matches!(c, Component::RootDir)).collect();
    let mut found = vec![];
    // SAFETY: `room` is as long as is said, and the handle is closed once.
    unsafe {
        let mut room = vec![0u16; 32_768];
        let mut len = room.len() as u32;
        let search = FindFirstFileNameW(wide(path).as_ptr(), 0, &mut len, room.as_mut_ptr());
        if search == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        loop {
            let end = room.iter().position(|c| *c == 0).unwrap_or(room.len());
            let mut whole = drive.clone().into_os_string();
            whole.push(OsString::from_wide(&room[..end]));
            found.push(whole.into());
            len = room.len() as u32;
            if FindNextFileNameW(search, &mut len, room.as_mut_ptr()) == 0 {
                break;
            }
        }
        FindClose(search);
    }
    Ok(found)
}
