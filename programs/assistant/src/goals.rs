//! Goals of the user in the assistant: `/goal` in its window, `misan-assistant goal` without one, and what a chat may do with them.

use crate::{cloud, Assistant, Part, BROWSER};
use misan_harness::features::Feature;
use misan_harness::guard::Approver;
use misan_harness::plugin::Plugin;
use misan_plugin_budget::{Budget, Price};
use misan_plugin_crew::{Gear, Own, Rooms};
use misan_plugin_goals::{Desk, Goals, House, Make};
use misan_plugin_habits::Habits;
use std::path::Path;
use std::sync::Arc;

impl Assistant {
    /// Who works on goals: the model of the assistant, or whoever the user set in `crew.json`. They get nothing that was learned in conversations, and
    /// change nothing about who the assistant is.
    fn rooms(&self, user: Arc<dyn Approver>, tell: Box<dyn Fn(&str) + Send + Sync>) -> Rooms {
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
        let make = move |project: &Path| -> Make {
            let (parts, user, folder) = (parts.clone(), user.clone(), project.to_path_buf());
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
        // The limit of the month is the same as for tasks that it sends elsewhere.
        let budget = move || {
            let month = counts.cloud.get().map_or(Budget::DEFAULT, |c| c.limit);
            Budget::open(&counts.shared, &counts.home.join("budget"), month, crate::now().utc_offset).map_err(|e| e.to_string())
        };
        let home = p.home.clone();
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
            budget: Box::new(budget),
            tell,
        })
    }

    /// The goals of this home, for a program in which the user can start them. `before` is what they type before a command, `user` answers what
    /// the work asks, and `tell` shows them what it says.
    pub async fn goals(&self, before: &str, user: Arc<dyn Approver>, tell: impl Fn(&str) + Send + Sync + 'static) -> Result<Desk, String> {
        self.desk(before, Some(Arc::new(self.rooms(user, Box::new(tell))))).await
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
