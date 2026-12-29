//! Keeping the requests to models, see [`misan_harness::requests`]: what the programs have in common.

use misan_harness::requests::Requests;
use misan_harness::settings::{as_rule, Settings};
use std::path::Path;
use std::time::Duration;

/// What turns it on in one of the programs. Only the user does that, also where all commands are allowed.
const SWITCHES: [&str; 4] =
    ["misan *--requests*", "misan.exe *--requests*", "misan-assistant requests *", "misan-assistant.exe requests *"];

/// For how many days, as the user gave it.
pub fn days(text: &str) -> Result<u16, String> {
    let days = text.parse().ok().filter(|d| (1..=365).contains(d));
    days.ok_or_else(|| format!("Requests can be kept for 1 to 365 days, not {text:?}."))
}

/// Deletes what is too old in this folder, and with `days` keeps new requests there. Nothing if there is nothing to do.
pub fn open(folder: &Path, days: Option<u16>) -> Result<Option<Requests>, String> {
    if days.is_none() && !folder.is_dir() {
        return Ok(None);
    }
    let keep = days.map(|d| Duration::from_secs(u64::from(d) * 24 * 60 * 60));
    Requests::open(folder, keep).map(Some).map_err(|e| format!("The kept requests in {} can't be used: {e}.", folder.display()))
}

/// Keeps the agent from turning it on, and from reading what another program keeps there meanwhile.
pub fn keeps_from(settings: Settings, folder: &Path) -> Result<Settings, String> {
    let settings = settings.deny(&format!("Read({}/**)", as_rule(folder)))?;
    let rules = SWITCHES.iter().flat_map(|s| ["Bash", "PowerShell"].map(|tool| format!("{tool}({s})")));
    rules.into_iter().try_fold(settings, |s, rule| s.deny(&rule))
}
