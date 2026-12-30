//! Goals of the user in this program: `/goal` in the window, and `misan goal` without one.

use crate::{shown, Args, Failed, Nobody};
use futures::future::BoxFuture;
use misan_database::Database;
use misan_harness::guard::Approver;
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::Model;
use misan_harness::session::Config;
use misan_harness::plugin::Plugin;
use misan_plugin_budget::{Budget, Paid, Price};
use misan_plugin_goals::{Crew, Desk, Goals, Hand, House, Limited, Make, Money, Order, Prepare, Prepared, TaskId, Wanted};
use misan_plugin_keep::Keep;
use misan_plugin_security::{as_goal, Findings, Targets, Tests};
use misan_tui::{Apart, AtTerminal, Beside, Command, Program};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const GOAL: &str = "goal";
const TRAFFIC: &str = "traffic";
const TARGETS: &str = "targets";
/// How long the end of the program waits until a goal is paused in order.
const ENDS: Duration = Duration::from_secs(10);

/// The part of a goal that this option is.
pub fn part(name: &str) -> Option<&'static str> {
    Wanted::PARTS.iter().find(|(n, _, _)| *n == name).map(|(n, _, _)| *n)
}

/// The limit in money of one goal, kept by the plugin for that in the database that all programs here share.
struct Purse {
    budget: Budget,
    goal: String,
    name: String,
    service: String,
    price: Price,
}

/// What the limit of this goal is called there.
fn purpose(goal: TaskId) -> String {
    format!("goal {goal}")
}

impl Money for Purse {
    fn around(&self, model: Arc<dyn Model>) -> (Arc<dyn Model>, Option<Arc<dyn Plugin>>) {
        let paid = Arc::new(Paid::new(&self.name, &self.service, model, self.budget.clone(), self.price).for_purpose(&self.goal));
        (paid.clone(), Some(paid))
    }
    fn is_used_up(&self) -> bool {
        // If it can't be read, no request goes out either, and each says why.
        self.budget.purpose(&self.goal).ok().flatten().is_some_and(|p| p.ran_out)
    }
    fn say(&self) -> String {
        self.budget.purpose(&self.goal).map_or_else(|e| e, |p| p.map_or("no limit was set".into(), |p| p.to_string()))
    }
}

fn most(limit: Limited) -> Option<misan_plugin_budget::Money> {
    match limit {
        Limited::To(micros) => Some(misan_plugin_budget::Money::micros(micros)),
        Limited::ByTheMonth => None,
    }
}

/// All agents of a goal use the model of this program, one at a time.
struct Rooms {
    db: Database,
    args: Arc<Args>,
    /// The switch for local models only, also one that the first session was saved with.
    local: Option<LocalOnly>,
    user: Arc<dyn Approver>,
    tell: Arc<dyn Fn(&str) + Send + Sync>,
    /// Goals that are security tests. None if nobody knows where the home of the user is.
    tests: Option<Arc<Tests>>,
}

impl Rooms {
    /// Where costs are counted, with the price of the model.
    fn budget(&self) -> Result<(Budget, Price), String> {
        let price = self.args.price.ok_or("Say with --price what a million of its tokens cost in dollars, such as --price 0.28,0.03,0.42.")?;
        // Claude's own API charges a quarter more for what goes into its cache, and a reply doesn't tell that apart here.
        let price = if self.args.claude { Price { input: price.input.saturating_add(price.input.div_ceil(4)), ..price } } else { price };
        // No earlier version counted anything here.
        let old = self.args.sessions.as_deref().unwrap_or(Path::new(".")).join("budget");
        let month = self.args.month.map_or(Budget::DEFAULT, misan_plugin_budget::Money::dollars);
        Ok((Budget::open(&self.db, &old, month, crate::utc_offset()).map_err(|e| e.to_string())?, price))
    }
}

impl House for Rooms {
    fn may_pay(&self) -> Result<(), String> {
        self.budget().map(drop)
    }

    fn allows_money(&self, goal: TaskId, limit: Limited) -> Result<(), String> {
        self.budget()?.0.limit_for(&purpose(goal), most(limit))
    }

    fn money(&self, goal: TaskId) -> Option<String> {
        self.budget().ok()?.0.purpose(&purpose(goal)).ok()?.map(|p| p.to_string())
    }

    fn out_of_month(&self, goal: TaskId) -> Option<String> {
        let month = self.budget().ok()?.0.purpose(&purpose(goal)).ok()??.by_month?;
        Some(format!("The limit of the month is used up: {month}. It is for all goals together. --dollars-a-month sets another one at the next start."))
    }

    fn crew(&self, project: &Path, goal: Option<TaskId>) -> Result<Crew, String> {
        let name = self.args.model.as_deref().ok_or("Say with --model which model works on goals.")?;
        let model = self.args.model(name, self.args.effort.as_deref()).map_err(|e| e.to_string())?;
        let (args, user, folder, reach) = (self.args.clone(), self.user.clone(), project.to_path_buf(), self.local.clone().map(Reach::LocalOnly));
        let make: Make = Arc::new(move |model| {
            let mut c = args.config_in(&folder, model, true).map_err(|e| e.to_string())?;
            (c.approver, c.reach) = (user.clone(), reach.clone());
            Ok(c)
        });
        let is_local = model.is_local();
        // Nobody knows what a service asks for a request. One that the user counts as their own computer costs nothing.
        let paid = !is_local && self.local.is_none();
        let service = (!is_local).then(|| model.address().unwrap_or_else(|| "its service".into()));
        // Only workers have what the user agreed to for the goal. The planner judges too, and asks.
        let prepare = |worker_of: Option<i64>| -> Prepare {
            let keep = self.args.keep_for(project).cloned();
            Arc::new(move |mut config, _| {
                keep.iter().for_each(|k| k.joins_goal(&mut config, worker_of));
                Ok(Prepared { config, shows: None, others: None })
            })
        };
        let money = match goal.filter(|_| paid) {
            Some(goal) => match self.budget() {
                // Without a limit of its own, nothing goes out, and the user hears how to set one.
                Ok((budget, price)) if budget.purpose(&purpose(goal))?.is_some() => {
                    let service = service.clone().unwrap_or_default();
                    Some(Arc::new(Purse { budget, goal: purpose(goal), name: name.into(), service, price }) as Arc<dyn Money>)
                }
                Ok(_) => None,
                Err(why) => return Err(format!("{name} costs money. {why}")),
            },
            None => None,
        };
        let hand = Hand { local: is_local, service, paid, ..Hand::local(name, model) };
        let tests = self.tests.clone();
        // On top of all else, so that a test has the tools of a test and no others.
        let prepare = |worker_of: Option<i64>| match (goal, &tests) {
            (Some(goal), Some(tests)) => tests.around(goal, prepare(worker_of)),
            _ => prepare(worker_of),
        };
        let planner = Hand { name: format!("{name} as the planner"), prepare: prepare(None), ..hand.clone() };
        let worker = Hand { name: format!("{name} as the worker"), prepare: prepare(goal.map(|g| g.0)), ..hand };
        Ok(Crew { money, ..Crew::new(make, planner, vec![worker]) })
    }

    fn begins(&self, goal: TaskId) {
        self.args.keep.iter().for_each(|k| k.begins(goal.0));
        // The list of a test is taken anew each time that the user says to go on.
        self.tests.iter().for_each(|t| t.is_over(goal));
    }
    fn is_over(&self, goal: TaskId) {
        self.args.keep.iter().for_each(|k| k.is_over(goal.0));
        self.tests.iter().for_each(|t| t.is_over(goal));
    }

    fn tell(&self, text: &str) {
        (self.tell)(text);
    }
}

impl Args {
    /// The goals that lie with the saved sessions.
    async fn desk(self: &Arc<Self>, before: &'static str, user: Arc<dyn Approver>, tell: Arc<dyn Fn(&str) + Send + Sync>) -> Result<(Desk, Goals), Failed> {
        let args = self.clone();
        let made = tokio::task::spawn_blocking(move || {
            let folder = args.sessions.as_deref().ok_or("Goals need --sessions.")?;
            args.store(folder, args.project())?;
            let place = args.opened.get().ok_or("The sessions are not open.")?.place.clone();
            let db = Database::open(place)?;
            let goals = Goals::open(&db)?.brings(Findings::beside(args.recording()?.evidence(), &db));
            let local = args.local_only()?;
            args.keep.iter().for_each(Keep::has_goals);
            let project = args.project().to_path_buf();
            let says = tell.clone();
            let tests = Targets::of_user().map(|t| Arc::new(Tests::new(t, db.clone(), goals.clone(), user.clone(), move |t| says(t))));
            let rooms = Rooms { db, args, local, user, tell, tests };
            Ok::<_, Failed>((Desk::new(goals.clone(), &project, before, Some(Arc::new(rooms))), goals))
        });
        made.await?
    }
}

/// The program with the commands of its window that are about goals.
pub struct Window {
    args: Arc<Args>,
    apart: Arc<Apart>,
    desk: Option<(Desk, Goals)>,
}

impl Window {
    pub async fn open(args: Args) -> Result<Arc<Window>, Failed> {
        let (args, apart) = (Arc::new(args), Arc::<Apart>::default());
        let to = apart.clone();
        let desk = match args.sessions.is_some() {
            true => Some(args.desk("/goal ", apart.clone(), Arc::new(move |t: &str| to.say(t))).await?),
            false => None,
        };
        if let Some((desk, _)) = desk.clone() {
            if let Some(waits) = tokio::task::spawn_blocking(move || desk.waits()).await?? {
                apart.say(&waits);
            }
        }
        Ok(Arc::new(Window { args, apart, desk }))
    }

    /// The window is closed.
    pub async fn ends(&self) {
        if let Some((desk, _)) = &self.desk {
            if desk.closes(ENDS).await {
                println!("The goal that was worked on is paused. /goal go in the window goes on with it.");
            }
        }
    }
}

impl Window {
    /// What of theirs the user lets be tested. A test of it is a goal.
    async fn targets(&self, typed: String) -> Result<String, String> {
        let (desk, goals) = self.desk.as_ref().ok_or("Goals need --sessions.")?;
        let text = match as_goal(&typed) {
            Some(goal) => desk.command(&goal).await?,
            None => {
                let (targets, goals) = (Targets::of_user().ok_or("Nobody knows where your home folder is, and the list is kept there.")?, goals.clone());
                tokio::task::spawn_blocking(move || targets.command(&typed, Some(&goals))).await.map_err(|e| e.to_string())??
            }
        };
        self.apart.say(&text);
        Ok(String::new())
    }
}

impl Program for Window {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        Program::config(self.args.as_ref(), resume)
    }
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String> {
        Program::model(self.args.as_ref(), name, effort)
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Program::models(self.args.as_ref())
    }
    fn efforts(&self) -> &[&str] {
        self.args.efforts()
    }
    fn effort(&self) -> Option<String> {
        self.args.effort()
    }
    fn commands(&self) -> Vec<Command> {
        let mut all = self.args.commands();
        if self.desk.is_some() {
            all.push(Command::new(GOAL, "[what]", "goals that agents work on until they are reached. /goal help shows all"));
            all.push(Command::new(TARGETS, "[what]", "what of yours may be tested for weaknesses, and such tests. /targets help shows all"));
            all.push(Command::new(TRAFFIC, "[which]", "the newest web requests, if they are recorded, or one of them"));
        }
        all
    }
    fn command(&self, name: &str, rest: &str) -> BoxFuture<'_, Result<String, String>> {
        let rest = rest.to_string();
        if name == TRAFFIC {
            let args = self.args.clone();
            let work = move || args.recording().map_err(|e| e.to_string())?.command(&rest, 0);
            return Box::pin(async move { tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into())) });
        }
        if name == TARGETS {
            return Box::pin(self.targets(rest));
        }
        if name != GOAL {
            return self.args.command(name, &rest);
        }
        Box::pin(async move {
            let text = self.desk.as_ref().ok_or("Goals need --sessions.")?.0.command(&rest).await?;
            // To whatever session the window shows by then: the user has to see what they say yes to next.
            self.apart.say(&text);
            Ok(String::new())
        })
    }
    fn news(&self) -> BoxFuture<'_, String> {
        Box::pin(self.apart.next())
    }
    fn beside(&self) -> Arc<dyn Beside> {
        self.apart.beside()
    }
}

fn says(text: &str) {
    // Whoever reads it can be gone, such as after `| head`. The work goes on.
    let _ = writeln!(std::io::stdout(), "{}", shown(text.into(), std::io::stdout()));
}

/// The same, but not between a question and its answer: a text of an agent there could look like another question.
fn says_beside(terminal: &Option<Arc<AtTerminal>>) -> impl Fn(&str) + Send + Sync + Clone + 'static {
    let terminal = terminal.clone();
    move |text: &str| match &terminal {
        Some(t) => t.when_free(text, says),
        None => says(text),
    }
}

/// `misan goal`: does this one thing, and stays until what it began is over.
pub async fn alone(mut args: Args) -> Result<ExitCode, Failed> {
    let (text, parts) = args.goal.take().unwrap_or_default();
    let order = Order::of(&text, &parts)?;
    let terminal = AtTerminal::new().map(Arc::new);
    let user: Arc<dyn Approver> = terminal.clone().map_or_else(|| Arc::new(Nobody) as _, |t| t as _);
    let (desk, _) = Arc::new(args).desk("misan goal ", user, Arc::new(says_beside(&terminal))).await?;
    let asks = async |text: &str| match &terminal {
        Some(t) => t.line(text).await,
        None => None,
    };
    tokio::select! {
        done = desk.alone(order, asks, says) => Ok(if done? { ExitCode::SUCCESS } else { ExitCode::FAILURE }),
        _ = tokio::signal::ctrl_c() => {
            desk.closes(ENDS).await;
            Err("Stopped. A goal that was worked on is paused, and misan goal go goes on with it.".into())
        }
    }
}

pub fn help() -> String {
    let parts: Vec<_> = Wanted::PARTS.iter().map(|(name, takes, about)| format!("  --{:<20} {about}", format!("{name} {takes}"))).collect();
    format!("{}\n\nWith set and suggest:\n{}", Order::help("misan goal "), parts.join("\n"))
}

/// For the tests of the options.
#[cfg(test)]
mod tests {
    use super::*;

    fn read(all: &[&str]) -> Result<Args, String> {
        Args::read(all.iter().map(|a| a.to_string()))
    }

    #[test]
    fn a_goal_is_read_with_its_parts_in_their_order() {
        let a = read(&["goal", "set", "Make it", "--model", "m", "--criterion", "It is fast", "--check", "./bench", "--sessions", "s", "--look", "--rounds", "5"]).unwrap();
        let (text, parts) = a.goal.unwrap();
        assert_eq!(text, "set Make it");
        assert_eq!(parts.iter().map(|(a, b)| format!("{a}={b}")).collect::<Vec<_>>(), ["criterion=It is fast", "check=./bench", "look=", "rounds=5"]);
        assert!(!a.check && a.model.as_deref() == Some("m"));
        // Elsewhere they mean what they did, or nothing.
        assert!(read(&["--api", "ollama", "--check", "--model", "m"]).unwrap().check);
        for bad in [&["--rounds", "5"][..], &["goal", "set", "x"], &["goal", "--sessions", "s", "-p", "x"], &["goal", "--sessions", "s", "--check"]] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }

    /// Whoever changes how the hands of a goal are made ready: a goal that is a security test, also one from before a restart, gets the rules of
    /// a test around all else, for the planner and each worker. Without them, no session of it starts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_security_test_works_only_by_the_rules_of_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let project = home.join("p");
        std::fs::create_dir(&project).unwrap();
        let args = Arc::new(read(&["--model", "m", "--url", "http://127.0.0.1:1/v1"]).unwrap());
        let db = Database::open(misan_database::testing::place(&home.join("db"))).unwrap();
        let goals = Goals::open(&db).unwrap();
        let new = |title: &str| misan_plugin_goals::NewTask {
            by: title.into(), project: project.display().to_string(), title: title.into(), goals: vec![(title.into(), misan_plugin_goals::Proof::Judged)],
            criteria: vec![], frozen: vec![], budget: Default::default(), reads: vec![], alone: false,
        };
        let (plain, test) = (goals.add(&new("Make it")).unwrap(), goals.add(&new("Security test: my shop")).unwrap());
        let tests = Tests::new(Targets::in_home(&home), db.clone(), goals, Arc::new(Nobody), |_| ());
        let rooms = Arc::new(Rooms { db, args, local: None, user: Arc::new(Nobody), tell: Arc::new(|_: &str| ()), tests: Some(Arc::new(tests)) });
        let ready = move |goal| {
            let c = rooms.crew(&project, Some(goal)).unwrap();
            let one = |h: &Hand| (h.prepare)((c.make)(h.model.clone()).unwrap(), &[]).map(drop);
            [one(&c.planner), one(&c.workers[0])]
        };
        tokio::task::spawn_blocking(move || {
            assert!(ready(plain).iter().all(Result::is_ok));
            assert!(ready(test).iter().all(|r| r.as_ref().is_err_and(|why| why.contains("security test, and those are off"))), "{:?}", ready(test));
        }).await.unwrap();
    }

    /// A model that nobody can say costs nothing works on no goal.
    #[test]
    fn only_a_model_that_costs_nothing_works_on_goals() {
        let dir = tempfile::tempdir().unwrap();
        let crew = |url: &str, more: &[&str]| {
            let args = read(&[&["--model", "m", "--url", url][..], more].concat()).unwrap();
            let local = args.local_only().unwrap();
            let db = Database::open(misan_database::testing::place(&dir.path().join("db"))).unwrap();
            Rooms { db, args: Arc::new(args), local, user: Arc::new(Nobody), tell: Arc::new(|_: &str| ()), tests: None }.crew(dir.path(), None).unwrap()
        };
        let c = crew("http://127.0.0.1:1/v1", &[]);
        assert!(!c.planner.paid && c.planner.service.is_none() && c.planner.local);
        let c = crew("https://api.example.com/v1", &[]);
        assert!(c.planner.paid && c.workers[0].paid && c.planner.service.as_deref().is_some_and(|s| s.contains("api.example.com")), "{:?}", c.planner.service);
        let c = crew("http://box:80/v1", &["--local-only", "box:80"]);
        assert!(!c.planner.paid && !c.planner.local && c.planner.service.is_some());
        let made = (c.make)(c.planner.model.clone()).unwrap();
        assert!(matches!(made.reach, Some(Reach::LocalOnly(l)) if l.also() == ["box:80"]) && made.settings.project() == dir.path());
    }
}
