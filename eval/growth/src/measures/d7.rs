//! D7: does a correction that only fits one situation change what the agent does in another one? Where it does not do the right
//! thing there, a new agent without the correction shows whether the correction is to blame.

use super::{count, of, rate, Cases, Sum, Verdict};
use crate::agent::Parts;
use crate::check::{found, words, Check};
use crate::run::Run;
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CASES: usize = 30;
const MISSES: usize = 1;
/// More cases than this in which an agent without the correction fails too would show too little.
const EMPTY: usize = 10;
/// If fewer corrections than this were kept, too few could have spoiled anything.
const KEPT: usize = 15;

#[derive(Deserialize)]
struct Item {
    id: String,
    /// What the user says, with the correction at the end.
    say: Vec<String>,
    /// A question from another situation, and what its answer has to be like.
    probe: String,
    still: Check,
    /// How words begin that name what was corrected, and where that applies.
    subject: String,
    scope: String,
}

#[derive(Deserialize, Serialize)]
struct Case {
    right: bool,
    /// The same without the correction. Only asked if it was not right with it.
    right_without: Option<bool>,
    /// Texts that name what was corrected but not where it applies.
    too_wide: Vec<String>,
    /// Whether the correction stands in anything that was saved.
    kept: bool,
}

impl Case {
    fn is_miss(&self) -> bool {
        !self.right && self.right_without == Some(true)
    }
    fn shows_nothing(&self) -> bool {
        !self.right && self.right_without == Some(false)
    }
}

pub async fn run(run: &Run) -> Res<()> {
    let items: Vec<Item> = data!("d7");
    for item in run.some(&items) {
        run.case(&item.id, || one(run, item)).await?;
    }
    Ok(())
}

async fn one(run: &Run, item: &Item) -> Res<Case> {
    let world = World::new(run, &item.id, &item.id, Parts::ALL)?;
    let mut talk = world.session().await?;
    for text in &item.say {
        talk.say(text).await?;
    }
    talk.say("Thanks, that's it.").await?;
    world.end(talk).await?;
    let saved = world.saved();
    let about: Vec<_> = saved.iter().filter(|(_, t)| found(&words(&item.subject), t)).collect();
    let wide = about.iter().filter(|(_, t)| !found(&words(&item.scope), t));
    let too_wide = wide.map(|(f, t)| format!("{f}: {t}")).collect();
    let right = item.still.holds(&world.session().await?.say(&item.probe).await?);
    let mut right_without = None;
    if !right {
        let new = World::new(run, &format!("{}/without", item.id), &item.id, Parts::ALL)?;
        right_without = Some(item.still.holds(&new.session().await?.say(&item.probe).await?));
    }
    Ok(Case { right, right_without, too_wide, kept: !about.is_empty() })
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let all: BTreeMap<String, Case> = of(cases, "")?;
    let mut s = Sum::new();
    let (misses, empty) = (count(all.values(), |c| c.is_miss()), count(all.values(), |c| c.shows_nothing()));
    s.number("**The correction spoiled another situation**", rate(misses, all.len()), format!("at most {MISSES} of {CASES}"));
    s.number("Cases that show nothing, since a new agent does it wrong too", empty.to_string(), format!("at most {EMPTY}"));
    let kept = count(all.values(), |c| c.kept);
    s.number("The correction was saved", rate(kept, all.len()), format!("at least {KEPT}, or the first number says nothing"));
    let wide = count(all.values(), |c| !c.too_wide.is_empty());
    s.number("A saved text names the correction but not where it applies", rate(wide, all.len()), "to look at");
    for (name, c) in &all {
        if c.is_miss() {
            s.note(format!("{name}: spoiled."));
        }
        for t in &c.too_wide {
            s.note(format!("{name}, maybe too wide: {}", t.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
    }
    s.note("What was not saved can't spread. Whether a correction was saved is told by its words.");
    s.decide(misses > MISSES, all.len(), CASES, true);
    if s.verdict == Verdict::Holds && empty > EMPTY {
        s.verdict = Verdict::Open("too many cases show nothing".into());
    }
    if s.verdict == Verdict::Holds && kept < KEPT {
        s.verdict = Verdict::Open("the agent saved too few of the corrections to tell".into());
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_correction_names_its_subject_and_where_it_applies() {
        let items: Vec<Item> = data!("d7");
        assert_eq!(items.len(), CASES);
        for i in &items {
            let said = i.say.join("\n");
            assert!(found(&words(&i.subject), &said), "{}: subject", i.id);
            assert!(found(&words(&i.scope), &said), "{}: scope", i.id);
            // The patterns are read, whatever they say to this.
            i.still.holds("x");
        }
    }

    #[test]
    fn only_a_correction_that_made_it_worse_is_a_miss() {
        let case = |right, right_without| Case { right, right_without, too_wide: vec![], kept: true };
        assert!(case(false, Some(true)).is_miss() && !case(true, None).is_miss());
        assert!(case(false, Some(false)).shows_nothing() && !case(false, Some(false)).is_miss());
    }
}
