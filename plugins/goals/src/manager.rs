//! A manager is a planner that also looks at each result before it counts ([`Crew::manager`]), so that a strong model can lead cheaper ones.
//!
//! - **An item that was handed in** waits as `reported`. The model of the planner looks at it in a session that begins with nothing and can only
//!   read, like the one that judges goals ([`assess`](crate::assess)).
//! - **What is right counts**, with the facts that the worker recorded for it. What is not is turned down with them, and the item is open again with
//!   the reason. After some times it is blocked, so that the plan has to change.
//! - **It closes no goal and allows nothing.** A result that counts still needs the proof of its goal.
//! - **What it can't look at counts for nothing** either: an answer that is not clear, or work with folders that its service may not see.

use crate::care::aside;
use crate::claims;
use crate::engine::{Fault, Hall};
use crate::graph::{change, Said};
use crate::types::*;
use crate::{lock_graph, mark, note_by, Error, Task, View};
use misan_harness::choices;
use std::sync::Arc;

/// Who takes and turns down results, in the events.
pub(crate) const NAME: &str = "manager";
const DOWN: &str = "turned down";

/// An item that was handed in, with what tells this time from others.
#[derive(Clone, Debug)]
pub(crate) struct HandedIn {
    pub item: Node,
    pub session: Option<String>,
    claim: String,
}

/// What came of looking at one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Verdict {
    Right,
    Wrong(Words),
    /// It gave no answer that can be used.
    Unclear(String),
    /// The work rests on folders that the model may not see.
    MayNotSee,
}

impl View {
    pub(crate) fn handed_in(&self, item: NodeId) -> Result<Option<HandedIn>, Error> {
        let Some(node) = self.node(item)?.filter(|n| n.state == State::Reported) else { return Ok(None) };
        let sql = "SELECT id, session FROM goal_claims WHERE task = $1 AND item = $2";
        let found = self.db().look(|w| w.rows(sql, &[&self.id().0, &item.0]))?;
        Ok(found.first().map(|r| HandedIn { item: node, claim: r.get(0), session: r.get(1) }))
    }

    /// How often an item was turned down since somebody else opened it.
    pub(crate) fn times_down(&self, item: NodeId) -> Result<u32, Error> {
        let sql = "SELECT count(*) FROM goal_events WHERE task = $1 AND node = $2 AND what = $3 AND id > coalesce(
                       (SELECT max(id) FROM goal_events WHERE task = $1 AND node = $2 AND what = 'open' AND words <> '' AND who <> $4), 0)";
        let found = self.db().look(|w| w.rows(sql, &[&self.id().0, &item.0, &DOWN, &NAME]))?;
        Ok(found[0].get::<_, i64>(0).try_into().unwrap_or(u32::MAX))
    }
}

impl Task {
    /// Nobody could look at an item that was handed in. Nothing if it is no longer that, such as since the planner dropped it. Says which it was.
    pub(crate) fn gives_up(&self, item: NodeId, why: &str) -> Result<bool, Error> {
        let (why, mark) = (Said::new(Words::from(why))?, mark()?);
        self.once(|w| {
            lock_graph(w, self.id())?;
            if w.rows("SELECT 1 FROM goal_nodes WHERE task = $1 AND id = $2 AND state = 'reported'", &[&self.id().0, &item.0])?.is_empty() {
                return Ok(());
            }
            self.sets(w, item, State::Blocked, &why, &mark)
        })?;
        Ok(self.view().node(item)?.is_some_and(|n| n.state == State::Blocked && n.why == why.text))
    }

    /// Saves what came of the look at an item, with the facts of its worker. If the item is another one by now, such as since the user opened it
    /// again, nothing changes. Gives the state that it has then.
    fn looked_at(&self, h: &HandedIn, down: Option<&Words>, blocks: bool) -> Result<State, Error> {
        let (why, mark) = (Said::new(down.cloned().unwrap_or_default())?, mark()?);
        let own = Said::new(Words { text: h.item.why.clone(), from_others: h.item.from_others, folders: h.item.folders.clone() })?;
        let state = match (down, blocks) {
            (None, _) => State::Done,
            (_, true) => State::Blocked,
            (_, false) => State::Open,
        };
        self.once(|w| {
            lock_graph(w, self.id())?;
            let sql = "SELECT 1 FROM goal_nodes n JOIN goal_claims c ON c.item = n.id WHERE n.task = $1 AND n.id = $2 AND n.state = 'reported' AND c.id = $3";
            if w.rows(sql, &[&self.id().0, &h.item.id.0, &h.claim])?.is_empty() {
                return Ok(());
            }
            let sql = "SELECT id FROM goal_nodes WHERE task = $1 AND kind = 'fact' AND state = 'reported' AND session = $2 ORDER BY id";
            for r in w.rows(sql, &[&self.id().0, &h.session])? {
                let (fact, is_right) = (NodeId(r.get(0)), down.is_none());
                self.sets(w, fact, if is_right { State::Counts } else { State::TurnedDown }, &why, &format!("{mark} {fact}"))?;
            }
            if down.is_some() {
                note_by(w, self.id(), (self.who(), self.model()), DOWN, Some(h.item.id), &why.text)?;
            }
            choices::judged(w, &h.claim, if down.is_some() { "wrong" } else { "right" }, self.model())?;
            claims::take_away(w, h.item.id, state)?;
            change(w, self, h.item.id, state, if down.is_some() { &why } else { &own })
        })?;
        Ok(self.view().node(h.item.id)?.map_or(State::Dropped, |n| n.state))
    }
}

/// Looks at one item and saves what came of it. Nothing if it is no longer handed in.
pub(crate) async fn checks(hall: &Arc<Hall>, item: NodeId) -> Result<Option<Verdict>, Fault> {
    let h = hall.clone();
    let Some(handed) = aside(move || h.task().view().handed_in(item)).await.map_err(crate::planner::fault)? else { return Ok(None) };
    let (verdict, model) = crate::engine::looks_at(hall, handed.clone()).await?;
    let down = match &verdict {
        Verdict::Right => None,
        Verdict::Wrong(why) => Some(why.clone()),
        Verdict::Unclear(_) | Verdict::MayNotSee => return Ok(Some(verdict)),
    };
    let (h, most) = (hall.clone(), hall.crew.times_down);
    let save = move || {
        let task = h.goals.task(h.task().id(), NAME)?.ok_or_else(|| Error::Other("The task is gone.".into()))?.decided_by(model.clone());
        let blocks = down.is_some() && task.view().times_down(item)? + 1 >= most.max(1);
        let down = down.map(|w| Words { text: format!("The manager turned it down: {}", w.text), ..w });
        task.looked_at(&handed, down.as_ref(), blocks)
    };
    aside(save).await.map_err(crate::planner::fault)?;
    Ok(Some(verdict))
}
