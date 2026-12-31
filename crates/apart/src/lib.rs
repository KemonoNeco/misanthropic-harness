//! On Windows, a program gets every handle of the one that starts it that may be passed on, also where its input and output
//! are set to nothing. If our output goes to a file, whatever we start has that file open, and one that goes on after us keeps
//! it from being moved or deleted. [`status`] starts a program that gets none of them.
//!
//! The standard library can't do this yet (`CommandExt::inherit_handles` is unstable), and it takes `unsafe`, which the crates
//! that need it forbid.
#![cfg(windows)]

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, INFINITE,
    PROCESS_INFORMATION, STARTUPINFOW,
};

/// Runs the program of this command to its end, without a window and with no handle of ours.
///
/// Of the command, it takes the program, which has to be a whole path to an `.exe`, the arguments, the folder, and the
/// variables that were set one by one. It gets no other variables, so clear them on the command, which says the same to whoever
/// reads it. What the command says about input, output and flags counts for nothing: what the program writes is lost.
pub fn status(command: &Command) -> io::Result<ExitStatus> {
    let program = wide(command.get_program())?;
    let mut line = Vec::new();
    for word in std::iter::once(command.get_program()).chain(command.get_args()) {
        quote(word, &mut line)?;
    }
    line.push(0);
    let mut variables: Vec<_> = command.get_envs().filter_map(|(name, value)| Some((name, value?))).collect();
    // As Windows wants them.
    variables.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (name, value) in variables {
        block.extend(name.encode_wide().chain("=".encode_utf16()).chain(wide(value)?));
    }
    // Two zeros end it, also if it is empty.
    block.extend(if block.is_empty() { &[0, 0][..] } else { &[0] });
    let folder = command.get_current_dir().map(|f| wide(f.as_os_str())).transpose()?;

    let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: all texts end with a zero and live until the call returns, as do the two structures. The line may be written to.
    let done = unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // no handles
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            block.as_ptr().cast(),
            folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
            &startup,
            &mut made,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so both are open handles that nothing else closes.
    let (process, _thread) = unsafe { (OwnedHandle::from_raw_handle(made.hProcess), OwnedHandle::from_raw_handle(made.hThread)) };
    let mut code = 0;
    // SAFETY: the handle is open while `process` lives.
    let done = unsafe {
        WaitForSingleObject(process.as_raw_handle(), INFINITE);
        GetExitCodeProcess(process.as_raw_handle(), &mut code)
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ExitStatus::from_raw(code))
}

/// With a zero at its end, which must be the only one.
fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a zero in what a program is started with"));
    }
    wide.push(0);
    Ok(wide)
}

/// Adds a word to a command line, so that the program reads it back as it is: in quotes, where a quote has a backslash before
/// it, and backslashes before a quote are doubled.
fn quote(word: &OsStr, line: &mut Vec<u16>) -> io::Result<()> {
    let word = wide(word)?;
    if !line.is_empty() {
        line.push(u16::from(b' '));
    }
    line.push(u16::from(b'"'));
    let mut backslashes = 0;
    for &c in &word[..word.len() - 1] {
        if c == u16::from(b'"') {
            line.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes + 1));
        }
        backslashes = if c == u16::from(b'\\') { backslashes + 1 } else { 0 };
        line.push(c);
    }
    line.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes));
    line.push(u16::from(b'"'));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_gets_its_words_folder_and_variables_as_they_are_and_says_how_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a folder");
        std::fs::create_dir(&folder).unwrap();
        let words = ["", "two words", r#"a "quote""#, r"ends\", r#"back\"slash\\"#, "ü€"];
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "tests::writes_what_it_got", "--"]).args(words).current_dir(&folder);
        command.env_clear().env("SystemRoot", std::env::var_os("SystemRoot").unwrap()).env("MISAN_TEST_WRITES", "yes");
        assert_eq!(status(&command).unwrap().code(), Some(7));
        let got = std::fs::read_to_string(folder.join("got")).unwrap();
        let got: Vec<_> = got.split('\n').collect();
        assert_eq!(got, [&words[..], &["no PATH"]].concat());
    }

    /// Tests nothing. The test above starts it.
    #[test]
    fn writes_what_it_got() {
        if std::env::var_os("MISAN_TEST_WRITES").is_none() {
            return;
        }
        let mut got: Vec<String> = std::env::args().skip_while(|w| w != "--").skip(1).collect();
        got.push(if std::env::var_os("PATH").is_none() { "no PATH" } else { "PATH" }.into());
        std::fs::write("got", got.join("\n")).unwrap();
        std::process::exit(7);
    }
}
