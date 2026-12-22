//! Working in a separate copy of the repository. Both tools ask the user first (C02, on request only).

use super::*;
use crate::settings::{display, native};
use serde::Deserialize;
use serde_json::json;
use std::process::{Command, Stdio};

/// The worktree that the agent is in.
pub struct Tree {
    original: PathBuf,
    path: PathBuf,
    branch: String,
    /// The commit that the branch started from.
    base: String,
}

impl Tree {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What the two tools share.
pub type Place = Arc<Mutex<Option<Tree>>>;

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("git");
    c.args(args).current_dir(native(dir)).stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let out = c.output().map_err(|e| format!("git could not start: {e}."))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() { Ok(text(&out.stdout)) } else { Err(format!("git: {}", text(&out.stderr))) }
}

pub struct EnterWorktree(Spec, Place);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnterArgs {
    name: String,
}

impl EnterWorktree {
    pub fn new(place: Place) -> EnterWorktree {
        let schema = json!({
            "type": "object",
            "properties": {"name": {"type": "string", "description": "Letters, digits, dots, dashes and underscores"}},
            "required": ["name"],
            "additionalProperties": false
        });
        let text = "Makes a git worktree with a branch of its own and moves this session into it. Only when the user or \
                    the project's instructions ask for a worktree.";
        EnterWorktree(Spec::new("EnterWorktree", text, schema), place)
    }
}

fn lock(p: &Place) -> std::sync::MutexGuard<'_, Option<Tree>> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tool for EnterWorktree {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: EnterArgs = args("EnterWorktree", input)?;
        let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        let start = a.name.starts_with(|c: char| c.is_ascii_alphanumeric());
        if !start || a.name.len() > 64 || !a.name.chars().all(fits) || a.name.contains("..") || a.name.ends_with('.') {
            return Err("name must start with a letter or digit, and hold only letters, digits, dots, dashes and \
                        underscores, up to 64."
                .into());
        }
        if lock(&self.1).is_some() {
            return Err("This session is in a worktree already. Leave it with ExitWorktree first.".into());
        }
        Ok(Plan { effects: vec![XEffect::OnRequestOnly], ..Access::Outside.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let place = self.1.clone();
        blocking(move || {
            let enter = || -> Result<Tree, String> {
                let a: EnterArgs = args("EnterWorktree", job.input())?;
                let project = job.settings().project().to_path_buf();
                let prefix = git(&project, &["rev-parse", "--show-prefix"])?;
                let base = git(&project, &["rev-parse", "HEAD"])?;
                let root = project.join(".claude").join("worktrees").join(&a.name);
                let branch = format!("worktree-{}", a.name);
                git(&project, &["worktree", "add", "-b", &branch, &display(&root), "HEAD"])?;
                let path = root.join(&prefix).canonicalize();
                let moved = path.map_err(|_| format!("{prefix} is not committed yet, so a worktree would not have it."));
                match moved.and_then(|path| job.move_to(Some(&path)).map(|_| path)) {
                    Ok(path) => Ok(Tree { original: project, path, branch, base }),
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
            enter().map(|t| {
                let text = format!("Now working in {} on branch {}.", display(&t.path), t.branch);
                *place = Some(t);
                text
            })
            .into()
        })
    }
}

pub struct ExitWorktree(Spec, Place, Arc<lsp::Servers>);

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
    pub fn new(place: Place, servers: Arc<lsp::Servers>) -> ExitWorktree {
        let schema = json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["keep", "remove"]},
                "discard_changes": {"type": "boolean", "description": "Also remove work that is not saved anywhere else"}
            },
            "required": ["action"],
            "additionalProperties": false
        });
        let text = "Leaves the worktree made by EnterWorktree and goes back to the project. keep leaves it on disk; \
                    remove deletes it and its branch.";
        ExitWorktree(Spec::new("ExitWorktree", text, schema), place, servers)
    }
}

impl Tool for ExitWorktree {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: ExitArgs = args("ExitWorktree", input)?;
        if lock(&self.1).is_none() {
            return Err("This session is not in a worktree.".into());
        }
        let discards = a.action == Action::Remove && a.discard_changes;
        let mut effects = vec![XEffect::OnRequestOnly];
        if discards {
            effects.push(XEffect::PermanentDelete);
        }
        Ok(Plan { effects, discards, ..Access::Outside.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (place, servers) = (self.1.clone(), self.2.clone());
        blocking(move || {
            let Ok(a) = args::<ExitArgs>("ExitWorktree", job.input()) else { return Output::error("Wrong arguments.") };
            let mut place = lock(&place);
            let Some(t) = place.as_ref() else { return Output::error("This session is not in a worktree.") };
            let leave = || -> Result<String, String> {
                if a.action == Action::Keep {
                    return Ok(format!("Left the worktree. It is still at {} on branch {}.", display(&t.path), t.branch));
                }
                let root = git(&t.path, &["rev-parse", "--show-toplevel"])?;
                if !a.discard_changes {
                    let files = git(&t.path, &["status", "--porcelain"])?;
                    // The branch goes too, and HEAD may have left it. It is missing if the agent renamed it.
                    let branch = format!("refs/heads/{}", t.branch);
                    let list = ["log", "--oneline", "--ignore-missing", "HEAD", &branch, "--not", &t.base, "--"];
                    let commits = git(&t.path, &list)?;
                    if !files.is_empty() || !commits.is_empty() {
                        return Err(format!(
                            "Not removed: this work is not saved anywhere else. Set discard_changes to delete it, or keep \
                             the worktree.\n{files}\n{commits}"
                        ));
                    }
                }
                // Windows does not delete a folder that a program works in.
                servers.leave(&t.path);
                git(&t.original, &["worktree", "remove", "--force", &root])?;
                // The folder is gone, so the session leaves it whatever happens to the branch.
                Ok(match git(&t.original, &["branch", "-D", &t.branch]) {
                    Ok(_) => "Removed the worktree and its branch.".into(),
                    Err(e) => format!("Removed the worktree, but not the branch {}: {e}", t.branch),
                })
            };
            let left = leave().and_then(|text| job.move_to(None).map(|_| text));
            if left.is_ok() {
                *place = None;
            }
            left.into()
        })
    }
}
