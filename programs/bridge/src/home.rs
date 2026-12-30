//! What the bridge uses of the home of the harness: its database, what the user allowed and cleared, and the usual record.

use crate::text::clean;
use crate::{For, Kept};
use misan_database::{Database, Error};
use misan_harness::local::Reach;
use misan_harness::record::Recorder;
use misan_harness::settings::{display, Settings};
use misan_import::Wanted;
use misan_plugin_clearance::Clearance;
use misan_plugin_goals::Goals;
use serde::Deserialize;
use serde_json::Value;
use std::cell::OnceCell;
use std::fs::DirBuilder;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// All that is the bridge's own in the home. No agent of the harness can change what is in it, see `Parts::config` of the assistant.
const FOLDER: &str = "bridge";
/// What the assistant calls the lists of cleared folders in the database.
const LISTS: &str = "clearance";
const ALLOWED: &str = "settings.json";
pub const LOCAL_ONLY: &str = "The user set the harness to local models only, so nothing is shown or changed from here.";
pub const UNREAD: &str = "Whether the user set the harness to local models only can't be read, so nothing is shown or changed from here.";
/// Bytes that a file with settings has at most.
const LARGEST: u64 = 1 << 20;

/// The paths, and what is told apart before the database is asked.
#[derive(Clone)]
pub struct Home {
    folder: PathBuf,
    kept: Kept,
    pub whom: For,
    pub settings: Settings,
    /// Where the user has the database, which can be a server of their own.
    database: Wanted,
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

/// The folder of the saved sessions, by which their database is found.
fn sessions(kept: &Kept) -> PathBuf {
    match kept {
        Kept::Home(home) => home.join("sessions"),
        Kept::Sessions(all) => all.clone(),
    }
}

impl Home {
    /// Call it before there are other threads, since it takes the variable with the password of the database out of the environment.
    pub fn new(kept: Kept, whom: For) -> Result<Home, String> {
        let folder = match &kept {
            Kept::Home(home) => home.clone(),
            Kept::Sessions(all) => all.parent().ok_or("The sessions can't be the whole disk.")?.into(),
        };
        let settings = Settings::new(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let database = Wanted::take(&sessions(&kept), None, None).map_err(|e| e.to_string())?;
        if let Some((name, password)) = database.secret() {
            settings.hide_key(name, password);
        }
        Ok(Home { folder, kept, whom, settings, database })
    }

    /// The variables of this program with keys are hidden already, but for those whose names don't show it. The user names them in files, also
    /// while this runs.
    pub fn hide_keys(&self) {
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

    /// A whole answer, whose parts are clean. A line in which a key seems to show only now doesn't go out, but all others do.
    pub fn clean_whole(&self, text: &str) -> String {
        let line = |l: &str| if self.settings.for_saving(l) == l { format!("{l}\n") } else { "    | [hidden: a line that looks like a key]\n".into() };
        text.lines().map(line).collect()
    }

    /// With what the user clears a folder in this very home. Without its name, that would be done in the usual one.
    pub fn clears(&self) -> String {
        let service = self.whom.service();
        match &self.kept {
            Kept::Home(home) => format!("misan-assistant clear {service} \"FOLDER\" --home \"{}\"", display(home)),
            Kept::Sessions(all) => format!("misan clear {service} \"FOLDER\" --sessions \"{}\"", display(all)),
        }
    }

    /// With what the user lifts "local models only" for what was saved under it.
    pub fn lifts(&self) -> String {
        match &self.kept {
            Kept::Home(home) => format!("by starting the assistant with: misan-assistant --local-only off --home \"{}\"", display(home)),
            Kept::Sessions(all) => {
                format!("by going on with each such session: misan --resume SESSION --local-only off --sessions \"{}\"", display(all))
            }
        }
    }

    pub fn refused(&self) -> String {
        let file = display(&self.folder.join(FOLDER).join(ALLOWED));
        format!("Refused, and nothing was changed: only the user can allow changes from here, by writing {{\"changes\": true}} into the file {file}")
    }

    /// The rule by which a call was refused with this answer. Nothing if it failed for another reason.
    pub fn rule(&self, answer: &str) -> Option<&'static str> {
        match answer {
            a if a == self.refused() => Some("changes are not allowed in bridge/settings.json"),
            a if a.starts_with(LOCAL_ONLY) => Some("local models only"),
            UNREAD => Some("choices.json can't be read"),
            _ => None,
        }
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

    /// The usual record of the harness, where the user sees what was asked and given, and when.
    pub fn record(&self) -> std::io::Result<Recorder> {
        Recorder::to(&self.folder.join("record"))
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
    clearance: OnceCell<Clearance>,
}

impl Base {
    /// Joins the server of the home, or starts it as the other programs do. Nothing if the harness never saved anything here.
    pub fn open(home: &Home) -> Result<Option<Base>, Error> {
        let away = |e: std::io::Error| Error::Away(e.to_string());
        let (_, at) = misan_import::locate(&sessions(&home.kept), &home.database).map_err(away)?;
        if !at.is_set_up().map_err(away)? {
            return Ok(None);
        }
        let db = Database::open(at.place(&|t| eprintln!("misan-bridge: {t}")).map_err(away)?)?;
        Ok(Some(Base { db, clearance: OnceCell::new() }))
    }

    /// The same lists as the assistant has. Nothing if there are none yet, since opening them would make them.
    pub fn clearance(&self, home: &Home) -> std::io::Result<Option<&Clearance>> {
        if self.clearance.get().is_none() {
            let is_there = self.db.look(|w| {
                let has_table = !w.rows("SELECT 1 WHERE to_regclass('shared') IS NOT NULL", &[])?.is_empty();
                Ok::<_, Error>(has_table && !w.rows("SELECT 1 FROM shared WHERE name = $1", &[&LISTS])?.is_empty())
            })?;
            if !is_there {
                return Ok(None);
            }
            let old = home.folder.join("clearance");
            let _ = self.clearance.set(Clearance::open(&self.db, LISTS, Some(&old), std::slice::from_ref(&home.folder))?);
        }
        Ok(self.clearance.get())
    }

    /// Nothing if no goal was ever set here.
    pub fn goals(&self) -> Result<Option<Goals>, Error> {
        Goals::beside(&self.db)
    }
}
