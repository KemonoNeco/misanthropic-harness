//! Whether a command uses the network in one of the usual ways.
//!
//! `sends` only knows the programs whose addresses can be read well. Here, what may reach another computer counts, also
//! without an address, as in `git push`. A script in a file, a program of the project and unusual spellings stay unseen.

use super::{behind_options, is_harmless, program, sends, spoken, tokens, Token};
use crate::guard::is_here;

/// Programs that are there to reach other computers, whatever their arguments are.
const ALWAYS: &[&str] = &[
    "ansible", "ansible-playbook", "aria2c", "aws", "az", "azcopy", "bitsadmin", "bunx", "cloudflared", "connect-pssession",
    "croc", "dig", "enter-pssession", "etsn", "find-module", "find-package", "firebase", "flyctl", "gcloud", "glab",
    "gsutil", "heroku", "hf", "host", "http", "https", "huggingface-cli", "install-module", "install-package",
    "install-psresource", "install-script", "kubectl", "lftp", "mail", "mailx", "mosh", "msmtp", "mutt", "netcat",
    "netlify", "new-pssession", "ngrok", "npx", "nslookup", "nsn", "oras", "pipx", "plink", "pscp", "psexec", "psftp",
    "publish-module", "publish-psresource", "publish-script", "putty", "rclone", "rcp", "resolve-dnsname", "rsh", "s3cmd",
    "save-module", "sendmail", "skopeo", "smbclient", "socat", "start-bitstransfer", "swaks", "tftp", "twine",
    "update-module", "uvx", "vercel", "whois", "winrs", "winscp", "wrangler", "xh",
];

/// Programs that only ask whether a computer answers. Asking this one is a usual way to wait in Windows.
const PINGS: &[&str] = &["ping", "test-connection", "test-netconnection", "tnc", "tracert", "traceroute"];

/// Programs for databases, which reach another computer only if one is named.
const DATABASES: &[&str] = &[
    "createdb", "dropdb", "mariadb", "mariadb-dump", "mongodump", "mongosh", "mysql", "mysqldump", "pg_dump", "pg_dumpall",
    "pg_restore", "psql", "redis-cli", "sqlcmd",
];

/// Programs that only do so with some of their commands.
const WITH: &[(&[&str], &[&str])] = &[
    (&["git"], &["clone", "fetch", "fetch-pack", "ls-remote", "p4", "pull", "push", "send-email", "send-pack", "svn"]),
    (&["npm", "pnpm", "yarn", "bun"], &[
        "access", "add", "adduser", "audit", "ci", "create", "deprecate", "dist-tag", "dlx", "i", "info", "install", "login",
        "outdated", "owner", "ping", "publish", "search", "unpublish", "update", "upgrade", "view", "whoami", "x",
    ]),
    (&["npm"], &["exec"]),
    (&["pip", "pip3"], &["download", "index", "install", "search", "wheel"]),
    (&["uv", "poetry", "composer", "pipenv", "pdm", "bundle", "conda", "mamba"], &[
        "add", "install", "lock", "pip", "publish", "require", "sync", "tool", "update",
    ]),
    (&["cargo"], &["add", "fetch", "install", "login", "owner", "publish", "search", "update", "yank"]),
    (&["go"], &["get"]),
    (&["gem"], &["fetch", "install", "push", "search", "update"]),
    (&["dotnet"], &["nuget", "restore"]),
    (&["docker", "podman"], &["build", "login", "pull", "push", "run", "search"]),
    (&["helm"], &["install", "pull", "push", "repo", "upgrade"]),
    (&["terraform", "tofu"], &["apply", "destroy", "init", "plan"]),
    (&["hg"], &["clone", "in", "incoming", "out", "outgoing", "pull", "push"]),
    (&["svn"], &["checkout", "ci", "co", "commit", "copy", "export", "import", "list", "log", "ls", "switch", "up", "update"]),
    (&["brew", "winget", "choco", "scoop", "apt", "apt-get", "apk", "dnf", "yum", "zypper", "rustup"], &[
        "add", "install", "search", "update", "upgrade",
    ]),
    (&["nuget"], &["install", "push", "restore", "search"]),
    (&["openssl"], &["ocsp", "s_client", "s_server"]),
    (&["net"], &["use"]),
];

/// Commands that have commands of their own. Those can stand anywhere behind, as in `docker compose -f a.yml push`.
const WITHIN: &[(&[&str], &str, &[&str])] = &[
    (&["docker", "podman"], "compose", COMPOSE),
    (&["docker", "podman"], "image", &["build", "pull", "push"]),
    (&["docker", "podman"], "buildx", &["bake", "build", "imagetools"]),
    (&["docker", "podman"], "manifest", &["create", "inspect", "push"]),
    (&["docker", "podman"], "plugin", &["install", "push", "upgrade"]),
    (&["git"], "lfs", &["fetch", "pull", "push"]),
    (&["git"], "remote", &["prune", "show", "update"]),
    (&["git"], "submodule", &["add", "update"]),
    (&["git"], "subtree", &["add", "pull", "push"]),
    (&["go"], "mod", &["download", "tidy", "vendor"]),
    (&["dotnet"], "add", &["package"]),
    (&["dotnet"], "package", &["add", "search", "update"]),
    (&["dotnet"], "tool", &["install", "restore", "search", "update"]),
    (&["dotnet"], "workload", &["install", "restore", "search", "update"]),
    (&["yarn"], "npm", &["info", "login", "publish"]),
    (&["yarn"], "workspace", &["add", "install", "publish", "up"]),
];
const COMPOSE: &[&str] = &["build", "create", "publish", "pull", "push", "run", "up"];

/// Libraries that reach other computers, as they stand in code that a command brings along for each of these programs.
/// Python's are what it imports, the others can stand anywhere.
const PYTHON: &[&str] = &[
    "aiohttp", "boto3", "ftplib", "http", "httpx", "imaplib", "paramiko", "poplib", "requests", "smtplib",
    "socket", "ssl", "telnetlib", "urllib", "urllib2", "urllib3", "webbrowser", "websocket", "websockets", "xmlrpc",
];
const IN_CODE: &[(&[&str], &[&str])] = &[
    (&["node", "deno", "bun", "tsx"], &["fetch(", "axios", "websocket", "xmlhttprequest"]),
    (&["perl"], &["io::socket", "lwp", "http::tiny", "net::", "use socket"]),
    (&["ruby"], &["net/http", "net::", "open-uri", "socket", "faraday", "httparty"]),
    (&["php"], &["curl_", "fsockopen", "mail(", "stream_socket", "socket_"]),
];
const NODE: &[&str] = &["http", "https", "http2", "net", "tls", "dns", "dgram", "undici"];

/// The same for .NET and for programs of Windows. Files and tests are called like this too, so it only counts beside a sign
/// that something is made of it.
const NAMES: &[&str] = &[
    "net.webclient", "net.webrequest", "net.httpwebrequest", "net.http.", "net.sockets.", "net.websockets.", "net.mail.",
    "net.dns]", "httpclient", "outlook.application", "xmlhttp", "winhttp",
];
const MADE: &[&str] = &["new-object", "]::", "new(", "new httpclient", "new system.net.", "createobject(", "activexobject("];

/// Whether a command seems to use the network, to send something or to get it.
pub(crate) fn uses_network(text: &str) -> bool {
    if sends(text) {
        return true;
    }
    let lower = text.to_lowercase();
    // Bash takes these for connections, and only where they are redirected to or from.
    let tight: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if ["/dev/tcp/", "/dev/udp/"].iter().any(|d| [">", "<", ">&", "<&", ">|"].iter().any(|r| tight.contains(&format!("{r}{d}")))) {
        return true;
    }
    let all = tokens(text, '\\');
    // What grep looks for is no code.
    let made = NAMES.iter().any(|a| lower.contains(a)) && MADE.iter().any(|m| lower.contains(m));
    if (made || lower.contains("mailto:")) && !all.iter().all(|w| is_harmless(w) || looks(w)) {
        return true;
    }
    let shares = ['\\', '`'].into_iter().flat_map(|e| tokens(text, e)).any(|words| {
        let copies = words.first().is_some_and(|w| COPIES.contains(&program(&w.text).to_lowercase().as_str()));
        words.iter().any(|t| (copies || t.file) && on_a_share(&t.text))
    });
    let mut room = MOST_WORDS;
    shares || spoken(&lower).iter().any(|words| reaches(words, &lower, &mut room, 0))
}

/// Whether a command only lists files or looks for text in them.
fn looks(words: &[Token]) -> bool {
    let name = words.first().map(|t| t.text.to_lowercase()).unwrap_or_default();
    matches!(name.as_str(), "dir" | "findstr" | "gc" | "gci" | "get-childitem" | "sls" | "type")
}

/// Programs that read, write or list the files that they are given.
const COPIES: &[&str] = &[
    "add-content", "cat", "copy", "copy-item", "cp", "dir", "gci", "get-childitem", "get-content", "ls", "move", "move-item",
    "mv", "new-psdrive", "out-file", "pushd", "robocopy", "set-content", "tee", "tee-object", "type", "xcopy",
];

/// Whether a path is in a shared folder of another computer, such as `\\server\share`.
fn on_a_share(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let Some((server, folder)) = path.strip_prefix("//").and_then(|p| p.split_once('/')) else { return false };
    let here = matches!(server.to_lowercase().as_str(), "localhost" | "127.0.0.1" | "wsl$" | "wsl.localhost");
    server.starts_with(char::is_alphanumeric) && !folder.is_empty() && !here
}

/// How many words may be looked at for one command. Each program that starts another one looks at all that follows again.
const MOST_WORDS: usize = 1_000_000;
/// How many programs may start one another. Nobody writes more than a few.
const MOST_DEEP: u32 = 30;

/// Whether one command, in lower case, is of a program that reaches another computer. `text` is all that was written. If there is no `room` for
/// more words, the answer is yes.
fn reaches(words: &[String], text: &str, room: &mut usize, depth: u32) -> bool {
    if depth > MOST_DEEP {
        return true;
    }
    // As in `$x = git fetch` in PowerShell.
    let words = if words.len() > 2 && words[0].starts_with('$') && words[1] == "=" { &words[2..] } else { words };
    let starts = 0..behind_options(words).end.min(words.len());
    // As in `PGHOST=a.test psql`.
    let set = words[starts.clone()].iter().find_map(|w| w.strip_prefix("pghost="));
    starts.into_iter().any(|i| {
        let (name, rest) = (program(&words[i]), &words[i + 1..]);
        let Some(left) = room.checked_sub(rest.len() + 1) else { return true };
        *room = left;
        if ALWAYS.contains(&name) {
            return true;
        }
        if PINGS.contains(&name) {
            let mut named = rest.iter().filter(|w| !w.starts_with(['-', '/']) && w.parse::<u32>().is_err()).peekable();
            return named.peek().is_none() || named.any(|w| !is_here(w));
        }
        if DATABASES.contains(&name) {
            return set.into_iter().chain(hosts(name, rest)).any(|h| !(is_here(h) || h.starts_with(['/', '.'])));
        }
        // Many commands of PowerShell can do their work on another computer.
        let remote = |w: &String| REMOTE.iter().any(|r| w.starts_with(r));
        if (name.contains('-') || matches!(name, "icm" | "cp" | "copy" | "cpi" | "gwmi" | "gcim")) && rest.iter().any(remote) {
            return true;
        }
        // The computer or the session can also stand first, without an option.
        if matches!(name, "icm" | "invoke-command") && rest.first().is_some_and(|w| !w.starts_with('-')) {
            return true;
        }
        let at = first_word(rest, VALUE);
        let (does, after) = rest.get(at..).and_then(<[_]>::split_first).map_or(("", &[][..]), |(d, a)| (d.as_str(), a));
        // The program that these start stands behind their own options.
        let starts_one = match name {
            "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "conda" | "mamba" => does == "run",
            "bundle" | "pnpm" | "yarn" => does == "exec",
            _ => false,
        };
        if starts_one {
            let own = first_word(after, OF_RUN);
            let (options, own) = after.split_at(own.min(after.len()));
            return options.iter().any(|w| w.starts_with("--with")) || reaches(own, text, room, depth + 1);
        }
        if matches!(name, "start-process" | "saps" | "start") {
            return reaches(&started(rest), text, room, depth + 1);
        }
        if name == "certutil" {
            // Its other commands work on files here.
            return rest.iter().any(|w| matches!(w.trim_start_matches(['-', '/']), "urlcache" | "url" | "ping" | "verifyctl"));
        }
        if name.starts_with("python") || name == "py" {
            // Also as one word, as in `-mhttp.server`.
            let module = rest.iter().position(|w| w.starts_with("-m")).map(|m| match &rest[m][2..] {
                "" => rest[m + 1..].to_vec(),
                name => [&[name.to_string()], &rest[m + 1..]].concat(),
            });
            let serves = module.is_some_and(|m| m.first().is_some_and(|m| m == "http.server") || reaches(&m, "", room, depth + 1));
            return serves || imports(text);
        }
        if IN_CODE.iter().any(|(who, code)| who.contains(&name) && code.iter().any(|c| text.contains(c))) {
            return true;
        }
        if matches!(name, "node" | "deno" | "bun" | "tsx") {
            let plain = text.replace('\\', "").replace("node:", "").replace('"', "'");
            if NODE.iter().any(|n| plain.contains(&format!("'{n}'"))) {
                return true;
            }
        }
        let mut names = after.iter().filter(|w| !w.starts_with('-'));
        match (name, does) {
            ("yarn", "") => !rest.iter().any(|w| matches!(w.as_str(), "-v" | "--version" | "-h" | "--help")),
            // With a name, it gets a template. Without one, it only asks questions.
            ("npm" | "pnpm" | "yarn" | "bun", "init") => names.next().is_some(),
            // What is in the project is built like any other part of it.
            ("go", "install") => names.any(|w| !w.starts_with(['.', '/'])),
            ("go", "run") => names.any(|w| w.contains('@')),
            ("git", "archive") => after.iter().any(|w| w.starts_with("--remote")),
            ("mvn" | "mvnw" | "gradle" | "gradlew", _) => {
                rest.iter().any(|w| matches!(w.rsplit(':').next(), Some(t) if t == "deploy" || t.starts_with("publish")))
            }
            ("docker-compose" | "podman-compose", _) => rest.iter().any(|w| COMPOSE.contains(&w.as_str())),
            _ => {
                let within = |(who, group, what): &(&[&str], &str, &[&str])| {
                    who.contains(&name) && *group == does && after.iter().any(|w| what.contains(&w.as_str()))
                };
                WITHIN.iter().any(within) || WITH.iter().any(|(who, what)| who.contains(&name) && what.contains(&does))
            }
        }
    })
}

/// Options with which a command of PowerShell works on another computer. It lets people cut them short.
const REMOTE: &[&str] = &[
    "-computern", "-cn", "-cimsession", "-fromsession", "-hostname", "-pssession", "-session", "-tosession",
];

/// The computers that a command for a database names, in lower case like all of it.
fn hosts<'a>(name: &str, words: &'a [String]) -> Vec<&'a str> {
    let short = if name == "sqlcmd" { "-s" } else { "-h" };
    let behind = |(i, w): (usize, &'a String)| {
        if w == short || w == "--host" {
            return words.get(i + 1).map(String::as_str);
        }
        let host = w.strip_prefix("--host=").or_else(|| w.strip_prefix(short));
        // As in `psql "host=a.test dbname=b"`.
        host.or_else(|| w.split_whitespace().find_map(|p| p.strip_prefix("host=")))
    };
    words.iter().enumerate().filter_map(behind).collect()
}

/// What `Start-Process` starts, as words of their own.
fn started(words: &[String]) -> Vec<String> {
    let mut all = Vec::new();
    let mut words = words.iter();
    while let Some(w) = words.next() {
        match w.as_str() {
            "-filepath" | "-argumentlist" | "-args" | "-wait" | "-nonewwindow" | "-passthru" => {}
            "-workingdirectory" | "-windowstyle" | "-verb" => _ = words.next(),
            w => all.extend(w.split([',', ' ']).filter(|w| !w.is_empty()).map(String::from)),
        }
    }
    all
}

/// Whether code in Python gets one of these libraries. Their names are usual words, so only what follows an `import` or a
/// `from` counts, up to the end of the statement.
fn imports(text: &str) -> bool {
    let gets = |(at, word): (usize, &str)| {
        // Also `__import__('socket')` and `import_module('socket')`.
        let rest = text[at + word.len()..].trim_start_matches("_module").trim_start_matches(['_', '(', '\'', '"', '\\', ' ']);
        let statement = rest.split([';', '\n', '\'', '"', ')', '#']).next().unwrap_or_default();
        statement.split(|c: char| !c.is_alphanumeric() && c != '_').any(|n| PYTHON.contains(&n))
    };
    text.contains("import")
        && (text.contains("open_connection") || text.match_indices("import").chain(text.match_indices("from ")).any(gets))
}

/// Options that take the next word as their value, before the command of a program and before what `uv run` starts.
const VALUE: &[&str] = &[
    "-c", "--config", "--config-env", "--context", "--cwd", "--dir", "--filter", "--git-dir", "--host", "--manifest-path",
    "--namespace", "--prefix", "--registry", "--work-tree", "--workspace",
];
const OF_RUN: &[&str] = &[
    "-n", "-p", "--directory", "--env-file", "--extra", "--group", "--name", "--package", "--prefix", "--project", "--python",
];

/// Where the first word stands that is no option and no value of one, such as `push` in `git -C a push`.
fn first_word(words: &[String], value: &[&str]) -> usize {
    let mut at = 0;
    while words.get(at).is_some_and(|w| w.starts_with(['-', '+'])) {
        at += if value.contains(&words[at].as_str()) { 2 } else { 1 };
    }
    at
}

#[cfg(test)]
mod tests {
    use super::uses_network;

    /// G6. Usual ways to the network. Few have an address with `://`, since those are the easy ones.
    #[test]
    fn usual_ways_to_the_network_are_known() {
        // One each, with an empty line between them. The clearance plugin tries the same ones.
        let ways = include_str!("ways.txt").replace("\r\n", "\n");
        let ways: Vec<_> = ways.trim_end().split("\n\n").collect();
        assert!(ways.len() > 60);
        let missed: Vec<_> = ways.into_iter().filter(|c| !uses_network(c)).collect();
        assert!(missed.is_empty(), "{missed:#?}");
    }

    /// Else work with private content would ask at each step.
    #[test]
    fn work_that_stays_here_is_not_taken_for_the_network() {
        let here = [
            "ls -la", "git status", "git log --oneline", "git add .", "git commit -m 'update the push and fetch code'",
            "git commit -m 'a; git push'", "git diff HEAD~1", "git checkout -b fetch", "git stash push", "git branch pull",
            "git remote -v", "git submodule status", "git show origin/main", "cargo test", "cargo build --release",
            "npm run build", "npm test", "yarn build", "go test ./...", "grep -rn urllib src", r"rg 'fetch\(' web",
            "grep -rn \"import socket\" .", "grep -rn Net.WebClient .", "python -m pytest tests/test_requests.py",
            "python fetch.py", "node server.js", "python -c 'print(1)'", "python -c 'import json, os'",
            "node -e 'console.log(1)'", "cat ssh.md", "mkdir -p mail", "cd aws && ls", "ls http", r"dir C:\Users",
            r"cat \\?\C:\a.txt", "docker ps", "certutil -hashfile a.zip SHA256", "openssl rand -hex 8", "echo done > a.txt",
            "npm ls", "pip list", "curl http://localhost:3000/", "findstr /s \"socket\" *.py", "sed 's//a/' a.txt",
            "cat <<'EOF' > a.md\nuse git\nEOF", "git checkout fix-httpclient", "git rm HttpClient.cs", "cargo test httpclient",
            "cargo test http::httpclient", "dotnet test --filter HttpClientTests", "dir *HttpClient*", "type HttpClient.cs",
            "gci -Filter *HttpClient*", "findstr HttpClient a.cs", "findstr \"new HttpClient(\" a.cs",
            "gci -r | sls 'New-Object Net.WebClient'", "find . -name '*HttpClient*'", "findstr mailto: a.html",
            "python -c \"import json; print(d['requests'])\"", "cd http && python -c \"import sys\"", "ping -n 1 127.0.0.1 > nul",
            "ping localhost", "yarn --version", "go install ./cmd/x", "go run ./cmd/x -v", "go mod why x", "npm init -y",
            "pnpm exec eslint .", "docker compose ps", "docker-compose logs web", "docker image ls",
            "dotnet tool list", "dotnet add a.csproj reference b.csproj", "uv run pytest tests/http", "poetry run python a.py",
            "bundle exec rspec", "psql -d mine -f a.sql", "psql -h localhost -c 'select 1'", "mysql -uroot -h127.0.0.1 a",
            "sqlcmd -S .\\SQLEXPRESS -i a.sql", "Invoke-Command -ScriptBlock { ls }", "Copy-Item a.txt b.txt", "Start-Process notepad a.txt",
            "Get-Process -Name x", "hg status", "svn status", "svn diff", "git archive -o a.zip HEAD", "mvn package",
            "./gradlew build", "terraform fmt",
        ];
        let wrong: Vec<_> = here.into_iter().filter(|c| uses_network(c)).collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
