//! Files and folders that nobody may change while the task is worked on, such as the tests that it is checked with.
//!
//! The guard refuses Edit and Write there. A command could change them all the same, so their checksums are compared before and
//! after each check. What looks like a test and isn't frozen is only told to the user.

use crate::calls::changed;
use crate::forbids::{differences, place, sum_and_mode, sum_of, sums, sums_and_links, FILES, TOO_MANY, UNREAD};
use crate::{lock_graph, note, wrong, Error, Task, View};
use misan_database::Work;
use misan_harness::plugin::{Look, Registry};
use misan_harness::settings::{display, Settings};
use misan_harness::tools::{search, Access, Paths};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The most tests that are watched without being frozen.
const WATCHED: usize = 20_000;
const NOT_ALL: &str = "There are too many files, so not all that look like tests were compared";

/// The checksums as they are kept: what is frozen, the file from there, and its checksum. The first is empty for a test that is
/// only watched, which then counts from the project folder.
#[derive(Default)]
pub(crate) struct Sums {
    roots: Vec<String>,
    paths: Vec<String>,
    sums: Vec<String>,
    /// What the user should know of what they froze, a line for each.
    notes: Vec<String>,
}

/// Stands in place of a checksum for a link to a folder in which all of the frozen one lies. Following it would freeze the work too.
const AROUND: &str = "a folder around it";

/// The checksums of what is frozen, with those of the files that links in it lead to: a link to a test stays the same when somebody
/// changes the test. These have the link in their name, then two slashes, which no name of a file has, and where it leads.
fn below(project: &Path, root: &Path) -> BTreeMap<String, String> {
    let (mut all, mut links) = sums_and_links(root);
    // A folder is looked at once, however many links lead there and in circles.
    let mut seen: Vec<PathBuf> = if root.is_symlink() { vec![] } else { root.canonicalize().into_iter().collect() };
    let home = root.canonicalize().unwrap_or_default();
    links.sort();
    let mut left = std::collections::VecDeque::from(links);
    while let Some(link) = left.pop_front() {
        // One that leads nowhere is new once it leads somewhere.
        let Some(real) = link.canonicalize().ok().filter(|r| !seen.iter().any(|s| r.starts_with(s))) else { continue };
        let name = crate::clean(&display(link.strip_prefix(root).unwrap_or(&link)));
        if real != home && home.starts_with(&real) {
            all.insert(format!("{name}//{}", crate::calls::name_of(project, &real)), AROUND.into());
            continue;
        }
        let (behind, mut more) = sums_and_links(&real);
        for (path, sum) in behind {
            let at = if path.is_empty() || sum == TOO_MANY { real.clone() } else { real.join(path) };
            all.insert(format!("{name}//{}", crate::calls::name_of(project, &at)), sum);
        }
        if all.len() > FILES {
            all.insert(String::new(), TOO_MANY.into());
            break;
        }
        more.sort();
        left.extend(more);
        seen.push(real);
    }
    all
}

impl Sums {
    fn add(&mut self, root: &str, path: String, sum: String) {
        self.roots.push(root.into());
        self.paths.push(path);
        self.sums.push(sum);
    }

    /// Looks at all that is to be frozen. What can't be compared later is an error now, when the user can still do something
    /// about it.
    pub fn of(project: &Path, frozen: &[PathBuf]) -> Result<Sums, Error> {
        let project = project.canonicalize().unwrap_or_else(|_| project.into());
        let mut all = Sums::default();
        for root in frozen {
            let (name, at) = (display(root), project.join(root));
            if at.symlink_metadata().is_err() {
                // A pattern or a short form of a path would freeze nothing.
                if name == "~" || name.starts_with("~/") {
                    return wrong(format!("There is no {name}. Write the whole path of what is to be frozen."));
                }
                place(&project, &name).map_err(Error::Other)?;
                all.notes.push(in_one_line(&format!("{name} is frozen but isn't there yet. It counts as a change once it is.")));
            }
            for (path, sum) in below(&project, &at) {
                let whole = if path.is_empty() { name.clone() } else { format!("{name}/{}", path.replacen("//", " -> ", 1)) };
                if sum == AROUND {
                    all.notes.push(in_one_line(&format!("{whole} is a folder around what is frozen, so what is in it is not frozen.")));
                }
                match sum.as_str() {
                    UNREAD => return wrong(format!("{whole} can't be frozen, since it can't be read.")),
                    TOO_MANY => return wrong(format!("{name} can't be frozen, since it has too many files.")),
                    _ => all.add(&name, path, sum),
                }
            }
        }
        Ok(all)
    }

    /// Adds the files that look like tests and aren't frozen.
    pub fn watching(mut self, project: &Path, frozen: &[PathBuf]) -> Sums {
        if let Some(tests) = tests(project, frozen) {
            for (path, sum) in tests {
                self.add("", path, sum);
            }
        }
        self
    }

    /// What the user should know of what they froze.
    pub fn say(&self) -> String {
        self.notes.join("\n")
    }

    pub fn insert(&self, w: &mut Work, task: crate::TaskId) -> Result<(), Error> {
        let sql = "INSERT INTO goal_frozen(task, root, path, hash) SELECT $1, * FROM unnest($2::text[], $3::text[], $4::text[])";
        w.run(sql, &[&task.0, &self.roots, &self.paths, &self.sums]).map(|_| ())
    }
}

/// The checksums of the files with `test` or `spec` in their path, by that path. Nothing if there is no such project.
fn tests(project: &Path, frozen: &[PathBuf]) -> Option<BTreeMap<String, String>> {
    let settings = Settings::new(project).ok()?;
    let frozen: Vec<PathBuf> = frozen.iter().map(|f| settings.project().join(f)).collect();
    let listed = search::list(&settings, "**/*").ok()?;
    let looks_so = |p: &PathBuf| {
        let name = display(p.strip_prefix(settings.project()).unwrap_or(p)).to_lowercase();
        (name.contains("test") || name.contains("spec")) && !frozen.iter().any(|f| p.starts_with(f))
    };
    let all: Vec<_> = listed.files.into_iter().filter(looks_so).collect();
    let mut found = BTreeMap::new();
    if listed.cut || all.len() > WATCHED {
        found.insert(String::new(), TOO_MANY.into());
    }
    for path in all.into_iter().take(WATCHED) {
        let name = crate::calls::name_of(settings.project(), &path);
        found.insert(name, sum_and_mode(&path).unwrap_or_else(|_| UNREAD.into()));
    }
    Some(found)
}

/// A name in one line, since a file can have a line break in it.
pub(crate) fn in_one_line(text: &str) -> String {
    let sign = |c: char| char::from_u32(0x2400 + c as u32).filter(|_| c < ' ').unwrap_or('\u{fffd}');
    text.chars().map(|c| if c.is_control() { sign(c) } else { c }).collect()
}

/// Refuses Edit and Write there, in the words of the user's own rules and for whatever way leads there.
pub(crate) fn register(project: &Path, frozen: &[PathBuf], to: &mut Registry) {
    for f in frozen {
        // The rule after this holds one that these words can't.
        if let Ok((_, rule)) = place(project, &display(f)) {
            to.deny(&rule);
        }
    }
    let (project, frozen) = (project.to_path_buf(), frozen.to_vec());
    to.rule(move |look: &Look| {
        let (Access::Change(files) | Access::Within(files)) = look.access else { return None };
        let hit = frozen.iter().find(|f| {
            // Where it lies and where it leads now.
            let real = Paths::of(&project, [display(f).as_str()]).map(|p| p.real().to_vec()).unwrap_or_default();
            let is_below = |file: &PathBuf| file.starts_with(project.join(f)) || real.iter().any(|r| file.starts_with(r));
            files.real().iter().any(is_below)
        })?;
        Some(format!("the user froze {} for this task, so nobody may change it", display(hit)))
    });
}

impl View {
    /// One checksum of all that is frozen, and the number of the last time that the user froze it anew.
    pub(crate) fn frozen_sum(&self) -> Result<(String, i64), Error> {
        let sql = "SELECT root, path, hash FROM goal_frozen WHERE task = $1 AND root <> '' ORDER BY root COLLATE \"C\", path COLLATE \"C\"";
        let last = "SELECT coalesce(max(id), 0) FROM goal_events WHERE task = $1 AND what = 'frozen'";
        let (roots, rows, froze) = self.db().look(|w| {
            let roots: Vec<String> = w.rows("SELECT frozen FROM goal_tasks WHERE id = $1", &[&self.id().0])?[0].get(0);
            Ok::<_, Error>((roots, w.rows(sql, &[&self.id().0])?, w.rows(last, &[&self.id().0])?[0].get(0)))
        })?;
        let rows = rows.iter().flat_map(|r| (0..3).map(|i| r.get::<_, String>(i)));
        Ok((sum_of(&roots.into_iter().chain(rows).collect::<Vec<_>>().join("\n")), froze))
    }

    /// The checksums that were kept, by what was frozen.
    fn kept(&self) -> Result<BTreeMap<String, BTreeMap<String, String>>, Error> {
        let rows = self.db().look(|w| w.rows("SELECT root, path, hash FROM goal_frozen WHERE task = $1", &[&self.id().0]))?;
        let mut all = BTreeMap::<String, BTreeMap<_, _>>::new();
        for r in rows {
            all.entry(r.get(0)).or_default().insert(r.get(1), r.get(2));
        }
        Ok(all)
    }

    /// What is different among the frozen files since they were frozen, a line for each. What can't be read counts, too. It reads
    /// all of them.
    pub fn changed_frozen(&self) -> Result<Vec<String>, Error> {
        let (info, kept, none) = (self.info()?, self.kept()?, BTreeMap::new());
        let project = PathBuf::from(&info.project);
        let project = project.canonicalize().unwrap_or(project);
        let mut told = Vec::<String>::new();
        for root in &info.frozen {
            let (name, at) = (display(root), project.join(root));
            let lines = differences(&name, &at, Some(kept.get(&name).unwrap_or(&none)), &below(&project, &at));
            for line in lines.iter().map(|l| in_one_line(l)) {
                // One can lie within another.
                if !told.contains(&line) {
                    told.push(line);
                }
            }
        }
        Ok(told)
    }

    /// The files that look like tests and are different since the task was set, but aren't frozen, a line for each. For the user,
    /// since an agent could have made them easier. It says so if not all could be compared.
    pub fn changed_tests(&self) -> Result<Vec<String>, Error> {
        let (info, mut kept) = (self.info()?, self.kept()?);
        let old = kept.remove("").unwrap_or_default();
        let project = PathBuf::from(&info.project);
        let Some(mut now) = tests(&project, &info.frozen) else {
            return Ok(if old.is_empty() { vec![] } else { vec![format!("The project folder {} can't be looked at", info.project)] });
        };
        // An agent can hide a file from the search, such as with a .gitignore.
        for name in old.keys().filter(|n| !n.is_empty()) {
            if let Some(sum) = sums(&project.join(name)).remove("").filter(|_| !now.contains_key(name)) {
                now.insert(name.clone(), sum);
            }
        }
        // Those that can't be told to have been there are new only if all were looked at then.
        if old.contains_key("") {
            now.retain(|name, _| old.contains_key(name));
        }
        let is_cut = old.contains_key("") || now.contains_key("");
        let told = differences(".", &project, Some(&old), &now);
        let told = told.iter().filter(|l| !l.starts_with(". has more")).map(|l| in_one_line(l));
        Ok(is_cut.then(|| NOT_ALL.into()).into_iter().chain(told).collect())
    }
}

impl Task {
    /// The user changed what is frozen, and it holds as it is now. Programs call it for them, and no tool of a model may lead here.
    pub fn freeze(&self) -> Result<(), Error> {
        let info = self.view().info()?;
        let now = Sums::of(Path::new(&info.project), &info.frozen)?;
        self.once(|w| {
            lock_graph(w, self.id())?;
            w.run("DELETE FROM goal_frozen WHERE task = $1 AND root <> ''", &[&self.id().0])?;
            now.insert(w, self.id())?;
            note(w, self.id(), self.who(), "frozen", None, &now.say())?;
            changed(w, self, "The user froze the files anew.")
        })
    }
}
