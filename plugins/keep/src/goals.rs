//! Where else a yes holds that the user gives while a session runs: for the workers of the goals that they began there.
//!
//! It holds for exactly the text of a tool, or exactly the command or address of a server, and only until that goal is over. All of this
//! is in memory, so after a new start of the program the user is asked again. What the tool or the server is told to do is asked about as
//! always, also in the session of a worker.

use crate::servers::Kept;
use misan_plugin_own_tools::Others;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// What the user agreed to in one session, or was asked about by the workers of one goal.
#[derive(Default)]
pub struct Given {
    /// Fingerprints of the exact texts of tools.
    texts: HashSet<String>,
    servers: Vec<Kept>,
}

impl Given {
    pub fn has_text(&self, fingerprint: &str) -> bool {
        self.texts.contains(fingerprint)
    }
    pub fn has_server(&self, server: &Kept) -> bool {
        self.servers.iter().any(|s| s.is(server))
    }
}

pub type Yeses = Arc<Mutex<Given>>;

fn of(yeses: &Yeses) -> MutexGuard<'_, Given> {
    yeses.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes a server that was added here. The first one of a name stays, as its files were then.
pub fn notes(yeses: &Yeses, server: Kept) {
    let mut given = of(yeses);
    if !given.servers.iter().any(|s| s.is(&server)) {
        given.servers.push(server);
    }
}

/// Whether this server was noted here already.
pub fn has(yeses: &Yeses, name: &str, exactly: &str) -> bool {
    of(yeses).servers.iter().any(|s| s.name == name && s.exactly() == exactly)
}

/// Takes the yes to these texts and to this server back here. Says whether there was one.
pub fn takes_back(yeses: &Yeses, texts: &[String], server: Option<&str>) -> bool {
    let mut given = of(yeses);
    let before = given.texts.len() + given.servers.len();
    given.texts.retain(|t| !texts.contains(t));
    given.servers.retain(|s| Some(s.name.as_str()) != server);
    given.texts.len() + given.servers.len() < before
}

#[derive(Default)]
struct Goal {
    /// The session in which the user began it, or went on with it after a new start of the program or after its end.
    from: Option<Yeses>,
    /// What its own workers asked for.
    own: Yeses,
}

impl Goal {
    fn all(&self) -> impl Iterator<Item = &Yeses> {
        self.from.iter().chain([&self.own])
    }
}

/// The goals that are not over, by their numbers.
#[derive(Clone, Default)]
pub struct Goals(Arc<Mutex<BTreeMap<i64, Goal>>>);

impl Goals {
    fn all(&self) -> MutexGuard<'_, BTreeMap<i64, Goal>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session in which it began first stays its own, also if the user goes on with it in another one.
    pub fn begins(&self, goal: i64, from: Yeses) {
        self.all().entry(goal).or_default().from.get_or_insert(from);
    }

    pub fn is_over(&self, goal: i64) {
        self.all().remove(&goal);
    }

    /// Where a yes to a worker of this goal is noted.
    pub fn own(&self, goal: i64) -> Yeses {
        self.all().entry(goal).or_default().own.clone()
    }

    /// The servers that its workers have.
    pub fn servers(&self, goal: i64) -> Vec<Kept> {
        let all = self.all();
        all.get(&goal).into_iter().flat_map(Goal::all).flat_map(|y| of(y).servers.clone()).collect()
    }

    /// Takes the yes to these texts and to this server back for all goals. Says whether there was one.
    pub fn takes_back(&self, texts: &[String], server: Option<&str>) -> bool {
        // All of them, and not only up to the first that had one.
        self.all().values().flat_map(Goal::all).filter(|y| takes_back(y, texts, server)).count() > 0
    }

    /// The goals whose workers have this without a question, for the user. Nothing if there are none.
    pub fn with(&self, is_it: impl Fn(&Given) -> bool) -> Option<String> {
        let all = self.all();
        let some = all.iter().filter(|(_, g)| g.all().any(|y| is_it(&of(y)))).map(|(id, _)| id.to_string()).collect::<Vec<_>>();
        (!some.is_empty()).then(|| format!("goal {}", some.join(", goal ")))
    }

    /// The servers that the workers of any goal have, each once.
    pub fn all_servers(&self) -> Vec<Kept> {
        let mut out: Vec<Kept> = vec![];
        let goals: Vec<i64> = self.all().keys().copied().collect();
        for s in goals.into_iter().flat_map(|g| self.servers(g)) {
            if !out.iter().any(|o| o.is(&s)) {
                out.push(s);
            }
        }
        out
    }
}

/// Whose session it is.
#[derive(Clone)]
pub enum Whose {
    /// The one in which the user types.
    User(Yeses),
    Worker(i64),
    /// Another agent of a goal, such as the planner. A yes there holds there alone.
    Other,
}

/// How a session stands to the goals.
#[derive(Clone)]
pub struct Round {
    pub goals: Goals,
    pub whose: Whose,
}

impl Round {
    /// Where a server that is added here is noted.
    pub fn yeses(&self) -> Option<Yeses> {
        match &self.whose {
            Whose::User(yeses) => Some(yeses.clone()),
            // Not one that is over, since nothing may come of it any more.
            Whose::Worker(goal) => self.goals.all().get(goal).map(|g| g.own.clone()),
            Whose::Other => None,
        }
    }

    /// What the user reads above a question here. `why_not` is why it can't hold for others, if it can't.
    pub fn about(&self, why_not: Option<String>) -> Option<String> {
        match (&self.whose, why_not) {
            (Whose::Worker(goal), None) => {
                Some(format!("A worker of goal {goal} asks. A yes also holds for all other workers of goal {goal}, until that goal ends."))
            }
            (Whose::Worker(goal), Some(why)) => Some(format!("A worker of goal {goal} asks. A yes holds for this worker alone: {why}.")),
            (Whose::User(yeses), None) => {
                let is_here = |g: &Goal| g.from.as_ref().is_some_and(|f| Arc::ptr_eq(f, yeses));
                let all: Vec<_> = self.goals.all().iter().filter(|(_, g)| is_here(g)).map(|(id, _)| id.to_string()).collect();
                (!all.is_empty()).then(|| format!("A yes also holds for the workers of what you began here, until that ends: goal {}.", all.join(", goal ")))
            }
            _ => None,
        }
    }
}

impl Others for Round {
    fn holds(&self, fingerprint: &str) -> bool {
        let Whose::Worker(goal) = &self.whose else { return false };
        self.goals.all().get(goal).is_some_and(|g| g.all().any(|y| of(y).has_text(fingerprint)))
    }
    fn agreed(&self, fingerprint: &str) {
        if let Some(yeses) = self.yeses() {
            of(&yeses).texts.insert(fingerprint.into());
        }
    }
    fn says(&self) -> Option<String> {
        self.about(None)
    }
}
