//! Keeping the requests to models, see [`misan_harness::requests`], and what only the user does with a program: what the programs have in common.

use misan_harness::requests::Requests;
use misan_harness::settings::{as_rule, Settings};
use std::path::Path;
use std::time::Duration;

/// What turns it on in one of the programs, what sets a goal there or says yes to one, and what lets a service see a folder. Only the user does that, also where all commands are
/// allowed: whoever sets a goal agrees to its commands.
const SWITCHES: [&str; 22] = [
    "misan *--requests*", "misan.exe *--requests*", "misan-assistant requests *", "misan-assistant.exe requests *",
    "misan goal", "misan goal *", "misan.exe goal", "misan.exe goal *",
    "misan-assistant goal", "misan-assistant goal *", "misan-assistant.exe goal", "misan-assistant.exe goal *",
    "misan clear *", "misan unclear *", "misan.exe clear *", "misan.exe unclear *",
    "misan-assistant clear *", "misan-assistant unclear *", "misan-assistant.exe clear *", "misan-assistant.exe unclear *",
    "misan-assistant *--clear *", "misan-assistant.exe *--clear *",
];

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

/// Keeps the agent from turning it on, from giving the user's word for goals, and from reading what another program keeps there meanwhile.
pub fn keeps_from(settings: Settings, folder: &Path) -> Result<Settings, String> {
    let settings = settings.deny(&format!("Read({}/**)", as_rule(folder)))?;
    let rules = SWITCHES.iter().flat_map(|s| ["Bash", "PowerShell"].map(|tool| format!("{tool}({s})")));
    rules.into_iter().try_fold(settings, |s, rule| s.deny(&rule))
}

#[cfg(test)]
mod tests {
    use super::*;
    use misan_harness::settings::{Decision, Subject};

    /// Also where the user allowed all commands: this lets a service see a folder, which is only the user's to say.
    #[test]
    fn no_agent_clears_a_folder_for_a_service() {
        let settings = Settings::new(&std::env::temp_dir()).unwrap().allow("Bash").unwrap().allow("PowerShell").unwrap();
        let settings = keeps_from(settings, Path::new("/kept")).unwrap();
        let decides = |command: &str| settings.decide("Bash", &Subject::Command(command), &[]);
        for command in [
            "misan clear api.example.com .", "misan.exe unclear api.example.com .", "/opt/misan clear a /p --sessions s", "misan-assistant clear a .",
            "misan-assistant.exe unclear a .", "misan-assistant --clear /p", "cd x && misan clear a .",
        ] {
            assert_eq!(decides(command), Decision::Deny, "{command}");
        }
        for command in ["misan --help", "clear", "echo misan"] {
            assert_eq!(decides(command), Decision::Allow, "{command}");
        }
    }
}
