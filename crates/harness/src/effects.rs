//! What a shell command does, as far as its words show.
//!
//! This is a guess from the text and cannot be complete: a script or an unusual spelling hides its effects (A1 in
//! spec/COVERAGE.md). It leans towards reporting too much, which only leads to a question that shows the exact command.
//! `GitCommit` is different: without git-ai it is a refusal, so it is only reported where git would really commit.

use misan_gate::XEffect;

/// The files on this computer that a command seems to name, such as `.env` in `curl -F file=@.env`. Not the key that a
/// program only uses to get in, and not places on another computer, such as `host:.env`.
pub fn files(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for words in simple(text) {
        let enters = words.iter().any(|w| matches!(program(w).to_lowercase().as_str(), "ssh" | "scp" | "sftp"));
        let uses = |w: &String| (enters && w == "-i") || matches!(w.as_str(), "--key" | "--cert" | "--netrc-file");
        for (i, word) in words.iter().enumerate() {
            // `$env:HOME/a` in PowerShell is a place here. Its `$` is gone by now.
            let away = word.find(':').is_some_and(|at| {
                at > 1 && !word[..at].contains(['=', '/', '\\']) && !word[..at].eq_ignore_ascii_case("env")
            });
            if !away && !(i > 0 && uses(&words[i - 1])) {
                found.extend(word.split(['=', '@', ',', ';']).filter(|p| !p.is_empty()).map(String::from));
            }
        }
    }
    found
}

/// Whether a command runs files that it doesn't name, such as tests or a build.
pub fn runs_any(text: &str) -> bool {
    const RUNNERS: &[&str] = &[
        "make", "nmake", "ninja", "cmake", "ctest", "msbuild", "just", "npm", "pnpm", "yarn", "bun", "npx", "cargo", "go",
        "dotnet", "gradle", "gradlew", "mvn", "mvnw", "pytest", "tox", "nox", "unittest", "rake", "docker", "docker-compose",
    ];
    commands(text).iter().flatten().any(|w| RUNNERS.contains(&program(w)))
}

/// Splits a command into the simple commands it seems to contain, each as lower-case words without quotes.
fn commands(text: &str) -> Vec<Vec<String>> {
    let lower = |w: Vec<String>| w.iter().map(|w| w.to_lowercase()).collect();
    simple(text).into_iter().map(lower).collect()
}

/// Characters that end one command and may start another.
fn ends(c: char) -> bool {
    matches!(c, ';' | '|' | '&' | '\n' | '\r' | '(' | ')' | '{' | '}' | '`' | '$')
}

/// The text, and below it the same as a shell may read it: a line goes on after a backslash or backtick at its end, and
/// quotes make one word, of which only the last part is kept if it is a path with spaces. Which shell will run it is not
/// known here, so both ways count.
pub fn readings(text: &str) -> String {
    let joined = text.replace("\r\n", "\n").replace("\\\n", "").replace("`\n", " ").replace("\\ ", "_");
    let mut all = format!("{text}\n");
    let splits = |c: char| c.is_whitespace() || ends(c);
    let mut rest = joined.as_str();
    while let Some(at) = rest.find(['\'', '"']) {
        let quote = &rest[at..at + 1];
        let Some((word, after)) = rest[at + 1..].split_once(quote) else { break };
        all += &rest[..at];
        all += &if word.contains(splits) { program(word).replace(splits, "_") } else { word.into() };
        rest = after;
    }
    all + rest
}

fn simple(text: &str) -> Vec<Vec<String>> {
    let plain: String = readings(text)
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '^'))
        .map(|c| if ends(c) { '\n' } else { c })
        .collect();
    let words = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
    plain.lines().map(words).filter(|w| !w.is_empty()).collect()
}

/// How many of the words may be the program: the first, and those after `X=1`, `sudo` and the like.
fn starts(words: &[String]) -> usize {
    const BEFORE: &[&str] = &[
        "sudo", "doas", "env", "nohup", "time", "command", "exec", "builtin", "xargs", "nice", "timeout", "stdbuf", "bash",
        "sh", "zsh", "dash", "cmd", "powershell", "pwsh", "start", "eval", "then", "do", "else", "!", "if", "while",
    ];
    let before = |(i, w): (usize, &String)| {
        let option = i > 0 && (w.starts_with(['-', '/']) || w.starts_with(|c: char| c.is_ascii_digit()));
        let sets = w.split_once('=').is_some_and(|(n, _)| n.chars().all(|c| c.is_alphanumeric() || c == '_'));
        option || sets || BEFORE.contains(&program(w).to_lowercase().as_str())
    };
    words.len().min(words.iter().enumerate().take_while(|w| before(*w)).count() + 1)
}

/// Each command in the text in its plainest spelling, for the user's deny and ask rules: one space between words, no
/// quotes, no folder before the program, and nothing before it such as `X=1` or `sudo`.
pub fn plain(text: &str) -> Vec<String> {
    let from = |words: &[String], i: usize| {
        std::iter::once(program(&words[i])).chain(words[i + 1..].iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    };
    simple(text).iter().flat_map(|words| (0..starts(words)).map(|i| from(words, i))).collect()
}

/// The name of a program without its folder and without the ending that Windows lets people leave out.
fn program(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    match name.rsplit_once('.') {
        Some((n, end)) if ["exe", "cmd", "bat", "ps1", "com"].iter().any(|e| end.eq_ignore_ascii_case(e)) => n,
        _ => name,
    }
}

/// Whether git would make a commit with these arguments.
fn commits(rest: &[String]) -> bool {
    let mut words = rest.iter().map(String::as_str);
    let command = loop {
        match words.next() {
            Some("-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env") => _ = words.next(),
            Some(w) if w.starts_with('-') => {}
            w => break w,
        }
    };
    let command = command.unwrap_or("");
    let never = |w: &str| match w {
        "-h" | "--help" => true,
        "--dry-run" => command == "commit",
        "--abort" | "--quit" | "--no-commit" => command != "commit",
        "--ff-only" | "--squash" => command == "merge",
        "-n" => matches!(command, "cherry-pick" | "revert"),
        _ => false,
    };
    matches!(command, "commit" | "merge" | "rebase" | "cherry-pick" | "revert" | "am") && !words.any(never)
}

pub fn of_command(text: &str) -> Vec<XEffect> {
    let mut found = Vec::new();
    for words in commands(text) {
        if (0..starts(&words)).any(|i| program(&words[i]) == "git" && commits(&words[i + 1..])) {
            found.push(XEffect::GitCommit);
        }
        // Any word may be the program: `sudo rm`, `xargs rm`, `bash -c "rm a"`, `X=1 rm`.
        for (i, word) in words.iter().enumerate() {
            of_program(program(word), &words[i + 1..], &mut found);
        }
    }
    let mut seen = Vec::new();
    found.retain(|e| {
        let kind = std::mem::discriminant(e);
        !seen.contains(&kind) && {
            seen.push(kind);
            true
        }
    });
    found
}

/// Whether a command seems to send something to another computer.
pub fn sends(text: &str) -> bool {
    const SENDERS: &[&str] = &[
        "curl", "wget", "iwr", "invoke-webrequest", "irm", "invoke-restmethod", "ssh", "scp", "sftp", "rsync", "ftp", "nc",
        "ncat", "telnet", "send-mailmessage",
    ];
    text.contains("://") || commands(text).iter().flatten().any(|w| SENDERS.contains(&program(w)))
}

fn of_program(name: &str, rest: &[String], found: &mut Vec<XEffect>) {
    use XEffect::*;
    let has = |w: &str| rest.iter().any(|r| r == w);
    let installs = has("install") || has("add") || has("i");
    match name {
        "git" => {
            if has("push") {
                found.push(GitPush);
            }
            let skips = has("--no-verify") || (has("commit") && has("-n"));
            if skips || rest.iter().any(|r| r.starts_with("core.hookspath")) {
                found.push(SkipGitHooks);
            }
            let drops = has("checkout") || has("restore") || has("clean") || has("stash");
            if drops || (has("reset") && has("--hard")) || ((has("branch") || has("update-ref")) && has("-d")) {
                found.push(DestructiveEdit);
            }
            // With a name and a value it writes a setting for all projects.
            let reads = ["get", "list", "--list", "-l"].iter().any(|w| has(w)) || rest.iter().any(|w| w.starts_with("--get"));
            let words = rest.iter().skip_while(|w| *w != "config").skip(1).filter(|w| !w.starts_with('-')).count();
            if (has("--global") || has("--system")) && words > 1 && !reads {
                found.push(StandingRule);
            }
        }
        "rm" | "rmdir" | "rd" | "del" | "erase" | "ri" | "unlink" | "shred" | "remove-item" | "clear-recyclebin"
        | "-delete" | "format-volume" | "clear-disk" | "diskpart" => found.push(PermanentDelete),
        "dd" if rest.iter().any(|w| w.starts_with("of=")) => found.push(PermanentDelete),
        n if n.starts_with("mkfs") || n.ends_with("]::delete") => found.push(PermanentDelete),
        "truncate" | "clear-content" | "clc" => found.push(DestructiveEdit),
        "cp" | "mv" | "copy" | "move" if has("/dev/null") => found.push(DestructiveEdit),
        "setx" | "crontab" | "register-scheduledtask" | "new-service" => found.push(StandingRule),
        "schtasks" if has("/create") || has("/change") || has("/delete") => found.push(StandingRule),
        "reg" if has("add") || has("delete") || has("import") => found.push(StandingRule),
        "set-executionpolicy" => found.push(ModifySecuritySettings),
        "npm" | "pnpm" | "yarn" | "bun" | "pip" | "pip3" | "uv" | "cargo" | "gem" | "go" if installs => {
            found.push(InstallThirdPartyCode)
        }
        "npx" | "uvx" | "bunx" | "pipx" => found.push(InstallThirdPartyCode),
        "winget" | "choco" | "scoop" | "apt" | "apt-get" | "brew" | "dnf" | "pacman" | "msiexec" if !rest.is_empty() => {
            found.push(InstallSoftware)
        }
        "curl" | "wget" | "iwr" | "invoke-webrequest" | "irm" | "invoke-restmethod" | "start-bitstransfer" => {
            found.push(Download)
        }
        "taskkill" | "kill" | "pkill" | "killall" | "stop-process" | "spps" | "shutdown" | "reboot" | "poweroff"
        | "stop-computer" | "restart-computer" => found.push(StopForeignProcess),
        "set-mppreference" | "netsh" | "ufw" | "set-netfirewallprofile" => found.push(DisableProtection),
        _ => {}
    }
}
