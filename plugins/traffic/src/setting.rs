//! What the programs have in common: whether traffic is recorded, which only the user decides, and what they see of it.

use crate::clean::{Body, Side};
use crate::proxy::Outcome;
use crate::store::sum;
use crate::{Kept, Limits, Store, Traffic, Which};
use misan_database::Database;
use misan_harness::evidence::{Evidence, Shown};
use misan_harness::layers::clock;
use misan_harness::session::Config;
use misan_harness::settings::display;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// For how many days, unless the user says so.
pub const DAYS: u16 = 7;
const FILE: &str = "settings.json";
/// How many requests a list has, and how many bytes of a body are shown.
const SHOWN: u32 = 20;
const BODY: usize = 4000;
/// What turns it on or off in one of the programs. Only the user does that, also where all commands are allowed.
const SWITCHES: [&str; 4] = ["misan *--traffic*", "misan.exe *--traffic*", "misan-assistant traffic *", "misan-assistant.exe traffic *"];

/// A password that the user types in a terminal must be in no record, and a browser can be signed in to their accounts.
const MISSING: &str = "Not recorded is what runs in a terminal of the agent, in its browser, in containers and in MCP servers. This is no protection: a \
    program that ignores the proxy is not recorded either, and nothing says so.";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    days: u16,
}

/// A number of days, as the user gave it.
pub fn read_days(text: &str) -> Result<u16, String> {
    let days = text.parse().ok().filter(|d| (1..=365).contains(d));
    days.ok_or_else(|| format!("Traffic can be kept for 1 to 365 days, not {text:?}."))
}

/// For how many days it is recorded, as [`set`] left it in this folder. Nothing if it is not.
pub fn days(folder: &Path) -> Result<Option<u16>, String> {
    let failed = |e: &dyn std::fmt::Display| format!("{} can't be read: {e}", display(&folder.join(FILE)));
    let file = match std::fs::read(folder.join(FILE)) {
        Ok(text) => serde_json::from_slice::<File>(&text).map_err(|e| failed(&e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(&e)),
    };
    read_days(&file.days.to_string()).map(Some).map_err(|e| failed(&e))
}

/// Turns it on for so many days, or off, from the next start on. What is there goes when its time is over.
pub fn set(folder: &Path, days: Option<u16>) -> io::Result<()> {
    match days {
        Some(days) => {
            crate::store::make(folder)?;
            std::fs::write(folder.join(FILE), serde_json::to_vec(&File { days })?)
        }
        None => match std::fs::remove_file(folder.join(FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// What the user sees of the setting, without the database.
pub fn status(folder: &Path) -> Result<String, String> {
    Ok(match days(folder)? {
        Some(days) => format!(
            "Web requests are recorded and kept for {days} days: those of the assistant, and those of its commands that go through its proxy. Keys, \
             cookies and passwords are taken out. /traffic shows them. {MISSING}"
        ),
        None => "Web requests are not recorded. What was recorded before goes when its time is over.".into(),
    })
}

/// The recorded traffic of a home, for a program. It is there also while nothing is recorded, so that what is old goes.
#[derive(Clone)]
pub struct Recording {
    folder: PathBuf,
    /// Nothing if it was never on.
    store: Option<Store>,
    is_on: bool,
}

impl Recording {
    /// As the user chose with [`set`].
    pub fn open(db: &Database, folder: &Path) -> io::Result<Recording> {
        Recording::for_days(db, folder, days(folder).map_err(io::Error::other)?)
    }

    /// Records with `days`, and else only looks after what is there.
    pub fn for_days(db: &Database, folder: &Path, days: Option<u16>) -> io::Result<Recording> {
        let folder = std::path::absolute(folder)?;
        let keep = Duration::from_secs(u64::from(days.unwrap_or(DAYS)) * 24 * 60 * 60);
        let store = match days.is_some() || folder.is_dir() {
            true => Some(Store::with(db, &folder, Limits { keep, ..Limits::default() }, SystemTime::now)?),
            false => None,
        };
        Ok(Recording { folder, store, is_on: days.is_some() })
    }

    pub fn is_on(&self) -> bool {
        self.is_on
    }

    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// What goals can rest on. It is there also while nothing is recorded, so that older evidence can still be looked at.
    pub fn evidence(&self) -> Vec<Arc<dyn Evidence>> {
        self.store.iter().map(|s| Arc::new(s.clone()) as Arc<dyn Evidence>).collect()
    }

    /// For each session of the program, also those of workers. Records it if the user wants that, and in any case keeps the agent from the
    /// setting and from what is there.
    pub fn offer(&self, to: &mut Config) -> Result<(), String> {
        let mut settings = to.settings.clone();
        for rule in SWITCHES.iter().flat_map(|s| ["Bash", "PowerShell"].map(|tool| format!("{tool}({s})"))) {
            settings = settings.deny(&rule)?;
        }
        settings.close(&self.folder.join(FILE));
        settings.lock_away(&self.folder)?;
        to.settings = settings;
        if let Some(store) = self.store.as_ref().filter(|_| self.is_on) {
            Traffic::new(store).map_err(|e| format!("Traffic can't be recorded: {e}"))?.offer(to);
        }
        Ok(())
    }

    /// What the user typed behind `/traffic`: nothing for the newest requests, the start of an id for one, or which to list. It asks the database, so async code
    /// needs a thread for it. The text can hold what others wrote.
    pub fn command(&self, rest: &str, utc_offset: i32) -> Result<String, String> {
        let Some(store) = &self.store else { return Err("Web requests are not recorded, and none were before.".into()) };
        let e = |e: misan_database::Error| e.to_string();
        let rest = rest.trim();
        let which = match rest.split_whitespace().collect::<Vec<_>>()[..] {
            [id] if !WORDS.contains(&id) => return Ok(whole(&store.find(id).map_err(e)?, utc_offset)),
            ref all => read(all)?,
        };
        let all = store.list(&which, SHOWN).map_err(e)?;
        let lines: Vec<_> = all.iter().map(|k| line(k, utc_offset)).collect();
        let how = if self.is_on { "" } else { "Nothing is recorded now. This is from before.\n" };
        let how = if self.is_on && crate::has_proxy() { format!("{}\n", crate::BESIDE) } else { how.to_string() };
        let trouble = store.trouble().map(|t| format!("\n{t}")).unwrap_or_default();
        Ok(match lines.is_empty() {
            true if rest.is_empty() => format!("{how}No web request is there yet.{trouble}"),
            true => format!("{how}No such web request is there, or no more.{trouble}"),
            false => {
                let said = Which { before: None, ..which }.to_string();
                // A full list can have more behind it.
                let more = all.last().filter(|_| all.len() == SHOWN as usize).map(|k| format!("\n/traffic {said}before {} goes further back.", cut(&k.id, 8)));
                format!("{how}The newest web requests{}. /traffic ID shows one of them. {HOW} {MISSING}\n{}{}{trouble}", if rest.is_empty() { "" } else { " of these" }, lines.join("\n"), more.unwrap_or_default())
            }
        })
    }
}

const WORDS: [&str; 3] = ["session", "goal", "before"];
/// What can stand behind `/traffic`, for the user.
const HOW: &str = "/traffic goal NUMBER lists those that a goal rests on, session ID those of a session, and before ID older ones.";

fn read(words: &[&str]) -> Result<Which, String> {
    let mut which = Which::default();
    for pair in words.chunks(2) {
        let to = match pair[0] {
            "session" => &mut which.session,
            "goal" => &mut which.goal,
            "before" => &mut which.before,
            _ => return Err(HOW.into()),
        };
        let value = pair.get(1).ok_or(HOW)?.trim_start_matches('#');
        *to = Some(if pair[0] == "goal" { format!("goal {value}") } else { value.into() });
    }
    Ok(which)
}

impl std::fmt::Display for Which {
    /// As the user types it, with a space behind it.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.goal.iter().try_for_each(|g| write!(f, "{g} "))?;
        self.session.iter().try_for_each(|s| write!(f, "session {s} "))?;
        self.before.iter().try_for_each(|b| write!(f, "before {b} "))
    }
}

fn cut(t: &str, most: usize) -> &str {
    &t[..t.floor_char_boundary(most)]
}

fn became(k: &Kept) -> String {
    match (&k.what.outcome, k.status) {
        (Outcome::Read, Some(status)) => status.to_string(),
        (Outcome::Read, None) => "ok".into(),
        (Outcome::Answered, _) => "answered here".into(),
        (Outcome::Unreadable(_), _) => "unreadable".into(),
        (Outcome::Refused(_), _) => "refused".into(),
        (Outcome::Failed(_), _) => "failed".into(),
    }
}

/// One line about a request.
pub fn line(k: &Kept, utc_offset: i32) -> String {
    let at = clock(k.at, utc_offset).replace('T', " ") + if utc_offset == 0 { " UTC" } else { "" };
    let address = if k.what.address.len() > 120 { format!("{}...", cut(&k.what.address, 120)) } else { k.what.address.clone() };
    format!("{}  {at}  {}: {} {address} -> {}, {} bytes", cut(&k.id, 8), k.by, k.what.method, became(k), k.what.got.size)
}

impl Evidence for Store {
    fn what(&self) -> &str {
        "request"
    }

    fn newest(&self, session: &str, most: usize) -> Result<Vec<(String, String)>, String> {
        let all = self.newest_shown(session, u32::try_from(most).unwrap_or(u32::MAX));
        Ok(all.map_err(|e| e.to_string())?.iter().map(|k| (k.id.clone(), line(k, 0))).collect())
    }

    fn keep(&self, id: &str, goal: &str) -> Result<String, String> {
        // A guess such as `0` can be the start of just one.
        if id.len() < 4 {
            return Err(format!("{id:?} is too short. Give at least 4 characters of the id."));
        }
        let whole = self.find(id).map_err(|e| e.to_string())?.id;
        Store::keep(self, &whole, goal).map_err(|e| e.to_string())
    }

    fn check(&self, id: &str, goal: &str) -> Result<Shown, String> {
        let whole = self.find(id).map_err(|e| e.to_string())?.id;
        let k = self.evidence(&whole, goal).map_err(|e| e.to_string())?;
        // Which folders its session had read before is not known here, but goals know it of theirs.
        Ok(Shown { line: line(&k, 0), sha256: sum(&k), from_others: true, folders: vec![], session: k.session, id: k.id })
    }

    fn release(&self, goal: &str) -> Result<(), String> {
        Store::release(self, goal).map(drop).map_err(|e| e.to_string())
    }
}

fn whole(k: &Kept, utc_offset: i32) -> String {
    let side = |name: &str, s: &Side| {
        let headers: String = s.headers.iter().map(|(n, v)| format!("\n  {n}: {v}")).collect();
        let body = match &s.body {
            Body::Text(t) if t.len() > BODY => format!("{}\n[{} more bytes]", cut(t, BODY), t.len() - cut(t, BODY).len()),
            Body::Text(t) => t.clone(),
            Body::Not(why) => format!("[No text: {why}]"),
        };
        format!("\n\n{name}, {} bytes:{headers}\n\n{body}", s.size)
    };
    let why = match &k.what.outcome {
        Outcome::Unreadable(why) | Outcome::Refused(why) | Outcome::Failed(why) => format!("\n{why}"),
        _ => String::new(),
    };
    let session = k.session.as_ref().map(|s| format!(", session {s}")).unwrap_or_default();
    format!("{}\n{}{session}, took {} ms{why}{}{}", line(k, utc_offset), k.id, k.took.as_millis(), side("Sent", &k.what.sent), side("Got", &k.what.got))
}
