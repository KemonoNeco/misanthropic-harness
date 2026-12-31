//! A task with a planner and workers that do as a test says.
#![allow(dead_code)]

use crate::common::{new, open, place, Judges};
use misan_database::Place;
use misan_harness::guard::{Answer, Approver};
use misan_harness::model::*;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct T {
    pub dir: tempfile::TempDir,
    pub place: Place,
    pub goals: Goals,
    pub id: TaskId,
    pub told: Arc<Mutex<Vec<(String, Value)>>>,
}

pub fn check(command: &str) -> Proof {
    Proof::Check { tool: "Bash".into(), command: command.into(), time: Duration::from_secs(20) }
}

pub fn one(tool: &str, input: Value) -> Reply {
    calls(&[(tool, input)])
}

pub fn item(text: &str) -> Reply {
    one("GoalPlan", json!({"action": "item", "text": text}))
}

pub fn hand_in(text: &str) -> Reply {
    one("GoalDone", json!({"text": text}))
}

/// All that a model was told so far, and the item that it is for.
pub fn all(r: &Request) -> String {
    let text = |m: &Message| match m {
        Message::User(t) | Message::Note(t) => t.clone(),
        Message::Results(all) => all.iter().map(|r| r.text.clone()).collect::<Vec<_>>().join("\n"),
        Message::Assistant(r) => format!("{} {:?}", r.text, r.calls),
    };
    r.messages.iter().map(text).collect::<Vec<_>>().join("\n")
}

/// Its replies in this session so far.
pub fn replies(r: &Request) -> usize {
    r.messages.iter().filter(|m| matches!(m, Message::Assistant(_))).count()
}

impl T {
    pub fn new(goals: &[(&str, Proof)], budget: Budget) -> T {
        T::with(goals, &[], budget)
    }

    /// The criteria are those of the first goal.
    pub fn with(goals: &[(&str, Proof)], criteria: &[(&str, Proof)], budget: Budget) -> T {
        let (dir, place) = place();
        let project = dir.path().join("p");
        std::fs::create_dir(&project).unwrap();
        let all = open(&place);
        let wanted = goals.iter().map(|(t, p)| (t.to_string(), p.clone())).collect();
        let criteria = criteria.iter().map(|(t, p)| (0, Criterion { text: t.to_string(), proof: p.clone() })).collect();
        let id = all.add(&NewTask { project: project.to_str().unwrap().into(), goals: wanted, criteria, budget, ..new("The task") }).unwrap();
        T { dir, place, goals: all, id, told: Arc::default() }
    }

    pub fn project(&self) -> PathBuf {
        self.dir.path().join("p")
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.project().join(name)
    }

    pub fn task(&self) -> Task {
        self.goals.task(self.id, "user").unwrap().unwrap()
    }

    pub fn report(&self) -> Report {
        self.task().view().report().unwrap()
    }

    pub fn nodes(&self, kind: Kind) -> Vec<Node> {
        self.task().view().graph().unwrap().nodes.into_iter().filter(|n| n.kind == kind).collect()
    }

    pub fn crew(&self, planner: Arc<dyn Model>, worker: Arc<dyn Model>, user: Arc<dyn Approver>) -> Crew {
        crew(self.dir.path(), planner, worker, user, true)
    }

    pub fn engine(&self, crew: Crew) -> Engine {
        let told = self.told.clone();
        let tells: Tells = Arc::new(move |text, data| told.lock().unwrap().push((text.into(), data)));
        self.goals.engine(self.goals.start_next(1).unwrap().unwrap(), crew, tells).unwrap()
    }

    pub async fn work(&self, planner: Arc<dyn Model>, worker: Arc<dyn Model>) -> Report {
        self.engine(self.crew(planner, worker, crate::working::User::new(Answer::Yes))).work().await.unwrap()
    }

    /// Its choices are noted, for which the sessions have to be in the same database, as they are in the programs.
    pub fn with_log(self) -> T {
        Store::in_database(&self.dir.path().join("log"), self.place.clone()).unwrap();
        self
    }

    /// All that is noted about its goal.
    pub fn noted(&self) -> Vec<misan_harness::choices::Noted> {
        misan_harness::choices::of(&misan_database::Database::open(self.place.clone()).unwrap(), Some(&work(self.id))).unwrap()
    }

    pub fn told(&self, words: &str) -> usize {
        self.told.lock().unwrap().iter().filter(|(t, _)| t.contains(words)).count()
    }
}

/// The crew for a task whose folder has the project in `p` and the sessions beside it.
pub fn crew(dir: &Path, planner: Arc<dyn Model>, worker: Arc<dyn Model>, user: Arc<dyn Approver>, stores: bool) -> Crew {
    let (project, sessions) = (dir.join("p"), dir.join("sessions"));
    let make: Make = Arc::new(move |model| {
        let mut c = Config::new(model, Settings::new(&project).map_err(|e| e.to_string())?, user.clone());
        c.skills.clear();
        c.options.retries = misan_harness::retry::Retries::none();
        c.store = stores.then(|| store(&sessions));
        Ok(c)
    });
    let waits = vec![Duration::from_millis(50); 2];
    let judge = Hand::local("Judge", Judges::agrees());
    // In turn, beginning with the first, so that a test knows who gets what. `choices.rs` looks at chance.
    Crew { judge: Some(judge), waits, picks: Arc::new(|_| 0), ..Crew::new(make, Hand::local("Planner", planner), vec![Hand::local("Worker", worker)]) }
}

pub fn store(folder: &Path) -> Store {
    misan_testkit::store(folder)
}

/// Adds these items in its first round, and then is content with what is there.
pub fn plans(items: &[&str]) -> impl Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync + 'static {
    let items: Vec<Reply> = items.iter().map(|t| item(t)).collect();
    move |_, n| Ok(items.get(n).cloned().unwrap_or_else(|| says("All is planned.")))
}
