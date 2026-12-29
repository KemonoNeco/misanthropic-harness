//! Real sessions that work on a task whose goals the harness proves, one after another in the same project.
#![allow(dead_code)]

use crate::common::{new, open, place};
use misan_database::testing::ask;
use misan_database::Place;
use misan_harness::agent::{Event, Listener};
use misan_harness::guard::Answer;
use misan_harness::model::Reply;
use misan_harness::session::Config;
use misan_plugin_goals::*;
use misan_testkit::{calls, Kit, Run};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Proving {
    pub kit: Kit,
    pub place: Place,
    pub goals: Goals,
    pub id: TaskId,
    pub running: Running,
    /// What the user was told in the sessions so far.
    pub told: Arc<Mutex<Vec<String>>>,
    /// The task that the next session works on.
    now: Arc<Mutex<Option<(Goals, TaskId)>>>,
    _dir: tempfile::TempDir,
}

pub fn check(command: &str) -> Proof {
    Proof::Check { tool: "Bash".into(), command: command.into(), time: Duration::from_secs(60) }
}

pub fn measure(pattern: &str, percent: u8) -> Proof {
    Proof::Measure { pattern: pattern.into(), percent }
}

/// One call in a reply of its own.
pub fn one(tool: &str, input: Value) -> Reply {
    calls(&[(tool, input)])
}

pub fn bash(command: &str) -> Reply {
    one("Bash", json!({ "command": command }))
}

pub fn read(path: &str) -> Reply {
    one("Read", json!({ "file_path": path }))
}

impl Proving {
    /// A task that runs, with these goals, in a project that is filled before the task is set.
    pub fn new(proofs: &[Proof], frozen: &[&str], fill: impl FnOnce(&Path)) -> Proving {
        Proving::with(proofs, frozen, fill, |c| c)
    }

    pub fn with(proofs: &[Proof], frozen: &[&str], fill: impl FnOnce(&Path), change: fn(Config) -> Config) -> Proving {
        let (dir, place) = place();
        let goals = open(&place);
        let now: Arc<Mutex<Option<(Goals, TaskId)>>> = Arc::default();
        let (first, second) = (now.clone(), now.clone());
        let of = |now: &Mutex<Option<(Goals, TaskId)>>| now.lock().unwrap().clone().unwrap();
        let told: Arc<Mutex<Vec<String>>> = Arc::default();
        let hears = told.clone();
        let kit = Kit::with(
            move || {
                let (goals, id) = of(&first);
                Arc::new(goals.proofs(id).unwrap())
            },
            move |mut c| {
                let (goals, id) = of(&second);
                c.plugins.push(Arc::new(goals.tools(id, Role::Alone, c.model.clone()).unwrap()));
                let hears = hears.clone();
                c.options.events = Some(Listener::new(move |e| {
                    if let Event::Plugin { text, .. } = e {
                        hears.lock().unwrap().push(text.clone());
                    }
                }));
                change(c)
            },
        );
        let project = kit.project().canonicalize().unwrap();
        fill(&project);
        let wanted = proofs.iter().enumerate().map(|(n, p)| (format!("Goal {n}"), p.clone())).collect();
        let (project, frozen) = (project.to_str().unwrap().into(), frozen.iter().map(PathBuf::from).collect());
        let id = goals.add(&NewTask { project, frozen, goals: wanted, ..new("The task") }).unwrap();
        let running = goals.start_next(1).unwrap().unwrap();
        *now.lock().unwrap() = Some((goals.clone(), id));
        Proving { kit, place, goals, id, running, told, now, _dir: dir }
    }

    pub async fn run(&self, replies: impl IntoIterator<Item = Reply>, answers: impl IntoIterator<Item = Answer>) -> Run {
        self.kit.run(replies, answers).await
    }

    /// Another task that runs beside the first, with this folder as its project. The sessions after this work on it.
    pub fn and_another(&self, project: &Path, proof: Proof) -> (Task, Running) {
        let project = project.to_str().unwrap().into();
        let id = self.goals.add(&NewTask { project, goals: vec![("Other".into(), proof)], ..new("Another task beside it") }).unwrap();
        let running = self.goals.start_next(2).unwrap().unwrap();
        *self.now.lock().unwrap() = Some((self.goals.clone(), id));
        (self.goals.task(id, "test").unwrap().unwrap(), running)
    }

    pub fn told(&self) -> Vec<String> {
        self.told.lock().unwrap().clone()
    }

    pub fn task(&self) -> Task {
        self.goals.task(self.id, "test").unwrap().unwrap()
    }

    pub fn project(&self) -> PathBuf {
        self.kit.project().canonicalize().unwrap()
    }

    /// The goals, with their states.
    pub fn states(&self) -> Vec<State> {
        self.nodes().iter().map(|n| n.state).collect()
    }

    pub fn nodes(&self) -> Vec<Node> {
        self.task().view().graph().unwrap().nodes.into_iter().filter(|n| n.kind == Kind::Goal).collect()
    }

    pub fn goal(&self) -> NodeId {
        self.nodes()[0].id
    }

    pub fn tries(&self) -> Vec<Try> {
        self.task().view().tries(self.goal()).unwrap()
    }

    pub fn calls(&self) -> Vec<Call> {
        self.task().view().calls(0).unwrap()
    }

    pub fn sql(&self, sql: &str) -> Vec<String> {
        ask(&self.place, sql)
    }
}

pub const YES: [Answer; 20] = [const { Answer::Yes }; 20];
