//! Whether the requests to models are kept, for the user to look at. They lie in `requests` in the home, with the file that turns
//! it on. The agent can't read what is in there nor change it, whatever is allowed otherwise.

use misan_harness::requests::Requests;
use misan_harness::settings::Settings;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

const FOLDER: &str = "requests";
const FILE: &str = "settings.json";
/// For how many days, unless the user says so.
pub const DAYS: u16 = 7;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    days: u16,
}

/// For how many days they are kept. Nothing if they are not.
pub fn days(home: &Path) -> Result<Option<u16>, String> {
    let failed = |e: &dyn std::fmt::Display| format!("{FOLDER}/{FILE} can't be read: {e}");
    let file = match std::fs::read(home.join(FOLDER).join(FILE)) {
        Ok(text) => serde_json::from_slice::<File>(&text).map_err(|e| failed(&e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(&e)),
    };
    misan_tui::requests::days(&file.days.to_string()).map(Some).map_err(|e| failed(&e))
}

/// Turns it on for so many days, or off, from the next start on. What is there goes when its time is over.
pub fn set(home: &Path, days: Option<u16>) -> io::Result<()> {
    let folder = home.join(FOLDER);
    match days {
        Some(days) => {
            let mut new = std::fs::DirBuilder::new();
            new.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
            new.create(&folder)?;
            std::fs::write(folder.join(FILE), serde_json::to_vec(&File { days })?)
        }
        None => match std::fs::remove_file(folder.join(FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// As the user chose. Deletes what is too old, also if it is off now.
pub fn open(home: &Path) -> Result<Option<Requests>, String> {
    misan_tui::requests::open(&home.join(FOLDER), days(home)?)
}

pub(crate) fn keeps_from(mut settings: Settings, home: &Path) -> Result<Settings, String> {
    settings.close(&home.join(FOLDER).join(FILE));
    misan_tui::requests::keeps_from(settings, &home.join(FOLDER))
}

/// What the user sees of it. This too deletes what is too old, since it may be the last time that the program starts.
pub fn status(home: &Path) -> Result<String, String> {
    let trouble = open(home)?.and_then(|r| r.trouble()).map(|t| format!("\n{t}")).unwrap_or_default();
    let folder = misan_harness::settings::display(&home.join(FOLDER));
    let what = match days(home)? {
        Some(1) => format!("Each request to a model is kept for 1 day, with its reply, in {folder}. Keys are left out, but all else is in there."),
        Some(days) => format!("Each request to a model is kept for {days} days, with its reply, in {folder}. Keys are left out, but all else is in there."),
        None => format!("Requests to models are not kept. What was kept before in {folder} goes when its time is over."),
    };
    Ok(what + &trouble)
}
