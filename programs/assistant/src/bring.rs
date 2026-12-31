//! Takes over the home that a program had for itself, such as the one for Discord did before all shared one. The old one stays as it is.

use crate::{places, Base, Choices, AGENT};
use misan_harness::place::bring_memories;
use misan_import::Wanted;
use misan_plugin_growth::bring;
use misan_plugin_heartbeat::{Heartbeat, Rhythm};
use std::io;
use std::path::Path;

/// Copies what the assistant knows from `old` to the home of `base`, once: conversations, memories, notes, skills, its character and the open long tasks. All
/// of it is labelled as learned at this service in private, since nobody can say any more where it was. The folders that it comes from count for
/// services as they did there. If it breaks off, the next time goes on with the rest. Says whether there was anything.
pub fn take_over(old: &Path, base: &Base, service: &str, owner: u64, tell: &dyn Fn(&str)) -> io::Result<bool> {
    let home = base.home();
    if !old.is_dir() || same(old, home) {
        return Ok(false);
    }
    let from = old.canonicalize()?;
    if places::change(home, service, owner, |at| at.brought.contains(&from))? {
        return Ok(false);
    }
    tell(&format!("Taking over what the assistant learned in {}, into {}. This is done once.", from.display(), home.display()));
    let there = Base::begin(old, &Wanted::Last, &[], false, tell)?;
    copy(&there, base, service, owner, tell)?;
    Ok(true)
}

pub(crate) fn copy(there: &Base, base: &Base, service: &str, owner: u64, tell: &dyn Fn(&str)) -> io::Result<()> {
    let (home, from, label) = (base.home(), there.home().canonicalize()?, places::before(service));
    // Before anything that could be sent, so that no service gets what it may not see.
    Choices::lists(base)?.takes_over(&Choices::lists(there)?)?;
    let (room, talks) = base.store().take_all(there.store(), &from.to_string_lossy(), &label)?;
    let memories = bring_memories(&from.join("memory"), &home.join("memory"), &label, service)?;
    let agent = |home: &Path| home.join("agents").join(AGENT);
    let learned = bring(&agent(&from), &agent(home), &label, service, crate::now().utc_offset, |n| room.new_number(n)).map_err(io::Error::other)?;
    let beats = |b: &Base| Heartbeat::open(b.shared(), &b.home().join("heartbeat"), Rhythm::default());
    let tasks = beats(base)?.takes_over(&beats(there)?, service).map_err(io::Error::other)?;
    places::change(home, service, owner, |at| at.brought.push(from.clone()))?;
    let left = if learned.left.is_empty() { String::new() } else { format!(" These are there already, so what they were in the old home is only there: {}.", learned.left.join(", ")) };
    tell(&format!(
        "Taken over: {talks} conversations, {memories} memories, {} notes, skills and texts of its character, and {tasks} open long tasks.{left} The old home stays as it was, \
         in {}. Only there are drafts that waited for your yes, tools and MCP servers that it proposed, and rules that you agreed to.",
        learned.files, from.display()
    ));
    Ok(())
}

fn same(a: &Path, b: &Path) -> bool {
    a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With databases as programs have them.
    #[test]
    fn an_old_home_is_taken_over_once() {
        let (old, new) = (misan_testkit::home(), misan_testkit::home());
        let folder = old.path().join("memory/user");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("tea.md"), "Green.").unwrap();
        drop(Base::start(old.path(), None, &[], &|_| ()).unwrap());
        let base = Base::start(new.path(), None, &[], &|_| ()).unwrap();
        let take = |old: &Path| take_over(old, &base, "discord", 5, &|_| ());
        assert!(take(old.path()).unwrap());
        assert_eq!(std::fs::read_to_string(new.path().join("memory/user/tea.md")).unwrap(), "---\nplace: discord:before\n---\nGreen.");
        assert!(!take(old.path()).unwrap() && !take(new.path()).unwrap() && !take(&old.path().join("none")).unwrap());
        // Where those come from that have no list, nobody knows. So they go to no service before the user clears them.
        assert!(!Choices::lists(&base).unwrap().withheld("example.com").unwrap().is_empty());
        assert!(take_over(old.path(), &base, "discord", 6, &|_| ()).is_err());
    }
}
