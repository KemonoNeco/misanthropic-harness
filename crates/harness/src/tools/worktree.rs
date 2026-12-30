//! Working in a separate copy of the repository. Both tools ask the user first (C02, on request only).

use super::*;
use crate::settings::{display, fold, native};
use serde::Deserialize;
use serde_json::json;
use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime};

/// The worktree that the agent is in.
pub struct Tree {
    original: PathBuf,
    /// The folder that git made for it. No other folder is ever removed.
    root: PathBuf,
    made: SystemTime,
    /// The project in it, which is a folder below `root` if the original is one of its repository.
    path: PathBuf,
    branch: String,
    /// EnterWorktree made it. One that was there before is never removed.
    ours: bool,
    /// The commit that the branch started from.
    base: String,
    /// Background tasks that started here have a higher number.
    tasks: u64,
}

/// When git tied this folder to its repository. A worktree that is made in the same place later has another time.
fn made(root: &Path) -> std::io::Result<SystemTime> {
    std::fs::metadata(root.join(".git"))?.modified()
}

impl Tree {
    /// The commit and the branch that git has for this worktree now. `None` if git lists it no longer, if its folder is
    /// gone, or if another worktree has taken its place.
    fn listed(&self) -> Result<Option<(String, Option<String>)>, String> {
        let list = git(&self.original, &["worktree", "list", "--porcelain"])?;
        let here = fold(&format!("worktree {}", display(&self.root)));
        let mut lines = list.lines().skip_while(|l| fold(l) != here).skip(1).take_while(|l| !l.is_empty());
        let commit = lines.next().and_then(|l| l.strip_prefix("HEAD ")).map(String::from);
        let branch = lines.next().and_then(|l| l.strip_prefix("branch refs/heads/")).map(String::from);
        let same = made(&self.root).is_ok_and(|m| m == self.made);
        Ok(commit.filter(|_| same).map(|c| (c, branch)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What the two tools share.
pub type Place = Arc<Mutex<Option<Tree>>>;
/// Saves where the session works now. A turn that was dropped does not save what its call did later.
pub type Keep = Arc<dyn Fn() + Send + Sync>;

/// How long one git command may take. Checking out a large repository takes many minutes.
const LIMIT: Duration = Duration::from_secs(30 * 60);
const STOPPED: &str = "git: it did not end in time and was stopped.";

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_within(dir, args, LIMIT).map(|out| String::from_utf8_lossy(&out).trim().into())
}

/// Stops git with what it started, such as a hook.
fn stop(git: &mut Child) {
    #[cfg(unix)]
    let below = super::shell::descendants(git.id());
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &git.id().to_string()]).stdout(Stdio::null()).stderr(Stdio::null());
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        let _ = c.status();
    }
    let _ = git.kill();
    #[cfg(unix)]
    super::shell::kill_each(&below);
    let _ = git.wait();
}

/// Waits for git itself to end, and no longer than `limit`.
fn wait(git: &mut Child, limit: Duration) -> Result<ExitStatus, String> {
    let (end, mut pause) = (Instant::now() + limit, Duration::from_millis(1));
    loop {
        match git.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < end => std::thread::sleep(pause),
            Ok(None) => {
                stop(git);
                return Err(STOPPED.into());
            }
            Err(e) => return Err(format!("git was lost track of: {e}.")),
        }
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

/// What git wrote, as bytes, since names of files need not be text.
fn git_within(dir: &Path, args: &[impl AsRef<OsStr>], limit: Duration) -> Result<Vec<u8>, String> {
    // Into files, not pipes: a hook can leave a program running, which would hold a pipe open for as long as it likes.
    let file = || tempfile::NamedTempFile::new().and_then(|f| Ok((f.reopen()?, f)));
    let (to_out, out) = file().map_err(|e| format!("git could not start: {e}."))?;
    let (to_err, err) = file().map_err(|e| format!("git could not start: {e}."))?;
    let mut c = Command::new("git");
    // Hooks of the repository run too.
    for name in crate::env::Env::default().left_out(&[]) {
        c.env_remove(name);
    }
    c.args(args).current_dir(native(dir)).stdin(Stdio::null()).stdout(to_out).stderr(to_err);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let mut child = c.spawn().map_err(|e| format!("git could not start: {e}."))?;
    let status = wait(&mut child, limit)?;
    let read = |f: tempfile::NamedTempFile| {
        let mut all = Vec::new();
        f.as_file().read_to_end(&mut all).map(|_| all).map_err(|e| format!("What git wrote can't be read: {e}."))
    };
    if status.success() {
        return read(out);
    }
    Err(format!("git: {}", String::from_utf8_lossy(&read(err)?).trim()))
}

/// A name of a file as git wrote it.
fn file_name(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec());
    #[cfg(not(unix))]
    return String::from_utf8_lossy(bytes).into_owned().into();
}

/// Tracked files that were changed, but marked so that `git status` does not look at them, also in submodules. Files
/// that are not there, as in a sparse checkout, have nothing to lose.
fn overlooked(tree: &Path) -> Result<Vec<String>, String> {
    let list = git_within(tree, &["ls-files", "-v", "--stage", "-z"], LIMIT)?;
    let (mut changed, mut files) = (Vec::new(), Vec::new());
    for entry in list.split(|b| *b == 0) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else { continue };
        let head = String::from_utf8_lossy(&entry[..tab]);
        let [tag, mode, saved, ..] = head.split(' ').collect::<Vec<_>>()[..] else { continue };
        let name = file_name(&entry[tab + 1..]);
        let path = tree.join(&name);
        // A small letter means assume-unchanged, and S or s skip-worktree.
        let marked = tag == "S" || tag.starts_with(|c: char| c.is_ascii_lowercase());
        let shown = || Path::new(&name).display().to_string();
        if mode == "160000" && path.join(".git").exists() {
            changed.extend(overlooked(&path)?.into_iter().map(|f| format!("{}/{f}", shown())));
        }
        let Ok(is) = path.symlink_metadata() else { continue };
        if !marked {
            continue;
        }
        let same = match mode {
            // Where links can't be made, it is a file that holds where it would lead.
            "120000" => {
                let to = match is.is_symlink() {
                    true => std::fs::read_link(&path).map(|p| p.into_os_string().into_encoded_bytes()),
                    false => std::fs::read(&path),
                };
                to.ok() == Some(git_within(tree, &["cat-file", "blob", saved], LIMIT)?)
            }
            // A submodule that was not fetched is an empty folder.
            "160000" => {
                std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none())
                    || git(&path, &["rev-parse", "HEAD"]).is_ok_and(|head| head == saved)
                        && git(&path, &["status", "--porcelain"]).is_ok_and(|s| s.is_empty())
            }
            _ if is.is_file() => {
                files.push((name.clone(), saved.to_string()));
                true
            }
            _ => false,
        };
        if !same {
            changed.push(shown());
        }
    }
    // Some at a time, since a command line can't be long. As it is saved, with its line ends changed, or as it is.
    for some in files.chunks(50) {
        let hashes = |how: &str| {
            let mut args: Vec<&OsStr> = vec!["hash-object".as_ref(), how.as_ref(), "--".as_ref()];
            args.extend(some.iter().map(|(name, _)| name.as_os_str()));
            git_within(tree, &args, LIMIT).map(|out| String::from_utf8_lossy(&out).into_owned())
        };
        let (filtered, plain) = (hashes("--filters")?, hashes("--no-filters")?);
        let found = filtered.lines().zip(plain.lines());
        for ((name, saved), (a, b)) in some.iter().zip(found) {
            if a != saved && b != saved {
                changed.push(Path::new(name).display().to_string());
            }
        }
    }
    Ok(changed)
}

pub struct EnterWorktree(Spec, Place, Arc<jobs::Jobs>, Keep);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnterArgs {
    name: Option<String>,
    path: Option<String>,
}

/// The worktree of this repository at a path, which was there before, with its branch and commit.
fn existing(project: &Path, path: &str) -> Result<(PathBuf, String, String), String> {
    let root = Paths::of(project, [path])?.real()[0].clone();
    let here = fold(&format!("worktree {}", display(&root)));
    let list = git(project, &["worktree", "list", "--porcelain"])?;
    // The first is the repository itself.
    let mut found = list.split("\n\n").skip(1).filter(|w| w.lines().next().is_some_and(|l| fold(l) == here));
    let lines = found.next().ok_or_else(|| format!("{path} is not a worktree of this repository. Make one with name."))?;
    if !root.is_dir() || fold(&display(&root)) == fold(&git(project, &["rev-parse", "--show-toplevel"])?) {
        return Err(format!("{path} is gone, or it is the folder that this session is in."));
    }
    let after = |start: &str| lines.lines().find_map(|l| l.strip_prefix(start)).unwrap_or_default().to_string();
    Ok((root, after("branch refs/heads/"), after("HEAD ")))
}

/// Where the session's project lies in a worktree, with links followed.
fn project_in(root: &Path, prefix: &str) -> Result<PathBuf, String> {
    let missing = |_| format!("{prefix} is not committed yet, so a worktree would not have it.");
    let path = root.join(prefix).canonicalize().map_err(missing)?;
    if !root.canonicalize().is_ok_and(|r| path.starts_with(r)) {
        return Err(format!("{prefix} is a link in that worktree, which leads out of it."));
    }
    Ok(path)
}

/// What the user is asked before the session goes into a worktree that is there.
fn asks(path: &Path) -> String {
    format!("Go into the worktree folder {}. Files in it can then be changed without a question.", display(path))
}

/// Makes a worktree with a new branch. If that fails, only what this call made is removed: git can leave a part behind,
/// for example if a hook fails.
fn add(project: &Path, root: &Path, branch: &str, limit: Duration) -> Result<(), String> {
    let place = display(root);
    let here = fold(&format!("worktree {place}"));
    let listed = |list: &str| {
        let entry = list.split("\n\n").find(|w| w.lines().next().is_some_and(|l| fold(l) == here));
        entry.map(|e| e.lines().any(|l| l.strip_prefix("branch refs/heads/") == Some(branch)))
    };
    // Git may still know a worktree whose folder is away.
    let known = listed(&git(project, &["worktree", "list", "--porcelain"])?).is_some();
    if known || root.symlink_metadata().is_ok() {
        return Err(format!("There is a worktree or folder at {place} already. Take another name, or go into it with path."));
    }
    // Only one of two sessions can make the branch, so whoever did owns all that follows.
    git(project, &["branch", "--no-track", branch, "HEAD"])?;
    git_within(project, &["worktree", "add", &place, branch], limit).map(|_| ()).inspect_err(|e| {
        // Git locks a worktree while it makes it, and if it was stopped, it may not have given it the branch yet.
        let stopped = e == STOPPED;
        let entry = git(project, &["worktree", "list", "--porcelain"]).ok().and_then(|l| listed(&l));
        if entry == Some(true) || (stopped && entry.is_some()) {
            let _ = git(project, &["worktree", "remove", "--force", "--force", &place]);
        }
        if stopped {
            // Only if it is empty.
            let _ = std::fs::remove_dir(root);
        }
        let _ = git(project, &["branch", "-D", branch]);
    })
}

impl EnterWorktree {
    pub fn new(place: Place, jobs: Arc<jobs::Jobs>, keep: Keep) -> EnterWorktree {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Letters, digits, dots, dashes and underscores. Default: made up"},
                "path": {"type": "string", "description": "A worktree of this repository to go into, instead of making one"}
            },
            "additionalProperties": false
        });
        let text = "Makes a git worktree with a branch of its own and moves this session into it. Only when the user or \
                    the project's instructions ask for a worktree.";
        EnterWorktree(Spec::new("EnterWorktree", text, schema), place, jobs, keep)
    }
}

fn lock(p: &Place) -> MutexGuard<'_, Option<Tree>> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The same without waiting, for `plan`, which runs where others wait too. `None` while a call that was left behind
/// still makes or removes a worktree.
pub(crate) fn free(p: &Place) -> Option<MutexGuard<'_, Option<Tree>>> {
    match p.try_lock() {
        Ok(place) => Some(place),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

impl Tool for EnterWorktree {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: EnterArgs = args("EnterWorktree", input)?;
        if a.name.is_some() && a.path.is_some() {
            return Err("Give name or path, not both.".into());
        }
        // If one is being made or removed, `run` waits for that and then says what is so.
        if free(&self.1).is_some_and(|p| p.is_some()) {
            return Err("This session is in a worktree already. Leave it with ExitWorktree first.".into());
        }
        let mut plan = Plan { effects: vec![XEffect::OnRequestOnly], ..Access::Outside.into() };
        if let Some(path) = &a.path {
            let (root, ..) = existing(project, path)?;
            plan.says = Some(asks(&project_in(&root, &git(project, &["rev-parse", "--show-prefix"])?)?));
        }
        let Some(name) = a.name else { return Ok(plan) };
        let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        let start = name.starts_with(|c: char| c.is_ascii_alphanumeric());
        if !start || name.len() > 64 || !name.chars().all(fits) || name.contains("..") || name.ends_with('.') {
            return Err("name must start with a letter or digit, and hold only letters, digits, dots, dashes and \
                        underscores, up to 64."
                .into());
        }
        Ok(plan)
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (place, jobs, keep) = (self.1.clone(), self.2.clone(), self.3.clone());
        blocking(move || {
            let enter = || -> Result<Tree, String> {
                let a: EnterArgs = args("EnterWorktree", job.input())?;
                let project = job.settings().project().to_path_buf();
                let prefix = git(&project, &["rev-parse", "--show-prefix"])?;
                if let Some(path) = &a.path {
                    let (root, branch, base) = existing(&project, path)?;
                    let path = project_in(&root, &prefix)?;
                    if job.says() != Some(asks(&path).as_str()) {
                        return Err("The path came to lead somewhere else before this was allowed. Look where it leads now.".into());
                    }
                    let made = made(&root).map_err(|e| format!("The worktree can't be read: {e}."))?;
                    job.move_to(Some(&path))?;
                    let tasks = jobs.number();
                    return Ok(Tree { original: project, root, made, path, branch, ours: false, base, tasks });
                }
                let base = git(&project, &["rev-parse", "HEAD"])?;
                let made_up = || {
                    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
                    format!("work-{:x}", time.as_millis())
                };
                let name = a.name.unwrap_or_else(made_up);
                let root = project.join(".claude").join("worktrees").join(&name);
                let branch = format!("worktree-{name}");
                add(&project, &root, &branch, LIMIT)?;
                let moved = || {
                    let path = project_in(&root, &prefix)?;
                    // With links followed, as git lists it.
                    let real = root.canonicalize().and_then(|r| Ok((made(&r)?, r)));
                    let (made, root) = real.map_err(|e| format!("The new worktree can't be read: {e}."))?;
                    job.move_to(Some(&path))?;
                    Ok((root, made, path))
                };
                match moved() {
                    Ok((root, made, path)) => {
                        Ok(Tree { original: project, root, made, path, branch, ours: true, base, tasks: jobs.number() })
                    }
                    Err(e) => {
                        git(&project, &["worktree", "remove", "--force", &display(&root)])?;
                        git(&project, &["branch", "-D", &branch])?;
                        Err(e)
                    }
                }
            };
            // Held from the start, so that a call that comes after a dropped turn waits until this is done.
            let mut place = lock(&place);
            if place.is_some() {
                return Output::error("This session is in a worktree already.");
            }
            let entered = enter().map(|t| {
                let at = if t.branch.is_empty() { format!("at commit {}", t.base) } else { format!("on branch {}", t.branch) };
                let text = format!("Now working in {} {at}.", display(&t.path));
                *place = Some(t);
                text
            });
            drop(place);
            if entered.is_ok() {
                keep();
            }
            entered.into()
        })
    }
}

pub struct ExitWorktree(Spec, Place, Arc<jobs::Jobs>, Arc<lsp::Servers>, Arc<agents::Team>, Keep);

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Keep,
    Remove,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitArgs {
    action: Action,
    #[serde(default)]
    discard_changes: bool,
}

impl ExitWorktree {
    pub fn new(
        place: Place,
        jobs: Arc<jobs::Jobs>,
        servers: Arc<lsp::Servers>,
        team: Arc<agents::Team>,
        keep: Keep,
    ) -> ExitWorktree {
        let schema = json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["keep", "remove"]},
                "discard_changes": {"type": "boolean", "description": "Also remove work that is not saved anywhere else"}
            },
            "required": ["action"],
            "additionalProperties": false
        });
        let text = "Leaves the worktree and goes back to the project. keep leaves it on disk; remove deletes it and \
                    its branch, if EnterWorktree made it.";
        ExitWorktree(Spec::new("ExitWorktree", text, schema), place, jobs, servers, team, keep)
    }
}

impl Tool for ExitWorktree {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: ExitArgs = args("ExitWorktree", input)?;
        let removes = a.action == Action::Remove;
        let Some(place) = free(&self.1) else {
            // The question for a removal names the folder, which is not known yet. Keeping it can wait in `run`.
            if removes {
                return Err("A worktree is still being made or removed. Try again in a moment.".into());
            }
            return Ok(Plan { effects: vec![XEffect::OnRequestOnly], ..Access::Outside.into() });
        };
        let t = place.as_ref().ok_or("This session is not in a worktree.")?;
        if removes && !t.ours {
            return Err(format!(
                "The worktree {} was there before this session went into it, so it is not removed. Leave it with keep.",
                display(&t.root)
            ));
        }
        let discards = removes && a.discard_changes;
        let says = removes.then(|| {
            let work = if discards { "with work that is saved nowhere else" } else { "if its work is saved elsewhere" };
            let (root, branch) = (display(&t.root), &t.branch);
            format!("Delete the worktree {root} and its branch {branch}, {work}. Files that git ignores go too.")
        });
        let mut effects = vec![XEffect::OnRequestOnly];
        if discards {
            effects.push(XEffect::PermanentDelete);
        }
        Ok(Plan { effects, discards, says, ..Access::Outside.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (place, jobs, servers, team) = (self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone());
        let keep = self.5.clone();
        blocking(move || {
            let Ok(a) = args::<ExitArgs>("ExitWorktree", job.input()) else { return Output::error("Wrong arguments.") };
            let mut place = lock(&place);
            let Some(t) = place.as_ref() else { return Output::error("This session is not in a worktree.") };
            let leave = || -> Result<String, String> {
                let root = display(&t.root);
                if a.action == Action::Keep {
                    return Ok(match t.listed() {
                        Ok(Some((_, Some(b)))) => format!("Left the worktree. It is still at {root} on branch {b}."),
                        Ok(Some((c, None))) => format!("Left the worktree. It is still at {root} at commit {c}."),
                        Ok(None) => format!("Left the worktree, which is no longer at {root}."),
                        Err(e) => format!("Left the worktree {root}. {e}"),
                    });
                }
                if !t.ours {
                    return Err("Not removed: this session did not make it.".into());
                }
                let Some((commit, _)) = t.listed()? else {
                    return Ok(format!(
                        "Left the worktree, but removed nothing, since it is no longer at {root}. Its branch {} may \
                         still be there.",
                        t.branch
                    ));
                };
                let tasks = jobs.running().into_iter().filter(|(id, _)| *id > t.tasks);
                let tasks: Vec<_> = tasks.map(|(id, what)| format!("{id} ({what})")).collect();
                if !tasks.is_empty() {
                    return Err(format!(
                        "Not removed: tasks that started in the worktree still run: {}. Stop them with TaskStop, or \
                         keep the worktree.",
                        tasks.join(", ")
                    ));
                }
                // Git would delete them with the folder, and does not count their files as changes if it ignores them.
                let list = git(&t.original, &["worktree", "list", "--porcelain"])?;
                let within = fold(&format!("worktree {root}/"));
                let others = list.lines().filter(|l| fold(l).starts_with(&within)).filter_map(|l| l.split_once(' '));
                let others: Vec<_> = others.map(|(_, p)| p).filter(|p| Path::new(p).exists()).collect();
                if !others.is_empty() {
                    return Err(format!(
                        "Not removed: other worktrees are in it: {}. Remove them first, or keep the worktree.",
                        others.join(", ")
                    ));
                }
                if !a.discard_changes {
                    // Whatever the settings of the repository hide.
                    let all = ["status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=none"];
                    let files = git(&t.root, &all)?;
                    // The branch goes too, and HEAD may have left it. It is missing if the agent renamed it. What other
                    // branches hold stays.
                    let (branch, but) = (format!("refs/heads/{}", t.branch), format!("--exclude={}", t.branch));
                    let work = ["log", "--oneline", "--ignore-missing", &commit, &branch];
                    let saved = ["--not", &but, "--branches", "--remotes", "--tags", &t.base, "--"];
                    let commits = git(&t.original, &[&work[..], &saved].concat())?;
                    let hidden = overlooked(&t.root)?;
                    let hidden: Vec<_> = hidden.iter().map(|f| format!("\n{f} (git was told to overlook it)")).collect();
                    let files = files + &hidden.concat();
                    if !files.is_empty() || !commits.is_empty() {
                        return Err(format!(
                            "Not removed: this work is not saved anywhere else. Set discard_changes to delete it, or keep \
                             the worktree.\n{files}\n{commits}"
                        ));
                    }
                }
                // Windows does not delete a folder that a program works in.
                servers.leave(&t.root);
                let failed = git(&t.original, &["worktree", "remove", "--force", &root]).err();
                if failed.is_some() && t.listed()?.is_some() {
                    return Err(failed.unwrap_or_default());
                }
                team.leave(&t.root);
                // What is left is no worktree any more: git commands in it would act on the project's repository. So
                // the session leaves it, whatever happens to the branch.
                let rest = match t.root.exists() {
                    true => format!(" A part of its folder is still there. {}", failed.unwrap_or_default()),
                    false => String::new(),
                };
                Ok(match git(&t.original, &["branch", "-D", &t.branch]) {
                    Ok(_) => format!("Removed the worktree and its branch.{rest}"),
                    Err(e) => format!("Removed the worktree, but not the branch {}: {e}{rest}", t.branch),
                })
            };
            let left = leave().and_then(|text| job.move_to(None).map(|_| text));
            if left.is_ok() {
                *place = None;
                drop(place);
                keep();
            }
            left.into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [&["init", "-q"][..], &["commit", "-qm", "a", "--allow-empty"]] {
            git(dir.path(), &[&["-c", "user.name=t", "-c", "user.email=t@t"][..], args].concat()).unwrap();
        }
        dir
    }

    #[test]
    fn a_worktree_that_git_takes_too_long_to_make_leaves_nothing_behind() {
        let dir = repository();
        let hook = dir.path().join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nsleep 120\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let root = dir.path().canonicalize().unwrap().join(".claude/worktrees/t");
        let e = add(dir.path(), &root, "worktree-t", Duration::from_secs(5)).unwrap_err();
        assert!(e.contains("did not end in time"), "{e}");
        assert!(!root.exists());
        assert_eq!(git(dir.path(), &["branch", "--list", "worktree-*"]).unwrap(), "");
        assert_eq!(git(dir.path(), &["worktree", "list"]).unwrap().lines().count(), 1);
    }
}
