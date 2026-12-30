//! Decides what the client may see. Each text is looked at by the folders that it came from, and all of them have to be cleared for the
//! service of the client. What nobody can tell the origin of counts as not cleared.

use crate::home::{Base, Home};
use misan_database::Error;
use misan_harness::local::{LocalOnly, Reach};
use misan_plugin_goals::{folders_in, Call, Limit, Node, TaskInfo, View};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

/// The folders that a text came from. Nothing if that isn't known.
pub type Origin = Option<BTreeSet<PathBuf>>;

/// For one answer. Make it after the texts were read, so that what the user takes back meanwhile counts.
pub struct Sight<'a> {
    home: &'a Home,
    base: &'a Base,
    /// What the clearance said of a folder.
    known: RefCell<HashMap<PathBuf, bool>>,
    /// All that the answer rests on.
    shown: RefCell<BTreeSet<PathBuf>>,
    held: Cell<bool>,
    /// A task was held back only because a session for it ran under "local models only".
    is_local: Cell<bool>,
    trouble: RefCell<Option<String>>,
}

impl<'a> Sight<'a> {
    pub fn new(home: &'a Home, base: &'a Base) -> Sight<'a> {
        Sight { home, base, known: RefCell::default(), shown: RefCell::default(), held: false.into(), is_local: false.into(), trouble: RefCell::default() }
    }

    /// Whether the client may see a text from there. If not, the answer says that something is held back.
    pub fn sees(&self, from: &Origin) -> bool {
        let may = self.may_show(from);
        if !may {
            self.held.set(true);
        }
        may
    }

    /// The same without a word about it, for what was looked at before by [`Sight::sees`].
    pub fn may_show(&self, from: &Origin) -> bool {
        let may = from.as_ref().is_some_and(|all| !all.is_empty() && all.iter().all(|f| self.is_open(f)));
        if may {
            self.shown.borrow_mut().extend(from.iter().flatten().cloned());
        }
        may
    }

    fn is_open(&self, folder: &Path) -> bool {
        // The client wrote that itself.
        if folder == self.home.written_by(self.home.whom) {
            return true;
        }
        if let Some(known) = self.known.borrow().get(folder) {
            return *known;
        }
        let is_open = self.ask(&BTreeSet::from([folder.to_path_buf()]));
        self.known.borrow_mut().insert(folder.into(), is_open);
        is_open
    }

    fn ask(&self, folders: &BTreeSet<PathBuf>) -> bool {
        let clearance = self.base.clearance(self.home);
        match clearance.and_then(|c| c.map(|c| c.not_cleared(self.home.whom.service(), folders)).transpose()) {
            // Without a list, nothing was cleared.
            Ok(closed) => closed.is_some_and(|c| c.is_empty()),
            Err(e) => {
                *self.trouble.borrow_mut() = Some(format!("The list of cleared folders can't be read: {e}"));
                false
            }
        }
    }

    /// Whether something was held back so far.
    pub fn held(&self) -> bool {
        self.held.get()
    }

    /// The same for "local models only", which no clearing of a folder lifts.
    pub fn held_for_local(&self) -> bool {
        self.is_local.get()
    }

    /// Looks once more whether all that the answer rests on is still cleared. False if it isn't, so the answer must not go out.
    pub fn still_holds(&self) -> Result<bool, String> {
        let own = self.home.written_by(self.home.whom);
        let shown: BTreeSet<_> = self.shown.borrow().iter().filter(|f| **f != own).cloned().collect();
        let holds = shown.is_empty() || self.ask(&shown);
        self.trouble.take().map_or(Ok(holds), Err)
    }

    /// Whether the client may hear of this task at all: its folder is cleared, and no session for it ran under "local models only", unless the
    /// user lifted that since.
    pub fn sees_task(&self, view: &View, info: &TaskInfo, reach: Option<&Reach>) -> Result<Option<PathBuf>, Error> {
        let project = project(info);
        // Its name can lead elsewhere by now than when its texts were written, so that name has to be cleared as well.
        let from = project.clone().and_then(|p| and(saved(&[info.project.clone().into()]), [p]));
        // First, so that nobody hears more of a task in a folder that isn't cleared.
        if !self.sees(&from) {
            return Ok(None);
        }
        let lifted = matches!(reach, Some(Reach::Anywhere));
        if !lifted && LocalOnly::is_on_in(&self.base.db, &view.sessions()?)? {
            self.is_local.set(true);
            return Ok(None);
        }
        Ok(project)
    }
}

/// The real folder of a task. Nothing if it is gone, since nobody can tell then where its name led.
fn project(info: &TaskInfo) -> Option<PathBuf> {
    let given = Path::new(&info.project);
    given.is_absolute().then(|| given.canonicalize().ok()).flatten()
}

/// Folders as they were saved. They were real ones then, so one in another form says nothing.
fn saved(folders: &[PathBuf]) -> Origin {
    let is_plain = |f: &PathBuf| f.is_absolute() && !f.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    (!folders.is_empty() && folders.iter().all(is_plain)).then(|| folders.iter().cloned().collect())
}

fn and(from: Origin, more: impl IntoIterator<Item = PathBuf>) -> Origin {
    from.map(|mut all| {
        all.extend(more);
        all
    })
}

/// Of what the user wrote for the task. It is about the project, and about each other folder that it names.
pub fn of_user(project: &Path, text: &str) -> Origin {
    and(Some(BTreeSet::from([project.to_path_buf()])), folders_in(text, project))
}

pub fn of_node(project: &Path, n: &Node) -> Origin {
    match n.kind {
        // What was said about it later came from others, and nobody noted from where.
        k if k.is_aim() && n.folders.is_empty() && n.from_others => None,
        // Only the user sets one.
        k if k.is_aim() && n.folders.is_empty() => of_user(project, &format!("{}\n{}", n.text, n.why)),
        k if k.is_aim() => and(saved(&n.folders), of_user(project, &format!("{}\n{}", n.text, n.why)).into_iter().flatten()),
        _ => of_agent(project, &n.folders),
    }
}

/// Of a text of an agent, with the folders that this one had read from.
pub fn of_agent(project: &Path, folders: &[PathBuf]) -> Origin {
    and(saved(folders), [project.to_path_buf()])
}

/// Of a text about the whole task or about a look at a goal, with the folders that its origin says. What it names counts too.
pub fn of_text(project: &Path, folders: &[PathBuf], text: &str) -> Origin {
    and(of_agent(project, folders), folders_in(text, project))
}

/// Of a saved call. What it names counts too, since the harness doesn't note that for a check that it runs itself.
pub fn of_call(project: &Path, c: &Call) -> Origin {
    fn texts(v: &Value, to: &mut Vec<String>) {
        match v {
            Value::String(s) => to.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|v| texts(v, to)),
            Value::Object(o) => o.values().for_each(|v| texts(v, to)),
            _ => {}
        }
    }
    let mut named = vec![];
    match serde_json::from_str(&c.input) {
        Ok(v) => texts(&v, &mut named),
        // One that was cut.
        Err(_) => named.push(c.input.clone()),
    }
    let named = named.iter().flat_map(|t| folders_in(t, project)).collect::<Vec<_>>();
    let file = match &c.path {
        Some(p) => of_file(project, p)?,
        None => BTreeSet::new(),
    };
    and(saved(&c.folders), named.into_iter().chain(file).chain([project.to_path_buf()]))
}

/// Of the name of a file, as the task calls it. Where it really lies counts.
pub fn of_file(project: &Path, name: &str) -> Origin {
    let path = project.join(name);
    if path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    // One that is gone lay in the folder that is still there.
    let real = path.ancestors().find_map(|p| Some((p == path, p.canonicalize().ok()?)));
    let folder = match real? {
        (true, real) if !real.is_dir() => real.parent()?.to_path_buf(),
        (_, real) => real,
    };
    let lies = path.parent()?.to_path_buf();
    Some(BTreeSet::from([folder, lies]))
}

pub fn of_limit(project: &Path, l: &Limit) -> Origin {
    let file = of_file(project, &l.path)?;
    and(saved(&l.folders), of_user(project, &l.words).into_iter().flatten().chain(file))
}
