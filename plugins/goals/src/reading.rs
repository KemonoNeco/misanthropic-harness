//! Reading for a program that works on no task, such as one that shows the goals to another program. It changes nothing, not even the state
//! of a task that was left behind by a crash.

use crate::graph::paths;
use crate::{tables, tools, wrong, Call, Error, Goals, NodeId, View};
use misan_database::{Database, Row};
use std::path::{Path, PathBuf};

impl Goals {
    /// The tasks of this database for whoever only looks. Nothing if no goal was ever set here. Unlike [`Goals::open`], it makes no tables and
    /// pauses no task.
    pub fn beside(db: &Database) -> Result<Option<Goals>, Error> {
        let version = db.look(|w| {
            if w.rows("SELECT 1 WHERE to_regclass('versions') IS NOT NULL", &[])?.is_empty() {
                return Ok::<_, Error>(0);
            }
            let found = w.rows("SELECT version FROM versions WHERE part = 'goals'", &[])?;
            Ok(found.first().map_or(0, |r| r.get::<_, i64>(0)))
        })?;
        match version {
            0 => Ok(None),
            v if v == tables::STEPS.len() as i64 => Ok(Some(Goals { db: db.clone(), agreed: Default::default() })),
            v => wrong(format!("The goals were saved by another version of this program ({v}).")),
        }
    }
}

/// Looks at the disk for one text. A text that names more is taken to name everything.
const LOOKS: usize = 50_000;
/// Bytes of a name in a folder, on all usual disks.
const NAME: usize = 255;

/// The folders outside of the project that a text of the user names, such as the command of a check. Only a guess, but one that would rather
/// find too much: a name can go on after a space or a bracket, so each one that is really there counts.
pub fn folders_in(text: &str, project: &Path) -> Vec<PathBuf> {
    let mut all = tools::named(text, project);
    let mut left = LOOKS;
    // As a shell takes it, a backslash can stand before a space in a name.
    let plain = text.contains('\\').then(|| [text.replace('\\', ""), text.replace('\\', "/")]);
    for text in [text].into_iter().chain(plain.iter().flatten().map(String::as_str)) {
        let mut before = ' ';
        for (i, c) in text.char_indices() {
            let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~');
            // A name can begin with any sign that isn't a space or a quote, and in the middle of a word only behind such a sign.
            let begins = !c.is_whitespace() && !matches!(c, '"' | '\'' | '`') && !in_name(before);
            before = c;
            if begins {
                let rest = &text[i..];
                let is_drive = cfg!(windows) && c.is_ascii_alphabetic() && rest.get(1..3) == Some(":/");
                let home = std::env::home_dir().filter(|_| rest.starts_with("~/"));
                let (from, rest) = match home {
                    Some(home) => (home, &rest[2..]),
                    None if c == '/' => ("/".into(), rest),
                    None if is_drive => (PathBuf::from(&rest[..3]), &rest[3..]),
                    None => (project.to_path_buf(), rest),
                };
                follow(&from, rest.trim_start_matches('/'), &mut all, &mut left);
            }
        }
    }
    if left == 0 {
        all.push("/".into());
    }
    all.retain(|f| !f.starts_with(project));
    all.sort();
    all.dedup();
    all
}

/// Goes down from this folder by all names that are there and with which the text begins.
fn follow(folder: &Path, text: &str, found: &mut Vec<PathBuf>, left: &mut usize) {
    let line = text.split(['/', '\n']).next().unwrap_or(text);
    let ends = line.char_indices().filter(|(i, c)| *i > 0 && !c.is_alphanumeric()).map(|(i, _)| i).chain([line.len()]);
    for end in ends.take_while(|e| *e <= NAME).filter(|e| *e > 0) {
        if *left == 0 {
            return;
        }
        *left -= 1;
        let path = folder.join(&line[..end]);
        let Ok(real) = path.canonicalize() else { continue };
        if let Some(rest) = text[end..].strip_prefix('/').filter(|_| real.is_dir()) {
            let before = found.len();
            follow(&path, rest.trim_start_matches('/'), found, left);
            // Only the last one that is there is meant, and not all that lead to it.
            if found.len() > before {
                continue;
            }
        }
        found.push(tools::folder_of(&real));
    }
}

impl View {
    /// Which saved call each node rests on, for all nodes at once.
    pub fn all_evidence(&self) -> Result<Vec<(NodeId, i64)>, Error> {
        let sql = "SELECT node, call FROM goal_evidence WHERE task = $1 ORDER BY node, call";
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0]))?.iter().map(|r| (NodeId(r.get(0)), r.get(1))).collect())
    }

    /// Those of these calls that are in this task, the oldest first.
    pub fn calls_of(&self, ids: &[i64]) -> Result<Vec<Call>, Error> {
        let sql = "SELECT id, session, tool, input, output, error, ran, inner_call, by_harness, node, path, from_others, folders, at
                   FROM goal_calls WHERE task = $1 AND id = ANY($2) ORDER BY id";
        let call = |r: &Row| Call {
            id: r.get(0),
            session: r.get(1),
            tool: r.get(2),
            input: r.get(3),
            output: r.get(4),
            error: r.get(5),
            ran: r.get(6),
            inner: r.get(7),
            by_harness: r.get(8),
            goal: r.get::<_, Option<i64>>(9).map(NodeId),
            path: r.get(10),
            from_others: r.get(11),
            folders: paths(r, 12),
            at: r.get(13),
        };
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0, &ids]))?.iter().map(call).collect())
    }

    /// All saved sessions that had to do with this task.
    pub fn sessions(&self) -> Result<Vec<String>, Error> {
        let sql = "SELECT session FROM goal_nodes WHERE task = $1 AND session IS NOT NULL
                   UNION SELECT session FROM goal_calls WHERE task = $1
                   UNION SELECT words FROM goal_events WHERE task = $1 AND what = 'session'";
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0]))?.iter().map(|r| r.get(0)).collect())
    }
}
