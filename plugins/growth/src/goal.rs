//! Learning from the goals of the user, on which other agents work. What they noted is no word of the user and can hold what others wrote, so all that
//! comes of it is a draft: the user, or a tidy-up by a model that has shown that it judges well, puts it into effect.

use crate::learned::Learned;
use crate::review::{alone, Done, Failed, Reviews};
use crate::{prompts, Alone, Growth, Mode};
use misan_harness::session::Config;
use misan_harness::tools::cut;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const STATE: &str = "goals";

/// The goals that were gone over, each with when it had ended, in seconds since 1970. One that went on and ended anew is new.
#[derive(Default, Deserialize, Serialize)]
struct Seen(BTreeMap<i64, u64>);

/// A goal that has ended.
#[derive(Clone, Debug)]
pub struct Past {
    pub id: i64,
    /// In seconds since 1970.
    pub ended: u64,
    /// What was planned, found and done.
    pub record: String,
    /// The folders that this comes from. A model that may not see one of them gets no draft that comes of it.
    pub folders: Vec<String>,
    /// Whether it can hold what others wrote.
    pub others: bool,
}

/// Whether the agent went over this goal as it ended then, or it ended before the agent began to learn.
pub fn went_over(agents: &Path, agent: &str, goal: i64, ended: u64) -> bool {
    let learned = Learned::new(&agents.join(agent), 0);
    let began = learned.kept::<crate::review::Reviewed>(crate::review::STATE).began;
    began == 0 || ended < began || learned.kept::<Seen>(STATE).0.get(&goal).is_some_and(|at| *at >= ended)
}

/// Goes over the work for a goal. The configuration is one as for [`review`](crate::review()). If this is dropped before it ends, the goal stays due.
pub async fn learn(mut c: Config, growth: &Growth, agent: &str, past: &Past, how: &Reviews) -> Result<Done, Failed> {
    let Some(agents) = c.agents.clone() else { return Err("Going over a goal needs the folder with the agents.".to_string().into()) };
    let learned = Learned::new(&agents.join(agent), c.utc_offset.unwrap_or(0));
    let mut done = Done::default();
    if growth.skills && !past.record.trim().is_empty() {
        // It is nothing that the user said, and a memory would count at once.
        c.memory = None;
        let growth = Growth { character: false, memory: false, ..growth.clone() };
        let mode = Mode::Goal { name: format!("goal {}", past.id), projects: past.folders.clone(), others: past.others };
        let task = format!("{}\n\nThe record, from {}:\n{}\n[End of the record]", prompts::GOAL, learned.today(), cut(&past.record, how.digest));
        done = alone(c, Alone { growth, mode }, how, "goal-review", prompts::goal(), task).await?;
    }
    learned.keep(STATE, |s: &mut Seen| s.0.insert(past.id, past.ended))?;
    Ok(done)
}
