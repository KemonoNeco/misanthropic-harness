//! Goals of the user in this program: `/goal` in the window, and `misan goal` without one.

use crate::{claude, shown, Args, Failed, Nobody};
use futures::future::BoxFuture;
use misan_database::Database;
use misan_harness::decisions::To;
use misan_harness::guard::Approver;
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::Model;
use misan_harness::session::Config;
use misan_plugin_budget::{Budget, Price};
use misan_plugin_crew::{Gear, Own, Parts, Rooms};
use misan_plugin_goals::{Desk, Goals, Make, Order, Wanted};
use misan_plugin_security::{as_goal, Findings, Targets, Tests};
use misan_tui::{Apart, AtTerminal, Beside, Command, Program};
use std::collections::BTreeMap;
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

/// Who works on goals: the model of this program, or whoever the user set with --crew. `local` is the switch for local models only, also one that the
/// first session was saved with.
fn rooms(args: &Arc<Args>, (db, goals): (Database, Goals), local: Option<LocalOnly>, user: Arc<dyn Approver>, tell: Arc<dyn Fn(&str) + Send + Sync>) -> Result<Rooms, Failed> {
    let own = || {
        let name = args.model.as_deref().ok_or("Say with --model which model works on goals.")?;
        let model = args.model(name, args.effort.as_deref()).map_err(|e| e.to_string())?;
        // Claude's own API charges a quarter more for what goes into its cache, and a reply doesn't tell that apart here.
        let price = args.price.map(|p| if args.claude { Price { input: p.input.saturating_add(p.input.div_ceil(4)), ..p } } else { p });
        let service = misan_plugin_crew::service_of(model.as_ref(), args.url.as_deref());
        Ok(Own { name: name.into(), model, service, // The usual one of Ollama, if they named none.
            url: args.url.clone().or_else(|| (!args.claude).then(|| crate::OLLAMA.into())), price, sizes: None })
    };
    // With models of several services, each has to be cleared for the project.
    let clearance = args.crew.as_ref().map(|_| args.clearance(&db)).transpose()?;
    let (reach, made) = (local.clone().map(Reach::LocalOnly), args.clone());
    let asks = user.clone();
    let make = move |project: &Path| -> Make {
        let (args, user, project, reach) = (made.clone(), asks.clone(), project.to_path_buf(), reach.clone());
        Arc::new(move |model| {
            let mut c = args.config_in(&project, model, true).map_err(|e| e.to_string())?;
            (c.approver, c.reach) = (user.clone(), reach.clone());
            Ok(c)
        })
    };
    let (counts, clears) = (args.clone(), args.clone());
    let (says, of_tests) = (tell.clone(), db.clone());
    let tests = Targets::of_user().map(|t| Arc::new(Tests::new(t, of_tests, goals, user, move |t| says(t))));
    let budget = move || {
        // No earlier version counted anything here.
        let old = counts.sessions.as_deref().unwrap_or(Path::new(".")).join("budget");
        let month = counts.month.map_or(Budget::DEFAULT, misan_plugin_budget::Money::dollars);
        Budget::open(&db, &old, month, crate::utc_offset()).map_err(|e| e.to_string())
    };
    Ok(Rooms::new(Parts {
        setup: args.setup.clone(),
        own: own(),
        others: BTreeMap::new(),
        make: Box::new(make),
        claude: Arc::new(|name, window, key| claude(name, Some(window), None, key).map_err(|e| e.to_string())),
        around: None,
        clearance,
        clears: Box::new(move |service, folder| clears.clears(service, folder)),
        local_only: local,
        gear: Arc::new(Gear {
            keep: args.keep.clone(),
            may_keep: Box::new(|project| !crate::holds_own(project)),
            scripts: true,
            terminals: true,
            browser: crate::own_folder().filter(|_| args.browser).map(|f| f.join("browser")),
        }),
        // A session of this program keeps nothing of others.
        knows: None,
        tests,
        budget: Box::new(budget),
        month: "--dollars-a-month sets another one at the next start.".into(),
        tell: Box::new(move |t| tell(t)),
    }))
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
            let project = args.project().to_path_buf();
            let rooms = rooms(&args, (db, goals.clone()), local, user, tell)?;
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
            all.push(misan_tui::own::DECISIONS);
        }
        all
    }
    fn command(&self, name: &str, rest: &str) -> BoxFuture<'_, Result<String, String>> {
        if name == "decisions" {
            let (args, rest) = (self.args.clone(), rest.to_string());
            let work = move || {
                let folder = args.sessions.as_deref().ok_or("Decisions are only kept with --sessions.")?;
                let store = args.store(folder, args.project()).map_err(|e| e.to_string())?;
                let here = std::env::current_dir().map_err(|e| e.to_string())?;
                store.decisions_command("/decisions", &rest, 0, To::Anywhere(&here))
            };
            return Box::pin(async move { tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into())) });
        }
        if name == TRAFFIC {
            let (args, rest) = (self.args.clone(), rest.to_string());
            let work = move || args.recording().map_err(|e| e.to_string())?.command(&rest, 0);
            return Box::pin(async move { tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into())) });
        }
        if name == TARGETS {
            return Box::pin(self.targets(rest.to_string()));
        }
        if name != GOAL {
            return Program::command(self.args.as_ref(), name, rest);
        }
        let rest = rest.to_string();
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
    use misan_plugin_goals::House;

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

    /// A model that nobody can say costs nothing works on no goal.
    #[test]
    fn only_a_model_that_costs_nothing_works_on_goals() {
        let dir = tempfile::tempdir().unwrap();
        let crew = |url: &str, more: &[&str]| {
            let args = read(&[&["--model", "m", "--url", url][..], more].concat()).unwrap();
            let local = args.local_only().unwrap();
            let db = Database::open(misan_database::testing::place(&dir.path().join("db"))).unwrap();
            rooms(&Arc::new(args), (db.clone(), Goals::open(&db).unwrap()), local, Arc::new(Nobody), Arc::new(|_: &str| ())).unwrap().crew(dir.path(), None).unwrap()
        };
        let c = crew("http://127.0.0.1:1/v1", &[]);
        assert!(!c.planner.paid && c.planner.service.is_none() && c.planner.local);
        let c = crew("https://api.example.com/v1", &[]);
        assert!(c.planner.paid && c.workers[0].paid && c.planner.service.as_deref().is_some_and(|s| s.contains("api.example.com")), "{:?}", c.planner.service);
        let c = crew("http://box:80/v1", &["--local-only", "box:80"]);
        assert!(!c.planner.paid && !c.planner.local && c.planner.service.is_some());
        let made = (c.make)(c.planner.model.clone()).unwrap();
        assert!(matches!(made.reach, Some(Reach::LocalOnly(l)) if l.also() == ["box:80"]) && made.settings.project() == dir.path().canonicalize().unwrap());
    }
}
