//! Where a server was started, noted beside its data. Another container or computer that shares the folder sees neither its
//! process nor its port, so without that, it would start a second server on the same data and destroy them.
//!
//! As long as the system is the same, a lock tells whether the server runs, also to other containers. This note is for what a
//! lock can't tell: whether a system that isn't this one is gone, or runs somewhere else.

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Started {
    /// The kind of system, such as `linux`.
    system: String,
    /// Another one after each start of the computer.
    boot: String,
    /// Which processes can be seen from there. Each container has its own.
    space: String,
    /// The computer, as long as it isn't set up anew. Containers can have that of their image, or none.
    machine: String,
    /// Its name, and what the user is told.
    pub(crate) name: String,
    /// When, in seconds.
    at: u64,
}

/// The number that Linux gives to the processes that are in no container.
const NO_CONTAINER: &str = "pid:[4026531836]";

impl Started {
    pub(crate) fn here_and_now() -> Started {
        let read = |file: &str| std::fs::read_to_string(file).unwrap_or_default().trim().replace('\n', " ");
        let variable = |name: &str| if cfg!(windows) { std::env::var(name).unwrap_or_default() } else { String::new() };
        // On macOS, all but the first and the last stay empty, and on Windows the second and third.
        Started {
            system: std::env::consts::OS.into(),
            boot: read("/proc/sys/kernel/random/boot_id"),
            space: std::fs::read_link("/proc/self/ns/pid").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            machine: if cfg!(target_os = "linux") { read("/etc/machine-id") } else { variable("COMPUTERNAME") },
            name: if cfg!(target_os = "linux") { read("/proc/sys/kernel/hostname") } else { variable("COMPUTERNAME") },
            at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        }
    }

    pub(crate) fn text(&self) -> String {
        [&self.system, &self.boot, &self.space, &self.machine, &self.name, &self.at.to_string()].map(|l| format!("{l}\n")).concat()
    }

    pub(crate) fn read(text: &str) -> Started {
        let mut lines = text.lines().map(String::from);
        let mut next = || lines.next().unwrap_or_default();
        let (system, boot, space, machine, name) = (next(), next(), next(), next(), next());
        Started { system, boot, space, machine, name, at: next().parse().unwrap_or(u64::MAX) }
    }

    /// Whether the number of a process means the same there as here.
    pub(crate) fn has_the_processes_of(&self, here: &Started) -> bool {
        (&self.system, &self.boot, &self.space) == (&here.system, &here.boot, &here.space)
    }

    /// Whether what ran there can still run, though a lock of the system here says that nothing does. In doubt it can.
    /// `booted` is when this computer was started, if that is known.
    pub(crate) fn may_run_elsewhere(&self, here: &Started, booted: Option<u64>) -> bool {
        if self.system != here.system {
            return true;
        }
        if self.boot == here.boot {
            return self.boot.is_empty() && self.machine != here.machine;
        }
        // Either this computer was started again since, or it is another one.
        if !self.machine.is_empty() && self.space == NO_CONTAINER && here.space == NO_CONTAINER {
            return self.machine != here.machine;
        }
        // Containers of one image can look the same on two computers. But a computer that runs since before that was not started
        // again since.
        (&self.machine, &self.name) != (&here.machine, &here.name) || booted.is_none_or(|b| b <= self.at)
    }
}

/// When this computer was started, in seconds.
pub(crate) fn booted() -> Option<u64> {
    let all = std::fs::read_to_string("/proc/stat").ok()?;
    all.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(boot: &str, space: &str, machine: &str, name: &str) -> Started {
        let [system, boot, space, machine, name] = ["linux", boot, space, machine, name].map(String::from);
        Started { system, boot, space, machine, name, at: 100 }
    }

    #[test]
    fn what_was_started_elsewhere_may_run_unless_this_computer_was_started_again_since() {
        let (inside, other) = ("pid:[4026532000]", "pid:[4026532111]");
        for (there, here, booted, may) in [
            // The same system. There, a lock says it, in each container.
            (on("a", NO_CONTAINER, "m", "n"), on("a", NO_CONTAINER, "m", "n"), Some(50), false),
            (on("a", inside, "", "n"), on("a", other, "", "k"), Some(50), false),
            // Started again, perhaps with another name, or with a clock that is wrong.
            (on("a", NO_CONTAINER, "m", "n"), on("b", NO_CONTAINER, "m", "k"), Some(200), false),
            (on("a", NO_CONTAINER, "m", "n"), on("b", NO_CONTAINER, "m", "n"), Some(50), false),
            // Another computer.
            (on("a", NO_CONTAINER, "m", "n"), on("b", NO_CONTAINER, "o", "n"), Some(200), true),
            (on("a", NO_CONTAINER, "", "n"), on("b", NO_CONTAINER, "", "k"), Some(200), true),
            // A container that came back with its computer.
            (on("a", inside, "", "n"), on("b", other, "", "n"), Some(200), false),
            // The same name on a computer that ran at that time already, or since nobody knows when.
            (on("a", inside, "", "n"), on("b", other, "", "n"), Some(50), true),
            (on("a", inside, "", "n"), on("b", other, "", "n"), None, true),
            // Other containers, or one and its computer.
            (on("a", inside, "", "n"), on("b", other, "", "k"), Some(200), true),
            (on("a", inside, "", "n"), on("b", NO_CONTAINER, "m", "k"), Some(200), true),
            (on("a", NO_CONTAINER, "m", "n"), on("b", inside, "", "k"), Some(200), true),
        ] {
            assert_eq!(there.may_run_elsewhere(&here, booted), may, "{there:?} {here:?} {booted:?}");
            assert_eq!(Started::read(&there.text()), there);
        }
        // Where the system tells no more than its kind, and the name of the computer.
        let plain = |system: &str, machine: &str| Started { system: system.into(), ..on("", "", machine, machine) };
        assert!(!plain("windows", "PC").may_run_elsewhere(&plain("windows", "PC"), None));
        assert!(plain("windows", "PC").may_run_elsewhere(&plain("windows", "LAPTOP"), None));
        assert!(!plain("macos", "").may_run_elsewhere(&plain("macos", ""), None));
        assert!(plain("macos", "").may_run_elsewhere(&on("b", NO_CONTAINER, "m", "n"), Some(200)));
        // A note that broke off can come from anywhere.
        assert!(Started::read("").may_run_elsewhere(&on("b", NO_CONTAINER, "m", "n"), Some(200)));
    }
}
