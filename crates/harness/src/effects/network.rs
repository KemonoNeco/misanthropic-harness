//! Whether a command uses the network in one of the usual ways.
//!
//! `sends` only knows the programs whose addresses can be read well. Here, what may reach another computer counts, also
//! without an address, as in `git push`. A script in a file, a program of the project and unusual spellings stay unseen.

use super::{behind_options, is_harmless, program, sends, spoken, tokens};

/// Programs that are there to reach other computers, whatever their arguments are.
const ALWAYS: &[&str] = &[
    "aria2c", "aws", "az", "azcopy", "bitsadmin", "bunx", "dig", "gcloud", "gsutil", "host", "http", "https", "kubectl",
    "lftp", "mail", "mailx", "msmtp", "mutt", "netcat", "npx", "nslookup", "ping", "pipx", "rclone", "resolve-dnsname",
    "s3cmd", "sendmail", "socat", "start-bitstransfer", "swaks", "test-connection", "test-netconnection", "tftp", "tnc",
    "tracert", "traceroute", "twine", "uvx", "xh",
];

/// Programs that only do so with some of their commands.
const WITH: &[(&[&str], &[&str])] = &[
    (&["git"], &["clone", "fetch", "ls-remote", "p4", "pull", "push", "send-email", "svn"]),
    (&["npm", "pnpm", "yarn", "bun"], &[
        "add", "audit", "ci", "create", "dlx", "i", "info", "install", "login", "outdated", "publish", "search", "update",
        "upgrade", "view", "x",
    ]),
    (&["pip", "pip3"], &["download", "index", "install", "search", "wheel"]),
    (&["uv", "poetry", "composer"], &["add", "install", "lock", "pip", "publish", "require", "sync", "tool", "update"]),
    (&["cargo"], &["add", "fetch", "install", "login", "owner", "publish", "search", "update", "yank"]),
    (&["go"], &["get", "install"]),
    (&["gem"], &["fetch", "install", "push", "search", "update"]),
    (&["dotnet"], &["nuget", "restore"]),
    (&["mvn"], &["deploy"]),
    (&["docker", "podman"], &["build", "login", "pull", "push", "run", "search"]),
    (&["brew", "winget", "choco", "scoop", "apt", "apt-get"], &["install", "search", "update", "upgrade"]),
    (&["openssl"], &["ocsp", "s_client", "s_server"]),
    (&["net"], &["use"]),
];

/// Libraries that reach other computers, as they stand in code that a command brings along for each of these programs.
/// Python's are words of their own after an `import`, the others can stand anywhere.
const PYTHON: &[&str] = &[
    "aiohttp", "boto3", "ftplib", "http", "httpx", "imaplib", "open_connection", "paramiko", "poplib", "requests", "smtplib",
    "socket", "ssl", "telnetlib", "urllib", "urllib2", "urllib3", "webbrowser", "websocket", "websockets", "xmlrpc",
];
const IN_CODE: &[(&[&str], &[&str])] = &[
    (&["node", "deno", "bun", "tsx"], &["fetch(", "axios", "websocket", "xmlhttprequest"]),
    (&["perl"], &["io::socket", "lwp", "http::tiny", "net::", "use socket"]),
    (&["ruby"], &["net/http", "net::", "open-uri", "socket", "faraday", "httparty"]),
    (&["php"], &["curl_", "fsockopen", "mail(", "stream_socket", "socket_"]),
];
const NODE: &[&str] = &["http", "https", "http2", "net", "tls", "dns", "dgram", "undici"];

/// The same for .NET, for programs of Windows and for what Bash opens itself. No other text looks like them.
const ANYWHERE: &[&str] = &[
    "net.webclient", "net.webrequest", "net.httpwebrequest", "net.http.", "net.sockets.", "net.websockets.", "net.mail.",
    "net.dns]", "httpclient", "outlook.application", "xmlhttp", "winhttp", "mailto:",
];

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
    if ANYWHERE.iter().any(|a| lower.contains(a)) && !all.iter().all(|w| is_harmless(w)) {
        return true;
    }
    let shares = ['\\', '`'].into_iter().flat_map(|e| tokens(text, e)).any(|words| {
        let copies = words.first().is_some_and(|w| COPIES.contains(&program(&w.text).to_lowercase().as_str()));
        words.iter().any(|t| (copies || t.file) && on_a_share(&t.text))
    });
    shares || spoken(&lower).iter().any(|words| reaches(words, &lower))
}

/// Programs that read or write the files that they are given.
const COPIES: &[&str] = &[
    "add-content", "cat", "copy", "copy-item", "cp", "get-content", "move", "move-item", "mv", "new-psdrive", "out-file",
    "robocopy", "set-content", "tee", "tee-object", "type", "xcopy",
];

/// Whether a path is in a shared folder of another computer, such as `\\server\share`.
fn on_a_share(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let Some((server, folder)) = path.strip_prefix("//").and_then(|p| p.split_once('/')) else { return false };
    let here = matches!(server.to_lowercase().as_str(), "localhost" | "127.0.0.1" | "wsl$" | "wsl.localhost");
    server.starts_with(char::is_alphanumeric) && !folder.is_empty() && !here
}

/// Whether one command, in lower case, is of a program that reaches another computer. `text` is all that was written.
fn reaches(words: &[String], text: &str) -> bool {
    // As in `$x = git fetch` in PowerShell.
    let words = if words.len() > 2 && words[0].starts_with('$') && words[1] == "=" { &words[2..] } else { words };
    (0..behind_options(words).end.min(words.len())).any(|i| {
        let (name, rest) = (program(&words[i]), &words[i + 1..]);
        if ALWAYS.contains(&name) {
            return true;
        }
        if name == "certutil" {
            // Its other commands work on files here.
            return rest.iter().any(|w| matches!(w.trim_start_matches(['-', '/']), "urlcache" | "url" | "ping" | "verifyctl"));
        }
        if name.starts_with("python") || name == "py" {
            let module = rest.iter().position(|w| w == "-m").map(|m| &rest[m + 1..]);
            let serves = module.is_some_and(|m| m.first().is_some_and(|m| m == "http.server") || reaches(m, ""));
            let mut names = text.split(|c: char| !c.is_alphanumeric() && c != '_');
            return serves || (text.contains("import") && names.any(|n| PYTHON.contains(&n)));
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
        let [does, then] = first_two(rest);
        match (name, does) {
            ("yarn", "") => true,
            ("git", "submodule") => matches!(then, "add" | "update"),
            ("git", "remote") => matches!(then, "prune" | "show" | "update"),
            ("git", "lfs") => matches!(then, "fetch" | "pull" | "push"),
            _ => WITH.iter().any(|(who, what)| who.contains(&name) && what.contains(&does)),
        }
    })
}

/// The first two words that are no options and no values of the options before a command, such as `push` in
/// `git -C a push`.
fn first_two(words: &[String]) -> [&str; 2] {
    const VALUE: &[&str] = &[
        "-c", "--config", "--config-env", "--context", "--cwd", "--dir", "--filter", "--git-dir", "--host", "--manifest-path",
        "--namespace", "--prefix", "--registry", "--work-tree",
    ];
    let mut at = 0;
    [(); 2].map(|()| {
        while words.get(at).is_some_and(|w| w.starts_with(['-', '+'])) {
            at += if VALUE.contains(&words[at].as_str()) { 2 } else { 1 };
        }
        at += 1;
        words.get(at - 1).map_or("", String::as_str)
    })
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
            "cat <<'EOF' > a.md\nuse git\nEOF",
        ];
        let wrong: Vec<_> = here.into_iter().filter(|c| uses_network(c)).collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
