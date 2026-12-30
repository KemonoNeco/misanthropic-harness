//! After the user has allowed the same kind of call several times, they are asked once whether to make a rule of it. Nothing
//! becomes a rule without their yes, which goes from the user to this plugin and not through the model.
//!
//! What counts is only a yes to a question that is there because no rule says anything about the call. What always asks is never
//! counted, and would still ask with a rule. Neither is a yes in a conversation that had text by others before it, since the
//! call could be what that text wanted. With a connector, that is so from the start.
//!
//! A rule for a command holds in the project that the user agreed to it in, since the same command runs other files elsewhere.
//!
//! ```no_run
//! # fn f(mut config: misan_harness::session::Config) -> std::io::Result<()> {
//! // One for each session.
//! let habits = misan_plugin_habits::Habits::open("/home/me/.misan/habits".as_ref())?;
//! config.approver = habits.asks(config.approver);
//! config.plugins.push(std::sync::Arc::new(habits));
//! # Ok(()) }
//! ```

mod kind;

use futures::future::BoxFuture;
use kind::Kind;
use misan_harness::guard::{Answer, Approver, Choice, Offers, Pick, PutOff, Question, Secret, SecretAsk, Why};
use misan_harness::plugin::{Events, Plugin, Registry};
use misan_harness::settings::{display, Settings};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

const FILE: &str = "rules.json";
/// Kinds of calls that are counted at the same time. The ones that were not seen for the longest time go first.
const MOST: usize = 200;

const KEEP_ASKING: &str = "Keep asking";
const ALLOW: &str = "Always allow it";

/// A rule that the user agreed to.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Agreed {
    pub rule: String,
    /// The project that it holds in. Nothing if it holds everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl fmt::Display for Agreed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.rule)?;
        self.project.iter().try_for_each(|p| write!(f, " in {p}"))
    }
}

impl Kind {
    fn agreed(&self) -> impl Iterator<Item = Agreed> + '_ {
        self.rules.iter().map(|r| Agreed { rule: r.clone(), project: self.project.clone() })
    }
}

/// What is kept from one session to the next.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Book {
    rules: Vec<Agreed>,
    /// What they were asked about, whatever they said.
    offered: Vec<String>,
    /// How often they allowed something else, the newest last.
    counted: Vec<(String, u32)>,
}

type Now = Option<(Arc<Settings>, Events, Offers)>;

/// The plugin. It is for one session, so make a new one for each. Copies share it.
#[derive(Clone)]
pub struct Habits {
    folder: PathBuf,
    after: u32,
    /// Only there once the session begins.
    now: Arc<Mutex<Now>>,
}

impl Habits {
    /// `folder` is where the rules are kept. It should be outside all projects.
    pub fn open(folder: &Path) -> io::Result<Habits> {
        std::fs::create_dir_all(folder)?;
        let habits = Habits { folder: folder.canonicalize()?, after: 3, now: Arc::default() };
        habits.load()?;
        Ok(habits)
    }

    /// After how many times the user is asked. Default: 3.
    pub fn after(mut self, times: u32) -> Habits {
        self.after = times.max(1);
        self
    }

    /// Goes around the way to the user, to count what they allow and to ask them. Give the session the result.
    pub fn asks(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        Arc::new(Counts { user, habits: self.clone() })
    }

    /// The rules that the user agreed to.
    pub fn rules(&self) -> io::Result<Vec<Agreed>> {
        Ok(self.load()?.rules)
    }

    /// Takes a rule away, from the next session on: the one of a project as [`Agreed`] writes it, or the rule alone for all projects.
    /// It is not offered again. Says whether there was one.
    pub fn forget(&self, rule: &str) -> io::Result<bool> {
        self.change(|b| {
            let before = b.rules.len();
            b.rules.retain(|r| r.rule != rule && r.to_string() != rule);
            b.rules.len() < before
        })
    }

    fn load(&self) -> io::Result<Book> {
        match std::fs::read(self.folder.join(FILE)) {
            Ok(text) => serde_json::from_slice(&text).map_err(|e| io::Error::other(format!("{FILE} can't be read: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Book::default()),
            Err(e) => Err(e),
        }
    }

    /// Several programs can do this at once.
    fn change<T>(&self, f: impl FnOnce(&mut Book) -> T) -> io::Result<T> {
        let lock = File::options().create(true).truncate(false).write(true).open(self.folder.join("lock"))?;
        lock.lock()?;
        let mut book = self.load()?;
        let done = f(&mut book);
        let new = self.folder.join("new.json");
        std::fs::write(&new, serde_json::to_vec_pretty(&book)?)?;
        std::fs::rename(new, self.folder.join(FILE))?;
        Ok(done)
    }

    /// Counts a yes. Says how often there was one if it is time to ask about a rule, which it is only once.
    fn count(&self, kind: &Kind) -> io::Result<Option<u32>> {
        let known = |b: &Book| b.offered.contains(&kind.name) || kind.agreed().all(|r| b.rules.contains(&r));
        if known(&self.load()?) {
            return Ok(None);
        }
        self.change(|b| {
            if known(b) {
                return None;
            }
            let at = b.counted.iter().position(|(k, _)| *k == kind.name);
            let times = at.map_or(0, |i| b.counted.remove(i).1).saturating_add(1);
            if times >= self.after {
                // Before the user answers, so that nobody asks a second time.
                b.offered.push(kind.name.clone());
                return Some(times);
            }
            b.counted.push((kind.name.clone(), times));
            let too_many = b.counted.len().saturating_sub(MOST);
            b.counted.drain(..too_many);
            None
        })
    }

    /// The user had no time to decide, so they are asked once more after their next yes.
    fn put_off(&self, kind: &Kind, times: u32) {
        // Else it is just never offered again.
        let _ = self.change(|b| {
            b.offered.retain(|k| *k != kind.name);
            if !b.counted.iter().any(|(k, _)| *k == kind.name) {
                b.counted.push((kind.name.clone(), times));
            }
        });
    }

    async fn offer(&self, kind: &Kind, times: u32) {
        let Some((settings, events, offers)) = self.now() else { return };
        let place = display(&self.folder.join(FILE));
        let question = format!(
            "You allowed this {times} times: {}. Should it run without a question from now on, also in later conversations{}? \
             What always asks still does.{} The rule is kept in {place}.",
            kind.name,
            if kind.project.is_some() { " there" } else { "" },
            kind.note
        );
        let pick = |label: &str, about: String| Pick { label: label.into(), description: about, preview: None };
        // The careful answer comes first, for a user who presses Enter without reading.
        let options = vec![pick(KEEP_ASKING, "You are not asked about a rule for this again.".into()), pick(ALLOW, format!("Adds: {}", kind.rules.join(", ")))];
        let choice = Choice { question, options, by: None, multi_select: false, header: Some("Rule".into()), may_skip: true };
        match offers.make(choice).await {
            Ok(answers) if answers.as_deref().is_some_and(|a| a == [ALLOW]) => {}
            Ok(_) => return,
            Err(PutOff) => return self.put_off(kind, times),
        }
        let kept = self.change(|b| b.rules.extend(kind.agreed().filter(|r| !b.rules.contains(r)).collect::<Vec<_>>()));
        let done = kept.map_err(|e| e.to_string()).and_then(|()| kind.rules.iter().try_for_each(|r| settings.allow_now(r)));
        match done {
            Ok(()) => events.tell(&format!("This runs without a question from now on: {}.", kind.name), json!({"rules": kind.rules})),
            Err(e) => events.tell(&format!("The rule could not be added: {e}"), json!({})),
        }
    }

    fn now(&self) -> Now {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Plugin for Habits {
    fn name(&self) -> &str {
        "habits"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // Else an agent could give itself rules.
        to.guard(&self.folder);
        let (settings, events) = (to.settings().clone(), to.events());
        let here = display(settings.project());
        for Agreed { rule, .. } in self.load()?.rules.into_iter().filter(|r| r.project.as_ref().is_none_or(|p| *p == here)) {
            if let Err(e) = settings.allow_now(&rule) {
                // Such as one with a typing mistake of the user. Without it, there is only a question more.
                events.tell(&format!("A rule in {FILE} does not count: {e}"), json!({}));
            }
        }
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) = Some((settings, events, to.offers()));
        Ok(())
    }
}

struct Counts {
    user: Arc<dyn Approver>,
    habits: Habits,
}

impl Approver for Counts {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let answer = self.user.ask(q).await;
            // The user decided only since no rule did. All other questions are there to be asked each time.
            let counts = matches!(q.why, Why::NoReviewer | Why::NoVerdict | Why::ReviewerStuck) && q.effects.is_empty() && !q.heard_others;
            if answer == Answer::Yes && counts {
                let kind = self.habits.now().and_then(|(settings, ..)| Kind::of(q, &settings));
                if let Some(kind) = kind {
                    // If it can't be counted, the user is just asked again.
                    if let Ok(Some(times)) = self.habits.count(&kind) {
                        // Beside the work: what they allowed must not wait for their word about a rule.
                        let habits = self.habits.clone();
                        tokio::spawn(async move { habits.offer(&kind, times).await });
                    }
                }
            }
            answer
        })
    }

    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        self.user.choose(questions)
    }

    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        self.user.secret(ask)
    }
}
