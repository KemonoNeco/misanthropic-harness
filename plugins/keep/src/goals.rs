//! Where else a yes holds that the user gives while a session runs: for the workers of the goals that they began there.
//!
//! It holds for exactly the text of a tool, or exactly the command or address of a server, and only until that goal is over. All of this
//! is in memory, so after a new start of the program the user is asked again. What the tool or the server is told to do is asked about as
//! always, also in the session of a worker.

use crate::servers::Kept;
use misan_plugin_own_tools::Others;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// What the user agreed to in one session, or was asked about by the workers of one goal.
#[derive(Default)]
pub struct Given {
    /// Fingerprints of the exact texts of tools, each with the name of the tool without what stands before it.
    texts: HashMap<String, String>,
    servers: Vec<Kept>,
}

impl Given {
    pub fn has_text(&self, fingerprint: &str) -> bool {
        self.texts.contains_key(fingerprint)
    }
    pub fn has_server(&self, server: &Kept) -> bool {
        self.servers.iter().any(|s| s.is(server))
    }
}

pub type Yeses = Arc<Mutex<Given>>;

fn of(yeses: &Yeses) -> MutexGuard<'_, Given> {
    yeses.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes a server that was added here, if it is still there. The first one of a name stays, as its files were then.
pub fn notes(yeses: &Yeses, server: Kept, is_there: impl Fn() -> bool) {
    let mut given = of(yeses);
    // The user takes it from the session first and from here then. So one that is there while this is held is found here by that.
    if is_there() && !given.servers.iter().any(|s| s.name == server.name) {
        given.servers.push(server);
    }
}

/// What the user takes back: each yes to any text of a tool, or a server.
#[derive(Clone, Copy)]
pub enum What<'a> {
    /// Without what stands before its name.
    Tool(&'a str),
    Server(&'a str),
}

/// Takes the yes to this back here. Says whether there was one.
pub fn takes_back(yeses: &Yeses, what: What) -> bool {
    let mut given = of(yeses);
    let before = given.texts.len() + given.servers.len();
    match what {
        What::Tool(name) => given.texts.retain(|_, n| n != name),
        What::Server(name) => given.servers.retain(|s| s.name != name),
    }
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
    /// What a worker asked for comes first. If the session has another server of that name later, the user knows of the first one that it holds for all.
    fn all(&self) -> impl Iterator<Item = &Yeses> {
        [&self.own].into_iter().chain(&self.from)
    }
}

/// The goals that are not over, by their numbers.
#[derive(Clone, Default)]
pub struct Goals {
    all: Arc<Mutex<BTreeMap<i64, Goal>>>,
    /// Whether the user can begin some in this program.
    there_are: Arc<AtomicBool>,
    /// Whether some workers are in containers, where they have no servers.
    inside: Arc<AtomicBool>,
}

impl Goals {
    fn all(&self) -> MutexGuard<'_, BTreeMap<i64, Goal>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session in which it began first stays its own, also if the user goes on with it in another one.
    pub fn begins(&self, goal: i64, from: Yeses) {
        self.all().entry(goal).or_default().from.get_or_insert(from);
    }

    pub fn can_begin(&self) {
        self.there_are.store(true, Ordering::SeqCst);
    }

    pub fn in_containers(&self) {
        self.inside.store(true, Ordering::SeqCst);
    }

    pub fn is_over(&self, goal: i64) {
        self.all().remove(&goal);
    }

    /// For a worker of this goal that is made now, or for another agent of any goal. From here on a yes to one of its workers counts.
    pub fn whose(&self, worker_of: Option<i64>) -> Whose {
        match worker_of {
            Some(goal) => Whose::Worker(goal, self.all().entry(goal).or_default().own.clone()),
            None => Whose::Other(Arc::default()),
        }
    }

    /// The servers that its workers have.
    pub fn servers(&self, goal: i64) -> Vec<Kept> {
        let all = self.all();
        all.get(&goal).into_iter().flat_map(Goal::all).flat_map(|y| of(y).servers.clone()).collect()
    }

    /// Takes the yes to this back for all goals. Says whether there was one.
    pub fn takes_back(&self, what: What) -> bool {
        // All of them, and not only up to the first that had one.
        self.all().values().flat_map(Goal::all).filter(|y| takes_back(y, what)).count() > 0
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
    /// Of this goal, with where a yes to its workers is noted. If the goal ended and was begun again, that is another one.
    Worker(i64, Yeses),
    /// Another agent of a goal, such as the planner. A yes there holds there alone.
    Other(Yeses),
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
            Whose::User(yeses) | Whose::Other(yeses) => Some(yeses.clone()),
            // Not one that is over, since nothing may come of it any more.
            Whose::Worker(..) => self.of_goal(|g| g.own.clone()),
        }
    }

    /// Something of the goal whose worker this is, as long as that isn't over.
    fn of_goal<T>(&self, get: impl FnOnce(&Goal) -> T) -> Option<T> {
        let Whose::Worker(goal, own) = &self.whose else { return None };
        self.goals.all().get(goal).filter(|g| Arc::ptr_eq(&g.own, own)).map(get)
    }

    pub fn is_worker(&self) -> bool {
        matches!(self.whose, Whose::Worker(..))
    }

    /// The goals that began in this session, or whose worker this is.
    fn numbers(&self) -> Vec<i64> {
        let is_here = |g: &Goal, yeses| g.from.as_ref().is_some_and(|f| Arc::ptr_eq(f, yeses));
        match &self.whose {
            Whose::User(yeses) => self.goals.all().iter().filter(|(_, g)| is_here(g, yeses)).map(|(id, _)| *id).collect(),
            Whose::Worker(goal, _) => vec![*goal],
            Whose::Other(_) => vec![],
        }
    }

    /// Whether workers have this server from here already.
    pub fn has(&self, server: &Kept) -> bool {
        let here = self.yeses().is_some_and(|y| of(&y).has_server(server));
        here || self.of_goal(|g| g.all().any(|y| of(y).has_server(server))) == Some(true)
    }

    /// Whether a goal here has another server of this name, which stays the one for its workers.
    pub fn has_other(&self, server: &Kept) -> bool {
        self.numbers().into_iter().flat_map(|g| self.goals.servers(g)).any(|s| s.name == server.name && !s.is(server))
    }

    /// The same above a question about a server.
    pub fn about_server(&self, why_not: Option<String>) -> Option<String> {
        let holds = why_not.is_none();
        let says = self.about(why_not)?;
        let inside = holds && self.goals.inside.load(Ordering::SeqCst);
        Some(if inside { format!("{says} Workers in a container have no such servers.") } else { says })
    }

    /// What the user reads above a question here. `why_not` is why it can't hold for others, if it can't.
    pub fn about(&self, why_not: Option<String>) -> Option<String> {
        match (&self.whose, why_not) {
            (Whose::Worker(goal, _), None) => {
                Some(format!("A worker of goal {goal} asks. A yes also holds for all other workers of goal {goal}, until that goal ends."))
            }
            (Whose::Worker(goal, _), Some(why)) => Some(format!("A worker of goal {goal} asks. A yes holds for this worker alone: {why}.")),
            (Whose::User(_), None) => {
                let now: Vec<_> = self.numbers().iter().map(i64::to_string).collect();
                let text = "A yes also holds for the workers of the goals that you begin in this session, until each ends.";
                match now.is_empty() {
                    true => self.goals.there_are.load(Ordering::SeqCst).then(|| text.into()),
                    false => Some(format!("{text} Now that is goal {}.", now.join(", goal "))),
                }
            }
            _ => None,
        }
    }
}

impl Others for Round {
    fn holds(&self, fingerprint: &str) -> bool {
        match &self.whose {
            Whose::User(yeses) | Whose::Other(yeses) => of(yeses).has_text(fingerprint),
            Whose::Worker(..) => self.of_goal(|g| g.all().any(|y| of(y).has_text(fingerprint))) == Some(true),
        }
    }
    fn agreed(&self, name: &str, fingerprint: &str) {
        if let Some(yeses) = self.yeses() {
            of(&yeses).texts.insert(fingerprint.into(), name.into());
        }
    }
    fn says(&self) -> Option<String> {
        self.about(None)
    }
}
