//! What differs between Unix and Windows: how the shell is started, how commands get to it, and how all that it started ends.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// The variable with which all that a shell started can be found again.
pub const MARK: &str = "MISAN_TERMINAL";

/// What the shell says if it has to be asked again to wait for commands, by a line in the terminal.
pub const AGAIN: &str = "again";
/// What this program says when the shell is gone.
pub const OVER: &str = "over";

/// Whether what is typed can be seen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shows {
    Yes,
    No,
    Unknown,
}

/// What the shell says each time that it waits for a command: how the last one ended, and the folder.
pub fn idle(message: &str) -> Option<(i32, &str)> {
    let (status, folder) = message.strip_prefix("idle ")?.split_once(' ')?;
    Some((status.parse().ok()?, folder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_shell_says_is_read() {
        assert_eq!(idle("idle 0 /a b/c"), Some((0, "/a b/c")));
        assert_eq!(idle("idle -1073741510 C:\\x"), Some((-1073741510, "C:\\x")));
        assert_eq!(idle("over"), None);
        assert_eq!(idle("idle x /a"), None);
    }
}
