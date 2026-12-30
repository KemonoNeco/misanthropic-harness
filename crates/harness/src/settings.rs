//! The user's own rules, and which files need care.

use crate::effects::{self, Changes, How, Looked, Written};
use crate::env::Env;
use crate::reads::{sure_part, whole_folders, Runs};
use crate::secrets::without_keys;
use crate::tools::mcp::ADDED;
use crate::tools::mcp_add::MCP_ADD;
use crate::tools::Access;
use globset::{Candidate, GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use std::cell::LazyCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Component, Path, PathBuf};
use misan_gate::XEffect;
use std::rc::Rc;
use std::sync::{Arc, PoisonError, RwLock};

/// A rule such as `Bash`, `Bash(git status *)`, `Read(secret/**)`, `Edit(docs/**)`, `WebFetch(domain:example.com)`,
/// `computer(left_click)` or `mcp__server__*`. `Read` also covers Glob, Grep, LSP and Skill. `Edit` also covers Write and
/// NotebookEdit. `Bash` also covers Monitor. `mcp__server` stands for all of its tools.
///
/// An MCP server that the agent proposed has a name that the agent picked. So a rule only lets its tools run if it also names the
/// exact program with its arguments, or the address: `mcp__added-name(/usr/bin/thing --flag)`, as [`Server::exactly`] writes it.
/// To ask or to deny, the name is enough.
///
/// [`Server::exactly`]: crate::tools::mcp::Server::exactly
///
/// A path counts from the project folder, from the home folder after `~/`, or is a full path. On Unix a full path
/// starts with two slashes, such as `//etc/x`, since `/x` counts from the project. A name without a slash counts in
/// every folder of the project, but not outside it. A folder stands for everything in it.
#[derive(Clone, Debug)]
struct Rule {
    text: String,
    tool: GlobMatcher,
    name: String,
    /// It asks or denies, so in doubt it holds.
    strict: bool,
    pattern: Option<GlobSet>,
    /// The same for texts in lower case, for commands and for the files that they name.
    loose: GlobSet,
    /// The folder that a pattern for paths starts from, before anything that can vary.
    fixed: PathBuf,
    /// The same, and where links lead it. A pattern for paths only fits below one of them.
    roots: Vec<PathBuf>,
    /// A folder in which this rule does not count.
    not_in: Option<PathBuf>,
}

/// Files or folders that a call names. Rules look at both ways to write each one, since a link can make them differ.
#[derive(Clone, Debug, Default)]
pub struct Paths {
    /// Links followed, `..` removed, letter case as on disk. This is what tools use.
    real: Vec<PathBuf>,
    /// As the call named them, as full paths.
    named: Vec<PathBuf>,
    /// The same as the call wrote them.
    texts: Vec<String>,
}

impl Paths {
    pub fn of<'a>(project: &Path, texts: impl IntoIterator<Item = &'a str>) -> Result<Paths, String> {
        let mut all = Paths::default();
        for t in texts {
            let (real, named) = resolve(project, t)?;
            all.real.push(real);
            all.named.push(named);
            all.texts.push(t.into());
        }
        Ok(all)
    }

    /// The project folder itself.
    pub fn project(project: &Path) -> Paths {
        Paths { real: vec![project.into()], named: vec![project.into()], texts: vec![] }
    }

    pub fn real(&self) -> &[PathBuf] {
        &self.real
    }

    /// Whether each path still leads where it led when this was made.
    pub fn still_lead_there(&self) -> bool {
        self.real.iter().zip(&self.named).all(|(real, named)| follow(named).is_ok_and(|now| now == *real))
    }

    /// Every way in which a text is likely to name them: in full, from the project, and as the call wrote them.
    pub fn spellings(&self, project: &Path) -> Vec<String> {
        let below = self.both().filter_map(|p| p.strip_prefix(project).ok());
        self.both().map(PathBuf::as_path).chain(below).map(display).chain(self.texts.iter().cloned()).collect()
    }

    fn both(&self) -> impl Iterator<Item = &PathBuf> {
        self.real.iter().chain(&self.named)
    }
}

/// How the shell or program that gets the names in a command takes them.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Taken {
    /// A `*` also stands for names that begin with a dot, as in PowerShell.
    pub dots: bool,
    /// `**` stands for folders at any depth, as in zsh, and in Bash with `globstar`.
    pub deep: bool,
    /// They count in any letter case, though the system minds it. On Windows they do so anyway.
    pub any_case: bool,
    /// Those with a wildcard do, as an option of the shell can say too.
    pub loose: bool,
    /// PowerShell may read them, for which `[!a]` fits `!` and `a`.
    pub powershell: bool,
    /// A command is looked at twice, each time with limits of its own. The second look also finds what the first leaves out, such
    /// as what [`more_in`] tells of. That could use up the limits before the word with the closed file comes.
    pub again: bool,
}

impl Taken {
    /// For the first look. `powershell` says that this is the shell.
    pub(crate) fn first(command: &str, powershell: bool) -> Taken {
        let deep = command.contains("globstar") || command.contains("zsh");
        Taken { dots: powershell || command.contains("dotglob"), deep, powershell, ..Taken::default() }
    }

    /// For the second look.
    pub(crate) fn again(command: &str, powershell: bool) -> Taken {
        let powershell = powershell || effects::has_powershell(command);
        let any_case = !cfg!(windows) && effects::like_windows(command);
        // As zsh reads the names of its options.
        let options = command.to_lowercase().replace('_', "");
        Taken {
            dots: powershell || effects::mentions(command, &["dotglob"]),
            deep: effects::mentions(command, &["globstar", "zsh"]),
            any_case,
            loose: any_case || (!cfg!(windows) && effects::mentions(&options, &["caseglob", "nocasematch"])),
            powershell,
            again: true,
        }
    }
}

/// Whether the second look finds more in this word than the first, though it takes names in the same way.
pub(crate) fn more_in(word: &str) -> bool {
    let in_folder = word.starts_with('~') && !is_whole(word, true);
    let left_out = word.contains("..") || (cfg!(windows) && (word.contains("[!") || word.contains("[^")));
    in_folder || (has_wildcard(word) && left_out)
}

/// What a call acts on, for matching rules.
pub enum Subject<'a> {
    Paths(&'a Paths),
    Command(&'a str),
    /// The host of a web address.
    Host(&'a str),
    /// An MCP server that the agent proposed, with all that says which one it is.
    Server(&'a str),
    Nothing,
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Deny,
    Ask,
    Allow,
    /// No rule says anything about this call.
    #[default]
    Unset,
}

#[derive(Clone, Debug)]
pub struct Settings {
    project: PathBuf,
    home: Option<PathBuf>,
    allow: Vec<Rule>,
    ask: Vec<Rule>,
    deny: Vec<Rule>,
    /// Which keys the programs that the harness starts may have.
    pub(crate) env: Env,
    /// Files and folders that say what the agent may do, and those with standing instructions for it.
    guarding: Vec<PathBuf>,
    standing: Vec<PathBuf>,
    /// Settings of programs that the user starts beside the harness, see `close`.
    closing: Vec<PathBuf>,
    /// What no search or script looks into, see `hide`.
    hiding: Vec<PathBuf>,
    folders: Granted,
    /// Rules that the user agreed to while the session runs. Copies share them.
    added: Arc<RwLock<Vec<Rule>>>,
    /// Files with keys are refused instead of asked about, apart from these.
    no_keys: Option<Vec<PathBuf>>,
    /// Folders that nobody may read, see [`Settings::lock_away`].
    locked_away: Vec<PathBuf>,
}

/// Folders besides the project in which files may be changed as in the project. The user grants them, never an agent. Copies
/// share them, so what is added or taken back counts for all agents of a session at once.
#[derive(Clone, Default, Debug)]
pub struct Granted {
    folders: Arc<RwLock<Vec<PathBuf>>>,
    /// What plugins guard. Known only once all are there, while some look at the settings before.
    never: Arc<RwLock<Vec<PathBuf>>>,
}

impl Granted {
    /// Take the folder from [`Settings::may_grant`].
    pub fn add(&self, folder: PathBuf) {
        let mut all = self.folders.write().unwrap_or_else(PoisonError::into_inner);
        if !all.contains(&folder) {
            all.push(folder);
        }
    }

    /// Whether it was one of them.
    pub fn remove(&self, folder: &Path) -> bool {
        let mut all = self.folders.write().unwrap_or_else(PoisonError::into_inner);
        let before = all.len();
        all.retain(|f| fold(&display(f)) != fold(&display(folder)));
        all.len() < before
    }

    pub fn all(&self) -> Vec<PathBuf> {
        self.folders.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// These can't be granted any more, nor a folder that holds one. Those that were are taken back.
    pub(crate) fn never(&self, paths: &[PathBuf]) {
        self.never.write().unwrap_or_else(PoisonError::into_inner).extend(paths.iter().map(|p| end_of(p)));
        self.folders.write().unwrap_or_else(PoisonError::into_inner).retain(|f| !self.is_never(f));
    }

    fn is_never(&self, folder: &Path) -> bool {
        let plain = |p: &Path| PathBuf::from(fold(&display(p)));
        let folder = plain(folder);
        self.never.read().unwrap_or_else(PoisonError::into_inner).iter().map(|p| plain(p)).any(|p| p.starts_with(&folder) || folder.starts_with(&p))
    }

    fn holds(&self, path: &Path) -> bool {
        self.folders.read().unwrap_or_else(PoisonError::into_inner).iter().any(|f| path.starts_with(f))
    }
}

/// What [`Settings::keys_below`] found.
#[derive(Clone, Debug, PartialEq)]
pub enum Below {
    Nothing,
    /// The first file or folder with keys.
    Keys(PathBuf),
    /// Nothing in what was looked at, but that was not all: there is too much, or something can't be read.
    NotAll,
}

/// Folders of the system and of programs, by the variables that say where they are.
const OF_SYSTEM: &[&str] = &["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "APPDATA", "LOCALAPPDATA"];
#[cfg(not(windows))]
const FIXED: &[&str] = &["/bin", "/boot", "/dev", "/etc", "/lib", "/opt", "/proc", "/root", "/sbin", "/sys", "/usr", "/var", "/Library", "/System", "/Applications"];
#[cfg(windows)]
const FIXED: &[&str] = &[];

const PROTECTED: &[&str] = &[
    ".git", ".claude", ".vscode", ".idea", ".husky", ".gitconfig", ".gitmodules", ".bashrc", ".bash_profile",
    ".zshrc", ".zprofile", ".profile", ".ripgreprc", ".mcp.json", ".claude.json",
];

/// Folders whose files run when the user starts Windows or PowerShell.
const STARTS: &[&[&str]] = &[
    &["Documents", "PowerShell"],
    &["Documents", "WindowsPowerShell"],
    &["Start Menu", "Programs", "Startup"],
];

/// Whether a program runs this file without being told to. Documents can be granted as a folder, and has some of them in it.
fn starts_by_itself(path: &Path) -> bool {
    let names: Vec<_> = path.components().filter_map(|c| c.as_os_str().to_str()).collect();
    let is = |a: &[&str], b: &[&str]| a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b));
    names.last().map(|n| n.to_ascii_lowercase()).is_some_and(|n| n == "profile.ps1" || n.ends_with("_profile.ps1")) || STARTS.iter().any(|s| names.windows(s.len()).any(|w| is(w, s)))
}

const SENSITIVE: &[&str] = &[
    ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".azure", ".password-store", ".netrc", "_netrc", ".git-credentials",
    ".npmrc", ".pypirc", ".env", "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "id_ecdsa_sk", "id_ed25519_sk", ".pgpass",
    ".my.cnf", ".vault-token", ".terraformrc", ".s3cfg", ".boto",
    // What was typed before, with keys that were given to commands.
    ".bash_history", ".zsh_history", ".sh_history", ".histfile", "fish_history", "ConsoleHost_history.txt",
    ".python_history", ".node_repl_history", ".psql_history", ".mysql_history", ".rediscli_history",
];

/// Endings of files that hold private keys or passwords. A `.pem` or `.key` is often only a certificate.
const KEY_STORES: &[&str] = &["p12", "pfx", "jks", "keystore", "kdbx", "ppk"];

/// The same for names that only matter inside a certain folder.
const SENSITIVE_ENDS: &[&[&str]] = &[
    &[".claude", ".credentials.json"],
    &[".codex", "auth.json"],
    &[".config", "gh"],
    &[".config", "gcloud"],
    &[".config", "op"],
    &[".config", "rclone"],
    &[".cargo", "credentials"],
    &[".cargo", "credentials.toml"],
    &[".m2", "settings.xml"],
    &[".terraform.d", "credentials.tfrc.json"],
    &[".gem", "credentials"],
    &["Roaming", "gcloud"],
    &["Roaming", "GitHub CLI"],
    &["Microsoft", "Credentials"],
    &["Microsoft", "Protect"],
    &["Chrome", "User Data"],
    &["Edge", "User Data"],
    &["Brave-Browser", "User Data"],
    &["Vivaldi", "User Data"],
    &["Chromium", "User Data"],
    &["Opera Software", "Opera Stable"],
    &["Firefox", "Profiles"],
];

fn glob(text: &str, slashes: bool) -> Result<GlobMatcher, String> {
    cased(text, slashes, cfg!(windows))
}

fn cased(text: &str, slashes: bool, any_case: bool) -> Result<GlobMatcher, String> {
    let g = GlobBuilder::new(text).literal_separator(slashes).case_insensitive(any_case).build();
    Ok(g.map_err(|e| format!("rule pattern {text:?}: {e}"))?.compile_matcher())
}

/// Text for matching. Windows ignores letter case, also of letters that patterns don't know a lower case for.
pub(crate) fn fold(text: &str) -> String {
    fold_if(false, text)
}

fn fold_if(any_case: bool, text: &str) -> String {
    if any_case || cfg!(windows) { text.to_lowercase() } else { text.into() }
}

/// Whether a pattern for a single name fits it, in one of the ways that it may be taken. `None` if it is no pattern.
fn fits(pattern: &str, taken: Taken) -> Option<impl Fn(&str) -> bool> {
    // Each with whether it is compared with the name in lower case.
    let mut ways = vec![(glob(&fold(pattern), true).ok()?, cfg!(windows))];
    let mut also = |pattern: &str, lower| ways.extend(cased(pattern, true, lower).ok().map(|g| (g, lower)));
    if taken.again {
        if cfg!(windows) {
            // Bash minds letter case there too, so `[!A]` fits `a`.
            also(pattern, false);
        }
        let lower = pattern.to_lowercase();
        if taken.loose {
            also(&lower, true);
        }
        if taken.powershell && (pattern.contains("[!") || pattern.contains("[^")) {
            // No name holds a NUL, and behind one these signs are letters like others.
            also(&lower.replace("[!", "[\0!").replace("[^", "[\0^"), true);
        }
    }
    Some(move |name: &str| ways.iter().any(|(p, lower)| if *lower { p.is_match(name.to_lowercase()) } else { p.is_match(name) }))
}

/// The parts of a path pattern below a folder, with `.` and `..` worked out, and how many of them are the folder's own.
fn parts<'a>(base: &'a str, rest: &'a str) -> Result<(Vec<&'a str>, usize), String> {
    let mut all: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    let mut own = all.len();
    for p in rest.split('/') {
        match p {
            "" | "." => {}
            ".." if all.len() > own && all.last().is_some_and(|l| is_glob(l)) => {
                return Err(format!("rule path {rest:?} has .. after a *"));
            }
            ".." => {
                all.pop();
                own = own.min(all.len());
            }
            p => all.push(p),
        }
    }
    Ok((all, own))
}

/// A whole path as a rule has it, in which nothing stands for something else. Outside Windows such a path begins with two
/// slashes, since one alone counts from the project (see `path_patterns`).
pub fn as_rule(path: &Path) -> String {
    let one = |c: char| match c {
        '*' | '?' | '[' | ']' | '{' | '}' => format!("[{c}]"),
        // On Windows it is a slash by now.
        '\\' => "\\\\".into(),
        c => c.to_string(),
    };
    let text: String = display(path).chars().map(one).collect();
    if cfg!(windows) {
        text
    } else {
        format!("/{text}")
    }
}

fn is_glob(text: &str) -> bool {
    text.contains(['*', '?', '[', '{'])
}

fn covers(r: &Rule, tool: &str) -> bool {
    let reads = r.name == "Read" && matches!(tool, "Glob" | "Grep" | "LSP" | "Skill");
    let edits = r.name == "Edit" && matches!(tool, "Write" | "NotebookEdit");
    let runs = r.name == "Bash" && tool == "Monitor";
    let serves = server_of(&r.name).is_some_and(|s| server_of(tool).is_some_and(|t| t.eq_ignore_ascii_case(s)))
        && r.name.matches("__").count() == 1;
    is_named(r, tool) || reads || edits || runs || serves
}

/// Whether a rule names this tool. One for the resources of MCP servers also counts for folders of them.
fn is_named(r: &Rule, tool: &str) -> bool {
    let folder = tool == "ReadMcpResourceDirTool" && ["ListMcpResourcesTool", "ReadMcpResourceTool"].iter().any(|n| if r.strict { n.eq_ignore_ascii_case(&r.name) } else { *n == r.name });
    folder || r.tool.is_match(tool)
}

/// The server in names such as `mcp__server__tool`.
fn server_of(name: &str) -> Option<&str> {
    name.strip_prefix("mcp__")?.split("__").next()
}

/// Whether a rule for all tools of an MCP server also stops this look at the server's resources, or adding it.
fn closes_server(r: &Rule, tool: &str, names: &[String]) -> bool {
    let whole = r.pattern.is_none() && matches!(r.name.splitn(3, "__").nth(2), None | Some("*"));
    let server = server_of(&r.name).filter(|_| whole && (tool.contains("McpResource") || tool == MCP_ADD));
    server.is_some_and(|s| cased(s, false, r.strict || cfg!(windows)).is_ok_and(|g| names.iter().any(|n| g.is_match(n))))
}

/// Whether a rule for commands or for web pages also stops an MCP server that the agent wants to add, which is one or the other.
fn closes_adding(r: &Rule, tool: &str, on: &Subject) -> bool {
    let like: &[&str] = match on {
        Subject::Command(_) => &["Bash", "PowerShell", "Monitor"],
        Subject::Host(_) => &["WebFetch"],
        _ => &[],
    };
    tool == MCP_ADD && like.iter().any(|t| is_named(r, t))
}

/// Whether a rule may let this tool run. One for the servers that the user set up, or for all, was not meant for one that the agent added.
fn may_allow(r: &Rule, tool: &str) -> bool {
    let is_added = |name: &str| server_of(name).is_some_and(|s| s.starts_with(ADDED));
    !is_added(tool) || is_added(&r.name)
}

/// What stands in the brackets of a rule.
fn inner(rule: &str) -> Option<&str> {
    rule.split_once('(')?.1.strip_suffix(')')
}

/// Whether a rule that lets tools run can, by its name, be for one of this MCP server. One with a wildcard counts if that can stand for
/// the rest.
fn may_serve(r: &Rule, server: &str) -> bool {
    let (rule, all) = (r.name.to_lowercase(), format!("mcp__{server}__").to_lowercase());
    let sure = rule.split(['*', '?', '[', '{', '\\']).next().unwrap_or_default();
    let open = sure.len() < rule.len() && all.starts_with(sure);
    may_allow(r, &all) && (open || sure.starts_with(&all) || format!("{rule}__") == all)
}

/// Characters that can start a second command, or send output to a file. For programs that only look for text, they don't count within quotes, as
/// in `grep -E 'a|b' src`. Others can take such a text for a script.
fn is_simple(command: &str, by_bash: bool) -> bool {
    let starts = |n: &&str| command.trim_start().strip_prefix(*n).is_some_and(|r| r.starts_with(' '));
    let looks = by_bash && ["grep", "egrep", "fgrep", "rg"].iter().any(starts);
    // With any of these, a quote may not end where it seems to. `rg` can start a program for each file.
    let unsure = ['\\', '`', '$', '"', '#', '^', '\n', '\r', '\0'];
    let odd = |c: char| unsure.contains(&c) || matches!(c, '\u{2018}'..='\u{201f}');
    if looks && !command.contains(odd) && !command.contains("--pre") && command.matches('\'').count().is_multiple_of(2) {
        return command.split('\'').step_by(2).all(is_plain);
    }
    is_plain(command)
}

fn is_plain(command: &str) -> bool {
    !command.contains([';', '|', '&', '\n', '\r', '`', '$', '(', ')', '{', '}', '<', '>'])
}

impl Settings {
    /// `project` must exist. Files inside it may be changed without asking, except protected ones.
    pub fn new(project: &Path) -> io::Result<Settings> {
        let home = std::env::home_dir().and_then(|h| h.canonicalize().ok());
        let project = project.canonicalize()?;
        let (env, guarding, standing) = (Env::new(), vec![], vec![]);
        let mut s = Settings {
            project,
            home,
            allow: vec![],
            ask: vec![],
            deny: vec![],
            env,
            guarding,
            standing,
            closing: vec![],
            hiding: vec![],
            folders: Granted::default(),
            added: Arc::default(),
            no_keys: None,
            locked_away: vec![],
        };
        // Where programs with hooks like ours keep them.
        for folder in [Some(&s.project), s.home.as_ref()].into_iter().flatten().cloned().collect::<Vec<_>>() {
            for name in ["settings.json", "settings.local.json"] {
                s.guard(&folder.join(".claude").join(name));
            }
        }
        Ok(s)
    }

    /// Passes a variable on to all programs that the harness starts, though it holds a key or password. Take the names
    /// only from the user, never from a project.
    pub fn pass_env(mut self, name: &str) -> Settings {
        self.env.pass(None, name);
        self
    }

    /// The same for commands that run this program, such as `GH_TOKEN` for `gh`. The rest of the command gets it too.
    pub fn pass_env_to(mut self, program: &str, name: &str) -> Settings {
        self.env.pass(Some(program), name);
        self
    }

    /// Refuses to open files with keys and passwords instead of asking, for each tool and command. For `except`, the user is
    /// still asked, but only by tools for files: a command does not say reliably which files it opens. One that is known to go
    /// through whole folders, such as `grep -r`, is refused if there is such a file, or too much to look through.
    pub fn refuse_keys(mut self, except: &[PathBuf]) -> Settings {
        self.no_keys = Some(except.iter().map(|p| end_of(p)).collect());
        self
    }

    /// Whether a file or command is refused for the keys that it would open. `opens` is for a command.
    pub(crate) fn refuses_keys(&self, paths: Option<&Paths>, opens: bool) -> bool {
        let Some(except) = &self.no_keys else { return false };
        opens || paths.is_some_and(|p| p.both().any(|p| self.holds_credentials(p) && !except.contains(&end_of(p))))
    }

    /// Whether a command that reads all that is in a folder would come by a file with keys, if those are refused, or by what is
    /// locked away.
    pub(crate) fn reads_keys_below(&self, command: &str, bases: &[PathBuf], taken: Taken) -> bool {
        if self.no_keys.is_none() && self.locked_away.is_empty() {
            return false;
        }
        let is_there = |p: &PathBuf| native(p).exists();
        // Where the line goes, for each way to read it.
        let elsewhere = &bases[1.min(bases.len())..];
        let reached: Vec<_> = elsewhere.iter().filter(|p| native(p).is_dir()).cloned().collect();
        let root = effects::names_root(command);
        let mut left = BTreeSet::new();
        for reads in whole_folders(command) {
            let from = match reads.runs {
                Runs::There if !reached.is_empty() => &reached,
                Runs::ThereOrHere if !reached.is_empty() && reached.len() == elsewhere.len() => &reached,
                _ => bases,
            };
            let sure: Vec<_> = reads.places.iter().map(|w| sure_part(w)).collect();
            let at = |w: &str| from.iter().filter_map(|b| Some(clean(&self.place(b, w)?.0))).filter(is_there).collect::<Vec<_>>();
            let there: Vec<_> = sure.iter().flatten().flat_map(|w| at(w)).collect();
            // As PowerShell reads it outside Windows. The folder that it runs in still counts, since other programs don't.
            let slashed = sure.iter().flatten().filter(|_| taken.any_case)
                .filter_map(|w| effects::with_slashes(w, root)).flat_map(|w| at(&w));
            left.extend(slashed.map(|p| (reads.only.clone(), p)));
            // Else it may be the folder that it runs in.
            let own = if there.is_empty() || sure.contains(&None) { from } else { &[] };
            left.extend(own.iter().cloned().chain(there).map(|p| (reads.only.clone(), p)));
        }
        let takes = |only: &[String], name: &str| only.is_empty() || only.iter().any(|o| fits(o, taken).is_none_or(|f| f(name)));
        let holds_locked = |p: &Path| {
            let p = end_of(p);
            self.locked_away.iter().any(|l| l.starts_with(&p) || p.starts_with(l))
        };
        let locked = |p: &Path, _| holds_locked(p).then_some(());
        if !self.locked_away.is_empty() && self.links_to(command, taken.any_case, &locked).is_some() {
            return true;
        }
        // Files there can have many names, but the one that opens all others is the password.
        if left.iter().any(|(only, p)| takes(only, "password") && holds_locked(p)) {
            return true;
        }
        if self.no_keys.is_none() {
            return false;
        }
        let opens = |only: &[String], p: &Path| {
            self.holds_credentials(p) && takes(only, &p.file_name().unwrap_or_default().to_string_lossy())
        };
        let mut left: Vec<_> = left.into_iter().collect();
        let mut entries = MOST_BELOW;
        while let Some((only, folder)) = left.pop() {
            for e in std::fs::read_dir(native(&folder)).into_iter().flatten().flatten() {
                if entries == 0 || opens(&only, &e.path()) {
                    return true;
                }
                entries -= 1;
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    left.push((only.clone(), e.path()));
                }
            }
        }
        false
    }

    /// The folders besides the project that the user granted.
    pub fn folders(&self) -> &Granted {
        &self.folders
    }

    /// The whole path of a folder that the user could grant with [`Granted::add`], or why it can't be one.
    pub fn may_grant(&self, folder: &Path) -> Result<PathBuf, String> {
        // Before anything touches it, since only looking can send the user's sign-in to another computer.
        if is_elsewhere(folder) {
            return Err(format!("{} is on another computer.", display(folder)));
        }
        let real = folder.canonicalize().map_err(|e| format!("{} can't be opened: {e}.", display(folder)))?;
        // Such as a drive letter for a share. It could also be a share of this computer, which hides where it leads.
        if is_far(&real) {
            return Err(format!("{} is on another computer.", display(folder)));
        }
        let shown = display(&real);
        if !real.is_dir() {
            return Err(format!("{shown} is not a folder."));
        }
        let same = |p: &Path| PathBuf::from(fold(&display(p)));
        let (own, project) = (same(&real), same(&self.project));
        if own.starts_with(&project) {
            return Err(format!("{shown} is in the project, where files can be changed already."));
        }
        let above = |p: &Path| same(p).starts_with(&own);
        if real.parent().is_none() || self.home.as_deref().is_some_and(above) || above(&self.project) {
            return Err(format!("{shown} is a whole drive, or holds the home folder or the project. Name the folder in it that is needed."));
        }
        // The folder for passing files lies among those of programs on Windows.
        let passing = std::env::temp_dir().canonicalize().is_ok_and(|t| own.starts_with(same(&t)) && own != same(&t));
        let set = OF_SYSTEM.iter().filter_map(std::env::var_os).map(PathBuf::from).chain(FIXED.iter().map(PathBuf::from));
        if set.filter_map(|p| p.canonicalize().ok()).any(|p| (own.starts_with(same(&p)) && !passing) || above(&p)) {
            return Err(format!("{shown} belongs to the system or to programs."));
        }
        if self.on_agent(&real, true).is_some() || self.folders.is_never(&real) {
            return Err(format!("{shown} holds what says what agents may do and know."));
        }
        let inside = std::fs::read_dir(&real).map_err(|e| format!("{shown} can't be read: {e}."))?;
        if self.is_protected(&real) || inside.filter_map(Result::ok).any(|e| self.holds_credentials(&e.path())) {
            return Err(format!("{shown} holds keys or passwords, or is a protected folder."));
        }
        Ok(real)
    }

    /// Looks for files with keys and passwords in a folder and all folders in it, up to so many entries. It does not follow links,
    /// since a grant does not reach where they lead.
    pub fn keys_below(&self, folder: &Path, most: usize) -> Below {
        let (mut left, mut entries, mut all) = (VecDeque::from([folder.to_path_buf()]), most, true);
        // The nearest first, since those are what the user would think of.
        while let Some(folder) = left.pop_front() {
            let Ok(inside) = std::fs::read_dir(&folder) else {
                all = false;
                continue;
            };
            for e in inside {
                if entries == 0 {
                    return Below::NotAll;
                }
                entries -= 1;
                let Ok(e) = e else {
                    all = false;
                    continue;
                };
                let path = folder.join(e.file_name());
                if self.holds_credentials(&path) {
                    return Below::Keys(path);
                }
                match e.file_type() {
                    Ok(t) if t.is_dir() => left.push_back(path),
                    Ok(_) => {}
                    Err(_) => all = false,
                }
            }
        }
        if all { Below::Nothing } else { Below::NotAll }
    }

    /// The variables with keys and passwords that commands don't get.
    pub fn left_out(&self) -> Vec<String> {
        self.env.left_out(&[])
    }

    /// Hides a key that is not among the variables of this program, such as one that came from a file.
    pub fn hide_key(&self, name: &str, value: &str) {
        self.env.hidden.add(name, value);
    }

    /// The text without keys, for whoever saves it: known ones are hidden, and so is what has the form of a key though nobody knows it.
    /// Do this before a text is cut, since a part of a key is not recognised. In what is JSON, do it for each text and not for the whole.
    pub fn for_saving(&self, text: &str) -> String {
        without_keys(self.env.hidden.hide(text.into()))
    }

    /// The text without the keys that this session hides, and without what has the form of a key.
    pub fn without_keys(&self, text: String) -> String {
        crate::secrets::without_keys(self.env.hidden.hide(text))
    }

    /// Marks a file or folder that says what the agent may do, such as the settings of hooks. The user is always asked
    /// before an agent changes it.
    pub fn guard(&mut self, path: &Path) {
        self.guarding.push(end_of(path));
    }

    /// The same for one that holds standing instructions for the agent.
    pub fn guard_instructions(&mut self, path: &Path) {
        self.standing.push(end_of(path));
    }

    /// Keeps a folder out of searches and scripts that work in a folder above it, such as one with files that hold keys under names
    /// that don't tell.
    pub fn hide(&mut self, folder: &Path) {
        self.hiding.push(fold(&display(&end_of(folder))).into());
    }

    fn hides(&self, path: &Path) -> bool {
        !self.hiding.is_empty() && self.hiding.iter().any(|h| Path::new(&fold(&display(path))).starts_with(h))
    }

    /// Closes the settings of a program that the user starts beside the harness, such as a server for models, since they say what
    /// is started. No agent of the session can change them, also not with a yes: neither the folder with this JSON file, nor the
    /// files that it names, nor what [`is_library`] beside those. If one of them is a JSON file too, that also
    /// holds for the files that it names.
    ///
    /// The file is read again for each call, so it may come later or change. A command counts by its text, so a script that an
    /// agent wrote and the user lets run is not held back.
    pub fn close(&mut self, file: &Path) {
        self.closing.push(file.into());
    }

    /// The first of these files that is closed, see [`Settings::close`]. If a command is too much to look at as a whole, that is the
    /// first one of all, since a yes would not open it either. `tool` is the one that runs the command. One that is not sure only comes
    /// if none is.
    pub(crate) fn closed_by(&self, access: &Access, tool: &str) -> Option<Hit> {
        if self.closing.is_empty() {
            return None;
        }
        let closed = Closed::now(&self.closing);
        match access {
            Access::Change(paths) => paths.both().filter_map(|p| closed.on(p, &Reach::Holds)).max_by_key(|h| h.sure),
            Access::Shell(command) => {
                let lower = LazyCell::new(|| closed.in_any_case());
                let on = |p: &Path, reach: &Reach, any_case| if any_case { lower.on(p, reach) } else { closed.on(p, reach) };
                let place = |w: &str| Some(clean(&self.place(&self.project, w)?.0));
                let folders = |l: &Looked, any_case| closed.folders_by(&l.perhaps, &l.words, any_case, place);
                let how = How::Closed { bash: matches!(tool, "Bash" | "Monitor") };
                let (hits, all_seen) = self.command_hits(command, how, tool == "PowerShell", &on, &folders);
                // As long as nothing was set up, there is nothing that a command could change unseen.
                let is_set_up = |file: &&PathBuf| !all_seen && file.parent().is_some_and(Path::exists);
                let unseen = self.closing.iter().find(is_set_up).map(|f| Hit { file: f.clone(), sure: true });
                let by_link = || self.links_to(command, tool == "PowerShell", &|p, any_case| {
                    if any_case { lower.on(p, &Reach::Holds) } else { closed.on(p, &Reach::Holds) }
                });
                let (sure, perhaps): (Vec<_>, Vec<_>) = hits.into_iter().partition(|h| h.sure);
                sure.into_iter().next().or_else(by_link).or(unseen).or(perhaps.into_iter().next())
            }
            _ => None,
        }
    }

    /// What `on` says about a folder that a command could give a second name by a link. What it then does under that name can't be seen
    /// before it runs, so the link counts as if it changed or read all that is below. Only for a command that makes links at all.
    fn links_to<T>(&self, command: &str, powershell: bool, on: &dyn Fn(&Path, bool) -> Option<T>) -> Option<T> {
        let lower = command.to_lowercase();
        let is_word = |w: &str| lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|x| x == w);
        // `cp` makes links by an option, which can stand among others, as in `-rs`. `-S` is another one.
        let makes = ["ln", "link", "symlink", "mklink", "junction", "symboliclink", "hardlink", "mount"].iter().any(|w| is_word(w))
            || (is_word("cp")
                && command.split_whitespace().any(|w| w.starts_with('-') && (w.contains("link") || (!w.starts_with("--") && w.contains(['s', 'l'])))));
        if !makes {
            return None;
        }
        let taken = Taken::again(command, powershell);
        let (bases, _) = self.starts_in(&effects::goes_to_by(command).1, taken);
        let mut folders = Folders::default();
        let mut words = effects::files_by(command).1;
        // The folder that it runs in can be named by a variable or a dot. The project itself holds nothing of this kind.
        words.push(".".into());
        for base in &bases {
            for word in &words {
                if let Some(hit) = self.leads(base, word, &mut folders).iter().find_map(|p| on(Path::new(p), taken.any_case)) {
                    return Some(hit);
                }
            }
        }
        None
    }

    /// Refuses to read this file, or what is in this folder, whatever else is allowed, and asks before a change to it as [`Settings::guard`] does.
    /// A command that reads all below a folder further up asks too.
    pub fn lock_away(&mut self, folder: &Path) -> Result<(), String> {
        let folder = end_of(folder);
        // Nothing in its name may stand for something else in a rule. On Unix, a full path starts with two slashes there.
        let name = globset::escape(&display(&folder));
        for end in ["/**", ""] {
            let rule = self.rule(&format!("Read({}{name}{end})", if cfg!(windows) { "" } else { "/" }), true)?;
            self.deny.push(rule);
        }
        self.guard(&folder);
        self.locked_away.push(folder);
        Ok(())
    }

    /// What a change to this file means for the agent itself. With `holds`, a folder also counts for what is in it.
    fn on_agent(&self, path: &Path, holds: bool) -> Option<XEffect> {
        self.on_agent_in(path, holds, false)
    }

    fn on_agent_in(&self, path: &Path, holds: bool, any_case: bool) -> Option<XEffect> {
        let path = fold_if(any_case, &display(path));
        let within = |all: &[PathBuf]| {
            all.iter().any(|p| {
                let p = fold_if(any_case, &display(p));
                Path::new(&path).starts_with(&p) || (holds && Path::new(&p).starts_with(&path))
            })
        };
        if within(&self.guarding) {
            Some(XEffect::WeakenOwnGuard)
        } else if within(&self.standing) {
            Some(XEffect::StandingRule)
        } else {
            None
        }
    }

    /// Whether changing this always asks, wherever it is, or is refused: it holds keys, or says what agents or other programs do, or a rule
    /// of the user says so, or it is [closed](Settings::close). For what works on many files in one call, see
    /// [`Access::Within`](crate::tools::Access::Within).
    pub fn stays_as_it_is(&self, path: &Path) -> bool {
        self.is_protected(path)
            || self.hides(path)
            || self.on_agent(path, false).is_some()
            || self.is_ruled(path, &["Read", "Edit", "Write"])
            || (!self.closing.is_empty() && Closed::now(&self.closing).on(path, &Reach::Own).is_some())
    }

    /// The same for reading it.
    pub fn stays_closed(&self, path: &Path) -> bool {
        self.holds_credentials(path) || self.hides(path) || self.is_ruled(path, &["Read"])
    }

    /// Whether the user wants to be asked, or no such call at all.
    fn is_ruled(&self, path: &Path, tools: &[&str]) -> bool {
        if self.ask.is_empty() && self.deny.is_empty() {
            return false;
        }
        let paths = Paths { real: vec![path.into()], named: vec![], texts: vec![] };
        let on = Subject::Paths(&paths);
        tools.iter().any(|t| matches!(self.decide(t, &on, &[]), Decision::Deny | Decision::Ask))
    }

    pub(crate) fn changes_agent(&self, paths: &Paths) -> Vec<XEffect> {
        paths.both().filter_map(|p| self.on_agent(p, false)).collect()
    }

    /// The same for a command, by the files that it names, from each folder that it may be in. This runs while others
    /// wait, so like `decide_reading_from` it asks the disk as little as it can, and only so often. `powershell` says that this is
    /// the shell.
    pub(crate) fn command_changes_agent(&self, command: &str, powershell: bool) -> Vec<XEffect> {
        let on = |p: &Path, reach: &Reach, any_case| self.on_agent_in(p, !matches!(reach, Reach::Own), any_case);
        let (mut found, all_seen) = self.command_hits(command, How::Rules, powershell, &on, &|_, _| vec![]);
        // What is too much to look at counts as a change.
        found.extend((!all_seen).then_some(XEffect::WeakenOwnGuard));
        found
    }

    /// What `on` says about the files that a command may change, and whether all of them were looked at. For what is closed, also about
    /// those that it only may delete or replace. `powershell` says that this is the shell. `folders` gives those that the command may go
    /// to besides the ones that it names. With `true`, letter case doesn't count.
    fn command_hits<T>(
        &self,
        command: &str,
        how: How,
        powershell: bool,
        on: &On<T>,
        folders: &dyn Fn(&Looked, bool) -> Vec<String>,
    ) -> (Vec<T>, bool) {
        let (first, all) = effects::changes_by(command, how);
        // Which shell runs it is not known, so a `*` may also stand for names with a dot.
        let ways = [Taken::first(command, powershell), Taken::again(command, powershell)];
        let [once, again] = ways.map(|t| Taken { dots: true, ..t });
        let words = |c: &Changes| c.files.iter().chain(&c.doubt).any(|w| more_in(w));
        let more = all != first
            || again != (Taken { again: true, ..once })
            || all.goes.iter().flatten().any(|w| more_in(w))
            || all.each.iter().any(|w| words(&w.changes) || w.own.as_ref().is_some_and(words));
        let look = |mut looked: Looked, taken: Taken| {
            let perhaps = folders(&looked, taken.any_case);
            looked.goes.extend(perhaps.into_iter().map(|f| vec![f]));
            self.hits_from(looked, how != How::Rules, taken, on)
        };
        let (mut found, mut all_seen) = look(first, once);
        if more {
            let (also, also_seen) = look(all, again);
            found.extend(also);
            all_seen &= also_seen;
        }
        (found, all_seen)
    }

    /// The same for one of the two looks. Each command may be in any of the folders that all of them go to.
    fn hits_from<T>(&self, looked: Looked, closely: bool, taken: Taken, on: &On<T>) -> (Vec<T>, bool) {
        let Looked { each, goes, mut all_seen, .. } = looked;
        if each.iter().all(|w| w.changes.files.is_empty() && (!closely || w.changes.doubt.is_empty())) {
            return (vec![], all_seen);
        }
        let (bases, too_many) = self.starts_in(&goes, taken);
        all_seen &= too_many.is_none();
        let mut folders = Folders::default();
        let starts: Vec<Start> = bases.iter().map(|b| Start::new(&self.project, b, &mut folders)).collect();
        // No such file lies above or below a folder that is far from them.
        let near = |t: &String| on(Path::new(t), &Reach::Near, taken.any_case).is_some();
        let far: Vec<_> = starts.iter().map(|s| !s.texts.iter().any(near)).collect();
        let (mut entries, mut listed, mut links) = (MOST_ENTRIES, Listed::new(), Links { left: MOST_SKIMMED, seen: HashMap::new() });
        let (mut found, mut left) = (vec![], MOST_LOOKS);
        for Written { mut changes, own } in each {
            let mut doubt = if closely { changes.count_doubt() } else { HashSet::new() };
            // A name with `*`, `?` or `[` also stands for what it fits on disk, mostly in quotes too, as some shells and programs
            // take those.
            let own = own.map(|mut own| {
                let doubt = if closely { own.count_doubt() } else { HashSet::new() };
                (own, doubt)
            });
            let Changes { mut files, mut moved, wild, gets, mut finds, .. } = changes;
            let (words, moves, wild, doubts) =
                own.map_or_else(|| (files.clone(), moved.clone(), wild, doubt.clone()), |(own, doubt)| (own.files, own.moved, own.wild, doubt));
            for word in words.iter().filter(|w| has_wildcard(w) && wild.contains(*w)) {
                let (from, rest) = self.varies(&bases, word, taken);
                // In a folder far from what counts, only a link leads there. There can be very many files in such a folder.
                let skims = closely && !rest.contains('/') && !from.iter().any(|f| self.leads(&self.project, &display(f), &mut folders).iter().any(near));
                let all = if skims { links.matching(&from, &rest, taken) } else { matching(from, &rest, taken, &mut entries, &mut listed) };
                let Some(all) = all else {
                    all_seen = false;
                    break;
                };
                for path in all.iter().map(|p| display(p)) {
                    if moves.contains(word) {
                        moved.insert(path.clone());
                    }
                    if let Some(names) = finds.get(word).cloned() {
                        finds.entry(path.clone()).or_default().extend(names);
                    }
                    if doubts.contains(word) {
                        doubt.insert(path.clone());
                    }
                    files.push(path);
                }
            }
            for file in &files {
                let reach = match (gets.get(file), finds.get(file)) {
                    (Some(names), _) => Reach::Gets(names),
                    _ if moved.contains(file) => Reach::Holds,
                    (_, Some(names)) => Reach::Finds(names),
                    _ => Reach::Own,
                };
                let perhaps = doubt.contains(file).then_some(Reach::Perhaps);
                let text = if cfg!(windows) { file.replace('\\', "/") } else { file.clone() };
                let below = plain_below(&text, taken.again);
                for (i, start) in starts.iter().take(if is_whole(&text, taken.again) { 1 } else { starts.len() }).enumerate() {
                    let below = below.as_ref().filter(|(first, _)| start.has_no(first));
                    if below.is_some() && far[i] {
                        continue;
                    }
                    let cost = if below.is_some() { 1 } else { ON_DISK };
                    if i > 0 && left < cost {
                        return (found, false);
                    }
                    left -= if i > 0 { cost } else { 0 };
                    let texts = match below {
                        Some((_, below)) => start.texts.iter().map(|t| format!("{t}{below}")).collect(),
                        None => self.leads(start.folder, &text, &mut folders),
                    };
                    let reaches = || std::iter::once(&reach).chain(&perhaps);
                    found.extend(texts.iter().flat_map(|t| reaches().filter_map(|r| on(Path::new(t), r, taken.any_case))));
                }
            }
        }
        (found, all_seen)
    }

    /// `follow` is for rules that restrict: those also hold where a link leads, and `x *` also holds for `x` alone.
    fn rule(&self, text: &str, follow: bool) -> Result<Rule, String> {
        const KNOWN: &[&str] = &["Read", "Edit", "Write", "NotebookEdit", "Glob", "Grep", "LSP", "Bash"];
        let (name, inner) = match text.split_once('(') {
            None => (text.trim(), None),
            Some((name, rest)) => {
                let inner = rest.strip_suffix(')').ok_or_else(|| format!("rule {text:?} has no closing bracket"))?;
                (name.trim(), Some(inner))
            }
        };
        let name = KNOWN.iter().copied().find(|k| k.eq_ignore_ascii_case(name)).unwrap_or(name);
        // Letter case never counts for a tool in a rule that restricts. Such a rule would else hold for nothing, without a word.
        let server = name.get(..5).filter(|m| follow && m.eq_ignore_ascii_case("mcp__")).map(|_| format!("mcp__{}", &name[5..]));
        let name = server.unwrap_or(name.into());
        let is_path = name != "Bash" && KNOWN.contains(&name.as_str());
        let (mut fixed, mut roots) = (PathBuf::new(), vec![]);
        let mut set = GlobSetBuilder::new();
        let mut loose = GlobSetBuilder::new();
        match inner {
            None => {}
            Some(p) if is_path => {
                let (patterns, from, real) = self.path_patterns(p, follow)?;
                fixed = fold(&from).into();
                // In a pattern, a backslash stands before a character that counts as it is.
                let plain = |c: &Component| !c.as_os_str().to_string_lossy().contains('\\') || cfg!(windows);
                let root = |p: String| Path::new(&fold(&p)).components().take_while(plain).collect();
                roots = std::iter::once(from).chain(real).map(root).collect();
                for g in patterns {
                    set.add(glob(&fold(&g), true)?.glob().clone());
                    loose.add(cased(&g.to_lowercase(), true, true)?.glob().clone());
                }
            }
            Some(p) => {
                // Letter case never counts in the name of a host.
                let host = p.strip_prefix("domain:").or(name.eq_ignore_ascii_case("WebFetch").then_some(p)).map(str::to_lowercase);
                let p = host.as_deref().unwrap_or(p);
                let alone = p.strip_suffix(" *").filter(|a| follow && !a.is_empty() && !a.ends_with('*'));
                // `-c` and `-C` can be two options of a program, so what allows a command has its letters as they are.
                let as_is = !follow && ["Bash", "PowerShell", "Monitor"].iter().any(|n| n.eq_ignore_ascii_case(&name));
                // The command line of a server can hold brackets that are none of a pattern.
                let exact = server_of(&name).is_some_and(|s| s.starts_with(ADDED)) && glob(&fold(p), false).is_err();
                let escaped = exact.then(|| globset::escape(p));
                let (p, alone) = escaped.as_deref().map_or((p, alone), |p| (p, None));
                for g in [Some(p), alone].into_iter().flatten() {
                    set.add(if as_is { cased(g, false, false)? } else { glob(&fold(g), false)? }.glob().clone());
                    loose.add(cased(&g.to_lowercase(), false, true)?.glob().clone());
                }
            }
        }
        let pattern = inner.map(|_| set.build().map_err(|e| format!("rule {text:?}: {e}"))).transpose()?;
        let loose = loose.build().map_err(|e| format!("rule {text:?}: {e}"))?;
        Ok(Rule { text: text.into(), tool: cased(&name, false, follow || cfg!(windows))?, name, strict: follow, pattern, loose, fixed, roots, not_in: None })
    }

    /// The patterns for one path in a rule, and the folder they start from. With `follow`, also where that folder leads
    /// through links, which is the last part.
    fn path_patterns(&self, text: &str, follow: bool) -> Result<(Vec<String>, String, Option<String>), String> {
        let text = if cfg!(windows) { text.replace('\\', "/") } else { text.into() };
        let full = text.starts_with("//") || (cfg!(windows) && text.as_bytes().get(1) == Some(&b':'));
        let (base, rest) = if let Some(rest) = text.strip_prefix("~/") {
            (display(self.home.as_ref().ok_or("there is no home folder for a rule with ~/")?), rest)
        } else if full {
            (String::new(), text.as_str())
        } else {
            (display(&self.project), text.as_str())
        };
        // Work out `..` over the whole path, so that it can lead out of the project and back.
        let (list, own) = parts(&base, rest)?;
        let anywhere = !full && !text.starts_with("~/") && !rest.trim_end_matches('/').contains('/') && list.len() == own + 1;
        let escape = |(i, p): (usize, &&str)| if i < own { globset::escape(p) } else { p.to_string() };
        let root = if cfg!(windows) { "" } else { "/" };
        let join = |list: &[&str]| root.to_string() + &list.iter().enumerate().map(escape).collect::<Vec<_>>().join("/");
        // Before more is added: the root folder ends in a slash already, and `//**` would only fit at the top.
        let before = |folder: String| folder.trim_end_matches('/').to_string();
        let mut found = vec![join(&list)];
        if anywhere {
            found.push(format!("{}/**/{}", before(join(&list[..own])), list[own]));
        }
        let fixed = own + list[own..].iter().take_while(|p| !is_glob(p)).count();
        let from = |n: usize| root.to_string() + &list[..n].join("/");
        let real = resolve(&self.project, &from(fixed)).ok().filter(|_| follow).map(|(real, _)| display(&real));
        if let Some(real) = &real {
            let rest = list[fixed..].iter().map(|p| format!("/{p}")).collect::<String>();
            found.push(if rest.is_empty() { globset::escape(real) } else { before(globset::escape(real)) + &rest });
        }
        // A folder stands for what is in it, and a rule about what is in it for the folder.
        for i in 0..found.len() {
            let other = match found[i].strip_suffix("/**") {
                Some(folder) => folder.into(),
                None => format!("{}/**", before(found[i].clone())),
            };
            found.push(other);
        }
        Ok((found, from(if anywhere { own } else { fixed }), real))
    }

    /// The same rules for another project folder. Patterns without a full path count there too. Deny and ask rules also
    /// keep their meaning in the old folder. But a worktree lies in the old folder's `.claude`, and a rule about all of
    /// that is not meant for the files in the worktree. Made again for the new folder, it covers what it should. A
    /// worktree in another place has no such excuse.
    pub fn moved(&self, project: &Path) -> Result<Settings, String> {
        let new = PathBuf::from(fold(&display(project)));
        let usual = new.starts_with(fold(&display(&self.project.join(".claude").join("worktrees"))));
        let keep = |r: &mut Rule| {
            if usual && !r.fixed.starts_with(&new) && r.pattern.as_ref().is_some_and(|p| p.is_match(&new)) {
                r.not_in = Some(new.clone());
            }
        };
        let mut to = Settings { project: project.into(), ..self.clone() };
        // A worktree has its own copy of each file of the project.
        for list in [&mut to.guarding, &mut to.standing] {
            let there: Vec<_> = list.iter().filter_map(|p| Some(project.join(p.strip_prefix(&self.project).ok()?))).collect();
            list.extend(there);
        }
        let again = |rules: &[Rule], follow| rules.iter().map(|r| to.rule(&r.text, follow)).collect::<Result<Vec<_>, _>>();
        let (allow, ask, deny) = (again(&self.allow, false)?, again(&self.ask, true)?, again(&self.deny, true)?);
        to.allow = allow;
        to.ask.iter_mut().chain(&mut to.deny).for_each(keep);
        to.ask.extend(ask);
        to.deny.extend(deny);
        Ok(to)
    }

    pub fn allow(mut self, rule: &str) -> Result<Settings, String> {
        self.allow.push(self.rule(rule, false)?);
        Ok(self)
    }

    /// The same while a session runs, for all of its agents at once. Only for a rule that the user agreed to in person, never for
    /// what an agent or a text says. What always asks still does. Name files with their whole path.
    pub fn allow_now(&self, rule: &str) -> Result<(), String> {
        let rule = self.rule(rule, false)?;
        self.added.write().unwrap_or_else(PoisonError::into_inner).push(rule);
        Ok(())
    }

    /// The rules about tools of this MCP server that the agent proposes, as the user wrote them: those that let some run without a
    /// question, and those that don't count, since they only go by the name. `exactly` is what [`Server::exactly`] says of it.
    ///
    /// [`Server::exactly`]: crate::tools::mcp::Server::exactly
    pub(crate) fn allowing_server(&self, server: &str, exactly: &str) -> (Vec<String>, Vec<String>) {
        let added = self.added.read().unwrap_or_else(PoisonError::into_inner);
        let all: Vec<_> = self.allow.iter().chain(added.iter()).filter(|r| may_serve(r, server)).map(|r| r.text.clone()).collect();
        let (some, rest): (Vec<_>, _) = all.into_iter().partition(|r| inner(r) == Some(exactly));
        (some, rest.into_iter().filter(|r| inner(r).is_none()).collect())
    }

    pub fn ask(mut self, rule: &str) -> Result<Settings, String> {
        self.ask.push(self.rule(rule, true)?);
        Ok(self)
    }

    pub fn deny(mut self, rule: &str) -> Result<Settings, String> {
        self.deny.push(self.rule(rule, true)?);
        Ok(self)
    }

    pub fn project(&self) -> &Path {
        &self.project
    }

    /// Deny wins over ask, and ask over allow. For `names`, see `Plan`.
    pub fn decide(&self, tool: &str, on: &Subject, names: &[String]) -> Decision {
        let named = |r: &Rule, n: &String| is_named(r, tool) && r.pattern.as_ref().is_some_and(|p| p.is_match(fold(n)));
        // The spellings of a command are worked out once, however many rules look at them.
        let spelled = LazyCell::new(|| match on {
            Subject::Command(c) => Some(Spelled::new(c)),
            _ => None,
        });
        let matches = |r: &Rule| match (&r.pattern, on) {
            (Some(p), Subject::Command(_)) => spelled.as_ref().is_some_and(|s| s.matches(p, &r.loose)),
            _ => matches_any(r, on),
        };
        let any = |rules: &[Rule]| {
            rules.iter().any(|r| {
                let is_about = covers(r, tool) || closes_adding(r, tool, on);
                is_about && matches(r) || names.iter().any(|n| named(r, n)) || closes_server(r, tool, names)
            })
        };
        // A look at several MCP servers has the name of each, and needs leave for each.
        let first = if tool.contains("McpResource") { names } else { &names[..names.len().min(1)] };
        let added = self.added.read().unwrap_or_else(PoisonError::into_inner);
        let allow = || self.allow.iter().chain(added.iter()).filter(|r| may_allow(r, tool));
        let allowed = !first.is_empty() && first.iter().all(|n| allow().any(|r| named(r, n)));
        if any(&self.deny) {
            Decision::Deny
        } else if any(&self.ask) {
            Decision::Ask
        } else if allowed || allow().any(|r| covers(r, tool) && matches_all(r, on)) {
            Decision::Allow
        } else {
            Decision::Unset
        }
    }

    pub fn in_project(&self, path: &Path) -> bool {
        path.starts_with(&self.project)
    }

    /// The part of a path that rules about names look at. Where the project itself lies doesn't count, in whatever
    /// spelling the path has it.
    fn inside(&self, path: &Path) -> PathBuf {
        let (whole, project) = (fold(&display(path)), fold(&display(&self.project)));
        Path::new(&whole).strip_prefix(&project).map_or(path.into(), PathBuf::from)
    }

    fn is_protected(&self, path: &Path) -> bool {
        has_part(&self.inside(path), PROTECTED) || starts_by_itself(&self.inside(path)) || self.is_sensitive(path)
    }

    /// Files in the project or a granted folder that are not protected, wherever links lead.
    pub fn may_change(&self, paths: &Paths) -> bool {
        paths.real.iter().all(|p| self.in_project(p) || self.folders.holds(p)) && !paths.both().any(|p| self.is_protected(p))
    }

    /// The home folder itself, a folder above it, or a place that holds credentials.
    fn is_sensitive(&self, path: &Path) -> bool {
        self.holds_credentials(path) || self.home.as_ref().is_some_and(|h| h.starts_with(path))
    }

    pub fn any_sensitive(&self, paths: &Paths) -> bool {
        paths.both().any(|p| self.is_sensitive(p))
    }

    /// Whether this is a file or folder that programs keep keys and passwords in, by its name.
    pub fn holds_credentials(&self, given: &Path) -> bool {
        let path = self.inside(given);
        let names: Vec<_> = path.components().filter_map(|c| c.as_os_str().to_str()).collect();
        let env = names.last().is_some_and(|n| {
            let n = n.to_ascii_lowercase();
            n.starts_with(".env.") && !["example", "sample", "template"].iter().any(|e| n.ends_with(e))
        });
        let same = |a: &[&str], b: &[&str]| a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b));
        let store = path.extension().and_then(|e| e.to_str()).is_some_and(|e| KEY_STORES.iter().any(|k| k.eq_ignore_ascii_case(e)));
        // Names in Java, such as `android.security.keystore`, are no files unless there is one.
        let store = store && (names.last().is_none_or(|n| n.matches('.').count() < 2) || self.project.join(given).exists());
        env || store || has_part(&path, SENSITIVE) || SENSITIVE_ENDS.iter().any(|e| names.windows(e.len()).any(|w| same(w, e)))
    }

    /// The folders that a command's relative words may start from: the project, each folder it goes to as seen from there
    /// and from where it went before, and those on disk as seen from every folder so far, since a command can also go back.
    /// `goes_to` has a list for each way to read the command. For `dots`, see `expand`. The second part is a folder that
    /// leads to too many.
    pub fn starts_from(&self, goes_to: &[Vec<String>], dots: bool) -> (Vec<PathBuf>, Option<String>) {
        self.starts_in(goes_to, Taken { dots, ..Taken::default() })
    }

    pub(crate) fn starts_in(&self, goes_to: &[Vec<String>], taken: Taken) -> (Vec<PathBuf>, Option<String>) {
        let (mut all, mut left) = (vec![self.project.clone()], MOST_ENTRIES);
        for way in goes_to {
            let mut at = self.project.clone();
            for folder in way {
                let mut next = None;
                let new = if has_wildcard(folder) {
                    let Some(found) = self.matching(&all, &format!("{folder}/"), taken, &mut left, &mut Listed::new()) else {
                        return (all, Some(folder.clone()));
                    };
                    found.into_iter().map(|p| clean(&p)).filter(|p| native(p).is_dir()).collect()
                } else {
                    let to = |base: &Path| self.place(base, folder).map(|(full, _)| clean(&full));
                    next = to(&at);
                    let there = all[1..].iter().filter_map(|b| to(b)).filter(|p| native(p).is_dir());
                    to(&self.project).into_iter().chain(next.clone()).chain(there).collect::<Vec<_>>()
                };
                at = next.or(new.first().cloned()).unwrap_or(at);
                for new in new {
                    if !all.contains(&new) {
                        if all.len() == MOST_FOLDERS {
                            return (all, Some(folder.clone()));
                        }
                        all.push(new);
                    }
                }
            }
        }
        (all, None)
    }

    /// Whether a word of a command names a file with keys from one of these folders. Each word alone was looked at before,
    /// so this is about names that only matter inside a certain folder.
    pub fn holds_credentials_in(&self, bases: &[PathBuf], words: &[String]) -> bool {
        let up = |w: &&String| Path::new(w).components().any(|c| c == Component::ParentDir);
        let (ups, downs): (Vec<_>, Vec<_>) = words.iter().partition(up);
        let first = |w: &'_ String| Path::new(w).components().find(|c| *c != Component::CurDir).map(|c| c.as_os_str().into());
        let firsts: Vec<std::ffi::OsString> = downs.into_iter().filter_map(first).collect();
        bases.len() * ups.len() > MOST_LOOKS / ON_DISK
            || bases.iter().any(|b| {
                let last = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let inner = SENSITIVE_ENDS.iter().filter(|e| e[0].eq_ignore_ascii_case(last)).collect::<Vec<_>>();
                self.holds_credentials(b)
                    || inner.iter().any(|e| firsts.iter().any(|f| f.eq_ignore_ascii_case(e[1])))
                    || ups.iter().any(|w| self.holds_credentials(&clean(&b.join(w))))
            })
    }

    /// The files on disk that words of a command with `*`, `?` or `[` stand for, from one of `bases`. `dots` says whether a
    /// `*` also stands for names that begin with a dot, as in PowerShell. The second part is a word that stands for too
    /// much to look through.
    pub fn expand(&self, words: &[String], bases: &[PathBuf], dots: bool) -> (Vec<String>, Option<String>) {
        self.expand_in(words, bases, Taken { dots, ..Taken::default() })
    }

    pub(crate) fn expand_in(&self, words: &[String], bases: &[PathBuf], taken: Taken) -> (Vec<String>, Option<String>) {
        // Many words can look into the same folders.
        let (mut found, mut left, mut listed) = (Vec::new(), MOST_ENTRIES, Listed::new());
        for word in words.iter().filter(|w| has_wildcard(w)) {
            let Some(all) = self.matching(bases, word, taken, &mut left, &mut listed) else {
                return (found, Some(word.clone()));
            };
            found.extend(all.iter().map(|p| display(p)));
        }
        (found, None)
    }

    /// The paths that a word with wildcards stands for, from one of `bases`. `None` if there is too much to look at.
    fn matching(
        &self,
        bases: &[PathBuf],
        word: &str,
        taken: Taken,
        left: &mut usize,
        listed: &mut Listed,
    ) -> Option<Vec<PathBuf>> {
        let (from, rest) = self.varies(bases, word, taken);
        matching(from, &rest, taken, left, listed)
    }

    /// The folders that a word with wildcards starts from, up to the first part that varies, and the rest of it.
    fn varies(&self, bases: &[PathBuf], word: &str, taken: Taken) -> (Vec<PathBuf>, String) {
        let text = if cfg!(windows) { word.replace('\\', "/") } else { word.into() };
        let at = text.split_inclusive('/').take_while(|p| !has_wildcard(p)).map(str::len).sum();
        let (fixed, rest) = text.split_at(at);
        let from = match is_whole(fixed, taken.again) {
            true => self.place(&self.project, fixed).into_iter().map(|(full, _)| clean(&full)).collect(),
            false => {
                let mut from: Vec<_> = bases.iter().map(|b| b.join(fixed)).collect();
                // In `ls ~/../*`, a command within quotes, `ls ~` is no such folder.
                let is_command = [" ~/", "\"~/", "'~/"].iter().any(|s| fixed.contains(s));
                if taken.again && fixed.contains("..") && !is_command {
                    // A folder before a `..` may be made only by the command itself, and PowerShell doesn't follow a link there. So
                    // what is left without both counts too, if that is another place.
                    let plain: Vec<_> = from.iter().map(|p| clean(p)).collect();
                    let other = |(c, p): &(PathBuf, &PathBuf)| native(c).canonicalize().ok() != native(p).canonicalize().ok();
                    let also: Vec<_> = plain.into_iter().zip(&from).filter(other).map(|(c, _)| c).collect();
                    from.extend(also);
                }
                from
            }
        };
        (from, rest.into())
    }

    /// Whether a file with keys may be among what this word stands for, when that is too much to look through. Only its last part tells, since most
    /// files in such a folder are none.
    pub(crate) fn may_be_credentials(&self, word: &str, taken: Taken) -> bool {
        let last = word.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(word);
        let ends = SENSITIVE_ENDS.iter().filter_map(|e| e.last()).copied();
        let stores = KEY_STORES.iter().map(|end| format!("a.{end}"));
        let names: Vec<String> = SENSITIVE.iter().copied().chain([".env.local"]).chain(ends).map(String::from).chain(stores).collect();
        // What can't be read as a pattern stays in doubt.
        fits(last, Taken { again: true, loose: true, ..taken }).is_none_or(|f| names.iter().any(|n| f(n)))
    }

    /// Whether a word with `*`, `?` or `[` could stand for a file with keys, wherever the command looks for it.
    pub(crate) fn may_hold_credentials(&self, word: &str, taken: Taken) -> bool {
        has_wildcard(word) && word.split(['/', '\\']).any(|part| {
            // `*` and `i*` could be anything. What they stand for on disk is looked up.
            let known: String = part.chars().take_while(|c| !matches!(c, '*' | '?' | '[')).collect();
            let tells = known.starts_with('.') || known.len() > 2;
            let one = |fits: &dyn Fn(&str) -> bool| SENSITIVE.iter().chain(&[".env.local"]).any(|n| fits(n));
            tells && has_wildcard(part) && fits(part, taken).is_some_and(|f| one(&f))
        })
    }

    /// What the rules for reading say about the files that a command names, and the file that decides it.
    pub fn decide_reading(&self, files: &[String]) -> (Decision, Option<String>) {
        self.decide_reading_from(files, std::slice::from_ref(&self.project), Taken { again: true, ..Taken::default() })
    }

    /// The same if the command may name them from any of `bases`, the first of which is the project. A long command has
    /// thousands of words, so this lists each folder once instead of asking the disk about each word, and puts most paths
    /// together as text.
    pub(crate) fn decide_reading_from(&self, files: &[String], bases: &[PathBuf], taken: Taken) -> (Decision, Option<String>) {
        let about = |rules: &'_ [Rule]| rules.iter().filter(|r| r.pattern.is_some() && covers(r, "Read")).cloned().collect();
        let (deny, ask): (Vec<Rule>, Vec<Rule>) = (about(&self.deny), about(&self.ask));
        let (mut folders, mut asks, mut left) = (Folders::default(), None, MOST_LOOKS);
        let starts: Vec<Start> = bases.iter().map(|b| Start::new(&self.project, b, &mut folders)).collect();
        // Most rules are about one folder. Then only words that start above or below it need a closer look.
        let same = |t: &str| PathBuf::from(fold_if(taken.any_case, t));
        let roots: Vec<_> = deny.iter().chain(&ask).flat_map(|r| &r.roots).map(|r| same(&display(r))).collect();
        let near = |t: &String| roots.iter().any(|r| r.starts_with(same(t)) || same(t).starts_with(r));
        let far: Vec<_> = starts.iter().map(|s| !s.texts.iter().any(near)).collect();
        for file in files {
            let text = if cfg!(windows) { file.replace('\\', "/") } else { file.clone() };
            let below = plain_below(&text, taken.again);
            for (i, start) in starts.iter().take(if is_whole(&text, taken.again) { 1 } else { starts.len() }).enumerate() {
                let below = below.as_ref().filter(|(first, _)| start.has_no(first));
                if below.is_some() && far[i] {
                    continue;
                }
                let cost = if below.is_some() { 1 } else { ON_DISK };
                if i > 0 && left < cost {
                    asks.get_or_insert_with(|| file.clone());
                    continue;
                }
                left -= if i > 0 { cost } else { 0 };
                let texts = match below {
                    Some((_, below)) => start.texts.iter().map(|t| format!("{t}{below}")).collect(),
                    None => self.leads(start.folder, &text, &mut folders),
                };
                let lower: Vec<_> = texts.iter().filter(|_| taken.any_case).map(|t| t.to_lowercase()).collect();
                let ready: Vec<_> = texts.iter().map(Candidate::new).collect();
                let lower: Vec<_> = lower.iter().map(Candidate::new).collect();
                let fits = |r: &Rule, i: usize| matches_ready(r, &texts[i], &ready[i], lower.get(i));
                let any = |rules: &[Rule]| rules.iter().any(|r| (0..ready.len()).any(|i| fits(r, i)));
                if any(&deny) {
                    return (Decision::Deny, Some(file.clone()));
                }
                if asks.is_none() && any(&ask) {
                    asks = Some(file.clone());
                }
            }
        }
        (if asks.is_some() { Decision::Ask } else { Decision::Unset }, asks)
    }

    /// Whether a word of a command leads to a file with keys, as a link does whatever its own name is.
    pub(crate) fn links_to_credentials(&self, words: &[String], bases: &[PathBuf], taken: Taken) -> bool {
        let (mut folders, mut left) = (Folders::default(), MOST_LOOKS);
        let starts: Vec<Start> = bases.iter().map(|b| Start::new(&self.project, b, &mut folders)).collect();
        for word in words {
            let text = if cfg!(windows) { word.replace('\\', "/") } else { word.clone() };
            let below = plain_below(&text, taken.again);
            for (i, start) in starts.iter().take(if is_whole(&text, taken.again) { 1 } else { starts.len() }).enumerate() {
                // What is not in the folder is no link there.
                if below.as_ref().is_some_and(|(first, _)| start.has_no(first)) {
                    continue;
                }
                let cost = if i > 0 { ON_DISK } else { 0 };
                // Too much to look through, so it can't be told.
                if left < cost {
                    return true;
                }
                left -= cost;
                if self.leads(start.folder, &text, &mut folders).iter().any(|p| self.holds_credentials(Path::new(p))) {
                    return true;
                }
            }
        }
        false
    }

    /// The full path that a word of a command stands for if it is a path, with any `..` still in it. A relative word starts
    /// at `from`. The second part is another path that it can stand for on Windows.
    fn place(&self, from: &Path, text: &str) -> Option<(PathBuf, Option<PathBuf>)> {
        let text = if cfg!(windows) { text.replace('\\', "/") } else { text.into() };
        let bytes = text.as_bytes();
        if let Some(rest) = text.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/')) {
            return Some((self.home.as_ref()?.join(rest.trim_start_matches('/')), None));
        }
        // Git Bash writes C:/a as /c/a. For PowerShell it is a folder of the project's drive.
        let letter = bytes.len() > 1 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic();
        if cfg!(windows) && letter && matches!(bytes.get(2), None | Some(b'/')) {
            let full = format!("{}:/{}", &text[1..2], text[2..].trim_start_matches('/'));
            return Some((full.into(), Some(from.join(&text))));
        }
        // On Unix two slashes are the same as one.
        let bad = (cfg!(windows) && is_network(&text)) || text.contains('\0');
        (!bad).then(|| (from.join(&text), None))
    }

    /// Where a word of a command leads if it is a path, as text for matching: the full path, and where links lead it if
    /// there are some.
    fn leads(&self, from: &Path, text: &str, folders: &mut Folders) -> Vec<String> {
        let Some((full, other)) = self.place(from, text) else { return vec![] };
        let named = clean(&full);
        let real = folders.follow(&self.project, &named);
        // Unix follows a link before a `..` after it, so the path may lead elsewhere than its text says.
        let climbed = (cfg!(unix) && full.components().any(|c| c == Component::ParentDir)).then(|| folders.climb(&full));
        let other = other.map(|o| clean(&o));
        [Some(named), real, climbed, other].into_iter().flatten().map(|p| fold(&display(&p))).collect()
    }

    /// Whether a rule keeps this tool from some files, whichever they are.
    pub fn hides_files(&self, tool: &str) -> bool {
        self.deny.iter().chain(&self.ask).any(|r| covers(r, tool) && r.pattern.is_some())
    }

    /// Whether a search that was let through at `root` may look inside a file or folder below it. What the user agreed to
    /// for the root holds below it too; denied and other guarded places stay out.
    pub fn may_search(&self, tool: &str, root: &Paths, relative: &Path) -> bool {
        let below = |r: &PathBuf| if relative.as_os_str().is_empty() { r.clone() } else { r.join(relative) };
        let (real, named) = (root.real.iter().map(below).collect(), root.named.iter().map(below).collect());
        let here = Paths { real, named, texts: vec![] };
        let (on, at_root) = (Subject::Paths(&here), Subject::Paths(root));
        let denied = self.deny.iter().any(|r| covers(r, tool) && matches_any(r, &on));
        let asks = |r: &Rule| covers(r, tool) && matches_any(r, &on) && !matches_any(r, &at_root);
        let guarded = here.both().any(|p| self.holds_credentials(p)) && !root.both().any(|p| self.holds_credentials(p));
        !denied && !guarded && !here.both().any(|p| self.hides(p)) && !self.ask.iter().any(asks)
    }
}

/// Files and folders that the wildcards of one command may make the harness look at.
const MOST_ENTRIES: usize = 100_000;
/// Folders that the words of one command are looked for in.
const MOST_FOLDERS: usize = 128;
/// How often the words of one command are looked for in folders other than the project.
const MOST_LOOKS: usize = 200_000;
/// How many of those a look at the disk counts for.
const ON_DISK: usize = 20;

/// Whether a word is a path that doesn't depend on the folder that the command is in. `~1/a` can be one in that folder, which
/// only the second look knows.
fn is_whole(text: &str, again: bool) -> bool {
    let home = text.starts_with('~') && (!again || text.len() == 1 || text.starts_with("~/"));
    home || text.starts_with('/') || Path::new(text).is_absolute()
}

/// The first part of a relative word without `..`, and all of it as text to put after a folder.
fn plain_below(text: &str, again: bool) -> Option<(String, String)> {
    if is_whole(text, again) || text.contains([':', '\0']) || text.split('/').any(|p| p == "..") {
        return None;
    }
    let mut parts = text.split('/').filter(|p| !p.is_empty() && *p != ".").map(fold).peekable();
    let first = parts.peek()?.clone();
    Some((first, parts.map(|p| format!("/{p}")).collect()))
}

/// A folder that the words of a command may start from.
struct Start<'a> {
    folder: &'a Path,
    /// Its path as text for matching, and the one where links lead it.
    texts: Vec<String>,
    /// What is in it, if that is known. Nothing is in a folder that is not there.
    names: Option<Rc<Names>>,
}

impl Start<'_> {
    fn new<'a>(project: &Path, folder: &'a Path, folders: &mut Folders) -> Start<'a> {
        let real = folders.follow(project, folder);
        let text = |p: &Path| fold(&display(p)).trim_end_matches('/').to_string();
        let missing = || folder.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound).then(Rc::default);
        let names = folders.list(folder).or_else(missing);
        Start { folder, texts: [Some(folder), real.as_deref()].into_iter().flatten().map(text).collect(), names }
    }

    /// Whether this first part of a path is surely not there. Then nothing below it is a link. A short name such as
    /// PROGRA~1 is in no list.
    fn has_no(&self, first: &str) -> bool {
        !first.contains('~') && self.names.as_ref().is_some_and(|n| !n.contains_key(first))
    }
}

/// The most files and folders that are looked through for one command.
const MOST_BELOW: usize = 50_000;

/// The most entries of folders that are looked at only for whether they are links, which takes about a second.
const MOST_SKIMMED: usize = 2_000_000;

/// The links in folders that were looked at for one command.
struct Links {
    left: usize,
    seen: HashMap<PathBuf, Rc<[PathBuf]>>,
}

impl Links {
    /// Those in these folders that a name with wildcards stands for. `None` if there is too much to look at.
    fn matching(&mut self, folders: &[PathBuf], name: &str, taken: Taken) -> Option<Vec<PathBuf>> {
        let Some(fits) = fits(name, taken) else { return Some(vec![]) };
        let mut found = vec![];
        for folder in folders {
            if !self.seen.contains_key(folder) {
                let mut all = vec![];
                for e in std::fs::read_dir(native(folder)).into_iter().flatten().filter_map(Result::ok) {
                    self.left = self.left.checked_sub(1)?;
                    if e.file_type().is_ok_and(|t| t.is_symlink()) {
                        all.push(folder.join(e.file_name()));
                    }
                }
                self.seen.insert(folder.clone(), all.into());
            }
            let is_named = |p: &&PathBuf| p.file_name().is_some_and(|n| fits(&n.to_string_lossy()));
            found.extend(self.seen[folder].iter().filter(is_named).cloned());
        }
        Some(found)
    }
}

fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?', '['])
}

/// What is in the folders that were looked at: each name, and whether it can be a folder.
type Listed = HashMap<PathBuf, Rc<[(String, bool)]>>;

/// Lists a folder. `None` if it holds more than `left` allows.
fn list(folder: &Path, left: usize) -> Option<Rc<[(String, bool)]>> {
    let mut names = Vec::new();
    for e in std::fs::read_dir(native(folder)).into_iter().flatten().filter_map(Result::ok) {
        if names.len() == left {
            return None;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        names.push((name, e.file_type().is_ok_and(|t| !t.is_file())));
    }
    Some(names.into())
}

/// The paths below these folders that the parts, some with wildcards, stand for. With a slash at the end, only folders
/// count. `None` if there is too much to look at.
fn matching(
    mut all: Vec<PathBuf>,
    parts: &str,
    taken: Taken,
    left: &mut usize,
    listed: &mut Listed,
) -> Option<Vec<PathBuf>> {
    let any_kind = !parts.ends_with('/');
    let mut parts = parts.split('/').filter(|p| !p.is_empty()).peekable();
    while let Some(part) = parts.next() {
        if !has_wildcard(part) {
            all.iter_mut().for_each(|p| p.push(part));
            continue;
        }
        // A shell takes a wrong pattern as it is.
        let Some(fits) = fits(part, taken) else { return Some(vec![]) };
        // Then `**` is none or more folders, and at the end of a word also all that is in them.
        let every = taken.deep && part.len() > 1 && part.bytes().all(|b| b == b'*');
        let mut next = if every { all.clone() } else { Vec::new() };
        // The folders found by `**` are looked into too.
        let mut at = 0;
        while let Some(folder) = all.get(at).cloned() {
            at += 1;
            *left = left.checked_sub(1)?;
            let names = match listed.get(&folder) {
                Some(names) => names.clone(),
                None => listed.entry(folder.clone()).or_insert(list(&folder, *left)?).clone(),
            };
            *left = left.checked_sub(names.len())?;
            for (name, is_folder) in names.iter() {
                let hidden = name.starts_with('.') && !taken.dots && !part.starts_with('.');
                let leads_on = (any_kind && parts.peek().is_none()) || *is_folder;
                if !hidden && leads_on && fits(name) {
                    let path = folder.join(name);
                    // Links to folders are not gone into, so that one can't lead round in circles.
                    if every && *is_folder && !native(&path).is_symlink() {
                        all.push(path.clone());
                    }
                    next.push(path);
                }
            }
        }
        all = next;
    }
    Some(all)
}

fn has_part(path: &Path, names: &[&str]) -> bool {
    // The length first: a long command has thousands of paths to look at.
    let is = |s: &str| names.iter().any(|n| n.len() == s.len() && s.eq_ignore_ascii_case(n));
    path.components().any(|c| c.as_os_str().to_str().is_some_and(is))
}

/// Whether a rule with a pattern is about this path, which must be folded.
fn matches_path(r: &Rule, path: &str) -> bool {
    matches_ready(r, path, &Candidate::new(path), None)
}

/// The same for a path that was made ready for matching, which takes longer than the matching. `lower` is the same in lower
/// case, if letter case doesn't count.
fn matches_ready(r: &Rule, path: &str, ready: &Candidate, lower: Option<&Candidate>) -> bool {
    r.pattern.as_ref().is_some_and(|p| p.is_match_candidate(ready) || lower.is_some_and(|l| r.loose.is_match_candidate(l)))
        && !r.not_in.as_ref().is_some_and(|d| Path::new(path).starts_with(d))
}

/// A command in every spelling that a deny or ask rule should match.
struct Spelled {
    texts: Vec<String>,
    /// Whether these are all. A very long command has too many, and every rule then counts as matching it.
    all: bool,
    /// Whether a program in it takes names in any letter case, also outside Windows.
    any_case: bool,
}

impl Spelled {
    fn new(command: &str) -> Self {
        let read = effects::readings(command);
        let split = read.split([';', '|', '&', '\n', '\r', '`', '(', ')', '{', '}']);
        let (plain, all) = effects::plainly(command);
        let texts = std::iter::once(command).chain(split.map(str::trim)).chain(plain.iter().map(String::as_str)).map(fold);
        Self { texts: texts.collect(), all, any_case: effects::like_windows(command) }
    }

    fn matches(&self, pattern: &GlobSet, loose: &GlobSet) -> bool {
        !self.all || self.texts.iter().any(|t| pattern.is_match(t) || (self.any_case && loose.is_match(t.to_lowercase())))
    }
}

fn matches_any(r: &Rule, on: &Subject) -> bool {
    let Some(p) = &r.pattern else { return true };
    match on {
        Subject::Paths(ps) => ps.both().any(|x| matches_path(r, &fold(&display(x)))),
        Subject::Command(c) => Spelled::new(c).matches(p, &r.loose),
        Subject::Host(h) => p.is_match(fold(h)),
        Subject::Server(s) => inner(&r.text) == Some(s) || p.is_match(fold(s)),
        Subject::Nothing => false,
    }
}

fn matches_all(r: &Rule, on: &Subject) -> bool {
    // Its name says nothing about which server it is, and a pattern could fit another one.
    if let Subject::Server(s) = on {
        return inner(&r.text) == Some(s);
    }
    let Some(p) = &r.pattern else { return true };
    match on {
        Subject::Paths(ps) => !ps.real.is_empty() && ps.real.iter().all(|x| p.is_match(fold(&display(x)))),
        // In PowerShell, `--%` ends all quotes, and in cmd these are none.
        Subject::Command(c) => is_simple(c, r.name == "Bash") && p.is_match(c.trim()),
        Subject::Host(h) => p.is_match(fold(h)),
        Subject::Server(_) | Subject::Nothing => false,
    }
}

/// A path as people write it, without the prefix Windows adds to resolved paths.
pub fn display(path: &Path) -> String {
    let s = native(path).to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('\\', "/") } else { s }
}

/// A path for other programs, many of which don't know the prefix Windows adds to resolved paths.
pub fn native(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) if cfg!(windows) => match s.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}").into(),
            None => s.strip_prefix(r"\\?\").unwrap_or(s).into(),
        },
        _ => path.into(),
    }
}

/// Whether Windows would take this as a path on another computer or a device.
fn is_network(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 2 && b[..2].iter().all(|c| matches!(c, b'/' | b'\\')) && !text.starts_with(r"\\?\")
}

/// The same for a whole path, which can have the prefix that Windows adds.
fn is_far(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let is_drive = |t: &str| t.as_bytes().get(1) == Some(&b':');
    cfg!(windows) && text.strip_prefix(r"\\?\").map_or(is_network(&text), |t| !is_drive(t))
}

/// Whether a full path is on another computer, or a link on the way leads there. Found out without opening anything there, so ask
/// this before you open a path that the user has not agreed to.
pub fn is_elsewhere(path: &Path) -> bool {
    is_far(path) || leads_away(path, 40)
}

/// Whether a link on the way leads to another computer. Only opening such a path can send the user's sign-in there.
fn leads_away(path: &Path, hops: u32) -> bool {
    let mut at = PathBuf::new();
    for c in path.components() {
        at.push(c);
        if !matches!(c, Component::Normal(_)) || !at.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            continue;
        }
        let Ok(to) = std::fs::read_link(&at) else { continue };
        let text = to.to_string_lossy();
        let to_share = text.get(..8).is_some_and(|s| s.eq_ignore_ascii_case(r"\\?\UNC\"));
        if hops == 0 || to_share || (cfg!(windows) && is_network(&text)) {
            return true;
        }
        let target = clean(&at.parent().unwrap_or(&at).join(&to));
        if leads_away(&target, hops - 1) {
            return true;
        }
    }
    false
}

/// Removes `.` and `..` from the text of a path, as Windows does, so that a missing folder can't hide where it leads.
pub(crate) fn clean(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            c => plain.push(c),
        }
    }
    plain
}

/// Whether Windows gives this name a meaning of its own, or lets most programs only see a part of it. The resolved paths
/// here would make such a file all the same, and then hardly anything could open or delete it.
fn is_odd_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    let digit = |n: &str| n.chars().count() == 1 && "123456789\u{b9}\u{b2}\u{b3}".contains(n);
    let port = ["COM", "LPT"].iter().any(|p| stem.strip_prefix(p).is_some_and(digit));
    let device = port || matches!(&*stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$");
    device || (name.ends_with(['.', ' ']) && !matches!(name, "." | ".."))
}

/// What is in a folder: each name, as it counts for matching, and whether it is a link.
type Names = HashMap<String, bool>;

/// The folders that were looked at. `None` for one that can't be listed.
#[derive(Default)]
struct Folders(HashMap<PathBuf, Option<Rc<Names>>>);

impl Folders {
    fn list(&mut self, folder: &Path) -> Option<Rc<Names>> {
        let read = |folder: &Path| {
            let one = |e: io::Result<std::fs::DirEntry>| {
                let e = e?;
                Ok((fold(&e.file_name().to_string_lossy()), e.file_type()?.is_symlink()))
            };
            std::fs::read_dir(folder).ok()?.map(one).collect::<io::Result<_>>().ok().map(Rc::new)
        };
        self.0.entry(folder.into()).or_insert_with(|| read(folder)).clone()
    }

    /// Where a full path with `..` leads on Unix.
    fn climb(&mut self, full: &Path) -> PathBuf {
        let mut at = PathBuf::new();
        for c in full.components() {
            match c {
                Component::ParentDir => _ = at.pop(),
                Component::CurDir => {}
                Component::Normal(name) => {
                    let text = fold(&name.to_string_lossy());
                    let link = self.list(&at).is_none_or(|l| l.get(&text) == Some(&true));
                    at.push(name);
                    if let Some(real) = link.then(|| at.canonicalize().ok()).flatten() {
                        at = real;
                    }
                }
                c => at.push(c),
            }
        }
        at
    }

    /// Where links lead a full path. `None` if there are none in it, or if that can't be found out.
    fn follow(&mut self, project: &Path, plain: &Path) -> Option<PathBuf> {
        let slow = || follow(plain).ok();
        // The project's own path has no links.
        let (mut at, rest) = match plain.strip_prefix(project) {
            Ok(rest) => (project.to_path_buf(), rest),
            Err(_) => (PathBuf::new(), plain),
        };
        for c in rest.components() {
            if let Component::Normal(name) = c {
                let name = fold(&name.to_string_lossy());
                match self.list(&at).map(|l| l.get(&name).copied()) {
                    // A short name such as PROGRA~1 is in no list.
                    None | Some(Some(true)) => return slow(),
                    Some(None) if name.contains('~') => return slow(),
                    Some(None) => return None,
                    Some(Some(false)) => {}
                }
            }
            at.push(c);
        }
        None
    }
}

/// The real path of a file that may not exist yet, and its full path as the text named it. Paths on other computers are
/// refused before anything touches them, unless the project itself is there.
fn resolve(project: &Path, text: &str) -> Result<(PathBuf, PathBuf), String> {
    let bad = |why: &str| Err(format!("The path {text:?} can't be used: {why}."));
    if text.is_empty() {
        return bad("the path is empty");
    }
    if text.contains('\0') {
        return bad("it holds a character that no path has");
    }
    let home = display(project);
    let slashes = if cfg!(windows) { text.replace('\\', "/") } else { text.into() };
    let mut full = project.join(text);
    if is_network(text) {
        // On Unix two slashes are the same as one.
        let within = slashes.strip_prefix(&home).filter(|r| is_network(&home) && (r.is_empty() || r.starts_with('/')));
        match within {
            Some(rest) => full = project.join(rest.trim_start_matches('/')),
            None if cfg!(windows) || text.starts_with(r"\\") => {
                return bad("network and device paths are not supported");
            }
            None => {}
        }
    }
    let after_drive = if text.as_bytes().get(1) == Some(&b':') { &text[2..] } else { text };
    if cfg!(windows) && (after_drive.contains(':') || text.starts_with(r"\\?\")) {
        return bad("it names a hidden stream or a device");
    }
    if cfg!(windows) && slashes.split('/').any(is_odd_name) {
        return bad("Windows keeps names such as nul for devices, and allows no dot or space at the end of a name");
    }
    let plain = clean(&full);
    match follow(&plain) {
        Ok(real) => Ok((real, plain)),
        Err(why) => bad(&why),
    }
}

/// Where a full path really leads.
fn follow(plain: &Path) -> Result<PathBuf, String> {
    if leads_away(plain, 40) {
        return Err("a link on the way leads to another computer".into());
    }
    let mut missing = Vec::new();
    let mut at = plain;
    loop {
        match at.canonicalize() {
            Ok(real) => {
                let mut real = real;
                real.extend(missing.iter().rev());
                return Ok(real);
            }
            // A link that leads nowhere would be followed on writing, to a place nobody checked.
            Err(_) if at.symlink_metadata().is_ok_and(|m| m.is_symlink()) => return Err("it is a broken link".into()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.to_string()),
            Err(_) => match (at.file_name(), at.parent()) {
                (Some(name), Some(up)) => {
                    missing.push(name.to_owned());
                    at = up;
                }
                _ => return Err("the drive does not exist".into()),
            },
        }
    }
}

/// All files of a model. One that is split names its parts `…-00001-of-00003.gguf`.
pub fn model_parts(first: &Path) -> Vec<PathBuf> {
    let split = || {
        let name = first.file_name()?.to_str()?;
        let rest = name.strip_suffix(".gguf")?;
        let (head, count) = rest.rsplit_once("-of-")?;
        let start = head.strip_suffix("00001")?;
        let number: u32 = count.parse().ok().filter(|n| count.len() == 5 && (2..1000).contains(n))?;
        Some((1..=number).map(|i| first.with_file_name(format!("{start}{i:05}-of-{count}.gguf"))).collect())
    };
    split().unwrap_or_else(|| vec![first.into()])
}

/// Whether this is a library by its name. Programs load those that lie beside them, so they are as much of a program as its own file.
pub fn is_library(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    [".dll", ".so", ".dylib"].iter().any(|end| name.ends_with(end)) || name.contains(".so.")
}

/// What happens to a file or folder.
enum Reach<'a> {
    /// Only itself, so a folder does not count for what is in it.
    Own,
    /// All that is in it, too.
    Holds,
    /// The same, but it is not sure. Then a folder far above only leads to a question, or no archive could be unpacked in the home folder.
    Perhaps,
    /// None of this: it only asks whether something lies in it, at any depth.
    Near,
    /// The same, but if it is a folder that is there already, only what has these names in it.
    Gets(&'a [String]),
    /// Only what fits one of these names, at any depth, and all that is in that.
    Finds(&'a [String]),
}

/// What to say about a path that a command may change like this. With `true`, letter case doesn't count.
type On<'a, T> = dyn Fn(&Path, &Reach, bool) -> Option<T> + 'a;

/// A file that is closed, or a folder that holds one. Without `sure`, a call only might change it.
pub(crate) struct Hit {
    pub file: PathBuf,
    pub sure: bool,
}

/// What [`Settings::close`] closes, as the files say it now.
struct Closed {
    any_case: bool,
    paths: Vec<PathBuf>,
    /// Folders in which libraries are closed too, also those that are not there yet.
    beside: Vec<PathBuf>,
    /// Whether there is a folder yet for one of the files that say what is closed.
    is_set_up: bool,
}

impl Closed {
    /// Settings are small. A model can be named without an end that says so, and is not read.
    const MOST: u64 = 1024 * 1024;

    fn now(files: &[PathBuf]) -> Closed {
        let is_set_up = files.iter().any(|f| f.parent().is_some_and(Path::exists));
        let mut all = Closed { any_case: false, paths: vec![], beside: vec![], is_set_up };
        for file in files {
            all.add(file.parent().unwrap_or(file));
            for named in named_in(file) {
                model_parts(&named).iter().for_each(|p| all.add(p));
                named_in(&named).iter().flat_map(|n| model_parts(n)).for_each(|p| all.add(&p));
            }
        }
        all
    }

    fn add(&mut self, path: &Path) {
        for path in [path.to_path_buf(), end_of(path)] {
            let path = PathBuf::from(fold(&display(&path)));
            if self.paths.contains(&path) {
                continue;
            }
            self.beside.extend(path.parent().map(PathBuf::from));
            self.paths.push(path);
        }
    }

    /// The same for programs that take names in any letter case.
    fn in_any_case(&self) -> Closed {
        let lower = |all: &[PathBuf]| all.iter().map(|p| fold_if(true, &display(p)).into()).collect();
        Closed { any_case: true, paths: lower(&self.paths), beside: lower(&self.beside), is_set_up: self.is_set_up }
    }

    /// The folders on the way to what is closed that a command may go to by these words, as with `$(dirname /a/b)` and `$(echo /a)/b`.
    /// The others of the command may say where that begins. `place` says where a word leads. With `any_case`, letter case doesn't count,
    /// but the folders are named as they are on disk.
    fn folders_by(&self, words: &[String], others: &[String], any_case: bool, place: impl Fn(&str) -> Option<PathBuf>) -> Vec<String> {
        if words.is_empty() {
            return vec![];
        }
        let same = |p: &Path| PathBuf::from(fold_if(any_case, &display(p)));
        let pieces: HashSet<String> = words.iter().flat_map(|w| w.split(['/', '\\'])).map(|p| fold_if(any_case, p)).collect();
        let any = pieces.iter().any(|p| has_wildcard(p));
        let is_path = |w: &&String| w.contains(['/', '\\', '~']) || w.contains("..");
        let places = |all: &[String]| all.iter().filter(is_path).filter_map(|w| place(w)).map(|p| same(&p)).collect::<HashSet<_>>();
        let closed: Vec<_> = self.paths.iter().map(|p| same(p)).collect();
        let above = |p: &Path| closed.iter().any(|q| q.starts_with(p));
        let own: HashSet<PathBuf> = places(words).iter().flat_map(|p| p.ancestors().map(PathBuf::from).collect::<Vec<_>>()).filter(|p| above(p)).collect();
        let near: HashSet<PathBuf> = places(others).into_iter().filter(|p| above(p)).collect();
        let mut found = vec![];
        for path in self.paths.iter().chain(&self.beside) {
            for on_disk in path.ancestors() {
                let folder = same(on_disk);
                let below = |n: &PathBuf| folder != *n && folder.strip_prefix(n).is_ok_and(|rest| any || rest.iter().all(|p| p.to_str().is_some_and(|p| pieces.contains(p))));
                let leads = own.contains(&folder) || own.iter().chain(&near).any(below);
                let text = display(on_disk);
                if leads && !found.contains(&text) && on_disk.is_dir() {
                    found.push(text);
                }
            }
        }
        found
    }

    /// Whether a change like this is one to what is closed, and whether that is sure. If it only might be one, it is asked about.
    fn on(&self, path: &Path, reach: &Reach) -> Option<Hit> {
        let folded = fold_if(self.any_case, &display(path));
        let own = Path::new(&folded);
        let is_beside = |folder: &Path| self.beside.iter().any(|b| b == folder);
        let is_own = self.paths.iter().any(|p| own.starts_with(p)) || (is_library(own) && own.parent().is_some_and(is_beside));
        let near = || self.paths.iter().any(|p| p.starts_with(own));
        let next_to = || self.paths.iter().any(|p| p.parent() == Some(own));
        // As long as nothing is there, a folder far above can be replaced: that changes nothing, so a yes counts.
        let holds = || near().then(|| self.is_set_up || next_to());
        let sure = if is_own { Some(true) } else { match reach {
            Reach::Own => None,
            Reach::Near => near().then_some(true),
            Reach::Holds => holds(),
            Reach::Perhaps => near().then(next_to),
            Reach::Gets(_) if path.is_dir() && !near() => None,
            Reach::Gets(names) if path.is_dir() => {
                let next: Vec<_> = self.paths.iter().filter_map(|p| p.strip_prefix(own).ok()?.iter().next()?.to_str()).collect();
                // A `*` alone says nothing about what gets there.
                let is_far = !next_to();
                let (any, names): (Vec<&String>, Vec<_>) = names.iter().partition(|name| is_far && name.chars().all(|c| c == '*'));
                let gets = names.iter().any(|name| {
                    // Some file systems take no account of letter case.
                    let fits = has_wildcard(name).then(|| cased(name, false, true).ok()).flatten();
                    // With a wildcard at the end, it can be a library, too.
                    let any_end = name.rsplit('.').next().is_some_and(has_wildcard);
                    next.iter().any(|n| n.eq_ignore_ascii_case(name) || fits.as_ref().is_some_and(|f| f.is_match(n)))
                        || (is_beside(own) && (any_end || is_library(Path::new(name))))
                });
                (gets || !any.is_empty()).then_some(gets)
            }
            Reach::Gets(_) => holds(),
            Reach::Finds(names) => names.iter().filter_map(|name| {
                let Ok(fits) = cased(name, false, true) else { return Some(true) };
                let is_found = |p: &Path| p.strip_prefix(own).is_ok_and(|p| p.iter().any(|part| part.to_str().is_none_or(|n| fits.is_match(n))));
                // The folder itself is found, too, by its name.
                let itself = [".", ".."].iter().any(|n| fits.is_match(n)) || own.file_name().and_then(|n| n.to_str()).is_some_and(|n| fits.is_match(n));
                let any_end = name.rsplit('.').next().is_some_and(has_wildcard);
                let found = self.paths.iter().any(|p| is_found(p))
                    || ((any_end || is_library(Path::new(name))) && self.beside.iter().any(|b| b.starts_with(own)));
                if found { Some(true) } else { itself.then(holds).flatten() }
            }).max(),
        } };
        sure.map(|sure| Hit { file: path.into(), sure })
    }
}

/// The files that a JSON file names, at any depth: by a whole path, or by one from its own folder or from the one that it calls `cwd`.
/// None if it can't be read, since nothing can be started by it then.
fn named_in(file: &Path) -> Vec<PathBuf> {
    fn walk(value: &serde_json::Value, from: &[PathBuf], found: &mut Vec<PathBuf>) {
        match value {
            serde_json::Value::String(s) if !s.is_empty() && s.len() < 5000 => {
                // Windows starts a program also without the end of its name.
                let ends = if cfg!(windows) { &["", ".exe"][..] } else { &[""] };
                let all = from.iter().flat_map(|f| ends.iter().map(move |end| f.join(format!("{s}{end}"))));
                found.extend(all.filter(|p| p.is_file()));
            }
            serde_json::Value::Array(all) => all.iter().for_each(|v| walk(v, from, found)),
            serde_json::Value::Object(all) => all.values().for_each(|v| walk(v, from, found)),
            _ => {}
        }
    }
    let mut found = vec![];
    let is_json = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if is_json && file.metadata().is_ok_and(|m| m.is_file() && m.len() <= Closed::MOST) {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) {
            let own = file.parent().unwrap_or(file);
            let from: Vec<_> = value["cwd"].as_str().map(|cwd| own.join(cwd)).into_iter().chain([own.to_path_buf()]).collect();
            walk(&value, &from, &mut found);
        }
    }
    found
}

/// Where a path leads, also if its end is not there yet.
fn end_of(path: &Path) -> PathBuf {
    follow(path).unwrap_or_else(|_| path.into())
}
