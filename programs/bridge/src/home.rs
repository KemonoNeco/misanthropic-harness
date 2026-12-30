//! What the bridge uses of the home of the harness: its database, what the user allowed and cleared, and the record of what was read.

use crate::text::clean;
use crate::For;
use misan_database::{Database, Error, Place, Server};
use misan_harness::local::Reach;
use misan_harness::settings::Settings;
use misan_plugin_clearance::Clearance;
use misan_plugin_goals::Goals;
use serde::Deserialize;
use serde_json::Value;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// All that is the bridge's own in the home. No agent of the harness can change what is in it, see `Parts::config` of the assistant.
const FOLDER: &str = "bridge";
const ALLOWED: &str = "settings.json";
const RECORD: &str = "record.jsonl";
/// Bytes that a file with settings has at most.
const LARGEST: u64 = 1 << 20;

pub const REFUSED: &str = "Refused, and nothing was changed: only the user can allow changes from here, by writing {\"changes\": true} into the file \
                           bridge/settings.json in the home of the harness.";

/// The paths, and what is told apart before the database is asked.
#[derive(Clone)]
pub struct Home {
    folder: PathBuf,
    pub whom: For,
    pub settings: Settings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowed {
    changes: bool,
}

/// What this needs of the choices of the assistant.
#[derive(Default, Deserialize)]
struct Choices {
    reach: Option<Reach>,
}

/// A file with settings, or nothing if there is none.
fn small(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        // Something else, such as a pipe, could make this wait forever.
        Ok(m) if m.is_file() && m.len() <= LARGEST => {}
        Ok(_) => return Err("it is no file of a usual size".into()),
        Err(e) => return Err(e.to_string()),
    }
    std::fs::read(path).map(Some).map_err(|e| e.to_string())
}

impl Home {
    pub fn new(folder: PathBuf, whom: For) -> Result<Home, String> {
        let settings = Settings::new(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let home = Home { folder, whom, settings };
        home.hide_keys();
        Ok(home)
    }

    /// The variables of this program with keys are hidden already, but for those whose names don't show it. The user named them.
    fn hide_keys(&self) {
        fn names(v: &Value, to: &mut Vec<String>) {
            match v {
                Value::Object(o) => o.iter().for_each(|(k, v)| match v {
                    Value::String(name) if k == "key_env" => to.push(name.clone()),
                    v => names(v, to),
                }),
                Value::Array(a) => a.iter().for_each(|v| names(v, to)),
                _ => {}
            }
        }
        let mut all = vec![];
        for file in ["choices.json", "cloud.json", "search.json", "reviewers.json"] {
            let read = small(&self.folder.join(file)).ok().flatten();
            if let Some(v) = read.and_then(|t| serde_json::from_slice(&t).ok()) {
                names(&v, &mut all);
            }
        }
        for name in all.iter().filter(|n| !n.is_empty() && !n.contains(['=', '\0'])) {
            if let Some(value) = std::env::var_os(name) {
                self.settings.hide_key(name, &value.to_string_lossy());
            }
        }
    }

    pub fn clean(&self, text: &str) -> String {
        clean(&self.settings, text)
    }

    /// A whole answer, whose parts are clean. Should a key show only now that they stand together, nothing of it goes out.
    pub fn clean_whole(&self, text: String) -> String {
        let is_clean = self.settings.for_saving(&text) == text;
        if is_clean { text } else { "What was to be shown here looks like a key when it stands together, so nothing is shown.".into() }
    }

    /// Whether the user allowed changes. Looked up at each call, so that a no counts at once.
    pub fn may_change(&self) -> bool {
        let read = small(&self.folder.join(FOLDER).join(ALLOWED)).ok().flatten();
        read.and_then(|t| serde_json::from_slice::<Allowed>(&t).ok()).is_some_and(|a| a.changes)
    }

    /// What the user chose for "local models only". What can't be read counts as on.
    pub fn reach(&self) -> Result<Option<Reach>, String> {
        let read = small(&self.folder.join("choices.json"))?;
        read.map_or(Ok(None), |t| serde_json::from_slice::<Choices>(&t).map(|c| c.reach).map_err(|e| e.to_string()))
    }

    /// Stands for all that this client writes, since nobody knows what it had read before. The user can clear it for another service like
    /// any folder.
    pub fn written_by(&self, whom: For) -> PathBuf {
        self.folder.join(FOLDER).join(format!("from-{}", whom.word()))
    }

    /// Makes that folder, since only one that is there can be cleared.
    pub fn make_own(&self) -> Result<PathBuf, String> {
        let own = self.written_by(self.whom);
        private(&own).map_err(|e| e.to_string())?;
        Ok(own)
    }

    /// Adds a line to the record, whole or not at all. Several bridges can do it at once.
    pub fn note(&self, mut line: Value) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("the record can't be written: {e}");
        line["at"] = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string().into();
        line["for"] = self.whom.service().into();
        line["process"] = std::process::id().into();
        let folder = self.folder.join(FOLDER);
        private(&folder).map_err(failed)?;
        let mut file = OpenOptions::new();
        file.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        let path = folder.join(RECORD);
        // Opening a pipe would wait for whoever reads it.
        if path.metadata().is_ok_and(|m| !m.is_file()) {
            return Err("the record is no file".into());
        }
        file.open(path).and_then(|mut f| f.write_all(format!("{line}\n").as_bytes())).map_err(failed)
    }
}

fn private(folder: &Path) -> std::io::Result<()> {
    let mut make = DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.create(folder)
}

/// The database in use. Its server runs as long as this is there, unless another program uses it too.
pub struct Base {
    pub db: Database,
    pub clearance: Clearance,
}

impl Base {
    /// Joins the server of the home, or starts it as the other programs do. Nothing if the harness never saved anything here.
    pub fn open(home: &Home) -> Result<Option<Base>, Error> {
        let (_, server) = misan_import::folders(&home.folder.join("sessions"), None).map_err(|e| Error::Away(e.to_string()))?;
        if !server.join("data").is_dir() {
            return Ok(None);
        }
        let server = Server::start(&server, &|t| eprintln!("misan-bridge: {t}"))?;
        let db = Database::open(Place::own(Arc::new(server)))?;
        // The same lists as the assistant has.
        let clearance = Clearance::open(&db, "clearance", Some(&home.folder.join("clearance")), std::slice::from_ref(&home.folder));
        Ok(Some(Base { clearance: clearance.map_err(|e| Error::Other(e.to_string()))?, db }))
    }

    /// Nothing if no goal was ever set here.
    pub fn goals(&self) -> Result<Option<Goals>, Error> {
        Goals::beside(&self.db)
    }
}
