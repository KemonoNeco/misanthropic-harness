//! Finds what an agent may have written among the files that a command names, to warn the user before they type a password.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How many are named. The user has to read them.
const MOST: usize = 20;
/// The words that are looked at.
const WORDS: usize = 2_000;

/// Files and folders that these commands name and that an agent may have written: those in the project, and those that changed since the
/// session began. The harness only knows of what its tools for files wrote, but a command can write one too, or move it. A name with a
/// pattern counts as its folder.
pub fn may_run(commands: &[String], folder: &Path, project: &Path, since: SystemTime) -> Vec<PathBuf> {
    let text = commands.join("\n");
    let breaks = |c: char| c.is_whitespace() || "'\"`;|&<>(){}=,:\\".contains(c);
    let words: Vec<&str> = text.split(breaks).filter(|w| !w.is_empty() && !w.starts_with('-')).take(WORDS).collect();
    // The folder now can be another than that of what runs, since one can have gone elsewhere in it.
    let mut bases = vec![folder.to_path_buf(), project.to_path_buf()];
    for w in &words {
        let to = folder.join(w);
        if bases.len() < 10 && to.is_dir() {
            bases.push(to);
        }
    }
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
    let project = real(project);
    let mut found: Vec<PathBuf> = vec![];
    for w in words {
        let is_pattern = |part: &str| part.contains(['*', '?', '[', '$']);
        // Up to the part with the pattern.
        let known = w.split('/').take_while(|part| !is_pattern(part)).collect::<Vec<_>>().join("/");
        let name = if is_pattern(w) && known.is_empty() { if w.starts_with('/') { "/" } else { "." } } else { &known };
        // Such as a module for Python.
        let ways = [name.to_string(), format!("{name}.py"), format!("{name}.sh"), format!("{name}.js")];
        for path in bases.iter().flat_map(|b| ways.iter().map(|w| b.join(w))) {
            let Ok(of) = path.metadata() else { continue };
            let path = real(&path);
            // The folder that one works in says nothing by itself, only what is in it does.
            let is_place = !is_pattern(w) && project.starts_with(&path);
            let changed = of.modified().is_ok_and(|m| m >= since);
            let is_own = path.starts_with(&project) || !of.is_dir() && changed;
            if !is_place && is_own && path.is_absolute() && !path.starts_with("/dev") && !found.contains(&path) {
                found.push(path);
            }
        }
        if found.len() >= MOST {
            break;
        }
    }
    found
}
