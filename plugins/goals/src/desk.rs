//! What a program offers its user for their goals, in one place: set one, see how it stands, pause it, end it and go on, agree to what a model
//! suggests, and answer what the work asks. The window, the command line and a chat only pass on what the user typed ([`Desk::command`]).
//!
//! - **Only the user types here.** No tool of a model may lead here, since much of it is a yes: to a goal, to its checks, or to more budget. An agent
//!   can only suggest a goal ([`Talks`](crate::Talks)), which the user reads in full and says yes to in person.
//! - **What runs without a question is shown.** The user's own command counts as they typed it, and to go on with a goal is a yes to its checks
//!   again. They stand in the answer, so that the user can stop it. What a model suggested, a service on another computer, a goal of another
//!   folder and a command with signs that nobody sees are shown first, and nothing begins before the user says so after that.
//! - **Nothing begins by itself.** After a start of the program, a goal waits until the user says to go on, also one that never began.
//! - **Without a [`House`]** a program only shows, pauses and stops goals that others work on.

use crate::care::aside;
use crate::frozen::in_one_line;
use crate::meter::{locked, short, NO_MONEY};
use crate::types::*;
use crate::engine::Named;
use crate::{suggest_criteria, Engine, Error, Goals, Mode, Running, Suggested, Task, Tells, Tools, WorkerState};
use misan_harness::agent::{Agent, Event, Listener};
use misan_harness::session;
use misan_harness::local::Reach;
use misan_harness::model::Asker;
use misan_harness::settings::display;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{watch, Notify};

/// How often a goal that waits looks whether there is room for it, since nobody says so when another program is gone.
const LOOKS: Duration = Duration::from_secs(3);
/// Bytes of a goal in a list, and how many that have ended are in it.
const TITLE: usize = 100;
const ENDED: usize = 5;
/// Goals whose checks are shown when a program starts.
const SHOWN: usize = 3;
const CHECK: Duration = Duration::from_secs(600);

/// What a program brings, so that it can work on goals.
pub trait House: Send + Sync {
    /// Who works in this project, on this goal if there is one already. Asked each time that the work on a goal begins, and before one is
    /// added. It can wait for the database.
    fn crew(&self, project: &Path, goal: Option<TaskId>) -> Result<Crew, String>;
    /// The user just began this goal in this program, or said to go on with it. What they agreed to in the session where they said so can go along.
    fn begins(&self, _goal: TaskId) {}
    /// Whether a limit in money can be kept here. If not, this says why, and then no model that costs money works on a goal.
    fn may_pay(&self) -> Result<(), String> {
        Err("This program knows no price for its model, so it can't keep a limit.".into())
    }
    /// The user says how much this goal can cost in all. What was spent for it stays. It is kept for after a restart, and [`Crew::money`] of this
    /// goal draws from it. It waits for the database, as does the next.
    fn allows_money(&self, _goal: TaskId, _most: Limited) -> Result<(), String> {
        self.may_pay()
    }
    /// The same for a request of the planner before there is a goal, such as for a suggestion. The name is for [`House::moves_money`].
    fn holds_money(&self, _project: &Path, _most: Limited) -> Result<(String, Arc<dyn Money>), String> {
        Err("So it suggests nothing before there is a goal.".into())
    }
    /// [`House::allows_money`] for a goal that comes of a suggestion: what was held under this name counts for it too. Both or nothing, so
    /// that it never draws from a limit that doesn't know yet what was spent. Twice is the same as once.
    fn moves_money(&self, _held: &str, _goal: TaskId, _most: Limited) -> Result<(), String> {
        Ok(())
    }
    /// How the money of this goal stands, for the user. Nothing if it has none.
    fn money(&self, _goal: TaskId) -> Option<String> {
        None
    }
    /// If it is the limit of the month and not its own that keeps this goal from going on, what the user can do about it. It waits for the database.
    fn out_of_month(&self, _goal: TaskId) -> Option<String> {
        None
    }
    /// It has ended, so what went along holds no longer. A pause is no end. It can be said more than once.
    fn is_over(&self, _goal: TaskId) {}
    /// Something that the user should read, while they do something else. It can hold what others wrote.
    fn tell(&self, text: &str);
}

/// What the user wants.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    List,
    Show(Option<TaskId>),
    /// All that is kept of its work, or of this one goal, item, fact or hint, by its number.
    Open(Option<TaskId>, Option<NodeId>),
    /// What the goal and its facts rest on, or all that was saved of one call.
    Evidence(Option<TaskId>, Option<i64>),
    /// A goal that begins as it is.
    Set(Wanted),
    /// A model first suggests what it needs to be reached.
    Suggest(Wanted),
    /// The user agrees to what was shown last: all of it, or these of what was suggested.
    Start(Option<Vec<usize>>),
    Pause(Option<TaskId>),
    Stop(Option<TaskId>),
    /// With another budget, and something to know.
    Go(Option<TaskId>, More, String),
    Budget(Option<TaskId>, More),
    /// Something that whoever plans the work should know.
    Tell(Option<TaskId>, String),
    /// The user looked, and says whether it is reached.
    Looked(Option<TaskId>, bool, String),
    /// This limit holds, or doesn't any more.
    Limit(i64, bool),
    /// What a command left running and what stopped a check last can go on.
    LetRun,
    /// What is frozen counts as it is now.
    Freeze(Option<TaskId>),
    /// The user has the worker with this number pause, go on or stop. The others go on with what there is.
    Worker(Option<TaskId>, Turn, usize),
}

/// What a worker is told by the user.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turn {
    Pause,
    Go,
    Stop,
}

/// A goal as the user gave it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    pub goal: String,
    /// How the goal itself is proven. Without that, another agent judges it.
    pub proof: Option<Proof>,
    pub criteria: Vec<Criterion>,
    /// One agent plans and works, without a crew.
    pub alone: bool,
    /// As in [`NewTask::outside`].
    pub outside: bool,
    /// As in [`NewTask::network`].
    pub network: bool,
    pub frozen: Vec<PathBuf>,
    pub reads: Vec<TaskId>,
    pub budget: More,
}

/// How much a goal can cost in money.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limited {
    /// Millionths of a dollar.
    To(u64),
    /// The user wants no limit for the goal itself, only that of the month.
    ByTheMonth,
}

impl std::fmt::Display for Limited {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            // Rounded up, so that it never looks like less.
            Limited::To(micros) => write!(f, "at most ${}.{:02}", micros.div_ceil(10_000) / 100, micros.div_ceil(10_000) % 100),
            Limited::ByTheMonth => write!(f, "no limit but that of the month"),
        }
    }
}

/// The parts of a budget that the user named. Each is for the whole work, with what was used before.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct More {
    pub rounds: Option<u32>,
    pub tokens: Option<u64>,
    pub time: Option<Duration>,
    pub money: Option<Limited>,
}

impl More {
    pub fn is_nothing(&self) -> bool {
        *self == More::default()
    }

    fn on(&self, b: Budget) -> Budget {
        Budget { rounds: self.rounds.unwrap_or(b.rounds), tokens: self.tokens.unwrap_or(b.tokens), time: self.time.unwrap_or(b.time) }
    }

    /// Takes one part, if it is one.
    fn takes(&mut self, name: &str, value: &str) -> Result<bool, String> {
        let bad = || format!("{value:?} is no value for {name}. Say it such as rounds: 40, tokens: 3m, time: 90min or money: 5.");
        let value = value.trim();
        match name {
            "rounds" => self.rounds = Some(value.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?),
            "tokens" => {
                let v = value.to_lowercase().replace([',', '_', ' '], "");
                let (digits, by) = if let Some(d) = v.strip_suffix('m') { (d, 1_000_000) } else if let Some(d) = v.strip_suffix('k') { (d, 1_000) } else { (v.as_str(), 1) };
                self.tokens = Some(digits.parse::<u64>().ok().and_then(|n| n.checked_mul(by)).filter(|n| *n > 0).ok_or_else(bad)?);
            }
            "time" => {
                let v = value.to_lowercase().replace(' ', "");
                let at = v.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
                let by = match &v[at..] { "h" => 3600, "min" | "m" => 60, "s" => 1, _ => return Err(bad()) };
                self.time = Some(Duration::from_secs(v[..at].parse::<u64>().ok().and_then(|n| n.checked_mul(by)).filter(|n| *n > 0).ok_or_else(bad)?));
            }
            "money" if value == "month" => self.money = Some(Limited::ByTheMonth),
            "money" => {
                let dollars = value.trim_start_matches('$').parse::<f64>().ok().filter(|d| (0.0001..1_000_000.0).contains(d));
                self.money = Some(Limited::To((dollars.ok_or_else(bad)? * 1e6).round() as u64));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl Wanted {
    /// The words that begin a line of their own below a goal, or that are an option on a command line, with what follows and what it means.
    pub const PARTS: [(&'static str, &'static str, &'static str); 13] = [
        ("check", "COMMAND", "it is proven when this command ends without an error. After a criterion, it proves that one"),
        ("files", "PATTERN", "it is proven when all files that fit were read, such as docs/*.md, or a share: 80% docs/*.md"),
        ("criterion", "TEXT", "something that has to be so at the end. Can be repeated"),
        ("look", "", "you look at it yourself in the end, and say yes or no"),
        ("freeze", "PATH", "a file or folder that nobody may change, such as the tests. Can be repeated"),
        ("alone", "", "one agent plans and works, without a crew"),
        ("outside", "", "its workers get no containers, such as for programs of Windows. Their commands ask as ever"),
        ("network", "", "its workers have a network in their containers, which they don't have without this. Then their commands ask as ever"),
        ("reads", "NUMBER", "an earlier goal whose results this one can read"),
        ("rounds", "NUMBER", "at most so many rounds of planning and work items (default: 30)"),
        ("tokens", "NUMBER", "at most so many tokens, such as 500k (default: 2m)"),
        ("time", "TIME", "at most this long, such as 90min or 3h (default: 2h)"),
        ("money", "DOLLARS", "at most so much for a model that costs money, such as 5 or 0.50, or month for no limit but that of the month"),
    ];

    /// Takes one part of it. False if there is none of that name.
    pub fn takes(&mut self, name: &str, value: &str) -> Result<bool, String> {
        let value = value.trim();
        let part = Wanted::PARTS.iter().find(|(n, _, _)| *n == name);
        if let Some((_, takes, _)) = part.filter(|(_, takes, _)| takes.is_empty() != value.is_empty()) {
            return Err(if takes.is_empty() { format!("Nothing follows {name}.") } else { format!("{name} needs a value.") });
        }
        let proof = match name {
            "check" => {
                let tool = if cfg!(windows) { "PowerShell" } else { "Bash" };
                Proof::Check { tool: tool.into(), command: value.into(), time: CHECK }
            }
            "files" => {
                let share = value.split_once(char::is_whitespace).and_then(|(s, p)| Some((s.strip_suffix('%')?.parse::<u8>().ok(), p.trim())));
                match share {
                    Some((Some(percent @ 1..=100), pattern)) => Proof::Measure { pattern: pattern.into(), percent },
                    Some(_) => return Err(format!("{value:?} has no share from 1% to 100%.")),
                    None => Proof::Measure { pattern: value.into(), percent: 100 },
                }
            }
            "look" => Proof::Look,
            "alone" | "outside" | "network" => {
                *match name { "alone" => &mut self.alone, "outside" => &mut self.outside, _ => &mut self.network } = true;
                return Ok(true);
            }
            "criterion" => {
                self.criteria.push(Criterion { text: value.into(), proof: Proof::Judged });
                return Ok(true);
            }
            "freeze" => {
                self.frozen.push(value.into());
                return Ok(true);
            }
            "reads" => {
                self.reads.push(number(value).ok_or_else(|| format!("{value:?} is not the number of a goal."))?);
                return Ok(true);
            }
            _ => return self.budget.takes(name, value),
        };
        match self.criteria.last_mut() {
            Some(c) if c.proof == Proof::Judged => c.proof = proof,
            None if self.proof.is_none() => self.proof = Some(proof),
            _ => {
                let text = match &proof {
                    Proof::Check { command, .. } => format!("This runs without an error: {}", in_one_line(command)),
                    Proof::Measure { pattern, percent } => format!("{percent}% of {pattern} were read"),
                    _ => "The user looked at it".into(),
                };
                self.criteria.push(Criterion { text, proof });
            }
        }
        Ok(true)
    }

    /// The words of the user. A line that begins with the name of a part and a colon is that part, and all other lines are the goal.
    pub fn read(text: &str) -> Result<Wanted, String> {
        let (mut out, mut goal) = (Wanted::default(), vec![]);
        for (i, line) in text.trim().lines().enumerate() {
            let line_ = line.trim();
            let (name, value) = line_.split_once(':').unwrap_or((line_, ""));
            let name = name.trim().to_lowercase();
            // The first line is the goal, whatever it looks like. A word alone in a line is only a part if nothing has to follow it.
            let is_part = i > 0 && (line_.contains(':') || Wanted::PARTS.iter().any(|(n, takes, _)| *n == name && takes.is_empty()));
            if !(is_part && out.takes(&name, value)?) {
                goal.push(line);
            }
        }
        out.goal = goal.join("\n").trim().into();
        Ok(out)
    }

    /// One alone works outside of the containers.
    pub(crate) fn fits(&mut self, crew: &Crew) {
        if crew.inside.is_some() && !self.alone && !self.outside {
            self.for_containers();
        }
    }

    /// In a container there is only a shell for what Bash takes, whatever this computer has.
    fn for_containers(&mut self) {
        for proof in self.proof.iter_mut().chain(self.criteria.iter_mut().map(|c| &mut c.proof)) {
            if let Proof::Check { tool, .. } = proof {
                *tool = "Bash".into();
            }
        }
    }

    fn task(&self, project: &str) -> Result<NewTask, Error> {
        let title = short(self.goal.lines().next().unwrap_or_default().trim(), TITLE);
        Ok(NewTask {
            by: crate::mark()?,
            project: project.into(),
            title,
            goals: vec![(self.goal.clone(), self.proof.clone().unwrap_or(Proof::Judged))],
            criteria: self.criteria.iter().map(|c| (0, c.clone())).collect(),
            alone: self.alone,
            outside: self.outside,
            network: self.network,
            frozen: self.frozen.clone(),
            budget: self.budget.on(Budget::default()),
            reads: self.reads.clone(),
        })
    }
}

fn number(text: &str) -> Option<TaskId> {
    text.trim_start_matches('#').parse().ok().map(TaskId)
}

/// The number of a goal, if one comes first, and what follows it.
fn which(text: &str) -> (Option<TaskId>, &str) {
    let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    match number(first) {
        Some(id) => (Some(id), rest.trim()),
        None => (None, text),
    }
}

/// The parts of a budget in this text, and the text without them.
fn more(text: &str) -> Result<(More, String), String> {
    let (mut out, mut left, mut words) = (More::default(), vec![], text.split_whitespace().peekable());
    while let Some(w) = words.next() {
        // With or without a space before the value.
        let part = w.split_once(':').filter(|(n, _)| ["rounds", "tokens", "time", "money"].contains(&n.to_lowercase().as_str()));
        match part {
            Some((name, value)) => {
                let value = if value.is_empty() { words.next().unwrap_or_default() } else { value };
                out.takes(&name.to_lowercase(), value)?;
            }
            None => left.push(w),
        }
    }
    // As the user wrote it, if there was nothing to take out.
    Ok((out, if out.is_nothing() { text.trim().into() } else { left.join(" ") }))
}

impl Order {
    /// What the user can type, with what it does.
    pub const ALL: [(&'static str, &'static str); 17] = [
        ("", "all goals"),
        ("set TEXT", "a new goal, also without the word set. Lines below it can say more: check: COMMAND, criterion: TEXT, freeze: PATH, rounds: 30"),
        ("suggest TEXT", "the same, but a model first suggests how to tell that it is reached"),
        ("start [1 3]", "begin with what was shown, or with only these of what was suggested. 0 is none of them"),
        ("show [N] [all | #12]", "how a goal stands, or all that was done and found for it, or one part of that by its number"),
        ("evidence [N] [call C]", "what its checks printed and what the facts rest on, or all of one call"),
        ("pause [N]", "take a break"),
        ("go [N] [more]", "go on, also with one that has ended. More is a budget such as rounds: 60, or an answer"),
        ("stop [N]", "end it"),
        ("tell [N] TEXT", "something that it should know"),
        ("budget [N] rounds: 60", "how much it can use in all: rounds, tokens, time or money"),
        ("yes [N]", "you looked, and it is reached"),
        ("no [N] WHY", "you looked, and it isn't"),
        ("hold LIMIT", "let a suggested limit hold. drop LIMIT takes one back"),
        ("let-run", "let run what stopped the last check"),
        ("freeze [N]", "take what is frozen as it is now"),
        ("pause [N] worker 2", "let only this worker take a break. show has their numbers, and go and stop take one the same way"),
    ];

    pub fn read(text: &str) -> Result<Order, String> {
        let text = text.trim();
        let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let rest = rest.trim();
        let (id, said) = which(rest);
        let alone = |order: Order| if said.is_empty() { Ok(order) } else { Err(format!("After {word} only comes the number of a goal, not {said:?}.")) };
        // Only these words alone: what follows go can be anything that the user wants to say.
        let of_one = said.strip_prefix("worker").filter(|n| n.starts_with(char::is_whitespace)).and_then(|n| n.trim().trim_start_matches('#').parse::<usize>().ok());
        let limit = |holds| rest.trim_start_matches('#').parse().map(|id| Order::Limit(id, holds)).map_err(|_| format!("After {word} comes the number of a limit."));
        // A phone writes the first letter large.
        Ok(match word.to_lowercase().as_str() {
            "" => Order::List,
            // A number with a # behind the goal, or alone, is of a part of it.
            "show" if rest.starts_with('#') && said.is_empty() => Order::Open(None, id.map(|n| NodeId(n.0))),
            "show" if said == "all" => Order::Open(id, None),
            "show" if said.starts_with('#') => {
                Order::Open(id, Some(NodeId(said[1..].parse().map_err(|_| format!("{said:?} is not the number of a part, such as #12."))?)))
            }
            "show" => alone(Order::Show(id))?,
            "pause" if of_one.is_some() => Order::Worker(id, Turn::Pause, of_one.unwrap_or_default()),
            "go" if of_one.is_some() => Order::Worker(id, Turn::Go, of_one.unwrap_or_default()),
            "stop" | "end" if of_one.is_some() => Order::Worker(id, Turn::Stop, of_one.unwrap_or_default()),
            "evidence" if said.is_empty() => Order::Evidence(id, None),
            "evidence" => {
                let call = said.strip_prefix("call").and_then(|c| c.trim().parse().ok());
                Order::Evidence(id, Some(call.ok_or("After evidence comes the number of a goal, and perhaps a call, such as: evidence 1 call 17.")?))
            }
            "pause" => alone(Order::Pause(id))?,
            "stop" | "end" => alone(Order::Stop(id))?,
            "freeze" => alone(Order::Freeze(id))?,
            "set" => Order::Set(Wanted::read(rest)?),
            "suggest" => Order::Suggest(Wanted::read(rest)?),
            "start" if rest.is_empty() => Order::Start(None),
            "start" => {
                let all: Result<Vec<usize>, _> = rest.split([' ', ',']).filter(|w| !w.is_empty()).map(str::parse).collect();
                let all = all.map_err(|_| "After start come the numbers of what you agree to, such as 1 3, or 0 for none.")?;
                if all.contains(&0) && all.len() > 1 {
                    return Err("0 is none of them, so it stands alone.".into());
                }
                Order::Start(Some(all))
            }
            "go" => {
                let (more, said) = more(said)?;
                Order::Go(id, more, said)
            }
            "budget" => match more(said)? {
                (more, left) if left.is_empty() => Order::Budget(id, more),
                _ => return Err("After budget comes how much it can use in all, such as rounds: 60 tokens: 4m time: 5h.".into()),
            },
            "tell" if said.is_empty() => return Err("After tell comes what it should know.".into()),
            "tell" => Order::Tell(id, said.into()),
            "yes" => alone(Order::Looked(id, true, String::new()))?,
            "no" if said.is_empty() => return Err("Say what is missing, too.".into()),
            "no" => Order::Looked(id, false, said.into()),
            "hold" => limit(true)?,
            "drop" => limit(false)?,
            "let-run" => Order::LetRun,
            // A sentence is a goal. One or two words can be a mistake in typing, and that must not begin something.
            _ if text.split_whitespace().nth(2).is_some() && number(rest.split_whitespace().next().unwrap_or_default()).is_none() => Order::Set(Wanted::read(text)?),
            _ => return Err(format!("There is no {word:?} for goals. A new one begins with set.\n{}", Order::help(""))),
        })
    }

    /// The same from a command line, where the parts of a goal are options of their own: `parts` are their names without what stands before
    /// them, with their values, in the order in which they were given.
    pub fn of(text: &str, parts: &[(String, String)]) -> Result<Order, String> {
        let mut order = Order::read(text)?;
        for (name, value) in parts {
            let fits = match &mut order {
                Order::Set(w) | Order::Suggest(w) => w.takes(name, value)?,
                Order::Go(_, more, _) | Order::Budget(_, more) => more.takes(name, value)?,
                _ => false,
            };
            if !fits {
                return Err(format!("--{name} does not go with this."));
            }
        }
        if matches!(&order, Order::Budget(_, more) if more.is_nothing()) {
            return Err("Say how much it can use in all: rounds, tokens, time or money.".into());
        }
        Ok(order)
    }

    /// All of them in lines. `before` is what stands in front, such as `/goal `.
    pub fn help(before: &str) -> String {
        Order::ALL.iter().map(|(takes, about)| format!("  {:<30} {about}", format!("{before}{takes}").trim_end())).collect::<Vec<_>>().join("\n")
    }
}

/// What the user has to say to what was shown last, before anything begins.
#[derive(Clone, Copy, PartialEq)]
enum Asks {
    /// To start the draft.
    Start,
    /// The same once more.
    Again,
}

/// What comes of the wish to go on.
enum Go {
    /// This has to be shown first.
    Asks(String),
    /// It can begin, and this runs without a question.
    Goes(String),
}

/// What was shown to the user and waits for their yes.
struct Draft {
    wanted: Wanted,
    /// How many of its criteria, counted from the end, a model suggested.
    suggested: usize,
    /// What the suggestion cost, as [`House::holds_money`] calls it.
    held: Option<String>,
}

/// Processes that stopped a check of this goal, as [`Task::let_run`] takes them.
type Left = (TaskId, Vec<String>);

/// Who works on a goal just now.
#[derive(Clone)]
enum AtWork {
    Crew(Engine),
    Alone(Mode),
}

impl AtWork {
    fn crew(&self) -> Option<&Engine> {
        match self { AtWork::Crew(e) => Some(e), AtWork::Alone(_) => None }
    }
    fn task(&self) -> &Task {
        match self { AtWork::Crew(e) => e.task(), AtWork::Alone(m) => m.task() }
    }
    fn pause(&self) {
        match self { AtWork::Crew(e) => e.pause(), AtWork::Alone(m) => m.pause() }
    }
    fn stop(&self) {
        match self { AtWork::Crew(e) => e.stop(), AtWork::Alone(m) => m.stop() }
    }
}

pub(crate) struct Inner {
    pub goals: Goals,
    pub project: String,
    house: Option<Arc<dyn House>>,
    /// What stands before a command here, such as `/goal `.
    before: String,
    draft: Mutex<Option<Draft>>,
    /// The last answer showed something that begins only with another word of the user.
    asks: Mutex<Option<Asks>>,
    /// What began since a program without a window was asked for something.
    begun: Mutex<BTreeSet<TaskId>>,
    /// What the user saw of each goal that has to be shown before it goes on ([`Desk::to_show`]).
    shown: Mutex<HashMap<TaskId, String>>,
    /// The goals that the user started here, and that are not over.
    mine: watch::Sender<BTreeSet<TaskId>>,
    at_work: Mutex<Option<AtWork>>,
    /// The goals for which the user saw which services get something for a suggestion.
    sent: Mutex<BTreeSet<(String, String)>>,
    /// The processes that stopped a check last.
    left: Arc<Mutex<Option<Left>>>,
    woken: Notify,
    closes: AtomicBool,
    /// A goal is worked on here, or is being made ready for that.
    is_busy: AtomicBool,
    /// The program stays only until its goal is over, and nobody can type anything in it meanwhile.
    is_alone: AtomicBool,
    runner: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Why more than a look, a pause or an end can't be had here for a goal that begins with this line, if so.
    leaves: OnceLock<Leaves>,
}

type Leaves = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The goals of a user in one program. Copies are the same.
#[derive(Clone)]
pub struct Desk(pub(crate) Arc<Inner>);

fn failed(e: impl ToString) -> String {
    e.to_string()
}

impl Desk {
    /// New goals are for this project. `before` is what the user types before a command, such as `/goal `.
    pub fn new(goals: Goals, project: &Path, before: &str, house: Option<Arc<dyn House>>) -> Desk {
        let project = project.canonicalize().unwrap_or_else(|_| project.into()).to_string_lossy().into_owned();
        Desk(Arc::new(Inner {
            goals,
            project,
            house,
            before: before.into(),
            draft: Mutex::default(),
            asks: Mutex::default(),
            begun: Mutex::default(),
            shown: Mutex::default(),
            mine: watch::Sender::new(BTreeSet::new()),
            at_work: Mutex::default(),
            left: Arc::default(),
            sent: Mutex::default(),
            woken: Notify::new(),
            closes: AtomicBool::new(false),
            is_busy: AtomicBool::new(false),
            is_alone: AtomicBool::new(false),
            runner: Mutex::default(),
            leaves: OnceLock::new(),
        }))
    }

    /// Goals for which `why` has a reason can here only be shown, paused and stopped. It gets their first line. For a program that is not where the
    /// user has to be for them.
    pub fn leaves(self, why: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Desk {
        let _ = self.0.leaves.set(Box::new(why));
        self
    }

    fn may(&self, title: &str) -> Result<(), String> {
        self.0.leaves.get().and_then(|why| why(title)).map_or(Ok(()), Err)
    }

    /// The same as [`Desk::one`], for what does more than look at it, pause or stop it.
    fn one_to_work(&self, id: Option<TaskId>, fits: impl Fn(&TaskInfo) -> bool) -> Result<Task, String> {
        self.workable(self.one(id, fits)?)
    }

    fn workable(&self, task: Task) -> Result<Task, String> {
        self.may(&task.view().info().map_err(failed)?.title)?;
        Ok(task)
    }

    /// Does what the user typed, and gives what to tell them.
    pub async fn command(&self, text: &str) -> Result<String, String> {
        if ["help", "?"].contains(&text.trim()) {
            return Ok(Order::help(&self.0.before));
        }
        self.does(Order::of(text, &[])?).await
    }

    pub async fn does(&self, order: Order) -> Result<String, String> {
        let only_looks = matches!(order, Order::List | Order::Show(_) | Order::Pause(_) | Order::Stop(_));
        if self.0.house.is_none() && !only_looks {
            return Err("Here goals can only be shown, paused and stopped. All else is for the window or the command line on your computer.".into());
        }
        let me = self.clone();
        *locked(&self.0.asks) = None;
        match order {
            Order::Set(wanted) => self.sets(wanted, 0, None).await,
            Order::Suggest(wanted) => self.suggests(wanted).await,
            Order::Start(which) => self.starts(which).await,
            Order::Go(id, more, said) => self.goes(id, more, said).await,
            Order::Looked(id, yes, why) => self.looked(id, yes, why).await,
            other => aside(move || Ok(me.quick(other))).await.map_err(failed)?,
        }
    }

    /// A goal that is said to be worked on, but whose program is gone, is paused, also if this program was there before that one ended.
    fn tidies(&self) -> Result<(), String> {
        let is_other = |t: &TaskInfo| t.state == TaskState::Running && self.at(t.id).is_none();
        if self.0.goals.tasks().map_err(failed)?.iter().any(is_other) { self.0.goals.pause_left_behind().map_err(failed) } else { Ok(()) }
    }

    /// What needs no model and starts nothing. It waits for the database.
    fn quick(&self, order: Order) -> Result<String, String> {
        let me = &self.0;
        self.tidies()?;
        let is_open = |t: &TaskInfo| !t.state.has_ended();
        match order {
            Order::List => self.list(),
            Order::Show(id) => {
                let task = self.one(id, |_| true)?;
                self.report(&task)
            }
            Order::Open(id, part) => {
                let task = self.one(id, |_| true)?;
                let text = task.view().for_user(part).map_err(failed)?;
                Ok(match part {
                    None => format!("{text}\n{}show {} #NUMBER opens one of these.", me.before, task.id()),
                    Some(_) => text,
                })
            }
            Order::Evidence(id, call) => {
                let task = self.one(id, |_| true)?;
                let Some(call) = call else {
                    let all = task.view().evidence_for_user().map_err(failed)?;
                    return Ok(format!("{all}\n{}evidence {} call NUMBER shows all that was saved of a call.", me.before, task.id()));
                };
                let found = task.view().call(call).map_err(failed)?;
                found.map(|c| crate::report::whole(&c)).ok_or(format!("Goal {} has no call {call}.", task.id()))
            }
            Order::Pause(id) => {
                let task = self.one(id, is_open)?;
                task.pause("You paused it.").map_err(failed)?;
                if let Some(e) = self.at(task.id()) {
                    e.pause();
                }
                Ok(match me.house {
                    Some(_) => format!("Goal {} is paused. {}go {} goes on with it.", task.id(), me.before, task.id()),
                    None => format!("Goal {} is paused. It goes on from the window or the command line on your computer.", task.id()),
                })
            }
            Order::Stop(id) => {
                let task = self.one(id, is_open)?;
                match self.at(task.id()) {
                    // It says goodbye itself, with what there is.
                    Some(e) => e.stop(),
                    None => {
                        task.stop().map_err(failed)?;
                        self.is_over(task.id());
                    }
                }
                Ok(format!("Goal {} ends. What was done stays.", task.id()))
            }
            Order::Budget(id, more) => {
                let task = self.one_to_work(id, is_open)?;
                if let (Some(most), Some(h)) = (more.money, &me.house) {
                    h.allows_money(task.id(), most)?;
                }
                let now = task.view().info().map_err(failed)?.budget;
                let budget = more.on(now);
                if budget != now {
                    task.set_budget(&budget).map_err(failed)?;
                }
                Ok(format!("Goal {} can use this in all: {budget}{}.", task.id(), more.money.map(|m| format!(", {m}")).unwrap_or_default()))
            }
            Order::Tell(id, text) => {
                let task = self.one_to_work(id, is_open)?;
                self.tells(&task, &text)?;
                Ok(format!("Noted for goal {}. Whoever plans it hears of it.", task.id()))
            }
            Order::Limit(limit, holds) => {
                let task = self.workable(self.of_limit(limit)?)?;
                if holds { task.hold_limit(limit) } else { task.drop_limit(limit) }.map_err(failed)?;
                Ok(format!("The limit {limit} {}.", if holds { "holds" } else { "doesn't hold any more" }))
            }
            Order::LetRun => {
                let left = locked(&me.left).take().ok_or("Nothing stopped a check here.")?;
                let task = self.one_to_work(Some(left.0), is_open)?;
                left.1.iter().try_for_each(|p| task.let_run(p)).map_err(failed)?;
                Ok("These can run on beside the checks.".into())
            }
            Order::Freeze(id) => {
                let task = self.one_to_work(id, is_open)?;
                task.freeze().map_err(failed)?;
                Ok(format!("What is frozen for goal {} counts as it is now.", task.id()))
            }
            Order::Worker(id, turn, n) => {
                let e = locked(&me.at_work).as_ref().and_then(AtWork::crew).cloned().filter(|e| id.is_none_or(|id| e.task().id() == id));
                let e = e.ok_or("That goal is not worked on in this program just now, and only the program that does it can reach its workers.")?;
                if turn == Turn::Go {
                    self.may(&e.task().view().info().map_err(failed)?.title)?;
                }
                let who = match turn { Turn::Pause => e.pause_worker(n), Turn::Go => e.resume_worker(n), Turn::Stop => e.stop_worker(n) }?;
                let none = e.workers().iter().all(|w| matches!(w.state, WorkerState::Paused | WorkerState::Stopped));
                let hint = if none { format!("\nNobody works on it until one goes on: {}go {} worker {n}", me.before, e.task().id()) } else { String::new() };
                Ok(format!("{who}{hint}"))
            }
            Order::Set(_) | Order::Suggest(_) | Order::Start(_) | Order::Go(..) | Order::Looked(..) => Err("That can't be done here.".into()),
        }
    }

    fn tells(&self, task: &Task, text: &str) -> Result<(), String> {
        let by = crate::mark().map_err(failed)?;
        task.add(&NewNode::new(&by, Kind::Hint, &format!("The user says: {}", text.trim()))).map(drop).map_err(failed)
    }

    /// The one with this number, or the only one that fits. If several do, the one that is worked on.
    fn one(&self, id: Option<TaskId>, fits: impl Fn(&TaskInfo) -> bool) -> Result<Task, String> {
        let all = self.0.goals.tasks().map_err(failed)?;
        let found = match id {
            Some(id) => all.into_iter().find(|t| t.id == id).ok_or(format!("There is no goal {id}."))?,
            None => {
                let mut some: Vec<_> = all.into_iter().filter(|t| fits(t)).collect();
                let open = some.iter().filter(|t| !t.state.has_ended()).count();
                if let Some(at) = some.iter().position(|t| t.state == TaskState::Running) {
                    some.remove(at)
                } else if open == 1 {
                    some.into_iter().find(|t| !t.state.has_ended()).ok_or("There is no such goal.")?
                } else if open == 0 {
                    // The last one that ended.
                    some.into_iter().max_by_key(|t| (t.ended, t.id)).ok_or("There is no such goal.")?
                } else {
                    return Err(format!("Say which goal: {}.", some.iter().filter(|t| !t.state.has_ended()).map(|t| t.id.to_string()).collect::<Vec<_>>().join(", ")));
                }
            }
        };
        self.0.goals.task(found.id, "user").map_err(failed)?.ok_or(format!("There is no goal {}.", found.id))
    }

    /// The goal that the user says something about that proves it or takes that back. Without a number, there has to be only one that it can be.
    fn meant(&self, id: Option<TaskId>) -> Result<Task, String> {
        let is_open = |t: &TaskInfo| !t.state.has_ended() || t.state == TaskState::NeedsUser;
        let all: Vec<_> = self.0.goals.tasks().map_err(failed)?.into_iter().filter(is_open).map(|t| t.id).collect();
        match (id, all.as_slice()) {
            (None, [one]) => self.one(Some(*one), |_| true),
            (None, [_, _, ..]) => Err(format!("Say which goal: {}.", all.iter().map(TaskId::to_string).collect::<Vec<_>>().join(", "))),
            _ => self.one(id, |_| true),
        }
    }

    fn of_limit(&self, limit: i64) -> Result<Task, String> {
        for t in self.0.goals.tasks().map_err(failed)? {
            let Some(task) = self.0.goals.task(t.id, "user").map_err(failed)? else { continue };
            if task.view().limits().map_err(failed)?.iter().any(|l| l.id == limit) {
                return Ok(task);
            }
        }
        Err(format!("There is no limit {limit}."))
    }

    /// The engine that works on this goal here.
    fn at(&self, id: TaskId) -> Option<AtWork> {
        locked(&self.0.at_work).clone().filter(|e| e.task().id() == id)
    }

    fn list(&self) -> Result<String, String> {
        let mut all = self.0.goals.tasks().map_err(failed)?;
        let mut ended: Vec<_> = all.iter().filter(|t| t.state.has_ended()).map(|t| (t.ended, t.id)).collect();
        ended.sort();
        let old: Vec<_> = ended.iter().rev().skip(ENDED).map(|(_, id)| *id).collect();
        all.retain(|t| !old.contains(&t.id));
        if all.is_empty() {
            return Ok(match self.0.house {
                Some(_) => format!("There are no goals. {}set TEXT begins one, and {}help shows all that goes.", self.0.before, self.0.before),
                None => "There are no goals.".into(),
            });
        }
        let line = |t: &TaskInfo| {
            let elsewhere = if t.project == self.0.project { String::new() } else { format!(", in {}", display(Path::new(&t.project))) };
            let why = t.why.trim().lines().next().map(|w| format!("\n    {}", short(w, 2 * TITLE))).unwrap_or_default();
            format!("{:>3}  {}: {}{elsewhere}{why}", t.id, state(t.state), short(&in_one_line(&t.title), TITLE))
        };
        let more = if old.is_empty() { String::new() } else { format!("\n{} that ended before are left out.", old.len()) };
        Ok(all.iter().map(line).collect::<Vec<_>>().join("\n") + &more)
    }

    /// How it stands, with what the user can do.
    fn report(&self, task: &Task) -> Result<String, String> {
        let (r, id, before) = (task.view().report().map_err(failed)?, task.id(), &self.0.before);
        let mut out = r.to_string().trim_end().to_string();
        if let Some(money) = self.0.house.as_ref().and_then(|h| h.money(id)) {
            write!(out, "\nMoney: {money}").expect("a text takes all");
        }
        let by_month = self.0.house.as_ref().filter(|_| r.task.state == TaskState::OutOfBudget).and_then(|h| h.out_of_month(id));
        // One alone has nothing that the rest doesn't say.
        let workers = self.at(id).as_ref().and_then(AtWork::crew).map(Engine::workers).filter(|w| w.len() > 1);
        if let Some(all) = workers {
            write!(out, "\nWorkers:\n{}", all.iter().map(|w| format!("  {w}")).collect::<Vec<_>>().join("\n")).expect("a text takes all");
        }
        let can = match r.task.state {
            _ if self.0.house.is_none() => String::new(),
            TaskState::OutOfBudget if by_month.is_some() => format!("{} Then {before}go {id} goes on.", by_month.unwrap_or_default()),
            TaskState::OutOfBudget if r.task.why.contains(NO_MONEY) => format!("{before}go {id} money: 10 goes on with that much in all."),
            TaskState::Waiting | TaskState::Paused if !self.0.mine.borrow().contains(&id) => format!("{before}go {id} goes on with it."),
            TaskState::OutOfBudget => format!("{before}go {id} rounds: {} goes on with more. tokens: and time: go the same way.", r.task.budget.rounds.saturating_mul(2)),
            TaskState::NeedsUser => format!("{before}go {id} goes on, with your answer behind it if you were asked something. {before}yes {id} says that you looked and it is reached."),
            TaskState::Blocked | TaskState::Stopped => format!("{before}go {id} tries again, with what it should know behind it."),
            TaskState::Done => format!("If it isn't so: {before}no {id} WHY"),
            _ => String::new(),
        };
        if !can.is_empty() {
            write!(out, "\n{can}").expect("a text takes all");
        }
        if !r.limits.is_empty() && !r.task.state.has_ended() && self.0.house.is_some() {
            write!(out, "\n{before}drop LIMIT takes a limit back, and {before}hold LIMIT lets a suggested one hold.").expect("a text takes all");
        }
        Ok(out)
    }

    fn is_over(&self, id: TaskId) {
        self.0.house.iter().for_each(|h| h.is_over(id));
    }

    async fn crew(&self, project: &str, goal: Option<TaskId>) -> Result<Crew, String> {
        let house = self.0.house.clone().ok_or("This program can't work on goals.")?;
        let project = PathBuf::from(project);
        let made = tokio::task::spawn_blocking(move || house.crew(&project, goal));
        let crew = made.await.unwrap_or_else(|_| Err("Who works on it could not be made ready.".into()))?;
        crew.is_allowed().map_err(|e| match crew.pays() {
            Some(_) if goal.is_some() => format!("{e} {}budget {} money: 5 sets one.", self.0.before, goal.map_or(0, |g| g.0)),
            _ => e.to_string(),
        })?;
        Ok(crew)
    }

    /// Who would work on a new goal with this limit in money, before it is there.
    pub(crate) async fn crew_for(&self, money: Option<Limited>) -> Result<Crew, String> {
        let house = self.0.house.clone().ok_or("This program can't work on goals.")?;
        let project = PathBuf::from(&self.0.project);
        let made = tokio::task::spawn_blocking(move || house.crew(&project, None).map(|c| (c, house)));
        let (crew, house) = made.await.unwrap_or_else(|_| Err("Who works on it could not be made ready.".into()))?;
        match (crew.pays(), money) {
            (Some(name), limit) => {
                house.may_pay().map_err(|why| format!("{name} costs money. {why}"))?;
                limit.ok_or(format!("{name} costs money. Say with money: 5 how many dollars this goal can cost at most."))?;
            }
            (None, Some(_)) => return Err("No model that works here costs money, so leave money out.".into()),
            (None, None) => crew.is_allowed().map_err(failed)?,
        }
        Ok(crew)
    }

    /// Adds the goal at once, if nothing in it has to be shown before.
    async fn sets(&self, mut wanted: Wanted, suggested: usize, held: Option<String>) -> Result<String, String> {
        if wanted.goal.is_empty() {
            return Err(format!("Say what the goal is: {}set TEXT", self.0.before));
        }
        self.may(&wanted.goal)?;
        let crew = self.crew_for(wanted.budget.money).await?;
        wanted.fits(&crew);
        let services = services(&crew);
        if suggested == 0 && services.is_empty() {
            *locked(&self.0.draft) = None;
            return self.adds(wanted, crew, None).await;
        }
        let text = self.draft(&wanted, suggested, &services, crew.no_containers && !wanted.alone && !wanted.outside);
        *locked(&self.0.asks) = Some(Asks::Start);
        *locked(&self.0.draft) = Some(Draft { wanted, suggested, held });
        Ok(text)
    }

    fn draft(&self, w: &Wanted, suggested: usize, services: &str, asks: bool) -> String {
        let before = &self.0.before;
        let mut out = format!("Nothing has begun yet. The goal:\n{}", described(w, suggested, services, asks));
        out += &match suggested {
            0 => format!("{before}start begins."),
            _ => format!("A model suggested what has a number. {before}start takes all of it, {before}start 1 only that one, and {before}start 0 none of them."),
        };
        out
    }

    async fn suggests(&self, mut wanted: Wanted) -> Result<String, String> {
        if wanted.goal.is_empty() {
            return Err(format!("Say what the goal is: {}suggest TEXT", self.0.before));
        }
        self.may(&wanted.goal)?;
        let crew = self.crew_for(wanted.budget.money).await?;
        let services = services(&Crew { workers: vec![], judge: None, ..crew.clone() });
        if !services.is_empty() && locked(&self.0.sent).insert((wanted.goal.clone(), services.clone())) {
            *locked(&self.0.asks) = Some(Asks::Again);
            return Ok(format!("For a suggestion, the goal and the names of the files in the project go there. {services}\nSay it once more to have that."));
        }
        // The limit belongs to a goal, and there is none yet. What it costs until then is held, and counts for the goal once it begins.
        let (house, project, limit) = (self.0.house.clone(), PathBuf::from(&self.0.project), wanted.budget.money.filter(|_| crew.planner.paid));
        let held = tokio::task::spawn_blocking(move || limit.zip(house).map(|(most, h)| h.holds_money(&project, most)).transpose()).await;
        let held = held.unwrap_or_else(|e| Err(e.to_string())).map_err(|why| format!("{} costs money. {why} {}set TEXT begins one.", crew.planner.name, self.0.before))?;
        let (name, money) = held.unzip();
        let limits = money.clone();
        let goal = wanted.goal.clone();
        let made = tokio::task::spawn_blocking(move || {
            let hand = &crew.planner;
            Ok::<_, String>((hand.prepare)((crew.make)(limits.map_or(hand.model.clone(), |m| m.around(hand.model.clone()).0))?, &[])?.config)
        });
        let config = made.await.unwrap_or_else(|_| Err("The model could not be made ready.".into()))?;
        // As in a session, which this isn't: what the user said about models elsewhere holds, and the request is kept if they want that.
        let local = match config.reach { Some(Reach::LocalOnly(l)) => Some(l), _ => None };
        let model = local.as_ref().map_or(config.model.clone(), |l| l.model(config.model.clone()));
        let asker = Asker { requests: config.requests.clone(), urgent: true, local, ..Asker::default() };
        let Suggested { criteria, notes } = asker.asks(suggest_criteria(model.as_ref(), &config.settings, &goal)).await?;
        let n = criteria.len();
        wanted.criteria.extend(criteria);
        if n == 0 {
            return Err(format!("The model suggested nothing that works. {}\n{}set TEXT begins without that.", notes.join(" "), self.0.before));
        }
        let text = self.sets(wanted, n, name).await?;
        let cost = tokio::task::spawn_blocking(move || money.map(|m| format!("This took money that counts for the goal once it begins. {}", m.say()))).await;
        Ok(notes.into_iter().chain(cost.ok().flatten()).chain([text]).collect::<Vec<_>>().join("\n"))
    }

    async fn starts(&self, which: Option<Vec<usize>>) -> Result<String, String> {
        let Draft { mut wanted, suggested, held } = locked(&self.0.draft).take().ok_or(format!("There is nothing to start. {}set TEXT begins a goal.", self.0.before))?;
        if let Some(which) = which {
            let own = wanted.criteria.len() - suggested;
            if let Some(n) = which.iter().find(|n| **n > suggested) {
                let text = format!("Nothing was suggested with the number {n}.");
                *locked(&self.0.draft) = Some(Draft { wanted, suggested, held });
                return Err(text);
            }
            let mut at = 0;
            wanted.criteria.retain(|_| {
                at += 1;
                at <= own || which.contains(&(at - own))
            });
        }
        let crew = self.crew_for(wanted.budget.money).await?;
        self.adds(wanted, crew, held).await
    }

    pub(crate) async fn adds(&self, wanted: Wanted, crew: Crew, held: Option<String>) -> Result<String, String> {
        let (me, money) = (self.clone(), wanted.budget.money);
        let added = aside(move || {
            let new = wanted.task(&me.0.project)?;
            let id = me.0.goals.add(&new)?;
            Ok((id, me.0.goals.tasks()?.iter().any(|t| t.id != id && t.state == TaskState::Running)))
        });
        let (id, waits) = added.await.map_err(failed)?;
        if let (Some(most), Some(house)) = (money, self.0.house.clone()) {
            if let Err(why) = tokio::task::spawn_blocking(move || match held {
                Some(h) => house.moves_money(&h, id, most),
                None => house.allows_money(id, most),
            }).await.unwrap_or_else(|e| Err(e.to_string())) {
                // Else it would stand there and could never begin.
                let me = self.clone();
                let _ = aside(move || Ok(me.quick(Order::Stop(Some(id))))).await;
                return Err(format!("Goal {id} was stopped, since its limit in money could not be saved: {why}"));
            }
        }
        // They typed or saw it all, so it isn't shown again when it goes on.
        let me = self.clone();
        aside(move || {
            if let Some(task) = me.0.goals.task(id, "user")? {
                let shown = me.to_show(&me.0.project, &me.begins_with(&task, &crew)?.0, &crew);
                locked(&me.0.shown).insert(id, shown);
            }
            Ok(())
        }).await.map_err(failed)?;
        self.begins(id);
        let me = self.clone();
        let text = aside(move || Ok(me.one(Some(id), |_| true).and_then(|t| t.view().report().map_err(failed)))).await.map_err(failed)??;
        let when = if waits { "It begins once the one before it is over." } else { "It begins now." };
        Ok(format!("{}\n{when} {}show {id} says how it stands.", text.to_string().trim_end(), self.0.before))
    }

    /// What runs or gets something without a question once the user says to go on, and the text about it for them.
    fn begins_with(&self, task: &Task, crew: &Crew) -> Result<(Vec<Proof>, String), Error> {
        let graph = task.view().own_graph()?;
        let checks: Vec<Proof> = graph.nodes.iter().filter(|n| n.kind.is_aim() && n.state != State::Dropped).filter_map(|n| n.proof.clone()).filter(|p| matches!(p, Proof::Check { .. })).collect();
        let mut text = String::new();
        if !checks.is_empty() {
            let info = task.view().info()?;
            let place = plain(&info.project);
            text += &match crew.clone().of(&info).no_containers {
                true => format!("These ask each time in {place}, since there are no containers:\n"),
                false => format!("These run in {place} without a question each time:\n"),
            };
            checks.iter().for_each(|p| text += &format!("  {}\n", how(p)));
        }
        text += &services(crew);
        Ok((checks, text))
    }

    async fn goes(&self, id: Option<TaskId>, more: More, said: String) -> Result<String, String> {
        let me = self.clone();
        let task = aside(move || Ok(me.tidies().and_then(|()| me.one_to_work(id, |t| t.state != TaskState::Done)))).await.map_err(failed)??;
        let (t, id) = (task.clone(), task.id());
        let info = aside(move || t.view().info()).await.map_err(failed)?;
        if info.state == TaskState::Running {
            return Err(format!("Goal {id} is worked on already. {}tell and {}budget reach it.", self.0.before, self.0.before));
        }
        if info.state == TaskState::Done {
            return Err(format!("Goal {id} is reached. If it isn't so, say {}no {id} WHY.", self.0.before));
        }
        if info.state == TaskState::OutOfBudget && more.is_nothing() && !has_room(&info) {
            return Err(format!("Goal {id} has used up its budget: {}. Say how much it can use in all, such as {}go {id} rounds: {}.", info.budget, self.0.before, info.budget.rounds.saturating_mul(2)));
        }
        // More for the goal would not help then.
        let house = self.0.house.clone().filter(|_| info.state == TaskState::OutOfBudget);
        if let Some(what) = tokio::task::spawn_blocking(move || house.and_then(|h| h.out_of_month(id))).await.ok().flatten() {
            return Err(format!("Goal {id} can't go on. {what}"));
        }
        // They can have raised the limit before.
        let money = if more.money.is_none() { self.crew(&info.project, Some(id)).await?.money } else { None };
        let is_out = tokio::task::spawn_blocking(move || money.is_some_and(|m| m.is_used_up())).await.unwrap_or(false);
        if info.state == TaskState::OutOfBudget && is_out {
            return Err(format!("Goal {id} has used up its money. Say how many dollars it can cost in all, such as {}go {id} money: 10.", self.0.before));
        }
        if let (Some(most), Some(house)) = (more.money, self.0.house.clone()) {
            tokio::task::spawn_blocking(move || house.allows_money(id, most)).await.unwrap_or_else(|e| Err(e.to_string()))?;
        }
        let runs = match self.may_go(&task, &info.project).await? {
            Go::Asks(text) => return Ok(text),
            Go::Goes(runs) => runs,
        };
        let me = self.clone();
        let went = aside(move || {
            if more.is_nothing() { task.go_on()? } else { task.go_on_with(&more.on(info.budget))? }
            Ok(if said.trim().is_empty() { Ok(()) } else { me.tells(&task, &said) })
        });
        let told = went.await.map_err(failed)?;
        // It can have ended where nobody could say so here, such as in a chat or in another program.
        if info.state.has_ended() {
            self.is_over(id);
        }
        self.begins(id);
        told.map_err(|e| format!("Goal {id} goes on, but what you said was not noted: {e}"))?;
        Ok(format!("Goal {id} goes on.\n{runs}").trim_end().into())
    }

    /// What the user has to see before a goal goes on, though they say to go on with it: where something leaves the computer, commands in a folder
    /// that isn't the one of this program, and one that looks like another. Nothing if there is nothing like that.
    fn to_show(&self, project: &str, checks: &[Proof], crew: &Crew) -> String {
        let hides = |p: &&Proof| matches!(p, Proof::Check { command, .. } if command.chars().any(misan_harness::guard::hides));
        let is_elsewhere = project != self.0.project;
        let odd: Vec<String> = checks.iter().filter(|p| is_elsewhere || hides(p)).map(how).collect();
        let odd = if odd.is_empty() { String::new() } else { format!("{project}\n{}\n", odd.join("\n")) };
        odd + &services(crew)
    }

    /// Agrees to the checks of a goal, since the user says to go on with it, and gives them. What they have to see first is asked before.
    async fn may_go(&self, task: &Task, project: &str) -> Result<Go, String> {
        let crew = self.crew(project, Some(task.id())).await?;
        let (me, task, project) = (self.clone(), task.clone(), project.to_string());
        let looked = aside(move || {
            let (checks, text) = me.begins_with(&task, &crew)?;
            let (id, first) = (task.id(), me.to_show(&project, &checks, &crew));
            if !first.is_empty() && locked(&me.0.shown).get(&id) != Some(&first) {
                // The sum in it grows, so it is no part of what is compared.
                let money = crew.money.as_ref().map(|m| format!("\nMoney: {}", m.say())).unwrap_or_default();
                let says = format!("{}{money}\nSay it once more to go on with goal {id}.", text.trim_end());
                locked(&me.0.shown).insert(id, first);
                *locked(&me.0.asks) = Some(Asks::Again);
                return Ok(Go::Asks(says));
            }
            me.0.goals.agree(id, &checks)?;
            Ok(Go::Goes(text))
        });
        looked.await.map_err(failed)
    }

    async fn looked(&self, id: Option<TaskId>, yes: bool, why: String) -> Result<String, String> {
        let me = self.clone();
        let task = aside(move || Ok(me.tidies().and_then(|()| me.workable(me.meant(id)?)))).await.map_err(failed)??;
        let (t, id) = (task.clone(), task.id());
        let info = aside(move || t.view().info()).await.map_err(failed)?;
        let has_ended = info.state.has_ended();
        if yes && info.state == TaskState::Done {
            return Ok(format!("Goal {id} is reached already."));
        }
        // One that ended has to go on for that, with all that this means.
        let runs = if has_ended {
            match self.may_go(&task, &info.project).await? {
                Go::Asks(text) => return Ok(text),
                Go::Goes(runs) => format!("\n{runs}"),
            }
        } else {
            String::new()
        };
        let me = self.clone();
        let done = aside(move || {
            let graph = task.view().own_graph()?;
            let aims = graph.nodes.iter().filter(|n| n.kind.is_aim() && n.state != State::Dropped && matches!(n.proof, Some(Proof::Look | Proof::Judged)));
            // A no is about the whole, and a yes about each part that only a look shows.
            let aims: Vec<_> = aims.filter(|n| if yes { n.state != State::Proven } else { n.kind == Kind::Goal }).map(|n| n.id).collect();
            if aims.is_empty() && yes {
                return crate::wrong("Only its commands prove what is still open, so a look can't take their place.");
            }
            if has_ended {
                task.go_on()?;
            }
            for aim in &aims {
                task.looked(*aim, yes, &why)?;
            }
            if !yes && aims.is_empty() {
                // A test proves the goal, so the user's word is something to do for whoever plans it.
                return Ok(me.tells(&task, &format!("This is not done yet: {why}")));
            }
            Ok(Ok(()))
        });
        done.await.map_err(failed)?.map_err(failed)?;
        if has_ended {
            self.is_over(id);
            self.begins(id);
        }
        Ok(match (yes, has_ended) {
            (true, _) => format!("Noted that you looked at goal {id}. What only tests can show is still looked at."),
            (false, true) => format!("Goal {id} is open again, and goes on with what you said.{runs}").trim_end().into(),
            (false, false) => format!("Noted. Goal {id} is not reached until something was done about it."),
        })
    }

    /// The same as [`Desk::does`] for a program without a window: it asks what still has to be asked, and returns once the work is over.
    /// `asks` gives a line of the user, or nothing if nobody is there. Gives whether all that was worked on is reached.
    pub async fn alone(&self, order: Order, asks: impl AsyncFn(&str) -> Option<String>, says: impl Fn(&str)) -> Result<bool, String> {
        let mut order = order;
        locked(&self.0.begun).clear();
        self.0.is_alone.store(true, Ordering::SeqCst);
        let mut text = self.does(order.clone()).await?;
        loop {
            let how = match *locked(&self.0.asks) {
                None => break,
                Some(Asks::Start) => "Begin with that? y for all of it, the numbers that you want or 0 for none of them, or Enter to leave it:",
                Some(Asks::Again) => "Go on with that? y for yes, or Enter to leave it:",
            };
            let starts = *locked(&self.0.asks) == Some(Asks::Start);
            let line = asks(&format!("{text}\n\n{how}")).await.ok_or(format!("{text}\nNobody is there to say yes to that, so nothing began."))?;
            let is_yes = ["y", "yes"].contains(&line.trim().to_lowercase().as_str());
            order = match () {
                () if is_yes && starts => Order::Start(None),
                () if is_yes => order,
                () if starts && line.starts_with(|c: char| c.is_ascii_digit()) => Order::read(&format!("start {line}"))?,
                () => return Err("Nothing began.".into()),
            };
            text = self.does(order.clone()).await?;
        }
        says(&text);
        self.rests().await;
        let begun = locked(&self.0.begun).clone();
        // Also one that was ended elsewhere before it began.
        let me = self.clone();
        let all = aside(move || me.0.goals.tasks()).await.map_err(failed)?;
        Ok(begun.iter().all(|id| all.iter().any(|t| t.id == *id && t.state == TaskState::Done)))
    }

    /// What waits for the user when a program starts, for them to read. Nothing if there is nothing. It shows what would run without a question, so
    /// that one word is enough to go on. It waits for the database.
    pub fn waits(&self) -> Result<Option<String>, String> {
        let all = self.0.goals.tasks().map_err(failed)?;
        let line = |t: &TaskInfo| match self.may(&t.title) {
            Err(why) => format!("Goal {} waits: {}. {why}", t.id, short(&in_one_line(&t.title), TITLE)),
            Ok(()) => format!("Goal {} waits: {}. {}go {} goes on with it, and {}show {} says how it stands.", t.id, short(&in_one_line(&t.title), TITLE), self.0.before, t.id, self.0.before, t.id),
        };
        let shows = |t: &TaskInfo| {
            let crew = self.0.house.as_ref()?.crew(Path::new(&t.project), Some(t.id)).ok()?;
            let task = self.0.goals.task(t.id, "user").ok()??;
            let (checks, text) = self.begins_with(&task, &crew).ok()?;
            locked(&self.0.shown).insert(t.id, self.to_show(&t.project, &checks, &crew));
            Some(format!("\n{}", text.trim_end())).filter(|t| t.len() > 1)
        };
        let waiting = all.iter().filter(|t| matches!(t.state, TaskState::Paused | TaskState::Waiting));
        // Of many, nobody would read it all.
        let lines: Vec<_> = waiting.enumerate().map(|(i, t)| line(t) + &(i < SHOWN && self.may(&t.title).is_ok()).then(|| shows(t)).flatten().unwrap_or_default()).collect();
        Ok((!lines.is_empty()).then(|| lines.join("\n")))
    }

    /// From here on the program works on it, as soon as it is its turn.
    fn begins(&self, id: TaskId) {
        self.0.house.iter().for_each(|h| h.begins(id));
        locked(&self.0.begun).insert(id);
        self.0.mine.send_modify(|m| _ = m.insert(id));
        self.0.woken.notify_one();
        let mut runner = locked(&self.0.runner);
        if runner.as_ref().is_none_or(|r| r.is_finished()) {
            let me = self.clone();
            *runner = Some(tokio::spawn(async move { me.runs().await }));
        }
    }

    /// Returns once nothing that was started here is under way.
    pub async fn rests(&self) {
        let mut mine = self.0.mine.subscribe();
        let _ = mine.wait_for(BTreeSet::is_empty).await;
    }

    /// The program ends. What is worked on is paused, so that it goes on in order later. Gives whether something was.
    pub async fn closes(&self, wait: Duration) -> bool {
        self.0.closes.store(true, Ordering::SeqCst);
        let was = locked(&self.0.at_work).clone();
        was.iter().for_each(AtWork::pause);
        let was = was.is_some() || self.0.is_busy.load(Ordering::SeqCst);
        self.0.woken.notify_one();
        let runner = locked(&self.0.runner).take();
        if let Some(mut r) = runner {
            if tokio::time::timeout(wait, &mut r).await.is_err() {
                r.abort();
            }
        }
        was
    }

    fn tell(&self, text: &str) {
        if let Some(h) = &self.0.house {
            h.tell(text);
        }
    }

    /// Works on what the user started, one after the other.
    async fn runs(&self) {
        // If something in it breaks, nobody waits for what is not worked on any more.
        struct Clears<'a>(&'a Desk);
        impl Drop for Clears<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0 .0.mine.send_modify(BTreeSet::clear);
                }
            }
        }
        let _clears = Clears(self);
        let mut told_of_other = false;
        while !self.0.closes.load(Ordering::SeqCst) {
            let mine = self.0.mine.borrow().clone();
            if mine.is_empty() {
                self.0.woken.notified().await;
                continue;
            }
            let (me, some) = (self.clone(), mine.clone());
            let next = aside(move || {
                let next = me.0.goals.start_next_of(1, |id| some.contains(&id))?;
                let all = me.0.goals.tasks()?;
                Ok((next, all))
            });
            match next.await {
                Ok((Some(run), _)) => {
                    told_of_other = false;
                    let id = run.task().id();
                    self.works(run).await;
                    // The user can have said to go on while it came to its end. Once more after it is taken off, since that can have been just now.
                    if !self.waits_again(id).await {
                        self.0.mine.send_modify(|m| _ = m.remove(&id));
                        if self.waits_again(id).await {
                            self.0.mine.send_modify(|m| _ = m.insert(id));
                        }
                    }
                    continue;
                }
                Ok((None, all)) => {
                    // The user stopped or paused it elsewhere, or another program has it.
                    let waits = |id: &TaskId| all.iter().any(|t| t.id == *id && t.state == TaskState::Waiting);
                    let gone: Vec<_> = mine.iter().filter(|id| !waits(id)).copied().collect();
                    self.0.mine.send_modify(|m| m.retain(|id| !gone.contains(id)));
                    for t in all.iter().filter(|t| gone.contains(&t.id)) {
                        self.tell(&format!("Goal {} {}, though not from here.", t.id, state(t.state)));
                        if t.state.has_ended() {
                            self.is_over(t.id);
                        }
                    }
                    if gone.len() < mine.len() && !std::mem::replace(&mut told_of_other, true) {
                        self.tell("Another program works on a goal just now, and one is worked on at a time. Yours begins once that is over.");
                    }
                }
                Err(Error::Away(_) | Error::Busy(_)) => {}
                Err(e) => {
                    self.tell(&format!("The goals can't be worked on: {e}"));
                    self.0.mine.send_modify(BTreeSet::clear);
                    continue;
                }
            }
            tokio::select! {
                () = self.0.woken.notified() => {}
                () = tokio::time::sleep(LOOKS) => {}
            }
        }
    }

    async fn waits_again(&self, id: TaskId) -> bool {
        let me = self.clone();
        let state = aside(move || me.0.goals.earlier(id)?.map(|v| v.info()).transpose());
        state.await.ok().flatten().is_some_and(|t| t.state == TaskState::Waiting)
    }

    async fn works(&self, run: Running) {
        self.0.is_busy.store(true, Ordering::SeqCst);
        self.works_on(run).await;
        self.0.is_busy.store(false, Ordering::SeqCst);
    }

    async fn works_on(&self, run: Running) {
        let (task, id) = (run.task().clone(), run.task().id());
        let ready = async {
            let t = task.clone();
            let info = aside(move || t.view().info()).await.map_err(failed)?;
            let crew = self.crew(&info.project, Some(id)).await?;
            let (me, tells) = (self.clone(), self.passes_on(id));
            if info.alone {
                let (mode, agent) = alone(&self.0.goals, run, &crew, tells).await?;
                return Ok((AtWork::Alone(mode), Some(agent)));
            }
            let engine = aside(move || me.0.goals.engine(run, crew, tells)).await.map_err(failed)?;
            Ok::<_, String>((AtWork::Crew(engine), None))
        };
        let (engine, agent) = match ready.await {
            Ok(ready) => ready,
            Err(why) => {
                let text = why.clone();
                let _ = aside(move || task.pause(&text)).await;
                return self.tell(&format!("The work on goal {id} could not begin: {why}\n{}go {id} tries again.", self.0.before));
            }
        };
        *locked(&self.0.at_work) = Some(engine.clone());
        // It came too late to be told.
        if self.0.closes.load(Ordering::SeqCst) {
            engine.pause();
        }
        let done = match (&engine, agent) {
            (AtWork::Alone(m), Some(mut agent)) => m.work(&mut agent, &mut |_| {}).await,
            (AtWork::Crew(e), _) => e.work().await,
            (AtWork::Alone(_), None) => unreachable!("one alone comes with its agent"),
        };
        *locked(&self.0.at_work) = None;
        drop(engine);
        let (me, t) = (self.clone(), task.clone());
        let state = aside(move || t.view().info()).await.map_or(TaskState::Paused, |i| i.state);
        if state.has_ended() {
            self.is_over(id);
        }
        let text = match done {
            Ok(_) => aside(move || Ok(me.report(&task))).await.map_err(failed).and_then(|r| r),
            Err(e) => Err(format!("The work on goal {id} broke off: {e}\n{}go {id} goes on with it.", self.0.before)),
        };
        self.tell(&text.unwrap_or_else(|e| e));
    }

    /// Tells the user what the work has to say, with what they can type about it.
    fn passes_on(&self, id: TaskId) -> Tells {
        let (me, left) = (Arc::downgrade(&self.0), self.0.left.clone());
        Arc::new(move |text: &str, data: Value| {
            let Some(me) = me.upgrade() else { return };
            let mut out = format!("Goal {id}: {text}");
            for offer in data["offers"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let limit = &data["limit"];
                match offer {
                    "drop_limit" => out += &format!("\n{}drop {limit} takes it back.", me.before),
                    "hold_limit" => out += &format!("\n{}hold {limit} lets it hold.", me.before),
                    "resume_worker" => {
                        let which = data["worker"].as_u64().map_or("NUMBER".into(), |n| n.to_string());
                        out += &match me.is_alone.load(Ordering::SeqCst) {
                            // What the user types on a command line is another program, which only reaches the goal as a whole.
                            true => format!("\n{}pause {id} and then {}go {id} let it try again.", me.before, me.before),
                            false => format!("\n{}go {id} worker {which} tries it again.", me.before),
                        };
                    }
                    "let_run" => {
                        let all = data["processes"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect();
                        *locked(&left) = Some((id, all));
                        out += &format!("\n{}let-run lets them run beside the checks.", me.before);
                    }
                    "use_proof" => out += &format!("\n{}set TEXT with the line check: COMMAND below it begins one.", me.before),
                    _ => {}
                }
            }
            if let Some(h) = &me.house {
                h.tell(&out);
            }
        })
    }
}

/// A session of one agent that plans and works. The first who works is it, and goes on in the session that it had, if there is one that it may see.
async fn alone(goals: &Goals, run: Running, crew: &Crew, tells: Tells) -> Result<(Mode, Agent), String> {
    let hand = crew.workers.first().unwrap_or(&crew.planner).clone();
    let (task, id, goals, crew) = (run.task().clone(), run.task().id(), goals.clone(), crew.clone());
    let made = tokio::task::spawn_blocking(move || {
        let ready = (hand.prepare)((crew.make)(hand.model.clone())?, &[])?;
        let mut mode = goals.mode(run).map_err(failed)?.waits(crew.waits.clone());
        if let Some(shows) = &ready.shows {
            mode = mode.shows(shows.clone());
        }
        mode = mode.knows(ready.knows);
        if let Some(money) = hand.money.as_ref().or(crew.money.as_ref()).filter(|_| hand.paid) {
            mode = mode.pays(money.clone());
        }
        let mut c = ready.config;
        let project = task.view().info().map_err(failed)?.project;
        c.written.extend(task.written(Path::new(&project)).map_err(failed)?);
        // Another service would get what was cleared only for this one, so it judges only if it is here or the same. The limit in money is
        // around the model of the session alone, so one that costs money judges itself, as another agent.
        let judge = crew.judge.as_ref().filter(|j| (j.local || j.service == hand.service) && !j.paid && !hand.paid);
        c.judge = judge.map(|j| j.model.clone());
        c.approver = Arc::new(Named { user: c.approver, who: format!("Goal {id}"), turn: Arc::default(), slot: None });
        let events = c.options.events.take();
        c.options.events = Some(Listener::new(move |e| {
            if let Event::Plugin { text, data, .. } = e {
                tells(text, data.clone());
            }
            events.iter().for_each(|l| l.hear(e));
        }));
        // The whole conversation comes with the session, so the model has to be one that may see where that read.
        let before = task.view().report().map_err(failed)?.session.filter(|_| c.store.is_some());
        if let Some(session) = before {
            let tools = goals.tools(id, Role::Alone, hand.model.clone()).map_err(failed)?;
            let tools = ready.shows.into_iter().fold(tools, Tools::shows);
            c.resume = Some(session).filter(|s| task.view().read_in(s).is_ok_and(|f| tools.may_see(&f)));
        }
        Ok::<_, String>((mode.prepares(c), mode))
    });
    let (config, mode) = made.await.unwrap_or_else(|_| Err("The session could not be made ready.".into()))?;
    let agent = session::start(config).await.map_err(|e| format!("The session could not start: {e}"))?;
    Ok((mode, agent))
}

/// Whether the user allowed more since it ran out, so that it can go on as it is.
fn has_room(t: &TaskInfo) -> bool {
    t.used.rounds < t.budget.rounds && t.used.time < t.budget.time && t.used.tokens.saturating_add(t.budget.tokens / 2) < t.budget.tokens
}

pub(crate) fn state(s: TaskState) -> &'static str {
    match s {
        TaskState::Waiting => "waits",
        TaskState::Running => "is worked on",
        TaskState::Paused => "is paused",
        TaskState::Done => "is done",
        TaskState::Blocked => "is blocked",
        TaskState::NeedsUser => "needs you",
        TaskState::OutOfBudget => "out of budget",
        TaskState::Stopped => "was stopped",
    }
}

/// A goal that didn't begin yet, with all that the user agrees to. What an agent wrote stands in it as it is, but for signs that nobody sees, and
/// no line of a goal can look like one of the harness.
pub(crate) fn described(w: &Wanted, suggested: usize, services: &str, asks: bool) -> String {
    let mut out: String = w.goal.lines().map(|l| format!("  | {}\n", plain(l))).collect();
    if let Some(p) = &w.proof {
        out += &format!("  {}\n", how(p));
    }
    let own = w.criteria.len() - suggested;
    for (i, c) in w.criteria.iter().enumerate() {
        let mark = if i < own { "  -".to_string() } else { format!("{:>3}.", i - own + 1) };
        out += &format!("{mark} {}\n     {}\n", plain(&c.text), how(&c.proof));
    }
    out += &format!("Budget: {}{}.\n", w.budget.on(Budget::default()), w.budget.money.map(|m| format!(", {m}")).unwrap_or_default());
    if !services.is_empty() {
        out += &format!("{services}\n");
    }
    out += if asks { "Its commands ask each time, since there are no containers.\n" } else { "Its commands run in the project without a question each time.\n" };
    out
}

/// In one line, and with the signs written out that nobody would see.
pub(crate) fn plain(text: &str) -> String {
    let one = |c: char| if misan_harness::guard::hides(c) { c.escape_unicode().to_string() } else { c.to_string() };
    in_one_line(&text.chars().map(one).collect::<String>())
}

/// A proof in words, with a command whole and in one line, since the user agrees to just this.
fn how(p: &Proof) -> String {
    match p {
        Proof::Check { tool, command, time } => format!("{tool}, at most {}: {}", in_words(*time), plain(command)),
        Proof::Measure { pattern, percent } => format!("{percent}% of the files that fit {} were read", plain(pattern)),
        Proof::Look => "you look at it".into(),
        Proof::Judged => "another agent judges it".into(),
    }
}

/// Which services on other computers get what the goal needs. Nothing if there are none.
pub(crate) fn services(crew: &Crew) -> String {
    let all: BTreeSet<String> = crew.models().filter_map(|h| Some(format!("{} at {}", h.name, h.service.as_ref()?))).collect();
    if all.is_empty() {
        return String::new();
    }
    format!("For this goal, these get what they need of the project without a question each time: {}.", all.into_iter().collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On Windows a check is one for PowerShell, which no container has.
    #[test]
    fn in_containers_each_check_is_one_for_their_shell() {
        let check = |tool: &str| Proof::Check { tool: tool.into(), command: "cargo test".into(), time: CHECK };
        let criterion = |proof| Criterion { text: "It works".into(), proof };
        let mut w = Wanted { proof: Some(check("PowerShell")), criteria: vec![criterion(check("PowerShell")), criterion(Proof::Look)], ..Wanted::default() };
        w.for_containers();
        assert_eq!((w.proof, w.criteria), (Some(check("Bash")), vec![criterion(check("Bash")), criterion(Proof::Look)]));
    }
}
