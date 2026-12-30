//! `misan-bridge`: shows the goals of this harness and what came of them to Claude Code or Codex. They start it as an MCP server, and talk
//! with it over its standard input and output. It opens no port, asks no model and starts no work.
//!
//! - **It only reads**, until the user allows two small changes in a file of the home (`home.rs`). What it adds then counts as a text by
//!   others.
//! - **Both are cloud services**, so what they read leaves this computer. Each answer only has what the user cleared for the service, by the
//!   folders that its texts came from (`sight.rs`). Which service it is says the command line, and never the client.
//! - **It ends with its client**, and leaves the database alone as soon as nobody asks (`work.rs`).

mod home;
mod look;
mod sight;
mod text;
mod tools;
mod wire;
mod work;

use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
misan-bridge --home DIR --for claude|codex

Shows the goals of the harness to Claude Code or Codex, which start it as an MCP server and talk with it over its standard input and
output. --home is the folder where the harness keeps everything. Only what you cleared for \"Anthropic\" (claude) or \"OpenAI\" (codex) is
shown. To clear a folder: misan-assistant clear SERVICE DIR
What was asked and shown, and when, is in the record of the harness in that folder.";

/// Who gets what this program says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum For {
    Claude,
    Codex,
}

impl For {
    /// The name by which the user clears folders for it.
    pub fn service(self) -> &'static str {
        match self {
            For::Claude => "Anthropic",
            For::Codex => "OpenAI",
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            For::Claude => "Claude Code",
            For::Codex => "Codex",
        }
    }

    /// Its word on the command line.
    pub fn word(self) -> &'static str {
        match self {
            For::Claude => "claude",
            For::Codex => "codex",
        }
    }
}

/// Nothing if only the help is wanted.
fn read(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Option<(PathBuf, For)>, String> {
    let (mut home, mut whom, mut args) = (None, None, args);
    while let Some(name) = args.next() {
        let mut value = || args.next().ok_or(format!("{} needs a value.", name.to_string_lossy()));
        let is_new = match name.to_str() {
            Some("--home") => home.replace(PathBuf::from(value()?)).is_none(),
            Some("--for") => {
                let one = value()?;
                let one = [For::Claude, For::Codex].into_iter().find(|f| one == f.word());
                whom.replace(one.ok_or("--for needs claude or codex.")?).is_none()
            }
            Some("-h" | "--help") => return Ok(None),
            _ => return Err(format!("There is no option {}. --help shows them all.", name.to_string_lossy())),
        };
        if !is_new {
            return Err(format!("{} is there twice.", name.to_string_lossy()));
        }
    }
    let home = home.ok_or("Say with --home where the harness keeps everything.")?;
    let home = home.canonicalize().map_err(|e| format!("{}: {e}", home.display()))?;
    Ok(Some((home, whom.ok_or("Say with --for whether this is for claude or codex.")?)))
}

fn main() -> ExitCode {
    let done = match read(std::env::args_os().skip(1)) {
        Ok(Some((home, whom))) => wire::serve(home, whom),
        Ok(None) => {
            println!("{HELP}");
            Ok(())
        }
        Err(e) => Err(e),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("misan-bridge: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_has_to_be_told_for_whom_it_is() {
        let read = |all: &[&str]| read(all.iter().map(Into::into));
        let home = std::env::temp_dir();
        let home = home.to_str().unwrap();
        assert_eq!(read(&["--home", home, "--for", "codex"]).unwrap().unwrap().1.service(), "OpenAI");
        assert_eq!(read(&["--for", "claude", "--home", home]).unwrap().unwrap().1.service(), "Anthropic");
        for wrong in [&["--home", home][..], &["--for", "claude"], &["--home", home, "--for", "local"], &["--home", home, "--for"],
                      &["--home", home, "--for", "claude", "--for", "codex"], &["--home", home, "--for", "claude", "--changes"]] {
            assert!(read(wrong).is_err(), "{wrong:?}");
        }
    }
}
