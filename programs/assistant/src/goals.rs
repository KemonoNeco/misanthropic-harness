//! Goals of the user in the assistant: `/goal` in its window, `misan-assistant goal` without one, and what a chat may do with them.

use crate::{Assistant, Part, Parts, BROWSER};
use misan_harness::features::Feature;
use misan_harness::guard::Approver;
use misan_harness::plugin::Plugin;
use misan_harness::settings::display;
use misan_harness::tools::browser;
use misan_harness::model::Model;
use misan_plugin_budget::{Budget, Paid, Price};
use misan_plugin_goals::{Crew, Desk, Goals, Hand, House, Limited, Make, Money, Prepare, Prepared, TaskId};
use misan_plugin_habits::Habits;
use misan_plugin_scripts::Scripts;
use misan_plugin_terminal::Terminals;
use misan_plugin_upkeep::Upkeep;
use misan_plugin_security::{as_goal, Findings, Targets, Tests};
use std::path::Path;
use std::sync::Arc;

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

/// All agents of a goal use the model of the assistant, one at a time. They get nothing that was learned in conversations, and change nothing about
/// who the assistant is.
struct Rooms {
    parts: Arc<Parts>,
    upkeep: Option<Upkeep>,
    user: Arc<dyn Approver>,
    tell: Arc<dyn Fn(&str) + Send + Sync>,
    /// Goals that are security tests. None if nobody knows where the home of the user is.
    tests: Option<Arc<Tests>>,
}

impl Rooms {
    /// Where costs are counted, with the price of the model. The limit of the month is the same as for tasks that it sends elsewhere.
    fn budget(&self) -> Result<(Budget, Price), String> {
        let p = &self.parts;
        let price = p.choices.price.ok_or("Say with --price what a million of its tokens cost in dollars, such as --price 0.28,0.03,0.42.")?;
        // Claude's own API charges a quarter more for what goes into its cache, and a reply doesn't tell that apart here.
        let price = if p.choices.url.is_none() { Price { input: price.input.saturating_add(price.input.div_ceil(4)), ..price } } else { price };
        Ok((p.budget()?, price))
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
        Some(format!("The limit of the month is used up: {month}. It is for all goals together. --dollars-a-month sets another one at the next start, unless cloud.json has a smaller one."))
    }

    fn crew(&self, project: &Path, goal: Option<TaskId>) -> Result<Crew, String> {
        let p = &self.parts;
        let service = p.choices.service();
        let mut withheld = false;
        if let (Some(c), Some(s)) = (&p.clearance, &service) {
            if let Some(f) = c.missing(s, project, false).map_err(|e| e.to_string())?.first() {
                return Err(format!("{s} may not see what is in {}. This allows it: {}", display(f), crate::to_clear(s, f, &p.home)));
            }
            withheld = !c.withheld(s).map_err(|e| e.to_string())?.is_empty();
        }
        let (parts, user, folder) = (p.clone(), self.user.clone(), project.to_path_buf());
        let make: Make = Arc::new(move |model| {
            let mut c = parts.config(&folder)?;
            (c.model, c.approver) = (model, user.clone());
            (c.memory, c.off) = (None, vec![Feature::Memory, Feature::History]);
            (c.agents, c.agent, c.shapes_self) = (None, None, false);
            if parts.choices.has(Part::Undo) {
                let kept = parts.kept()?;
                // Else its list would name what the user wrote in conversations.
                c.plugins.push(Arc::new(kept.undo.apart()));
                c.plugins.extend(kept.fence.ok().map(|f| Arc::new(f) as Arc<dyn Plugin>));
            }
            if parts.choices.has(Part::Rules) {
                // What the user agreed to for conversations asks here neither.
                let habits = Habits::open(&parts.home.join("habits")).map_err(|e| format!("The rules that you agreed to can't be read: {e}."))?;
                c.plugins.push(Arc::new(habits));
            }
            Ok(c)
        });
        let (parts, upkeep, at) = (p.clone(), self.upkeep.clone(), service.clone());
        // Only workers have what the user agreed to for the goal. The planner judges too, and asks.
        let prepare = |worker_of: Option<i64>| -> Prepare {
            let (parts, upkeep, at) = (parts.clone(), upkeep.clone(), at.clone());
            Arc::new(move |mut c, _| {
                // What the assistant does by itself waits meanwhile, since both would want the same model.
                c.model = upkeep.iter().fold(c.model, |m, u| u.watches(m));
                if let Some(clearance) = &parts.clearance {
                    c = clearance.session(false).guards(c, |_| at.clone());
                }
                if parts.choices.browser {
                    // The conversation can have the one with the user's sign-ins open.
                    browser::add_passing(&mut c, &parts.home.join(BROWSER))?;
                }
                if parts.choices.has(Part::Terminal) {
                    c.plugins.push(Arc::new(Terminals));
                }
                if parts.choices.has(Part::Tools) {
                    c.plugins.push(Arc::new(Scripts));
                    // The agent may have written into its tools what it learned in folders that the service may not see.
                    if withheld { parts.keep.serves_goal(&mut c, worker_of) } else { parts.keep.joins_goal(&mut c, worker_of) }
                }
                Ok(Prepared { config: c, shows: None, others: None })
            })
        };
        let tests = self.tests.clone();
        // On top of all else, so that a test has the tools of a test and no others.
        let prepare = |worker_of: Option<i64>| match (goal, &tests) {
            (Some(goal), Some(tests)) => tests.around(goal, prepare(worker_of)),
            _ => prepare(worker_of),
        };
        let name = p.model.name().to_string();
        let is_local = p.choices.is_local();
        // Nobody knows what a service asks for a request. One that the user counts as their own computer costs nothing.
        let paid = !is_local && p.choices.local_only().is_none();
        let money = match goal.filter(|_| paid) {
            Some(goal) => match self.budget() {
                // Without a limit of its own, nothing goes out, and the user hears how to set one.
                Ok((budget, price)) if budget.purpose(&purpose(goal))?.is_some() => {
                    let service = service.clone().unwrap_or_default();
                    Some(Arc::new(Purse { budget, goal: purpose(goal), name: name.clone(), service, price }) as Arc<dyn Money>)
                }
                Ok(_) => None,
                Err(why) => return Err(format!("{name} costs money. {why}")),
            },
            None => None,
        };
        let hand = Hand { local: is_local, service, paid, ..Hand::local(&name, p.model.clone()) };
        let planner = Hand { name: format!("{name} as the planner"), prepare: prepare(None), ..hand.clone() };
        let worker = Hand { name: format!("{name} as the worker"), prepare: prepare(goal.map(|g| g.0)), ..hand };
        Ok(Crew { money, ..Crew::new(make, planner, vec![worker]) })
    }

    fn begins(&self, goal: TaskId) {
        self.parts.keep.begins(goal.0);
        // The list of a test is taken anew each time that the user says to go on.
        self.tests.iter().for_each(|t| t.is_over(goal));
    }
    fn is_over(&self, goal: TaskId) {
        self.parts.keep.is_over(goal.0);
        self.tests.iter().for_each(|t| t.is_over(goal));
    }

    fn tell(&self, text: &str) {
        (self.tell)(text);
    }
}

impl Assistant {
    /// The goals of this home, for a program in which the user can start them. `before` is what they type before a command, `user` answers what
    /// the work asks, and `tell` shows them what it says.
    pub async fn goals(&self, before: &str, user: Arc<dyn Approver>, tell: impl Fn(&str) + Send + Sync + 'static) -> Result<Desk, String> {
        self.parts.keep.has_goals();
        let (goals, tell) = (self.own_goals().await?, Arc::new(tell) as Arc<dyn Fn(&str) + Send + Sync>);
        let says = tell.clone();
        let tests = Targets::of_user().map(|t| Arc::new(Tests::new(t, self.parts.shared.clone(), goals, user.clone(), move |t| says(t))));
        self.desk(before, Some(Arc::new(Rooms { parts: self.parts.clone(), upkeep: self.upkeep.clone(), user, tell, tests }))).await
    }

    async fn own_goals(&self) -> Result<Goals, String> {
        let db = self.parts.shared.clone();
        tokio::task::spawn_blocking(move || Goals::open(&db).map_err(|e| e.to_string())).await.unwrap_or_else(|_| Err("The goals could not be opened.".into()))
    }

    /// What the user typed in person about what of theirs may be tested. A test of it is a goal, so `goals` gets that. Never from a chat, where
    /// others could write too.
    pub async fn targets(&self, typed: &str, goals: &Desk) -> Result<String, String> {
        if let Some(goal) = as_goal(typed) {
            return goals.command(&goal).await;
        }
        let targets = Targets::of_user().ok_or("Nobody knows where your home folder is, and the list is kept there.")?;
        let (typed, all) = (typed.to_string(), self.own_goals().await?);
        tokio::task::spawn_blocking(move || targets.command(&typed, Some(&all))).await.map_err(|e| e.to_string())?
    }

    /// The same where they can only be shown, paused and stopped, such as in a chat.
    pub async fn goals_shown(&self, before: &str) -> Result<Desk, String> {
        self.desk(before, None).await
    }

    async fn desk(&self, before: &str, house: Option<Arc<dyn House>>) -> Result<Desk, String> {
        let (db, project, before) = (self.parts.shared.clone(), self.project.clone(), before.to_string());
        let brings = Findings::beside(self.traffic().evidence(), &db);
        let made = tokio::task::spawn_blocking(move || Ok(Desk::new(Goals::open(&db).map_err(|e| e.to_string())?.brings(brings), &project, &before, house)));
        made.await.unwrap_or_else(|_| Err("The goals could not be opened.".into()))
    }
}
