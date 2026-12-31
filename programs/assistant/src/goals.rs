//! Goals of the user in the assistant: `/goal` in its window, `misan-assistant goal` without one, and with [`crate::host`] wherever else they talk.

use crate::{cloud, Assistant, Part, AGENT, BROWSER};
use misan_harness::features::Feature;
use misan_harness::guard::Approver;
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use misan_plugin_budget::Price;
use misan_plugin_crew::{Gear, Own, Rooms};
use misan_plugin_goals::{Desk, Goals, House, Make};
use misan_plugin_habits::Habits;
use misan_plugin_security::{as_goal, is_test, Findings, Targets, Tests};
use std::path::Path;
use std::sync::Arc;

impl Assistant {
    /// Who works on goals: the model of the assistant, or whoever the user set in `crew.json`. They can read what was learned in conversations, if all
    /// of their services may see that. They change nothing of it, and get nothing of who the assistant is.
    fn rooms(&self, goals: Goals, user: Arc<dyn Approver>, tell: Arc<dyn Fn(&str) + Send + Sync>) -> Rooms {
        let p = &self.parts;
        // What the assistant does by itself waits meanwhile, since both would want the same model.
        let upkeep = self.upkeep.clone();
        let around = move |model| upkeep.iter().fold(model, |m, u| u.watches(m));
        let (price, by_claude) = (p.choices.price, p.choices.url.is_none());
        let own = Own {
            name: p.model.name().into(),
            model: around(p.model.clone()),
            service: p.choices.service(),
            url: p.choices.url.clone(),
            // Claude's own API charges a quarter more for what goes into its cache, and a reply doesn't tell that apart here.
            price: price.map(|p| if by_claude { Price { input: p.input.saturating_add(p.input.div_ceil(4)), ..p } } else { p }),
            sizes: None,
        };
        let others = p.cloud.get().map(|c| (cloud::NAME.to_string(), c.for_goals())).into_iter().collect();
        let (parts, counts) = (p.clone(), p.clone());
        let of_sessions = user.clone();
        let make = move |project: &Path| -> Make {
            let (parts, user, folder) = (parts.clone(), of_sessions.clone(), project.to_path_buf());
            Arc::new(move |model| {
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
            })
        };
        let learned = p.clone();
        let knows = move |c: &mut Config| {
            let memory = learned.home.join("memory");
            // In a folder with the memory in it, a session can have none.
            let has_place = misan_harness::session::can_remember(&memory, c.settings.project());
            learned.growth.shares(&learned.home.join("agents").join(AGENT), has_place.then_some(&*memory), c);
            Ok(())
        };
        // The limit of the month is the same as for tasks that it sends elsewhere.
        let budget = move || counts.budget();
        let home = p.home.clone();
        let says = tell.clone();
        let tests = Targets::of_user().map(|t| Arc::new(Tests::new(t, p.shared.clone(), goals, user, move |t| says(t))));
        Rooms::new(misan_plugin_crew::Parts {
            setup: p.crew.get().cloned().unwrap_or_default(),
            own: Ok(own),
            others,
            make: Box::new(make),
            claude: Arc::new(|name, window, key| crate::claude(name, Some(window), key)),
            around: Some(Arc::new(around)),
            clearance: p.clearance.clone(),
            clears: Box::new(move |service, folder| crate::to_clear(service, folder, &home)),
            local_only: p.choices.local_only().cloned(),
            gear: Arc::new(Gear {
                keep: p.choices.has(Part::Tools).then(|| p.keep.clone()),
                may_keep: Box::new(|_| true),
                scripts: p.choices.has(Part::Tools),
                terminals: p.choices.has(Part::Terminal),
                browser: p.choices.browser.then(|| p.home.join(BROWSER)),
            }),
            knows: Some(Arc::new(knows)),
            tests,
            budget: Box::new(budget),
            month: "--dollars-a-month sets another one at the next start, unless cloud.json has a smaller one.".into(),
            tell: Box::new(move |t| tell(t)),
        })
    }

    /// The goals of this home, for a program in which the user can start them. `before` is what they type before a command, `user` answers what
    /// the work asks, and `tell` shows them what it says.
    pub async fn goals(&self, before: &str, user: Arc<dyn Approver>, tell: impl Fn(&str) + Send + Sync + 'static) -> Result<Desk, String> {
        let goals = self.own_goals().await?;
        self.desk(before, Arc::new(self.rooms(goals, user, Arc::new(tell)))).await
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

    /// Lets the agent of this conversation propose goals and see how they stand. The conversation has to be the one that was made last, and `user` whoever
    /// sits at it. Where others write too, the program has to refuse both tools unless the user wrote. One that is kept apart from all others gets
    /// nothing.
    pub fn talks_of_goals(&self, c: &mut Config, goals: &Desk, user: Arc<dyn Approver>) {
        if self.apart {
            return;
        }
        let is_on = || Targets::of_user().is_some_and(|t| t.is_on());
        let mut talks = goals.talks(user, c.model.clone()).takes(move |title| match is_test(title) && !is_on() {
            true => Err("Security tests are off. Only the user can turn them on and say what may be tested, with /targets in the window at their computer.".into()),
            false => Ok(()),
        });
        let session = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(session) = session {
            let (of, service) = (session.clone(), self.service());
            talks = talks.shows(Arc::new(move |folders| of.hands(service.as_deref(), folders))).tells(move |service| match session.may_see(service) {
                true => Ok(()),
                false => Err(format!("{service} works on goals, and may not see all that this conversation had to do with, so you can't propose one here. The user can type it \
                    themselves with /goal set.")),
            });
        }
        c.plugins.push(Arc::new(talks));
        c.plugins.extend(Targets::of_user().map(|t| t.told()));
    }

    async fn desk(&self, before: &str, house: Arc<dyn House>) -> Result<Desk, String> {
        let (db, project, before) = (self.parts.shared.clone(), self.project.clone(), before.to_string());
        let brings = Findings::beside(self.traffic().evidence(), &db);
        let made = tokio::task::spawn_blocking(move || Ok(Desk::new(Goals::open(&db).map_err(|e| e.to_string())?.brings(brings), &project, &before, Some(house))));
        made.await.unwrap_or_else(|_| Err("The goals could not be opened.".into()))
    }
}
