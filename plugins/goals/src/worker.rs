//! One worker: it takes one item, does it in a session of its own, hands in what came out, and ends.
//!
//! The item is its own for a time that the program renews. If that runs out, such as while the database is away, the worker stops before its next
//! call, and another one can take over. A worker whose program was killed is gone with it: the next one goes on in the same saved session, in
//! which no call runs again that was done.

use crate::care::aside;
use crate::claims::Claim;
use crate::elsewhere::Past;
use crate::engine::{Fault, Hall, Kept, Place, Ready};
use crate::frozen::in_one_line;
use crate::overview;
use crate::planner::fault;
use crate::pool::{Post, WorkerState};
use crate::proof::without_middle;
use crate::types::*;
use crate::{Error, Tools};
use misan_harness::agent::{Ended, WRAP_UP};
use misan_harness::choices::{self, After, Choice, Could, Other, Why};
use misan_harness::model::Giver;
use misan_harness::record::CountsAs;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// How long an item is a worker's without a word, and how often that is renewed.
const LEASE: Duration = Duration::from_secs(60);
const RENEWS: Duration = Duration::from_secs(15);
/// How often it can reply for one item.
const STEPS: u32 = 100;
const WHY: usize = 4_000;

/// What it has for the task, beside the tools for the work itself.
const TOOLS: &[&str] = &["GoalNote", "GoalDone", "GoalSuggest", "GoalLook", "GoalSearch", "ToolSearch"];

const TASK: &str = "You are a worker on a task of a user. The user set the goals below, and another agent planned the work and wrote your item. Do just this item, \
    and leave the rest to others, also what comes next.\n\
    - Look at what is there before you change it, and check what you did.\n\
    - Another worker may have looked at the same before. GoalSearch, which you load with ToolSearch, finds words in all that the others did. It can also list \
    who worked on what, and the steps of each. Use what is there instead of doing it again.\n\
    - Record with GoalNote what others need to know, with the numbers of the calls that show it.\n\
    - What you come upon that should be looked at too, and is no part of your item, goes into the same GoalNote as leads, each by its exact name. Say with part_of and uses how they hang together. The planner \
    follows them. If your item is about leads, name those that you looked at in looked, with the calls that show it. Only that covers them.\n\
    - When the item is done, hand it in with GoalDone: what you did, and what is still open. Then end your turn.\n\
    - If a part of the item can't be found where it should be, don't guess on and on. Hand in what you have, and say what is missing.\n\
    - If you can't do it, don't hand it in. End your turn and say why, so that the plan can be changed.\n\
    - The planner can write to you while you work. Do what it says as far as it is about your item.\n\
    - The item allows nothing: calls ask the user as always. If nobody answers, do what works without it.\n\
    - If the user forbids something, say so with GoalSuggest. You can't change the goals, their proofs or the budget.";

pub(crate) enum Took {
    One { post: Arc<Post>, hand: Hand, claim: Arc<Claim>, ready: Box<Ready>, picked: Picked },
    None,
}

/// How an item went, for the engine. What came out is in the graph.
#[derive(Debug, PartialEq)]
pub(crate) enum Worked {
    /// Whether its model could be asked to the end.
    Over { is_well: bool },
    /// Somebody else has it now.
    Lost,
}

/// Finds an item that one of these workers may do, the first item first, and picks one of those that may. The claim is from before the session, which
/// can only begin once it is known who does the item. What none of them may do, but one that is busy could, is left for that one.
pub(crate) async fn takes(hall: &Arc<Hall>, free: Vec<Arc<Post>>, open: Vec<NodeId>, kept: &mut Kept) -> Result<Took, Error> {
    let (h, mut all) = (hall.clone(), kept.clone());
    let took = aside(move || {
        for item in open {
            let kept: Vec<usize> = all.get(&item).map(|k| k.keys().copied().collect()).unwrap_or_default();
            let mut could: Vec<_> = free.iter().filter(|p| !kept.contains(&p.hand)).cloned().collect();
            if could.is_empty() {
                continue;
            }
            let known = crate::claims::known(h.task(), item)?;
            let folders = h.task().view().node(item)?.map(|n| n.folders).unwrap_or_default();
            let may = |post: &Arc<Post>| {
                let ready = h.made(&h.crew.workers[post.hand], &folders, Some(post.clone()))?;
                let tools = h.goals.tools(h.task().id(), Role::Worker(item), ready.model.clone()).map_err(|e| e.to_string())?;
                let tools = ready.prepared.shows.clone().into_iter().fold(tools, Tools::shows);
                if tools.may_see(&folders) { Ok(ready) } else { Err("its text rests on folders that this model may not see".to_string()) }
            };
            // Each is asked before one is picked. If only the picked one was, its chance would depend on whom chance met before it.
            let mut made: BTreeMap<usize, (Arc<Post>, Ready)> = BTreeMap::new();
            for post in &could {
                if made.contains_key(&post.hand) || all.get(&item).is_some_and(|k| k.contains_key(&post.hand)) {
                    continue;
                }
                match may(post) {
                    Ok(ready) => _ = made.insert(post.hand, (post.clone(), ready)),
                    Err(why) => _ = all.entry(item).or_default().insert(post.hand, why),
                }
            }
            could.retain(|p| made.contains_key(&p.hand));
            if could.is_empty() {
                continue;
            }
            // Of several places of one worker, it is the one that was asked about. They are all alike.
            let hand = could[(h.crew.picks)(could.len()).min(could.len() - 1)].hand;
            let Some((post, ready)) = made.remove(&hand) else { continue };
            let hand = h.crew.workers[hand].clone();
            // Somebody else has it, or it isn't open any more.
            let Some(claim) = h.task().worker(&hand.name)?.take_this(LEASE, item)? else { continue };
            let kept = all.get(&item).map(|k| k.keys().copied().collect()).unwrap_or_default();
            let picked = Picked { could: could.iter().map(|p| p.hand).collect(), kept, known };
            return Ok((Took::One { post, hand, claim: Arc::new(claim), ready: Box::new(ready), picked }, all));
        }
        Ok((Took::None, all))
    })
    .await;
    match took {
        Ok((took, all)) => {
            *kept = all;
            Ok(took)
        }
        Err(Error::Away(_) | Error::Busy(_)) => Ok(Took::None),
        Err(e) => Err(e),
    }
}

/// How somebody was picked, for the log of choices.
pub(crate) struct Picked {
    /// Which of [`Crew::workers`] each place among those is that could have got it. One can have several places.
    could: Vec<usize>,
    /// Those that may not do this item.
    kept: Vec<usize>,
    known: Value,
}

/// Notes who was picked for an item, before it begins. The work doesn't wait for it to succeed.
pub(crate) async fn notes(hall: &Arc<Hall>, claim: &Arc<Claim>, hand: &Hand, picked: Picked) {
    let (h, claim, chosen) = (hall.clone(), claim.clone(), hand.name.clone());
    let done = aside(move || {
        let (all, workers) = (h.pool.all(), &h.crew.workers);
        let (mut could, mut others) = (vec![], vec![]);
        for (i, w) in workers.iter().enumerate() {
            let places = picked.could.iter().filter(|c| **c == i).count();
            if places > 0 {
                let model = Giver { service: w.service.clone(), local: w.local, ..Giver::of(&*w.model) };
                could.push(Could { name: w.name.clone(), model, price: w.price, chance: places as f64 / picked.could.len() as f64 });
                continue;
            }
            // With several places, one that is free but had no room comes before one that works.
            let state = all.iter().zip(h.pool.hands()).filter(|(_, hand)| *hand == i).map(|(w, _)| &w.state).next();
            let why = match state {
                _ if picked.kept.contains(&i) => "may not",
                Some(WorkerState::Works | WorkerState::Asks) => "busy",
                Some(WorkerState::Paused | WorkerState::Stopped) => "held by the user",
                Some(WorkerState::Rests(..)) => "can't be asked",
                Some(WorkerState::Free) | None => "no place",
            };
            others.push(Other { name: w.name.clone(), why: why.into() });
        }
        let mut known = picked.known;
        known["at_work"] = all.iter().filter(|w| w.item.is_some() && w.item != Some(claim.item())).count().into();
        known["inside"] = h.crew.inside.is_some().into();
        let why = if could.len() == 1 { Why::Only } else { Why::Chance };
        let (part_of, about) = (crate::work(h.task().id()), format!("item {}", claim.item()));
        let choice = Choice { mark: claim.mark(), part_of: &part_of, about: &about, known: &known, could: &could, others: &others, chosen: &chosen, why };
        choices::note(h.task().db(), &choice).map_err(|e| Error::Other(e.to_string()))
    });
    if let Err(e) = done.await {
        hall.care.tell(&format!("Who was chosen for an item could not be noted, so it is missing in the log of choices: {e}"), json!({}));
    }
}

/// Notes how it ended for whoever was picked.
pub(crate) async fn notes_end(hall: &Arc<Hall>, claim: &Arc<Claim>, done: &Result<Worked, Fault>) {
    let ended = match done {
        Ok(Worked::Over { .. }) => None,
        Ok(Worked::Lost) => Some("lost"),
        Err(Fault::Stopped) => Some("stopped"),
        Err(Fault::Taken) => Some("taken away"),
        Err(Fault::NoRoom) => Some("no room"),
        Err(Fault::Away(_) | Fault::Broken(_)) => Some("can't be asked"),
        Err(Fault::Kept(_) | Fault::NotForIt(_)) => Some("may not"),
    };
    let (h, claim) = (hall.clone(), claim.clone());
    let _ = aside(move || {
        let state = || Ok::<_, Error>(h.task().view().node(claim.item())?.map_or("dropped", |n| n.state.name()));
        let ended = ended.map_or_else(state, Ok)?.to_string();
        let after = After { ended, ..claim.went().clone() };
        choices::ended(h.task().db(), claim.mark(), &after).map_err(|e| Error::Other(e.to_string()))
    })
    .await;
}

/// What the worker is told. The words of the goals are those of the user, and it hears them as a note like all of this.
fn told(hall: &Hall, tools: &Tools, item: NodeId, most: usize) -> Result<Words, Error> {
    let view = hall.task().view();
    let graph = view.own_graph()?;
    let Some(n) = graph.nodes.iter().find(|n| n.id == item) else { return crate::wrong(format!("There is no item {item}.")) };
    let mut out = Words { text: format!("Your item, #{item}:\n{}", overview::within(&n.text)), from_others: n.from_others, folders: vec![] };
    let leads: Vec<_> = graph.things.iter().filter(|t| t.is_lead && t.by.iter().any(|(id, _)| *id == item)).collect();
    if !leads.is_empty() {
        out.from_others = true;
        let names: String = leads.iter().map(|t| format!("\n- {} {}", t.what, overview::within(&t.name))).collect();
        out.text += &format!("\nIt is about:{}", without_middle(&names, most / 4));
        let mut noted = view.noted_elsewhere(&leads)?;
        noted.retain(|(_, p)| tools.may_see(&p.folders));
        if !noted.is_empty() {
            let one = |(name, p): &(String, Past)| format!("\n- {}, goal {}: {}", overview::within(name), p.task, overview::within(&without_middle(p.text.trim(), WHY)));
            out.text += &format!("\nOther goals of this project looked there already and noted:{}", without_middle(&noted.iter().map(one).collect::<String>(), most / 4));
            for f in noted.iter().flat_map(|(_, p)| &p.folders) {
                if !out.folders.contains(f) {
                    out.folders.push(f.clone());
                }
            }
        }
    }
    before(&graph, tools, item, most / 4, &mut out);
    if !n.why.trim().is_empty() {
        out.text += &format!("\nWhat was said about it before: {}", overview::within(&without_middle(n.why.trim(), WHY)));
    }
    // Up to the goals that it is a part of. If it is a part of none, all that are open.
    let mut left = vec![item];
    let mut of: Vec<&Node> = vec![];
    while let Some(id) = left.pop() {
        for l in graph.links.iter().filter(|l| l.from == id && l.what == What::PartOf) {
            if let Some(n) = graph.nodes.iter().find(|n| n.id == l.to).filter(|n| !of.iter().any(|o| o.id == n.id)) {
                of.push(n);
                left.push(n.id);
            }
        }
    }
    // What was said for the item that this one took the place of, or for what it is a part of, holds for it too.
    let mut for_it: Vec<NodeId> = of.iter().map(|n| n.id).chain([item]).collect();
    let mut at = 0;
    while let Some(id) = for_it.get(at).copied() {
        let old = graph.links.iter().filter(|l| l.from == id && l.what == What::Replaces && !for_it.contains(&l.to)).map(|l| l.to);
        let old: Vec<_> = old.collect();
        for_it.extend(old);
        at += 1;
    }
    of.retain(|n| n.kind.is_aim());
    let open = || graph.nodes.iter().filter(|n| n.kind == Kind::Goal && n.state == State::Open);
    let of: Vec<&Node> = if of.is_empty() { open().collect() } else { of };
    out.text += "\n\nThe goals of the user that it is for:";
    let each = (most / 2 / of.len().max(1)).max(400);
    for g in of {
        let how = g.proof.as_ref().map(overview::proof).unwrap_or_default();
        out.text += &format!("\n#{}: {}\n    Proof: {how}", g.id, overview::within(&without_middle(g.text.trim(), each)));
    }
    let (mut hints, mut hidden) = (String::new(), 0);
    let is_about = |n: &Node| graph.links.iter().any(|l| l.from == n.id && for_it.contains(&l.to)) || !graph.links.iter().any(|l| l.from == n.id);
    for h in graph.nodes.iter().filter(|n| n.kind == Kind::Hint && n.state == State::Open && is_about(n)) {
        if tools.may_see(&h.folders) {
            out.from_others |= h.from_others;
            hints += &format!("\n- {}", overview::within(&h.text));
        } else {
            hidden += 1;
        }
    }
    if !hints.is_empty() {
        out.text += &format!("\n\nKeep in mind:{}", without_middle(&hints, most / 4));
    }
    if hidden > 0 {
        out.text += &format!("\n{hidden} hints are left out, since they rest on folders that you may not see.");
    }
    let limits: Vec<_> = view.in_force()?.iter().filter(|l| tools.may_see(&l.folders)).map(|l| in_one_line(&l.path)).collect();
    if !limits.is_empty() {
        out.text += &format!("\n\nNobody may change these, since the user said so:\n{}", without_middle(&limits.join("\n"), most / 4));
    }
    Ok(out)
}

/// What the steps before this one brought: what was handed in, with the facts recorded for it, and the facts that it follows from.
fn before(graph: &Graph, tools: &Tools, item: NodeId, most: usize, out: &mut Words) {
    let (mut lines, mut hidden, mut told) = (String::new(), 0, vec![]);
    for to in graph.links.iter().filter(|l| l.from == item && l.what == What::After).map(|l| l.to) {
        let counts = |n: &&Node| n.kind == Kind::Fact && matches!(n.state, State::Reported | State::Counts);
        let facts = graph.nodes.iter().filter(counts).filter(|n| graph.links.iter().any(|l| l.from == n.id && l.what == What::Supports && l.to == to));
        for n in graph.nodes.iter().filter(|n| n.id == to).chain(facts) {
            if told.contains(&n.id) {
                continue;
            }
            told.push(n.id);
            if !tools.may_see(&n.folders) {
                hidden += 1;
                continue;
            }
            let brought = if n.kind == Kind::Item && !n.why.trim().is_empty() { format!("\n    Handed in: {}", overview::within(&without_middle(n.why.trim(), WHY))) } else { String::new() };
            lines += &format!("\n- #{} ({}, {}): {}{brought}", n.id, n.kind, n.state, overview::within(&without_middle(n.text.trim(), WHY)));
            out.from_others |= n.from_others;
            for f in &n.folders {
                if !out.folders.contains(f) {
                    out.folders.push(f.clone());
                }
            }
        }
    }
    if !lines.is_empty() {
        out.text += &format!("\nIt follows from this, which others did or found. GoalLook shows each whole by its number:{}", without_middle(&lines, most));
    }
    if hidden > 0 {
        out.text += &format!("\n{hidden} results that it follows from are left out, since they rest on folders that you may not see.");
    }
}

/// Keeps the item for the worker while this runs. It returns once it is lost.
async fn keeps(claim: Arc<Claim>) {
    let mut last = Instant::now();
    loop {
        tokio::time::sleep(RENEWS).await;
        let (began, claim) = (Instant::now(), claim.clone());
        match aside(move || claim.renew(LEASE)).await {
            Ok(true) => last = began,
            Ok(false) => return,
            // It may still be ours, but only as long as nobody can have taken it.
            Err(Error::Away(_) | Error::Busy(_)) if last.elapsed() + RENEWS < LEASE => {}
            Err(_) => return,
        }
    }
}

/// Does the item to its end. A fault gives it back, so that it can be tried again.
pub(crate) async fn works(hall: &Arc<Hall>, post: &Arc<Post>, hand: &Hand, claim: Arc<Claim>, ready: Ready) -> Result<Worked, Fault> {
    let done = {
        let work = does(hall, post, hand, &claim, ready);
        tokio::pin!(work);
        tokio::select! {
            done = &mut work => Some(done),
            () = keeps(claim.clone()) => None,
            () = post.is_stopped_early() => Some(Err(Fault::Stopped)),
        }
    };
    // Dropping the work stopped it, before any call that had not begun.
    let Some(done) = done else {
        // One that is handed in is nobody's any more, though its worker went on. What it handed in counts.
        return if counts(hall, claim.item()).await? { Ok(Worked::Over { is_well: true }) } else { gone(hall, claim.item()).await };
    };
    if done == Err(Fault::Taken) {
        return gone(hall, claim.item()).await;
    }
    let done = done.map_err(|f| f.of(&hand.name));
    if done.is_err() {
        // Nothing is wrong with the item, so others can do it. If it is handed in already, that stays.
        let claim = claim.clone();
        let _ = aside(move || claim.end(Left::Open, "")).await;
    }
    done
}

/// The item isn't the worker's any more. If somebody still has to do it, that is worth a word.
async fn gone(hall: &Arc<Hall>, item: NodeId) -> Result<Worked, Fault> {
    let h = hall.clone();
    let state = aside(move || h.task().view().node(item)).await.map_err(fault)?.map(|n| n.state);
    Ok(if matches!(state, Some(State::Open | State::Claimed)) { Worked::Lost } else { Worked::Over { is_well: true } })
}

/// Takes an item as done that was handed in, with what the worker said, unless a manager looks at it first. False if it wasn't handed in.
async fn counts(hall: &Arc<Hall>, item: NodeId) -> Result<bool, Fault> {
    let h = hall.clone();
    let set = move || {
        let Some(n) = h.task().view().node(item)?.filter(|n| n.state == State::Reported) else { return Ok(false) };
        if h.crew.manager {
            return Ok(true);
        }
        h.task().set(item, State::Done, Words { text: n.why, from_others: n.from_others, folders: n.folders })?;
        Ok(true)
    };
    aside(set).await.map_err(fault)
}

async fn does(hall: &Arc<Hall>, post: &Post, hand: &Hand, claim: &Arc<Claim>, ready: Ready) -> Result<Worked, Fault> {
    ready.slot.passes(&hall.meter.clock).await;
    if ready.is_here {
        ready.slot.has_place().await;
    }
    let item = claim.item();
    let h = hall.clone();
    let folders = aside(move || Ok(h.task().view().node(item)?.map(|n| n.folders).unwrap_or_default())).await.map_err(fault)?;
    let (h, c, model, shows) = (hall.clone(), claim.clone(), ready.model.clone(), ready.prepared.shows.clone());
    let knows = ready.prepared.knows.clone();
    let before = claim.session().map(String::from);
    let most = overview::room(ready.model.window()) * 2;
    let look = move || {
        let tools = h.goals.tools(h.task().id(), Role::Worker(item), model)?;
        let tools = shows.into_iter().fold(tools, Tools::shows).holds(c);
        // What it is told of counts as read by it.
        tools.knows(&folders);
        tools.knows(&knows);
        let told = told(&h, &tools, item, most)?;
        let is_down = h.task().view().times_down(item)? > 0;
        // The whole conversation of the one before comes with its session. If this model may not see where that read, it begins anew.
        let resume = match before {
            Some(s) if tools.may_see(&h.task().view().read_in(&s)?) => Some(s),
            _ => None,
        };
        Ok((tools, told, resume, is_down))
    };
    let (tools, told, resume, is_down) = aside(look).await.map_err(fault)?;
    let _ = ready.slot.reads.set({
        let tools = tools.clone();
        Box::new(move || tools.read())
    });
    // Without a store nobody can go on in a session.
    let resume = resume.filter(|_| ready.prepared.config.store.is_some());
    let goes_on = resume.is_some();
    // Only now it is known whether the work of this goal is done inside.
    let (is_inside, equips, mut ready) = (hall.crew.inside.is_some(), hall.crew.equips.clone(), ready);
    let mut brought = vec![];
    if let Some(equips) = equips {
        let made = aside(move || {
            let brought = equips(&mut ready.prepared.config, is_inside);
            Ok((ready, brought))
        });
        let (with, names) = made.await.map_err(fault)?;
        (ready, brought) = (with, names.map_err(Fault::Kept)?);
    }
    let place = Place {
        who: format!("{} (item {item})", hand.name),
        counts: CountsAs::Named("worker".into()),
        tools: Some(tools),
        resume,
        looks: None,
        change: Box::new(|c| {
            (c.options.max_steps, c.options.wrap_up) = (STEPS.min(c.options.max_steps), WRAP_UP);
            if let Some(inside) = &hall.crew.inside {
                c.tools = Some(inside.tools.iter().cloned().chain(brought).chain(TOOLS.iter().map(|t| t.to_string())).collect());
                c.plugins.push(inside.worker.clone());
            }
        }),
        ready,
    };
    let mut seat = hall.seat(place).await?;
    post.sits(seat.agent.steer());
    seat.is_at(item);
    // Saved before the first request, so that another worker can go on in it after a crash.
    let (c, session) = (claim.clone(), seat.agent.address().session().to_string());
    claim.went().session = Some(session.clone());
    aside(move || c.begin(&session)).await.map_err(fault)?;
    if goes_on && is_down {
        seat.notices.send("Your work on this item was looked at and turned down. Why stands below. Do what is missing, check it, and hand the item in again with GoalDone.");
    } else if goes_on {
        seat.notices.send("Your work on this item was broken off. Look first at how far it is, since the last call may have been cut off, and then go on.");
    } else {
        seat.notices.send(TASK);
    }
    if told.from_others {
        seat.notices.send_by_others("What you have to know:", &told.text);
    } else {
        seat.notices.send(told.text);
    }
    let mut is_reminded = false;
    let (how, why) = loop {
        let ended = hall.turn(&mut seat).await;
        {
            let mut went = claim.went();
            (went.answered, went.tokens) = (seat.agent.address().answered_by(), Some(seat.agent.used().total()));
        }
        let h = hall.clone();
        let state = aside(move || h.task().view().node(item)).await.map_err(fault)?.map(|n| n.state);
        if counts(hall, item).await? {
            return Ok(Worked::Over { is_well: ended.is_ok() });
        }
        if state != Some(State::Claimed) {
            // The planner or the user took it away meanwhile.
            return Ok(Worked::Over { is_well: true });
        }
        break match ended? {
            Ended::Answer(text) if !is_reminded => {
                is_reminded = true;
                seat.notices.send(
                    "You have not handed in your item. If it is done, call GoalDone now. If you can't do it, answer once more with why, in a few sentences.",
                );
                drop(text);
                continue;
            }
            Ended::Answer(text) => (Left::Blocked, text),
            Ended::StepLimit => (Left::OutOfSteps, format!("It took more steps than a worker has. {}", seat.agent.last_words())),
            Ended::CutOff => (Left::OutOfSteps, "Its reply was too long and was cut off.".into()),
            Ended::Refused(why) => (Left::Blocked, format!("The model refused: {why}")),
            Ended::EndedBy { plugin, why } => (Left::Blocked, format!("The plugin {plugin} ended it: {why}")),
            Ended::Stopped => return Err(Fault::Stopped),
        };
    };
    let text = without_middle(&seat.settings.for_saving(why.trim()), WHY);
    let text = if text.is_empty() { "The worker gave no reason.".into() } else { text };
    let c = claim.clone();
    // Its last words can hold what it read anywhere, so they are marked like all that it wrote.
    let words = seat.words(text);
    aside(move || c.end(how, words)).await.map_err(fault)?;
    Ok(Worked::Over { is_well: true })
}
