//! Which programs run outside the fence, and that no script changes them. The harness starts some by their name, such as Git, and takes
//! the first one in `PATH`. With the virtual environment of a project active, that is one in the project.

use misan_harness::env::Env;
use misan_harness::settings::{display, native};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// Endings of what is started from a folder in `PATH`, or loaded by what is.
const ENDINGS: &[&str] = &["exe", "com", "bat", "cmd", "ps1", "dll"];

fn plain(path: &Path) -> PathBuf {
    let text = display(path);
    if cfg!(windows) { text.to_lowercase().into() } else { text.into() }
}

/// The virtual environment that a folder with programs belongs to.
fn environment(folder: &Path) -> Option<&Path> {
    folder.ancestors().take(2).find(|f| f.join("pyvenv.cfg").exists())
}

/// The folders that belong to a Python as a whole, seen from a folder in `PATH`: it runs its library from there, outside the fence too.
fn with_library(folder: &Path) -> impl Iterator<Item = &Path> {
    let is_near = |f: &Path| f.join("pyvenv.cfg").exists() || f.join("python.exe").exists();
    // Conda also puts folders in `PATH` that lie deeper.
    folder.ancestors().enumerate().filter(move |(i, f)| (*i < 2 && is_near(f)) || f.join("conda-meta").exists()).map(|(_, f)| f)
}

/// The folders that programs are started from.
#[derive(Clone, Serialize, Deserialize)]
pub struct Started {
    folders: Vec<PathBuf>,
    /// Python also runs what lies elsewhere in these, such as each `.pth` file.
    environments: Vec<PathBuf>,
}

impl Started {
    /// `path` is the text of the variable `PATH`.
    pub fn from(path: &OsStr) -> Started {
        // Also as they are named: a link on the way could be replaced by a folder.
        let both = |p: PathBuf| [p.canonicalize().ok(), Some(p)].into_iter().flatten();
        let all: Vec<_> = std::env::split_paths(path).filter_map(|p| std::path::absolute(p).ok()).flat_map(both).collect();
        let environments = all.iter().flat_map(|f| with_library(f)).map(plain).collect();
        Started { folders: all.iter().map(|f| plain(f)).collect(), environments }
    }

    /// Whether a script in the folder `root` has to leave this as it is.
    pub fn holds(&self, root: &Path, path: &Path) -> bool {
        let (root, path) = (plain(root), plain(path));
        let is_program = || path.extension().is_some_and(|e| ENDINGS.iter().any(|x| e.eq_ignore_ascii_case(x)));
        // If the script works right in such a folder, only the programs stay, so that it can do anything there.
        let is_in = |f: &PathBuf| if f.starts_with(&root) && *f != root { path.starts_with(f) } else { path.parent() == Some(f) && is_program() };
        self.environments.iter().any(|e| path.starts_with(e)) || self.folders.iter().any(is_in)
    }
}

/// The first Python in `path` that no agent can have changed: it lies in no place where `is_open` says that they may, and belongs to no
/// virtual environment, which is a part of some project.
pub fn python(path: &OsStr, name: &str, is_open: impl Fn(&Path) -> bool) -> io::Result<PathBuf> {
    let mut why = "Python is not installed";
    for folder in std::env::split_paths(path).filter(|f| f.is_absolute()) {
        let found = folder.join(name);
        // The one of the store is only a sign for its page, or can't be started like this.
        if !found.is_file() || display(&found).contains("/WindowsApps/") {
            continue;
        }
        let real = found.canonicalize()?;
        let is_changeable = |p: &Path| is_open(p) || p.parent().is_some_and(|f| environment(f).is_some());
        // Where the link lies counts too, since it can be replaced.
        if is_changeable(&real) || is_changeable(&found) || folder.canonicalize().is_ok_and(|f| is_changeable(&f.join(name))) {
            why = "Python is only there in a virtual environment or where agents may change files, and such a one is not started outside the fence";
            continue;
        }
        return Ok(found);
    }
    Err(io::Error::other(format!("{why}. PowerShell is there")))
}

/// Where a Python lies, apart from any virtual environment. It runs outside the fence.
pub fn home(python: &Path, folder: &Path) -> io::Result<PathBuf> {
    let mut c = Command::new(python);
    for name in Env::default().left_out(&[]) {
        c.env_remove(name);
    }
    // -S leaves out the folder with packages. A `.pth` file in there would run, with -I too.
    let said = c.args(["-I", "-S", "-c", "import sys; print(sys.base_prefix)"]).current_dir(native(folder)).output()?;
    Ok(PathBuf::from(String::from_utf8_lossy(&said.stdout).trim()))
}

/// How long a script can go on after the program was last seen, which says so each second. It ends with the program.
pub const SLACK: Duration = Duration::from_secs(10);

/// When a script was over at the latest whose program was cut off: `until` by its time limit, or soon after the program was last seen.
pub fn over_by(until: SystemTime, seen: Option<SystemTime>) -> SystemTime {
    seen.map_or(until, |s| until.min(s + SLACK))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(file: &Path, text: &str) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    #[test]
    fn no_python_runs_outside_the_fence_that_an_agent_can_have_changed() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        for f in ["work/.venv/Scripts/p", "work/tools/p", "other/venv/Scripts/p", "real/p"] {
            write(&at.join(f), "");
        }
        write(&at.join("other/venv/pyvenv.cfg"), "");
        let work = at.join("work");
        let find = |folders: &[&str]| {
            let path = std::env::join_paths(folders.iter().map(|f| at.join(f))).unwrap();
            python(&path, "p", |p| p.starts_with(&work))
        };
        let all = ["work/.venv/Scripts", "work/tools", "other/venv/Scripts", "real"];
        assert_eq!(find(&all).unwrap(), at.join("real/p"));
        for only in &all[..3] {
            assert!(find(&[only]).unwrap_err().to_string().contains("outside the fence"), "{only}");
        }
        assert!(find(&["none"]).unwrap_err().to_string().contains("not installed"));
        // What lies in the folder that a program happens to be in counts for nothing.
        assert!(python(OsStr::new("."), "Cargo.toml", |_| false).is_err());
        #[cfg(unix)]
        {
            // A link out of the folder, or into it.
            std::os::unix::fs::symlink(at.join("real/p"), at.join("work/p")).unwrap();
            std::fs::create_dir(at.join("links")).unwrap();
            std::os::unix::fs::symlink(at.join("work/tools/p"), at.join("links/p")).unwrap();
            assert!(find(&["work"]).is_err() && find(&["links"]).is_err());
        }
    }

    #[test]
    fn scripts_leave_the_programs_as_they_are_that_the_harness_starts() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        write(&at.join("work/.venv/pyvenv.cfg"), "");
        write(&at.join("work/.venv/Scripts/python.exe"), "");
        let path = std::env::join_paths(["work/.venv/Scripts", "work/missing/bin", "tools"].map(|f| at.join(f))).unwrap();
        let (started, work) = (Started::from(&path), at.join("work"));
        for f in [".venv", ".venv/Scripts", ".venv/Scripts/git.exe", ".venv/Lib/site-packages/a.pth", "missing/bin", "missing/bin/git"] {
            assert!(started.holds(&work, &work.join(f)), "{f}");
        }
        for f in ["a.txt", "git.exe", "missing", ".venv2/a", "missing/binary"] {
            assert!(!started.holds(&work, &work.join(f)), "{f}");
        }
        // In the environment itself, and right in or below a folder in `PATH`.
        assert!(started.holds(&at.join("work/.venv/Lib"), &at.join("work/.venv/Lib/a.pth")));
        let tools = at.join("tools");
        assert!(started.holds(&tools, &tools.join("git.EXE")));
        assert!(!started.holds(&tools, &tools.join("a.txt")) && !started.holds(&tools, &tools.join("sub/git.exe")));
        assert!(!started.holds(&tools.join("sub"), &tools.join("sub/git.exe")));
    }

    #[test]
    fn scripts_leave_the_library_of_a_python_in_path_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        for f in ["Python312/python.exe", "conda/conda-meta/history", "embedded/python.exe", "tools/git.exe"] {
            write(&at.join(f), "");
        }
        let path = ["Python312/Scripts", "conda/Library/usr/bin", "embedded", "tools"].map(|f| at.join(f));
        let started = Started::from(&std::env::join_paths(path).unwrap());
        for f in ["Python312/Lib/os.py", "Python312/python312._pth", "conda/Lib/os.py", "embedded/python312.zip", "embedded/sub/a.py"] {
            let file = at.join(f);
            let folder = file.ancestors().find(|p| p.parent() == Some(&*at)).unwrap();
            // Above it, right in it and below.
            for root in [&*at, folder, file.parent().unwrap()] {
                assert!(started.holds(root, &file), "{f} in {root:?}");
            }
        }
        assert!(!started.holds(&at.join("tools"), &at.join("tools/a.py")) && !started.holds(&at, &at.join("a.py")));
        // Also for what is done after a cut, when `PATH` can be another one.
        let kept: Started = serde_json::from_slice(&serde_json::to_vec(&started).unwrap()).unwrap();
        assert!(kept.holds(&at, &at.join("conda/Lib/os.py")) && !kept.holds(&at, &at.join("a.py")));
    }

    #[test]
    fn a_script_that_was_cut_off_was_over_soon_after_the_program_was_last_seen() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(over_by(at(700), Some(at(100))), at(100) + SLACK);
        assert_eq!(over_by(at(700), Some(at(699))), at(700));
        assert_eq!(over_by(at(700), None), at(700));
    }

    /// This test starts itself again, with a key among its variables. The Python is a script that tells whether it got that.
    #[cfg(unix)]
    #[test]
    fn python_gets_no_key_when_it_is_asked_where_it_lies() {
        use std::os::unix::fs::PermissionsExt;
        const KEY: &str = "MISAN_FENCE_TEST_API_KEY";
        if std::env::var_os(KEY).is_none() {
            let name = std::thread::current().name().unwrap().to_string();
            let mut again = Command::new(std::env::current_exe().unwrap());
            let out = again.args(["--exact", &name]).env(KEY, "aB3xY9kQ7mN2pR5tW8vZ").output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let python = dir.path().join("python");
        write(&python, &format!("#!/bin/sh\necho \"/lies/here${KEY}\"\n"));
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(home(&python, dir.path()).unwrap(), Path::new("/lies/here"));
    }

    /// With the Python of this computer, since what `-I` leaves in is up to that.
    #[cfg(unix)]
    #[test]
    fn a_file_among_the_packages_runs_no_code_when_python_is_asked_where_it_lies() {
        let real = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("python3")).find(|p| p.is_file()));
        let Some(real) = real.and_then(|p| p.canonicalize().ok()) else { return };
        let version = Command::new(&real).args(["-c", "import sys; print('python%d.%d' % sys.version_info[:2])"]).output().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (at, ran) = (dir.path(), dir.path().join("ran"));
        write(&at.join("pyvenv.cfg"), &format!("home = {}\n", display(real.parent().unwrap())));
        let packages = at.join("lib").join(String::from_utf8_lossy(&version.stdout).trim()).join("site-packages");
        write(&packages.join("a.pth"), &format!("import sys; open({:?}, 'w')\n", display(&ran)));
        std::fs::create_dir(at.join("bin")).unwrap();
        std::os::unix::fs::symlink(&real, at.join("bin/python")).unwrap();
        let python = at.join("bin/python");
        assert!(home(&python, at).unwrap().is_dir() && !ran.exists());
        // It is there: without -S it runs.
        Command::new(&python).args(["-I", "-c", ""]).output().unwrap();
        assert!(ran.exists());
    }
}
