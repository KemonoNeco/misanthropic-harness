//! Takes over what an agent of this name learned in another home, such as one that a program had for itself before all shared one.

use crate::learned::{By, Learned, Why, SELF};
use crate::review::{Reviewed, STATE};
use misan_harness::place::BEFORE;
use std::io;
use std::path::Path;

/// What came of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Brought {
    pub files: usize,
    /// Those that are only in the other home, since this one has its own.
    pub left: Vec<String>,
}

fn texts(at: &Path, before: &str, all: &mut Vec<String>) -> io::Result<()> {
    let list = match std::fs::read_dir(at) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        list => list?,
    };
    for e in list {
        let e = e?;
        let Ok(name) = e.file_name().into_string() else { continue };
        let kind = e.file_type()?;
        // What a link leads to is no part of the home.
        if kind.is_dir() {
            texts(&e.path(), &format!("{before}{name}/"), all)?;
        } else if kind.is_file() && name.ends_with(".md") {
            all.push(format!("{before}{name}"));
        }
    }
    Ok(())
}

/// The name of a note or skill beside one that is there.
fn beside(file: &str, ending: &str) -> Option<(String, String)> {
    let (folder, rest) = ["learned/notes/", "learned/skills/"].iter().find_map(|f| Some((f, file.strip_prefix(f)?)))?;
    let (name, end) = rest.split_once(['/', '.']).map(|(n, _)| (n, &rest[n.len()..]))?;
    let short: String = name.chars().take(59 - ending.len().min(40)).collect();
    let new = format!("{}-{ending}", short.trim_end_matches('-'));
    Some((format!("{folder}{new}{end}"), new))
}

/// Copies the character, the notes and the skills of `from` to `to`, two folders of the same agent. What has no label gets this one. A note or skill of a
/// name that is there comes under another, with this ending. All else that is there stays, and so does the other folder. `number` gives the numbers that
/// events of its conversations have now, so that what was gone over there isn't gone over again.
pub fn bring(from: &Path, to: &Path, label: &str, ending: &str, utc_offset: i32, number: impl Fn(i64) -> i64) -> Result<Brought, String> {
    let (old, new) = (Learned::new(from, utc_offset), Learned::new(to, utc_offset));
    let mut all = vec![];
    texts(from, "", &mut all).map_err(|e| format!("{} can't be read: {e}.", from.display()))?;
    all.sort();
    let places = old.places();
    let mut done = Brought::default();
    for file in all {
        let Some(mut text) = old.read(&file).filter(|t| !t.trim().is_empty()) else { continue };
        let labels = places.of(&file, Some(&text)).into_iter().map(|l| if l == BEFORE { label.to_string() } else { l }).collect();
        let mut at = file.clone();
        if new.read(&file).is_some_and(|t| t == text) {
            continue;
        }
        if new.path(&file).symlink_metadata().is_ok() {
            let Some((other, name)) = beside(&file, ending) else {
                done.left.push(file);
                continue;
            };
            text = text.lines().map(|l| if l.starts_with("name:") && file.ends_with("/SKILL.md") { format!("name: {name}") } else { l.into() }).collect::<Vec<_>>().join("\n") + "\n";
            // At an earlier try, or it is another one of that name.
            if new.path(&other).symlink_metadata().is_ok() {
                if new.read(&other).as_deref() != Some(&text) {
                    done.left.push(file);
                }
                continue;
            }
            at = other;
        }
        let why = Why {
            by: if old.is_the_users(&file) { By::User } else { By::Talk },
            reason: format!("Brought over from {}.", if file == SELF { "where this character grew" } else { "where it was learned" }),
            evidence: String::new(),
            session: String::new(),
            others: old.had_others(&[file]),
            batch: Some(format!("brought-{ending}")),
            draft: None,
            places: Some(labels),
            model: None,
        };
        new.change(vec![(at, Some(text))], &why)?;
        done.files += 1;
    }
    let before: Reviewed = old.kept(STATE);
    if before.began > 0 {
        new.keep(STATE, |now: &mut Reviewed| {
            // Else what was said here before anything was gone over would be due too.
            if now.began == 0 {
                now.began = before.began;
            }
            before.seen.into_iter().for_each(|(id, (last, at))| _ = now.seen.entry(id).or_insert((number(last), at)));
        })?;
    }
    Ok(done)
}
