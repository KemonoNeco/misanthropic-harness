//! What a program offers its user for security tests: a command for the list, and tests as goals.
//!
//! - **Only the user types here** ([`Targets::command`]). No tool of a model may lead here, since each line is a yes to test something.
//! - **A goal is a test by its words**: it begins with "Security test:". Only the user sets goals, so only they can begin one, and it is still
//!   one after a restart. If testing is off, such a goal does not begin at all, since its agents would otherwise work without the rules.
//! - **The question about the list** comes once the work begins, in the program that works on it ([`Tests::around`]).

use crate::area::Area;
use crate::targets::{Limits, Ports, Target, Targets};
use crate::store::Records;
use crate::{assets, Import, Security, Test};
use misan_database::Database;
use misan_harness::evidence::{Evidence, Shown};
use misan_harness::guard::Approver;
use misan_plugin_containers::{Containers, Room};
use misan_plugin_goals::{Goals, Prepare, TaskId, Thing, Tie};
use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

/// How the words of a goal begin that is a test.
const TEST: &str = "Security test:";
/// Finds that are named at once.
const OFFERS: usize = 60;

pub const HELP: &str = "\
/targets                 what may be tested, and the limits
/targets on | off        security testing at all. It is off until you turn it on
/targets add WHAT ...    https://example.com, tcp://example.com:22, *.example.com with all below it, or 192.0.2.0/24
/targets remove WHAT ... takes it out again
/targets except WHAT ... never tests this, wherever it is in: *.pay.example.com, mail.example.com, 192.0.2.7
/targets allow WHAT ...  takes such an exception back
/targets test TEXT       a goal that tests them, such as: Look for weaknesses in my shop. It stands with the other goals
/targets offers GOAL     what a test found outside of the list
/targets import URL TOOL ...  reads the assets of your scanner at its MCP address with these tools, or none. A key goes into MISAN_SCANNER_KEY
/targets most N | none   requests that a test may send in all
/targets pace N | none   requests in a second
/targets scan N | none   connections of commands to ports in a second
/targets image NAME      the image that commands of a test run in";

/// The words for the goals of the user that begin a test, if that is what they typed after `targets`.
pub fn as_goal(typed: &str) -> Option<String> {
    let (word, rest) = typed.trim().split_once(char::is_whitespace)?;
    (word == "test" && !rest.trim().is_empty()).then(|| format!("set {TEST} {}", rest.trim()))
}

/// Whether a goal that begins with this line is a test.
pub fn is_test(title: &str) -> bool {
    title.trim_start().get(..TEST.len()).is_some_and(|t| t.eq_ignore_ascii_case(TEST))
}

/// One thing for the list, in the form in which the user wrote it.
enum One {
    Web(Target),
    Ports(Ports),
    Area(Area),
}

fn one(text: &str) -> Result<One, String> {
    if text.contains("://") {
        return if text.starts_with("tcp:") { text.parse().map(One::Ports) } else { text.parse().map(One::Web) };
    }
    match text.parse::<Area>()? {
        Area::Name(n) => format!("https://{n}").parse().map(One::Web),
        area => Ok(One::Area(area)),
    }
}

fn said(what: impl std::fmt::Display, is_new: bool, done: &str, was: &str) -> String {
    format!("{what} {}.", if is_new { done } else { was })
}

impl Targets {
    /// Does what the user typed after `targets`, and says what came of it. It waits for files, and with `offers` for the database.
    pub fn command(&self, typed: &str, goals: Option<&Goals>) -> Result<String, String> {
        let (word, rest) = typed.trim().split_once(char::is_whitespace).unwrap_or((typed.trim(), ""));
        let all = || Some(rest.split_whitespace().collect::<Vec<_>>()).filter(|a| !a.is_empty()).ok_or_else(|| format!("Say what: {word} https://example.com"));
        // All are read before the first is taken, so that a mistake changes nothing.
        let lines = |all: Vec<Result<String, String>>| all.into_iter().collect::<Result<Vec<_>, _>>().map(|l| l.join("\n"));
        let number = || match rest.trim() {
            "none" => Ok(None),
            n => n.parse().ok().filter(|n| *n > 0).map(Some).ok_or_else(|| format!("Say {word} with a number, or {word} none for no limit.")),
        };
        match word {
            "" => self.shown(),
            "help" => Ok(HELP.into()),
            "on" | "off" if rest.is_empty() => {
                self.turn(word == "on")?;
                Ok(if word == "on" { "Security testing is on. Only add what is yours to test, or what its owner allowed." } else { "Security testing is off." }.into())
            }
            "add" => {
                let all = all()?.into_iter().map(one).collect::<Result<Vec<_>, _>>()?;
                all.iter().try_for_each(|o| if let One::Area(a) = o { a.is_for_tests() } else { Ok(()) })?;
                let add = |o| {
                    Ok(match o {
                        One::Web(t) => said(&t, self.add(t.clone())?, "may be tested now", "was on the list already"),
                        One::Ports(p) => said(&p, self.add_ports(p.clone())?, "may be tested now", "was on the list already"),
                        One::Area(a) => said(&a, self.add_area(a.clone())?, "may be tested now, with all that is found in it", "was on the list already"),
                    })
                };
                let done = lines(all.into_iter().map(add).collect())?;
                Ok(done + "\nA test that runs keeps its list. To take this in, pause its goal and go on with it.")
            }
            "remove" => lines(
                all()?.into_iter().map(one).collect::<Result<Vec<_>, _>>()?.into_iter().map(|o| {
                    Ok(match o {
                        One::Web(t) => said(&t, self.remove(&t)?, "is off the list", "was not on the list"),
                        One::Ports(p) => said(&p, self.remove_ports(&p)?, "is off the list", "was not on the list"),
                        One::Area(a) => said(&a, self.remove_area(&a)?, "is off the list", "was not on the list"),
                    })
                }).collect(),
            ).map(|done| done + "\nA test that runs keeps its list until its goal is paused."),
            "except" | "allow" => {
                let all = all()?.into_iter().map(str::parse::<Area>).collect::<Result<Vec<_>, _>>()?;
                let takes = |a: Area| {
                    Ok(match word {
                        "except" => said(&a, self.except(a.clone())?, "is never tested from the next start on", "was an exception already"),
                        _ => said(&a, self.remove_except(&a)?, "is no exception any more", "was no exception"),
                    })
                };
                lines(all.into_iter().map(takes).collect())
            }
            "most" | "pace" | "scan" => {
                let n: Option<u32> = number()?;
                self.limit(|l| *match word {
                    "most" => &mut l.most,
                    "pace" => &mut l.pace,
                    _ => &mut l.scan,
                } = n)?;
                self.limits().map(|l| l.to_string())
            }
            "image" if !rest.trim().is_empty() => {
                let name = rest.trim().to_string();
                self.limit(|l| l.image = name.clone())?;
                Ok(format!("Commands of a test run in {name}. It has to be on this computer already."))
            }
            "import" if rest.trim() == "none" => self.set_import(None).map(|()| "No assets are read from a scanner any more.".into()),
            "import" => {
                let all = all().map_err(|_| "Say import with the address of the scanner and its reading tools: import https://scanner.example.com/mcp list_assets")?;
                let import = Import::at(all[0], all[1..].iter().copied())?;
                self.set_import(Some(import.clone()))?;
                Ok(format!("{import} This counts for the tests that begin from now on."))
            }
            "offers" => {
                let goal = rest.trim().trim_start_matches('#').parse().map(TaskId).map_err(|_| "Say offers with the number of the goal, such as offers 3.")?;
                offers(goals.ok_or("There are no goals here.")?, goal)
            }
            _ => Err(format!("There is no {word:?} here.\n{HELP}")),
        }
    }

    fn shown(&self) -> Result<String, String> {
        let mut out = if self.is_on() { "Security testing is on.\n" } else { "Security testing is off. /targets on turns it on.\n" }.to_string();
        let list = |title: &str, all: Vec<String>| all.iter().fold(title.to_string(), |t, l| t + "\n- " + l) + "\n";
        let texts = |all: Vec<Area>| all.iter().map(Area::to_string).collect::<Vec<_>>();
        let mut may: Vec<String> = self.list()?.iter().map(Target::to_string).collect();
        may.extend(self.list_ports()?.iter().map(Ports::to_string));
        may.extend(texts(self.list_areas()?));
        out += &if may.is_empty() { "Nothing may be tested yet.\n".into() } else { list("These may be tested:", may) };
        let except = texts(self.list_except()?);
        if !except.is_empty() {
            out += &list("And never these:", except);
        }
        if let Some(import) = self.import()? {
            out += &format!("{import}\n");
        }
        Ok(format!("{out}{}\n/targets help shows what there is.", self.limits()?))
    }
}

/// What the test of a goal found outside of what it may reach. The names are by others.
fn offers(goals: &Goals, goal: TaskId) -> Result<String, String> {
    let task = goals.task(goal, "user").map_err(|e| e.to_string())?.ok_or_else(|| format!("There is no goal {goal}."))?;
    let graph = task.view().graph().map_err(|e| e.to_string())?;
    let all: Vec<_> = graph.things.iter().filter(|t| t.outside && [assets::NAME, assets::ADDRESS, assets::SERVICE].contains(&t.what.as_str())).collect();
    // A domain that is only there for the names below it was not found itself.
    let is_group = |t: &&Thing| {
        let holds = |o: &Thing| o.ties.iter().any(|(tie, what, name)| *tie == Tie::PartOf && o.what == assets::NAME && *what == t.what && *name == t.name);
        t.ties.is_empty() && graph.things.iter().any(holds)
    };
    let all: Vec<_> = all.into_iter().filter(|t| !is_group(t)).collect();
    if all.is_empty() {
        return Ok(format!("Goal {goal} found nothing outside of the list."));
    }
    let line = |t: &&Thing| {
        let from = t.ties.iter().find(|(tie, ..)| *tie == Tie::FoundBy).or(t.ties.first()).map(|(_, _, name)| format!(", from {name}")).unwrap_or_default();
        format!("- {}{from}", t.name)
    };
    let more = if all.len() > OFFERS { format!("\n- and {} more", all.len() - OFFERS) } else { String::new() };
    let lines = all.iter().take(OFFERS).map(line).collect::<Vec<_>>().join("\n");
    Ok(format!("Goal {goal} found these outside of the list, and left them alone:\n{lines}{more}\nIf some are yours, /targets add NAME NAME takes them in."))
}

/// The tests that a program works on, as goals of the user.
pub struct Tests {
    targets: Targets,
    db: Database,
    goals: Goals,
    /// The way to the user, in person.
    user: Arc<dyn Approver>,
    tell: Box<dyn Fn(&str) + Send + Sync>,
    change: Box<dyn Fn(Security) -> Security + Send + Sync>,
    running: std::sync::Mutex<HashMap<TaskId, Arc<Test>>>,
    /// One question at a time, and none twice.
    begins: std::sync::Mutex<()>,
}

impl Tests {
    pub fn new(targets: Targets, db: Database, goals: Goals, user: Arc<dyn Approver>, tell: impl Fn(&str) + Send + Sync + 'static) -> Tests {
        Tests { targets, db, goals, user, tell: Box::new(tell), change: Box::new(|s| s), running: Default::default(), begins: Default::default() }
    }

    /// Changes how each test is made, such as by another resolver.
    pub fn with(mut self, change: impl Fn(Security) -> Security + Send + Sync + 'static) -> Tests {
        self.change = Box::new(change);
        self
    }

    /// Goes around the way in which a program makes the sessions of a goal ready, for all of its hands. If the goal is a test, each of them gets
    /// its rules and tools, and the first one waits for the yes of the user. If there is none, no session starts.
    pub fn around(self: &Arc<Self>, goal: TaskId, before: Prepare) -> Prepare {
        let me = self.clone();
        Arc::new(move |config, folders| {
            let Some(test) = me.of(goal)? else { return before(config, folders) };
            test.prepares(before.clone())(config, folders)
        })
    }

    /// The goal has ended, or is paused. The next start begins its test anew, which asks only if something changed.
    pub fn is_over(&self, goal: TaskId) {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).remove(&goal);
    }

    /// Whether this goal is a test. Its workers then have the tools of a test, and get nothing else that a program gives to workers.
    pub fn has(&self, goal: TaskId) -> Result<bool, String> {
        let task = self.goals.task(goal, "user").map_err(|e| e.to_string())?.ok_or_else(|| format!("There is no goal {goal}."))?;
        Ok(is_test(&task.view().info().map_err(|e| e.to_string())?.title))
    }

    fn of(&self, goal: TaskId) -> Result<Option<Arc<Test>>, String> {
        if !self.has(goal)? {
            return Ok(None);
        }
        let _one = self.begins.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.targets.is_on() {
            self.is_over(goal);
            return Err("This goal is a security test, and those are off. Only you can turn them on, with /targets on.".into());
        }
        if let Some(test) = self.running.lock().unwrap_or_else(PoisonError::into_inner).get(&goal) {
            return Ok(Some(test.clone()));
        }
        // Sessions are made ready on a thread that may wait, but who asks and who looks names up are async.
        let on = tokio::runtime::Handle::current();
        let begun = std::thread::scope(|s| s.spawn(|| on.block_on(self.begin(goal))).join());
        let test = Arc::new(begun.map_err(|_| "The test stopped unexpectedly before it began.".to_string())??);
        self.running.lock().unwrap_or_else(PoisonError::into_inner).insert(goal, test.clone());
        Ok(Some(test))
    }

    async fn begin(&self, goal: TaskId) -> Result<Test, String> {
        let limits = self.targets.limits()?;
        let security = Security::new(self.targets.clone(), self.db.clone(), self.room(&limits, goal).await);
        let security = match self.targets.import()? {
            Some(import) => security.import(import),
            None => security,
        };
        let security = (self.change)(security.most(limits.most).pace(limits.pace).scan(limits.scan));
        security.begin(&*self.user, &self.goals, goal).await
    }

    async fn room(&self, limits: &Limits, goal: TaskId) -> Option<Room> {
        match Containers::find(&limits.image).await {
            Ok(c) => Some(c.room(&format!("security test {goal}"), false)),
            Err(why) => {
                (self.tell)(&format!("The security test of goal {goal} goes on without commands. {why} All else of it works."));
                None
            }
        }
    }
}

/// The confirmed findings of the user as evidence for their goals, for [`Goals::brings`]. As long as testing is off there are none, and nothing
/// of it is in the database.
pub struct Findings {
    targets: Targets,
    db: Database,
}

impl Findings {
    pub fn new(targets: Targets, db: Database) -> Findings {
        Findings { targets, db }
    }

    /// Those of this user, beside what else goals can rest on.
    pub fn beside(mut others: Vec<Arc<dyn Evidence>>, db: &Database) -> Vec<Arc<dyn Evidence>> {
        others.extend(Targets::of_user().map(|t| Arc::new(Findings::new(t, db.clone())) as Arc<dyn Evidence>));
        others
    }

    fn records(&self) -> Result<Records, String> {
        if !self.targets.is_on() {
            return Err("Security testing is off, so there are no findings.".into());
        }
        Records::open(self.db.clone()).map_err(|e| e.to_string())
    }
}

impl Evidence for Findings {
    fn what(&self) -> &str {
        "finding"
    }
    fn newest(&self, session: &str, most: usize) -> Result<Vec<(String, String)>, String> {
        if self.targets.is_on() { self.records()?.newest(session, most) } else { Ok(vec![]) }
    }
    fn keep(&self, id: &str, goal: &str) -> Result<String, String> {
        self.records()?.keep(id, goal)
    }
    fn check(&self, id: &str, goal: &str) -> Result<Shown, String> {
        self.records()?.check(id, goal)
    }
    fn release(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}
