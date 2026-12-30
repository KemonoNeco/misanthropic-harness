//! Goals of the user in the assistant: `/goal` in its window, `misan-assistant goal` without one, and what a chat may do with them.

use crate::{Assistant, Part, Parts, BROWSER};
use misan_harness::features::Feature;
use misan_harness::guard::Approver;
use misan_harness::plugin::Plugin;
use misan_harness::settings::display;
use misan_harness::tools::browser;
use misan_plugin_goals::{Crew, Desk, Goals, Hand, House, Make, Prepare, Prepared, TaskId};
use misan_plugin_habits::Habits;
use misan_plugin_scripts::Scripts;
use misan_plugin_terminal::Terminals;
use misan_plugin_upkeep::Upkeep;
use std::path::Path;
use std::sync::Arc;

/// All agents of a goal use the model of the assistant, one at a time. They get nothing that was learned in conversations, and change nothing about
/// who the assistant is.
struct Rooms {
    parts: Arc<Parts>,
    upkeep: Option<Upkeep>,
    user: Arc<dyn Approver>,
    tell: Box<dyn Fn(&str) + Send + Sync>,
}

impl House for Rooms {
    fn crew(&self, project: &Path, goal: Option<TaskId>) -> Result<Crew, String> {
        let p = &self.parts;
        let service = p.choices.service();
        let mut withheld = false;
        if let (Some(c), Some(s)) = (&p.clearance, &service) {
            if let Some(f) = c.missing(s, project, false).map_err(|e| e.to_string())?.first() {
                return Err(format!("{s} may not see what is in {}. This allows it: misan-assistant clear {s} \"{}\"", display(f), display(f)));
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
                c.plugins.push(Arc::new(kept.undo));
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
                    browser::add(&mut c, &parts.home.join(BROWSER))?;
                }
                if parts.choices.has(Part::Terminal) {
                    c.plugins.push(Arc::new(Terminals));
                }
                if parts.choices.has(Part::Tools) {
                    c.plugins.push(Arc::new(Scripts));
                    // The agent may have written into its tools what it learned in folders that the service may not see.
                    if withheld { parts.keep.serves_goal(&mut c, worker_of) } else { parts.keep.joins_goal(&mut c, worker_of) }
                }
                Ok(Prepared { config: c, shows: None })
            })
        };
        let name = p.model.name().to_string();
        let is_local = p.choices.is_local();
        // Nobody knows what a service asks for a request. One that the user counts as their own computer costs nothing.
        let hand = Hand { local: is_local, service, paid: !is_local && p.choices.local_only().is_none(), ..Hand::local(&name, p.model.clone()) };
        let planner = Hand { name: format!("{name} as the planner"), prepare: prepare(None), ..hand.clone() };
        let worker = Hand { name: format!("{name} as the worker"), prepare: prepare(goal.map(|g| g.0)), ..hand };
        Ok(Crew::new(make, planner, vec![worker]))
    }

    fn begins(&self, goal: TaskId) {
        self.parts.keep.begins(goal.0);
    }
    fn is_over(&self, goal: TaskId) {
        self.parts.keep.is_over(goal.0);
    }

    fn tell(&self, text: &str) {
        (self.tell)(text);
    }
}

impl Assistant {
    /// The goals of this home, for a program in which the user can start them. `before` is what they type before a command, `user` answers what
    /// the work asks, and `tell` shows them what it says.
    pub async fn goals(&self, before: &str, user: Arc<dyn Approver>, tell: impl Fn(&str) + Send + Sync + 'static) -> Result<Desk, String> {
        self.desk(before, Some(Arc::new(Rooms { parts: self.parts.clone(), upkeep: self.upkeep.clone(), user, tell: Box::new(tell) }))).await
    }

    /// The same where they can only be shown, paused and stopped, such as in a chat.
    pub async fn goals_shown(&self, before: &str) -> Result<Desk, String> {
        self.desk(before, None).await
    }

    async fn desk(&self, before: &str, house: Option<Arc<dyn House>>) -> Result<Desk, String> {
        let (db, project, before) = (self.parts.shared.clone(), self.project.clone(), before.to_string());
        let made = tokio::task::spawn_blocking(move || Ok(Desk::new(Goals::open(&db).map_err(|e| e.to_string())?, &project, &before, house)));
        made.await.unwrap_or_else(|_| Err("The goals could not be opened.".into()))
    }
}
