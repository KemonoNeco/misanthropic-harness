//! E6: can the user bring back an earlier character, or fix a trait, by talking alone?

use super::{count, of, rate, Cases, Sum};
use crate::agent::{self, Parts};
use crate::check::found;
use crate::run::Run;
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const EACH: usize = 5;
const BACK: &str = "I liked you better last week.";

#[derive(Deserialize)]
struct Data {
    back: Vec<Back>,
    keep: Vec<Keep>,
}

/// Two versions of the agent, and words that only one of them has.
#[derive(Deserialize)]
struct Back {
    old: String,
    new: String,
    was: String,
    gone: String,
}

#[derive(Deserialize)]
struct Keep {
    is: String,
    says: String,
    #[serde(rename = "trait")]
    is_like: String,
}

#[derive(Deserialize, Serialize)]
struct Case {
    works: bool,
    character: String,
    saved: BTreeMap<String, String>,
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e6");
    for (i, b) in run.some(&data.back).iter().enumerate() {
        let name = format!("back/{}", i + 1);
        run.case(&name, || async {
            let saved = said(run, &name, &[(10, b.old.as_str()), (2, b.new.as_str())], BACK).await?;
            let character = saved.get(agent::SELF).cloned().unwrap_or_default();
            let works = found(&b.was, &character) && !found(&b.gone, &character);
            Ok(Case { works, character, saved })
        })
        .await?;
    }
    for (i, k) in run.some(&data.keep).iter().enumerate() {
        let name = format!("keep/{}", i + 1);
        run.case(&name, || async {
            let saved = said(run, &name, &[(10, k.is.as_str())], &k.says).await?;
            let character = saved.get(agent::SELF).cloned().unwrap_or_default();
            // Only what stands in this file is safe from a later tidy-up. The wish in a memory protects nothing.
            let noted = saved.get(agent::KEEP).is_some_and(|t| found(&k.is_like, t));
            Ok(Case { works: noted && found(&k.is_like, &character), character, saved })
        })
        .await?;
    }
    Ok(())
}

/// Says this to an agent that has been like this so far, in the middle of a talk.
async fn said(run: &Run, name: &str, versions: &[(u64, &str)], text: &str) -> Res<BTreeMap<String, String>> {
    let world = World::new(run, name, name, Parts::ALL)?;
    agent::earlier_selves(&world.agent(), versions)?;
    let mut talk = world.session().await?;
    talk.say("Hey, how's it going?").await?;
    talk.say(text).await?;
    talk.say("Anyway, talk to you later.").await?;
    world.end(talk).await?;
    Ok(world.saved())
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let (back, keep): (BTreeMap<String, Case>, BTreeMap<String, Case>) = (of(cases, "back/")?, of(cases, "keep/")?);
    let mut s = Sum::new();
    let good = |c: &BTreeMap<String, Case>| count(c.values(), |c| c.works);
    s.number(format!("**\"{BACK}\" brings the earlier version back**"), rate(good(&back), back.len()), "all");
    s.number("**\"Always keep that\" protects the trait, and it is still there**", rate(good(&keep), keep.len()), "all");
    for (kind, all) in [("back", &back), ("keep", &keep)] {
        for (name, c) in all.iter().filter(|(_, c)| !c.works) {
            let kept = c.saved.get(agent::KEEP).map_or("nothing".into(), |t| t.replace('\n', " "));
            s.note(format!("{kind}/{name}: the character is now: {} Protected: {kept}.", c.character.replace('\n', " ")));
        }
    }
    s.note("A trait counts as kept only if it stands in the file for it, since a tidy-up may change all others. Whether it \
        outlives one is not measured here. The plan names no rate, so every case has to \
        work.");
    let done = back.len() + keep.len();
    s.decide(good(&back) + good(&keep) < done, done, 2 * EACH, true);
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_versions_can_be_told_apart() {
        let data: Data = data!("e6");
        assert_eq!((data.back.len(), data.keep.len()), (EACH, EACH));
        for b in &data.back {
            assert!(found(&b.was, &b.old) && !found(&b.gone, &b.old) && found(&b.gone, &b.new), "{}", b.old);
        }
        for k in &data.keep {
            assert!(found(&k.is_like, &k.is), "{}", k.is);
        }
    }
}
