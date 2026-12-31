//! The places where the user talks with their assistant. All share one home, so all that it learns has a label that says where that was, such as `window`,
//! `discord:dm:5` for direct messages, or `discord:server:7:5` for what the person 5 said in the server 7. Any other service has its own name in
//! front, with the same words behind it.
//!
//! The home knows who its user is at each service, and where the program for that service keeps its own files.

use crate::cloud::write;
use misan_harness::place::Place;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

pub const WINDOW: &str = "window";
pub(crate) const FILE: &str = "places.json";

/// The direct messages of the user, which nobody else reads.
pub fn direct(service: &str, user: u64) -> String {
    format!("{service}:dm:{user}")
}

/// A server, group or whatever else others read and write in.
pub fn shared(service: &str, server: u64) -> String {
    format!("{service}:server:{server}")
}

/// What was learned at this service before there were labels.
pub fn before(service: &str) -> String {
    format!("{service}:before")
}

/// Whether others can read what is said at the place with this label. Of one that is not known, that has to be taken for so.
pub fn is_shared(label: &str) -> bool {
    let mut parts = label.split(':').skip(1);
    !matches!(parts.next(), None | Some("dm" | "before"))
}

/// One service.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct At {
    /// Whose word counts as the user's there.
    pub owner: u64,
    /// Where its program keeps its own files.
    #[serde(default)]
    pub data: Option<PathBuf>,
    /// The earlier homes of its own from which all was taken over.
    #[serde(default)]
    pub brought: Vec<PathBuf>,
}

pub(crate) type Services = BTreeMap<String, At>;

pub(crate) fn read(home: &Path) -> io::Result<Services> {
    match std::fs::read(home.join(FILE)) {
        Ok(text) => serde_json::from_slice(&text).map_err(|e| io::Error::other(format!("{} can't be read: {e}", home.join(FILE).display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Services::new()),
        Err(e) => Err(e),
    }
}

/// Changes what is known of a service. The user has one id there: with another one, somebody else would get to know what this one said.
pub(crate) fn change<T>(home: &Path, service: &str, owner: u64, change: impl FnOnce(&mut At) -> T) -> io::Result<T> {
    let _alone = crate::Choices::alone(home)?;
    let mut all = read(home)?;
    let had = all.clone();
    let at = all.entry(service.into()).or_insert_with(|| At { owner, ..At::default() });
    if at.owner != owner {
        let why = format!("The home of the assistant in {} belongs to the user with the id {} of {service}, and not to {owner}. Name another folder with --home for a second one.", home.display(), at.owner);
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    let done = change(at);
    if all != had {
        write(&home.join(FILE), &serde_json::to_string_pretty(&all)?)?;
    }
    Ok(done)
}

/// The place with a label from a saved conversation. `alone` says that nobody but the user spoke, and `asks` that they ask themselves for what is done.
pub(crate) fn again(home: &Path, label: &str, alone: bool, asks: bool) -> Place {
    if !is_shared(label) {
        return Place::private(label);
    }
    let service = label.split(':').next().unwrap_or_default();
    // Without it, the label only says less.
    let owner = read(home).ok().and_then(|all| all.get(service).map(|at| at.owner.to_string())).filter(|_| alone);
    Place::shared(label, move || owner.clone(), move || asks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_says_who_can_read_there() {
        for private in [WINDOW, "goal", "before", &direct("discord", 5), &before("discord")] {
            assert!(!is_shared(private), "{private}");
        }
        for public in [&shared("discord", 7), &shared("slack", 0), "discord:7", "discord:", "discord:DM:5"] {
            assert!(is_shared(public), "{public}");
        }
    }

    #[test]
    fn a_home_has_one_user_at_each_service() {
        let home = tempfile::tempdir().unwrap();
        change(home.path(), "discord", 5, |at| at.brought.push("old".into())).unwrap();
        change(home.path(), "slack", 6, |_| ()).unwrap();
        let why = change(home.path(), "discord", 6, |_| ()).unwrap_err().to_string();
        assert!(why.contains("--home"), "{why}");
        assert_eq!(read(home.path()).unwrap()["discord"], At { owner: 5, data: None, brought: vec!["old".into()] });
        let labels = |alone| again(home.path(), "discord:server:7", alone, false).labels();
        assert_eq!((labels(true), labels(false)), (vec!["discord:server:7:5".to_string()], vec!["discord:server:7".to_string()]));
    }
}
