//! How the harness starts Git by itself, so that a rule about it stands in one place.

use crate::env::Env;
use crate::settings::native;
use std::path::Path;
use std::process::{Command, Stdio};

/// These lead Git to another repository than the one of the folder.
const LEADS: &[&str] = &["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_PREFIX"];

/// Makes a program that is or starts Git work in this folder: what it starts, such as a hook or a filter, gets no keys, nothing in the
/// variables leads it elsewhere, and it asks nothing. For a call that changes something as the user's own Git would.
pub fn held(c: &mut Command, folder: &Path) {
    for name in Env::default().left_out(&[]) {
        c.env_remove(name);
    }
    for name in LEADS {
        c.env_remove(name);
    }
    c.current_dir(native(folder)).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(c, 0x0800_0000); // no console window
}

/// Git for a look at the repository of this folder. The look itself writes nothing there and starts no program that the settings of the
/// repository name for it, and files with a long path count on Windows too. Filters can still run where files are compared.
pub fn look(folder: &Path) -> Command {
    let mut c = Command::new("git");
    held(&mut c, folder);
    c.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.longpaths=true"]);
    c
}
