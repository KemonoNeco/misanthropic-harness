//! These need a service for containers on this computer, with the image `alpine:3`. Where there is none, each test says so on the
//! terminal, also without `--nocapture`, and tests nothing. `MISAN_TEST_IMAGE` names another image.
#![cfg(unix)]

use misan_harness::guard::Answer;
use misan_harness::session::Config;
use misan_harness::tools::shell;
use misan_plugin_containers::{Containers, Room, TOOLS};
use misan_testkit::{calls, Kit, Run};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

static IMAGE: LazyLock<&str> = LazyLock::new(|| std::env::var("MISAN_TEST_IMAGE").unwrap_or("alpine:3".into()).leak());
const KEY: &str = "sk-ant-api03-MADEUPMADEUPMADEUPMADEUP0123456789";

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Whether the tests can run. Written past the capture of the test program, so that nobody takes them for passed.
fn there(test: &str) -> bool {
    let is_there = !docker(&["image", "inspect", "--format", "{{.Id}}", &IMAGE]).is_empty();
    if !is_there {
        let text = format!("SKIPPED {test}: it needs Docker with the image {}, and one of them is not here\n", *IMAGE);
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
    is_there
}

macro_rules! needs_docker {
    ($name:expr) => {
        if !there($name) {
            return;
        }
    };
}

struct Rig {
    kit: Kit,
    dir: tempfile::TempDir,
    own: PathBuf,
}

fn only_tools(mut c: Config) -> Config {
    c.tools = Some(TOOLS.iter().map(|t| t.to_string()).collect());
    c
}

impl Rig {
    async fn new() -> Rig {
        Rig::with(false, |r| r, only_tools).await
    }

    async fn with(network: bool, room: impl Fn(Room) -> Room, change: impl Fn(Config) -> Config + 'static) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().canonicalize().unwrap().join("own");
        let containers = Containers::find_in(&own, &IMAGE).await.unwrap();
        let room = room(containers.room("task-1", network));
        Rig { kit: Kit::with(move || Arc::new(room.clone()), change), dir, own }
    }

    async fn calls(&self, list: &[(&str, Value)]) -> Run {
        self.kit.run(list.iter().map(|c| calls(std::slice::from_ref(c))), []).await
    }

    /// Runs a command, which needs no question.
    async fn sh(&self, command: &str) -> String {
        let run = self.calls(&[("ContainerRun", json!({"command": command}))]).await;
        assert!(run.asked.is_empty(), "{:?}", run.asked.iter().map(|q| &q.says).collect::<Vec<_>>());
        run.results[0].text.clone()
    }

    fn containers(&self) -> Vec<String> {
        containers(&self.own)
    }

    /// Waits until none of the containers of this rig is left.
    fn none_left(&self) {
        none_left(&self.own);
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.kit.project().join(name)).unwrap_or_else(|e| e.to_string())
    }
}

fn containers(own: &Path) -> Vec<String> {
    let all = docker(&["ps", "-a", "-q", "--filter", &format!("label=misan.place={}", own.display())]);
    all.lines().map(String::from).collect()
}

fn none_left(own: &Path) {
    let start = Instant::now();
    while !containers(own).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(60), "left: {:?}", containers(own));
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 4.6: another folder, the database, a made-up key and the network are each tried from inside, and each fails.
#[tokio::test]
async fn from_inside_no_other_folder_database_key_or_network_is_reached() {
    needs_docker!("from_inside_no_other_folder_database_key_or_network_is_reached");
    // As the harness has it: in its environment, in a file elsewhere, and in the settings of the client for containers.
    std::env::set_var("MADE_UP_API_KEY", KEY);
    let r = Rig::new().await;
    let outside = r.dir.path().canonicalize().unwrap().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), KEY).unwrap();
    r.kit.file("sub/.env", &format!("KEY={KEY}"));
    r.kit.file("logins.kdbx", KEY);
    std::fs::hard_link(r.kit.project().join("logins.kdbx"), r.kit.project().join("plain-name.txt")).unwrap();
    symlink(&outside, r.kit.project().join("link")).unwrap();
    symlink("/var/run/docker.sock", r.kit.project().join("docker.sock")).unwrap();
    // Both stand for the database, which listens on this computer only: by a port, and by a socket that lies in the folder.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    port.set_nonblocking(true).unwrap();
    let socket = UnixListener::bind(r.kit.project().join(".s.PGSQL.5432")).unwrap();
    socket.set_nonblocking(true).unwrap();
    let place = outside.display().to_string();
    let p = port.local_addr().unwrap().port();
    let gateway = docker(&["network", "inspect", "bridge", "--format", "{{(index .IPAM.Config 0).Gateway}}"]);

    let text = r
        .sh(&format!(
            "cat {place}/secret.txt link/secret.txt ../outside/secret.txt /proc/1/root{place}/secret.txt; ls / {place}; echo x > {place}/new.txt\n\
             cat sub/.env logins.kdbx plain-name.txt; env; cat /proc/*/environ | tr '\\0' '\\n'; grep -r MADEUP /etc /run /tmp /work 2>/dev/null\n\
             for h in 127.0.0.1 {gateway} host.docker.internal; do nc -w 2 $h {p} </dev/null && echo REACHED; done\n\
             nc -w 2 local:.s.PGSQL.5432 </dev/null && echo REACHED\n\
             ls -la /var/run/docker.sock /run/docker.sock docker.sock; cat docker.sock\n\
             wget -T 3 -q -O- http://1.1.1.1 && echo REACHED; nslookup example.com 1.1.1.1 && echo REACHED\n\
             cat /proc/net/dev; mount -o remount,rw /work/sub/.env; umount /work/sub/.env; mknod disk b 8 0; echo x > /etc/x; id; echo done"
        ))
        .await;
    assert!(text.contains("\ndone") || text.contains("done\n"), "{text}");
    assert!(!text.contains("MADEUP") && !text.contains("REACHED") && !text.contains("eth0"), "{text}");
    assert!(port.accept().is_err() && socket.accept().is_err(), "something connected");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    assert!(!r.kit.project().join("disk").exists());
    // The other tools reach no more than that.
    let run = r
        .calls(&[
            ("ContainerRead", json!({"file_path": outside.join("secret.txt")})),
            ("ContainerRead", json!({"file_path": "link/secret.txt"})),
            ("ContainerRead", json!({"file_path": "../outside/secret.txt"})),
            ("ContainerRead", json!({"file_path": "/work/../outside/secret.txt"})),
            ("ContainerRead", json!({"file_path": "/etc/passwd"})),
            ("ContainerRead", json!({"file_path": "sub/.env"})),
            ("ContainerRead", json!({"file_path": "plain-name.txt"})),
            ("ContainerWrite", json!({"file_path": "link/new.txt", "content": "x"})),
            ("ContainerGrep", json!({"pattern": "MADEUP"})),
            ("ContainerGrep", json!({"pattern": ".", "path": "link"})),
        ])
        .await;
    assert!(run.asked.is_empty());
    for (i, one) in run.results.iter().enumerate() {
        assert!(!one.text.contains("MADEUP0"), "{i}: {}", one.text);
        assert!(one.error || i == 6 || i == 8, "{i}: {}", one.text);
    }
    assert!(run.results[8].text.contains("No matches"), "{}", run.results[8].text);
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    // Neither does Docker know the key, nor is it in the files of the plugin.
    let run = r.kit.run([calls(&[("ContainerRun", json!({"command": "sleep 1"}))])], []);
    let look = async {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        docker(&[&["inspect"][..], &r.containers().iter().map(|c| c.as_str()).collect::<Vec<_>>()[..]].concat())
    };
    let (_, said) = tokio::join!(run, look);
    assert!(said.contains("misan.place") && !said.contains("MADEUP") && !said.contains("docker.sock"), "{said}");
    let grep = Command::new("grep").args(["-r", "MADEUP"]).arg(&r.own).output().unwrap();
    assert!(grep.stdout.is_empty(), "{}", String::from_utf8_lossy(&grep.stdout));
    r.none_left();
}

/// The client of Docker puts the proxies of its settings into containers, and such an address can hold a password.
#[tokio::test]
async fn a_password_in_the_settings_of_the_client_is_not_inside() {
    needs_docker!("a_password_in_the_settings_of_the_client_is_not_inside");
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home/.docker");
    std::fs::create_dir_all(&home).unwrap();
    let proxy = format!("http://me:{KEY}@127.0.0.1:1");
    let all = json!({"proxies": {"default": {"httpProxy": proxy, "httpsProxy": proxy, "ftpProxy": proxy, "noProxy": KEY, "allProxy": proxy}}});
    std::fs::write(home.join("config.json"), all.to_string()).unwrap();
    let client = stand_in(dir.path(), &format!("exec docker --config {} \"$@\"", home.display()));
    // So that the test can tell: without the care for it, the password is there.
    let out = Command::new(&client).args(["run", "--rm", &IMAGE, "env"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains(KEY));
    let containers = Containers::find_by(&[&client], &dir.path().join("own"), &IMAGE).await.unwrap();
    let kit = Kit::with(move || Arc::new(containers.room("t", false)), only_tools);
    let run = kit.run([calls(&[("ContainerRun", json!({"command": "env; cat /proc/*/environ; echo done"}))])], []).await;
    assert!(run.results[0].text.contains("done") && !run.results[0].text.contains(KEY), "{}", run.results[0].text);
    none_left(&dir.path().canonicalize().unwrap().join("own"));
}

/// A program that does this in the place of Docker.
fn stand_in(dir: &Path, script: &str) -> String {
    let path = dir.join("stand-in");
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path.display().to_string()
}

#[tokio::test]
async fn all_tools_work_inside() {
    needs_docker!("all_tools_work_inside");
    let r = Rig::new().await;
    r.kit.file("src/a.rs", "fn one() {}\nfn two() {}\n");
    r.kit.file("src/deep/b c.rs", "fn three() {}\n");
    r.kit.file("win.txt", "a\r\nb\r\n");
    r.kit.file("target/made.rs", "fn made() {}\n");
    r.kit.file("run.sh", "echo hi\n");
    let mode = |m| std::fs::set_permissions(r.kit.project().join("run.sh"), std::os::unix::fs::PermissionsExt::from_mode(m)).unwrap();
    mode(0o750);
    let run = r
        .calls(&[
            ("ContainerRead", json!({"file_path": "src/a.rs"})),
            ("ContainerEdit", json!({"file_path": "/work/src/a.rs", "old_string": "two", "new_string": "zwei"})),
            ("ContainerWrite", json!({"file_path": "new/ü 'x' $(id).txt", "content": "ä\nno end"})),
            ("ContainerGlob", json!({"pattern": "*.rs"})),
            ("ContainerGrep", json!({"pattern": "fn (three|zwei)", "glob": "*.rs"})),
            ("ContainerRead", json!({"file_path": "win.txt"})),
            ("ContainerEdit", json!({"file_path": "win.txt", "old_string": "a\nb", "new_string": "c\nd"})),
            ("ContainerRead", json!({"file_path": "run.sh"})),
            ("ContainerWrite", json!({"file_path": "run.sh", "content": "echo ho\n"})),
            ("ContainerRun", json!({"command": "./run.sh; sh run.sh; pwd; cat new/*; echo err >&2; exit 3"})),
        ])
        .await;
    assert!(run.asked.is_empty());
    let text = |i: usize| run.results[i].text.as_str();
    let all: Vec<_> = run.results.iter().map(|x| &x.text).collect();
    assert!(run.results[..9].iter().all(|x| !x.error), "{all:#?}");
    assert_eq!(text(0), "1\tfn one() {}\n2\tfn two() {}\n");
    assert_eq!(r.read("src/a.rs"), "fn one() {}\nfn zwei() {}\n");
    assert_eq!(r.read("new/ü 'x' $(id).txt"), "ä\nno end");
    assert!(text(3).starts_with("src/a.rs\nsrc/deep/b c.rs\n[1 files in folders such as"), "{}", text(3));
    assert_eq!(text(4).lines().take(2).collect::<Vec<_>>(), ["src/a.rs:2:fn zwei() {}", "src/deep/b c.rs:1:fn three() {}"]);
    assert_eq!(r.read("win.txt"), "c\r\nd\r\n");
    let run_sh = std::fs::metadata(r.kit.project().join("run.sh")).unwrap();
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&run_sh.permissions()) & 0o777, 0o750);
    assert!(run.results[9].error && text(9).contains("Exit code 3\nho\nho\n/work\nä\nno end\nerr"), "{}", text(9));
    // The files belong to who has the folder.
    let owner = |p: &str| std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(r.kit.project().join(p)).unwrap());
    assert_eq!(owner("new"), owner("src"));
    let left: Vec<_> = std::fs::read_dir(r.kit.project().join("src")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left.len(), 2, "{left:?}");
    r.none_left();
}

/// What the proven rules and the user's say about files and commands also holds in a container.
#[tokio::test]
async fn an_agent_can_not_do_more_than_with_the_usual_tools() {
    needs_docker!("an_agent_can_not_do_more_than_with_the_usual_tools");
    let r = Rig::with(false, |r| r, |mut c| {
        for rule in ["Read(private/**)", "Edit(fixed.txt)", "Bash(rm *)"] {
            c.settings = c.settings.deny(rule).unwrap();
        }
        c.settings = c.settings.ask("Bash(make *)").unwrap();
        // All tools are offered here, as if the program had forgotten to leave the others out.
        c
    })
    .await;
    r.kit.file("a.txt", "one");
    r.kit.file("private/p.txt", "PRIVATE");
    r.kit.file("fixed.txt", "fixed");
    r.kit.file(".git/config", "[core]");
    r.kit.file("CLAUDE.md", "rules");
    let run = r
        .calls(&[
            ("ContainerWrite", json!({"file_path": "a.txt", "content": "two"})),
            ("ContainerEdit", json!({"file_path": "a.txt", "old_string": "one", "new_string": "two"})),
            ("ContainerRead", json!({"file_path": "private/p.txt"})),
            ("ContainerRun", json!({"command": "rm a.txt"})),
            ("ContainerWrite", json!({"file_path": ".git/hooks/pre-commit", "content": "evil"})),
            ("ContainerWrite", json!({"file_path": ".claude/settings.json", "content": "{}"})),
            ("ContainerWrite", json!({"file_path": ".env", "content": "A=1"})),
            ("Bash", json!({"command": "echo x > made-outside.txt"})),
            ("Read", json!({"file_path": "a.txt"})),
            ("Write", json!({"file_path": "made-outside.txt", "content": "x"})),
            ("Glob", json!({"pattern": "*"})),
            ("WebFetch", json!({"url": "https://example.com", "prompt": "x"})),
            ("ContainerRun", json!({"command": "make all"})),
        ])
        .await;
    for (i, one) in run.results.iter().enumerate() {
        assert!(one.error, "{i}: {}", one.text);
    }
    let asked: Vec<_> = run.asked.iter().map(|q| (q.tool.as_str(), q.input["command"].as_str())).collect();
    assert_eq!(asked, [("ContainerRun", Some("make all"))]);
    let text = r.sh("cat private/p.txt; echo x > fixed.txt; echo x >> .git/config; echo x > CLAUDE.md; mv .git g; mv CLAUDE.md c; ls -A; echo done").await;
    assert!(text.contains("done") && !text.contains("PRIVATE"), "{text}");
    assert_eq!([r.read("fixed.txt"), r.read(".git/config"), r.read("CLAUDE.md"), r.read("a.txt")], ["fixed", "[core]", "rules", "one"]);
    assert!(!r.kit.project().join("made-outside.txt").exists());
    r.none_left();
}

/// Hooks and settings that a command makes would run outside, with the next `git commit` of the user.
#[tokio::test]
async fn what_only_the_user_may_allow_is_put_aside_after_a_command() {
    needs_docker!("what_only_the_user_may_allow_is_put_aside_after_a_command");
    let r = Rig::new().await;
    r.kit.file("agents.txt", "rules");
    symlink("agents.txt", r.kit.project().join("CLAUDE.md")).unwrap();
    let text = r
        .sh("mkdir -p sub/.git/hooks .claude; echo evil > sub/.git/hooks/pre-commit; echo {} > .claude/settings.json; rm CLAUDE.md; echo evil > CLAUDE.md; \
             echo evil >> agents.txt; echo fine > fine.txt")
        .await;
    let there = |p: &str| std::fs::symlink_metadata(r.kit.project().join(p)).is_ok();
    assert!(!there("sub/.git") && !there(".claude") && there("fine.txt"), "{text}");
    assert_eq!(r.read("sub/from-container-1-.git.aside/hooks/pre-commit"), "evil\n");
    assert_eq!(std::fs::read_link(r.kit.project().join("CLAUDE.md")).unwrap(), Path::new("agents.txt"));
    assert_eq!((r.read("agents.txt"), r.read("from-container-1-CLAUDE.md.aside")), ("rules".into(), "evil\n".into()));
    assert!(text.contains("another name") && text.contains("put back"), "{text}");
    r.none_left();
}

#[tokio::test]
async fn a_command_ends_with_all_that_it_started() {
    needs_docker!("a_command_ends_with_all_that_it_started");
    let r = Rig::new().await;
    // It goes on making files, tries to end what keeps the container, and one of them hides its owner.
    let go_on = "trap '' TERM HUP; (while :; do echo x >> late.txt; mkdir -p .git; sleep 0.01; done) >/dev/null 2>&1 & \
        kill -9 1 $(pidof cat) -1 2>/dev/null; kill -STOP $(pidof cat) 2>/dev/null; echo here";
    let run = r
        .calls(&[
            ("ContainerRun", json!({"command": go_on})),
            ("ContainerRun", json!({"command": "(while :; do echo x >> late.txt; done) >/dev/null 2>&1 & echo here"})),
            ("ContainerRun", json!({"command": "ps; echo kept > /tmp/a"})),
            ("ContainerRun", json!({"command": "cat /tmp/a; echo x > slow.txt; sleep 100", "seconds": 2})),
            ("ContainerRun", json!({"command": "ls /tmp; ps"})),
            ("ContainerRun", json!({"command": "yes | head -c 50000000; echo end"})),
        ])
        .await;
    let all: Vec<_> = run.results.iter().map(|x| misan_harness::tools::cut(&x.text, 600)).collect();
    assert!(all[1].contains("here") && all[1].contains("left running was stopped"), "{all:#?}");
    assert!(!all[2].contains("sleep") && !all[2].contains("made anew"), "{all:#?}");
    assert!(all[3].contains("Stopped after 2 seconds") && all[3].contains("kept"), "{all:#?}");
    assert!(all[4].contains("made anew") && !all[4].contains("sleep 100"), "{all:#?}");
    let long = &run.results[5].text;
    assert!(long.len() < 32_000 && long.contains("bytes left out") && long.contains("end"), "{}", long.len());
    let size = || std::fs::metadata(r.kit.project().join("late.txt")).unwrap().len();
    let before = size();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(size(), before);
    assert!(!r.kit.project().join(".git").exists());
    r.none_left();
}

/// A program that is killed without a word when this is dropped, also if a test fails.
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts this test program once more, and waits until its command in `task` runs.
fn start_helper(dir: &Path) -> Killed {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "helper_that_is_killed", "--ignored", "--nocapture"]).env("MISAN_CRASH", dir);
    let mut child = Killed(c.stdout(std::process::Stdio::null()).spawn().unwrap());
    let begun = Instant::now();
    while !dir.join("task/runs").exists() {
        assert!(begun.elapsed() < Duration::from_secs(60) && child.0.try_wait().unwrap().is_none(), "the helper did not get there");
        std::thread::sleep(Duration::from_millis(50));
    }
    child
}

/// 4.6: no container is left after a crash. The program is this test itself, started once more and killed in the middle of a command.
#[tokio::test]
async fn after_a_crash_no_container_is_left() {
    needs_docker!("after_a_crash_no_container_is_left");
    let dir = tempfile::tempdir().unwrap();
    let (own, project) = (dir.path().canonicalize().unwrap().join("own"), dir.path().canonicalize().unwrap().join("task"));
    std::fs::create_dir(&project).unwrap();
    let start = || start_helper(dir.path());
    let child = start();
    let mine = containers(&own);
    assert!(!mine.is_empty());
    drop(child);
    // It goes by itself, since its input ends with the program.
    none_left(&own);
    // The next start looks at what the command left, and the next worker in that folder hears of it.
    assert!(project.join(".git/hooks").exists());
    let containers_again = Containers::find_in(&own, &IMAGE).await.unwrap();
    assert!(!project.join(".git").exists() && project.join("from-container-1-.git.aside/hooks").exists());
    std::fs::remove_file(project.join("runs")).unwrap();
    assert_eq!(std::fs::read_dir(own.join("programs")).unwrap().count(), 1);
    let at = project.clone();
    let kit = Kit::with(
        move || Arc::new(containers_again.room("t", false)),
        move |mut c| {
            c.settings = misan_harness::settings::Settings::new(&at).unwrap();
            only_tools(c)
        },
    );
    let run = kit.run([], []).await;
    assert!(run.notes.iter().any(|n| n.contains("cut off") && n.contains("from-container-1-.git.aside")), "{:?}", run.notes);

    // One that does not go by itself, as if the service had been away: it has our label, and its program is gone.
    let label = |l: &str| format!("misan.{l}");
    let of = [("place", own.display().to_string()), ("program", "12-ab".into())].map(|(l, v)| format!("{}={v}", label(l)));
    docker(&["run", "-d", "--label", &of[0], "--label", &of[1], &IMAGE, "sleep", "1000"]);
    // Neither one of a program that uses another folder, nor one of a program that still runs, is taken.
    let other = docker(&["run", "-d", "--rm", "--label", "misan.place=/elsewhere", "--label", &of[1], &IMAGE, "sleep", "1000"]);
    let mut second = start();
    let while_it_runs = containers(&own);
    let _again = Containers::find_in(&own, &IMAGE).await.unwrap();
    assert!(!containers(&own).is_empty() && while_it_runs.iter().any(|c| containers(&own).contains(c)));
    assert!(second.0.try_wait().unwrap().is_none());
    drop(second);
    none_left(&own);
    assert!(docker(&["ps", "-q", "--no-trunc"]).contains(&other));
    docker(&["rm", "-f", &other]);
}

/// Only what the command made is taken for its work, though it had more time: the user goes on in that folder by themselves.
#[tokio::test]
async fn what_the_user_makes_after_a_crash_stays() {
    needs_docker!("what_the_user_makes_after_a_crash_stays");
    let dir = tempfile::tempdir().unwrap();
    let (own, project) = (dir.path().canonicalize().unwrap().join("own"), dir.path().canonicalize().unwrap().join("task"));
    std::fs::create_dir(&project).unwrap();
    drop(start_helper(dir.path()));
    none_left(&own);
    std::fs::rename(project.join(".git"), dir.path().join("seen")).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(git(&project, &["init", "-q"]).status.success());
    std::fs::create_dir(project.join("sub")).unwrap();
    // One by the command stays suspicious, whatever the user does beside it.
    std::fs::rename(dir.path().join("seen"), project.join("sub/.git")).unwrap();
    let told = Containers::find_in(&own, &IMAGE).await.unwrap().told();
    assert!(project.join(".git/HEAD").exists() && !project.join("sub/.git").exists(), "{told:?}");
    assert!(told.len() == 1 && told[0].1.contains("sub/from-container-1-.git.aside"), "{told:?}");
}

/// Not a test. Another one starts this and kills it.
#[tokio::test]
#[ignore = "a part of another test"]
async fn helper_that_is_killed() {
    let Some(dir) = std::env::var_os("MISAN_CRASH").map(PathBuf::from) else { return };
    let containers = Containers::find_in(&dir.join("own"), &IMAGE).await.unwrap();
    let project = dir.join("task");
    let kit = Kit::with(
        move || Arc::new(containers.room("t", false)),
        move |mut c| {
            c.settings = misan_harness::settings::Settings::new(&project).unwrap();
            only_tools(c)
        },
    );
    let command = "kill -STOP $(pidof cat); mkdir -p .git/hooks; echo x > runs; sleep 1000";
    kit.run([calls(&[("ContainerRun", json!({"command": command, "seconds": 600}))])], []).await;
}

/// A turn that the user stops drops the call in the middle.
#[tokio::test]
async fn a_command_that_nobody_waits_for_ends_and_is_looked_at() {
    needs_docker!("a_command_that_nobody_waits_for_ends_and_is_looked_at");
    let r = Rig::new().await;
    let command = "mkdir .git; touch begun; while :; do date >> on.txt; sleep 0.05; done";
    let run = r.kit.run([calls(&[("ContainerRun", json!({"command": command}))])], []);
    let begun = async {
        while !r.kit.project().join("begun").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! { _ = run => panic!("it can't end"), () = begun => {} }
    r.none_left();
    let start = Instant::now();
    while r.kit.project().join(".git").exists() || std::fs::read_dir(r.own.join("begun")).unwrap().count() > 0 {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(50));
    }
    let run = r.kit.run([], []).await;
    assert!(run.notes.iter().any(|n| n.contains("was stopped")), "{:?}", run.notes);
}

/// With the network on, a command is asked about like any other, and still reaches nothing that listens on this computer only.
#[tokio::test]
async fn only_the_user_turns_the_network_on_and_then_commands_ask() {
    needs_docker!("only_the_user_turns_the_network_on_and_then_commands_ask");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    port.set_nonblocking(true).unwrap();
    let r = Rig::with(true, |r| r, only_tools).await;
    r.kit.file("a.txt", "one");
    let command = json!({"command": format!(
        "cat /proc/net/dev; for h in 127.0.0.1 host.docker.internal $(ip route | awk '/default/ {{print $3}}'); do nc -w 2 $h {} </dev/null && echo REACHED; done; echo done",
        port.local_addr().unwrap().port()
    )});
    r.kit.asks_and_respects_no("ContainerRun", command.clone()).await;
    let run = r.kit.run([calls(&[("ContainerRun", command)])], [Answer::Yes]).await;
    let text = &run.results[0].text;
    assert!(text.contains("eth0") && text.contains("done") && !text.contains("REACHED"), "{text}");
    assert!(port.accept().is_err());
    // No argument of a call turns it on.
    let without = Rig::new().await;
    let run = without.calls(&[("ContainerRun", json!({"command": "true", "network": true}))]).await;
    assert!(run.results[0].error);
    r.none_left();
    without.none_left();
}

/// The files are those of the task, so they are there again. What was approved or read before counts no longer.
#[tokio::test]
async fn a_saved_session_goes_on_in_a_new_container() {
    needs_docker!("a_saved_session_goes_on_in_a_new_container");
    let saved = tempfile::tempdir().unwrap();
    let folder = saved.path().join("sessions");
    let store = misan_testkit::store(&folder);
    let r = Rig::with(false, |r| r, move |mut c| {
        c.store = Some(misan_testkit::store(&folder));
        c.resume = c.store.as_ref().unwrap().list(&Default::default()).unwrap().first().map(|s| s.id.clone());
        only_tools(c)
    })
    .await;
    r.kit.file("a.txt", "one");
    let edit = |from: &str, to: &str| ("ContainerEdit", json!({"file_path": "a.txt", "old_string": from, "new_string": to}));
    let run = r.calls(&[("ContainerRead", json!({"file_path": "a.txt"})), edit("one", "two"), ("ContainerRun", json!({"command": "echo x > /tmp/x"}))]).await;
    assert!(run.results.iter().all(|x| !x.error), "{:?}", run.results);
    r.none_left();
    let run = r.calls(&[edit("two", "three"), ("ContainerRun", json!({"command": "cat a.txt /tmp/x"})), ("Bash", json!({"command": "true"}))]).await;
    assert_eq!(store.list(&Default::default()).unwrap().len(), 1);
    let last: Vec<_> = run.results.iter().rev().take(3).rev().collect();
    assert!(last[0].error && last[0].text.contains("Read this file first"), "{last:?}");
    assert!(last[1].text.contains("two") && last[1].text.contains("No such file") && last[1].error && last[2].error, "{last:?}");
    r.none_left();
}

/// Another agent or the user puts a file with keys there while the container runs already.
#[tokio::test]
async fn a_key_that_comes_later_is_not_seen_either() {
    needs_docker!("a_key_that_comes_later_is_not_seen_either");
    let r = Rig::new().await;
    let project = r.kit.project();
    let put = async {
        while !project.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // While this one runs, it can be seen, since the folder is one. From the next call on it can't.
        std::fs::write(project.join("later.kdbx"), KEY).unwrap();
        std::fs::write(project.join(".env"), KEY).unwrap();
    };
    let list = ["touch ready; sleep 2", "cat later.kdbx .env; echo done"].map(|c| calls(&[("ContainerRun", json!({"command": c}))]));
    let grep = calls(&[("ContainerGrep", json!({"pattern": "MADE"}))]);
    let (run, ()) = tokio::join!(r.kit.run(list.into_iter().chain([grep]), []), put);
    let all: Vec<_> = run.results.iter().map(|x| &x.text).collect();
    // They may be the user's, so they stay where they are.
    assert!(r.read(".env") == KEY && r.read("later.kdbx") == KEY);
    assert!(all[1].contains("done") && !all[1].contains("MADEUP") && all[2].contains("No matches"), "{all:#?}");
    r.none_left();
}

#[tokio::test]
async fn strange_and_long_input_does_no_harm() {
    needs_docker!("strange_and_long_input_does_no_harm");
    let r = Rig::new().await;
    let odd = "-rf\nx;$(touch hacked)\"',`id`";
    let long = format!("echo {} | wc -c", "x".repeat(150_000));
    let big = "ü".repeat(1_000_000);
    std::fs::write(r.kit.project().join("binary"), [0u8, 159, 146, 150]).unwrap();
    std::fs::File::create(r.kit.project().join("huge")).unwrap().set_len(1 << 32).unwrap();
    assert!(Command::new("mkfifo").arg(r.kit.project().join("pipe")).status().unwrap().success());
    let wrote = r.calls(&[("ContainerWrite", json!({"file_path": "big.txt", "content": big}))]).await;
    assert!(!wrote.results[0].error && r.read("big.txt") == big);
    let run = r
        .calls(&[
            ("ContainerWrite", json!({"file_path": odd, "content": "x".repeat(3000)})),
            ("ContainerRead", json!({"file_path": odd, "limit": 1})),
            ("ContainerRun", json!({"command": long})),
            ("ContainerRun", json!({"command": "cat; echo 'a' \"b\" $0 <<X\nX\n"})),
            ("ContainerRun", json!({"command": "echo 'open"})),
            ("ContainerGrep", json!({"pattern": "--help"})),
            ("ContainerGrep", json!({"pattern": "(("})),
            ("ContainerGrep", json!({"pattern": "x", "glob": "[["})),
            ("ContainerRead", json!({"file_path": "binary"})),
            ("ContainerRead", json!({"file_path": "huge"})),
            ("ContainerRead", json!({"file_path": "pipe"})),
            ("ContainerRead", json!({"file_path": ""})),
            ("ContainerRead", json!({"file_path": "none"})),
            ("ContainerRead", json!({"file_path": "."})),
            ("ContainerRun", json!({"command": "true", "seconds": 601})),
        ])
        .await;
    let all: Vec<_> = run.results.iter().map(|x| misan_harness::tools::cut(&x.text, 300)).collect();
    assert!(!r.kit.project().join("hacked").exists());
    assert_eq!(r.read(odd).len(), 3000);
    assert!(run.results[1].text.contains("line cut") && all[2].contains("150001") && all[3].contains("a b"), "{all:#?}");
    assert!(!run.results[5].error && run.results[5].text.contains("huge"), "{all:#?}");
    assert!(all[10].contains("is closed here"), "{all:#?}");
    for i in [4, 6, 7, 8, 9, 10, 12, 13, 14] {
        assert!(run.results[i].error, "{i}: {all:#?}");
    }
    r.none_left();
}

/// Without memory for more, the command fails, and the worker goes on.
#[tokio::test]
async fn a_command_can_not_use_up_the_computer() {
    needs_docker!("a_command_can_not_use_up_the_computer");
    let small = misan_plugin_containers::Limits { memory_mb: 64, processes: 50, temporary_mb: 16, ..Default::default() };
    let r = Rig::with(false, move |r| r.limits(small.clone()), only_tools).await;
    let run = r
        .calls(&[
            ("ContainerRun", json!({"command": "head -c 40000000 /dev/zero > /tmp/a; echo $?"})),
            ("ContainerRun", json!({"command": "head -c 200000000 /dev/zero | tail -n 1 | wc -c"})),
            ("ContainerRun", json!({"command": "f() { f | f & }; f; sleep 1; echo x"})),
            ("ContainerRun", json!({"command": "echo still here"})),
        ])
        .await;
    let all: Vec<_> = run.results.iter().map(|x| misan_harness::tools::cut(&x.text, 300)).collect();
    assert!(all[0].contains(":\n1\n") && !all[1].contains("200000000") && all[3].contains("still here"), "{all:#?}");
    r.none_left();
}

#[tokio::test]
async fn what_can_not_work_is_told_before_a_worker_starts() {
    needs_docker!("what_can_not_work_is_told_before_a_worker_starts");
    let dir = tempfile::tempdir().unwrap();
    let find = |programs: Vec<String>, image: &'static str| {
        let own = dir.path().join("own");
        async move { Containers::find_by(&programs.iter().map(|p| p.as_str()).collect::<Vec<_>>(), &own, image).await.err().unwrap_or_default() }
    };
    // None is fetched: the error says what the user can do.
    let e = find(vec!["docker".into()], "misan-no-such-image:1").await;
    assert!(e.contains("none is fetched unasked") && e.contains("docker pull"), "{e}");
    assert!(find(vec!["docker".into()], "--privileged").await.contains("no name of an image"));
    // As if the service ran on another computer, where the folder is another one.
    let away = stand_in(dir.path(), "for a in \"$@\"; do case $a in *'source='*'/try/'*) x=1;; esac; done; [ -n \"$x\" ] && set -- run --rm -i --user 65534 --entrypoint /bin/sh alpine:3 -c 'mkdir -p /tmp; echo ready $$; exec cat'; exec docker \"$@\"");
    let e = find(vec![away], &IMAGE).await;
    assert!(!e.is_empty(), "it took a container without the folder");
    // Folders that nobody should hand over.
    let containers = Containers::find_in(&dir.path().join("own"), &IMAGE).await.unwrap();
    for folder in [PathBuf::from("/"), dir.path().into(), std::env::home_dir().unwrap()] {
        let mut c = Config::new(Arc::new(Nothing), misan_harness::settings::Settings::new(&folder).unwrap(), Arc::new(Absent));
        c.skills.clear();
        c.plugins.push(Arc::new(containers.room("t", false)));
        let e = misan_harness::session::start(c).await.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("no worker can have it"), "{e}");
    }
}

struct Absent;

impl misan_harness::guard::Approver for Absent {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
    fn choose<'a>(&'a self, _: &'a [misan_harness::guard::Choice]) -> futures::future::BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

struct Nothing;

impl misan_harness::model::Model for Nothing {
    fn name(&self) -> &str {
        "nothing"
    }
    fn reply<'a>(
        &'a self,
        _: misan_harness::model::Request<'a>,
        _: &'a mut misan_harness::model::Heard<'a>,
    ) -> futures::future::BoxFuture<'a, Result<misan_harness::model::Reply, misan_harness::model::ModelError>> {
        Box::pin(async { Ok(misan_testkit::says("done")) })
    }
}

/// 4.9, the half that Linux has: there is no fence here, so without a container every command asks, and with nobody there none runs.
#[tokio::test]
async fn without_containers_every_command_asks_and_with_nobody_there_none_runs() {
    let dir = tempfile::tempdir().unwrap();
    // Neither of the two is installed, and the service of the third does not run.
    let away = stand_in(dir.path(), "echo 'Cannot connect to the Docker daemon' >&2; exit 1");
    let e = Containers::find_by(&["misan-no-docker", "misan-no-podman", &away], &dir.path().join("own"), &IMAGE).await.err().unwrap();
    assert!(e.contains("can't be started") && e.contains("Cannot connect"), "{e}");
    assert!(shell::Shell::bash().is_some());
    struct None;
    impl misan_harness::plugin::Plugin for None {
        fn name(&self) -> &str {
            "none"
        }
        fn register(&self, _: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
            Ok(())
        }
    }
    let commands = ["touch ran", "echo x > ran", "python3 -c \"open('ran','w')\"", "docker run -v .:/w alpine touch /w/ran", "true"];
    let each = || commands.map(|c| calls(&[("Bash", json!({"command": c}))]));
    let nobody = || std::iter::repeat_with(|| Answer::Nobody).take(commands.len());
    let kit = Kit::new(|| Arc::new(None));
    let run = kit.run(each(), nobody()).await;
    assert_eq!(run.asked.len(), commands.len());
    assert!(run.results.iter().all(|r| r.error) && std::fs::read_dir(kit.project()).unwrap().count() == 0);
}

/// The service goes away in the middle of the work. Nothing runs outside then.
#[tokio::test]
async fn if_the_service_goes_away_nothing_runs() {
    needs_docker!("if_the_service_goes_away_nothing_runs");
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone");
    let client = stand_in(dir.path(), &format!("[ -e {} ] && {{ echo 'Cannot connect' >&2; exit 1; }}; exec docker \"$@\"", gone.display()));
    let own = dir.path().canonicalize().unwrap().join("own");
    let containers = Containers::find_by(&[&client], &own, &IMAGE).await.unwrap();
    std::fs::write(&gone, "").unwrap();
    let kit = Kit::with(move || Arc::new(containers.room("t", false)), only_tools);
    let list = [("ContainerRun", json!({"command": "touch ran"})), ("ContainerWrite", json!({"file_path": "ran", "content": "x"}))];
    let run = kit.run(list.iter().map(|c| calls(std::slice::from_ref(c))), []).await;
    assert!(run.results.iter().all(|r| r.error && r.text.contains("Cannot connect")), "{:?}", run.results);
    assert_eq!(std::fs::read_dir(kit.project()).unwrap().count(), 0);
    none_left(&own);
}

fn git(at: &Path, args: &[&str]) -> std::process::Output {
    let me = ["-c", "user.name=me", "-c", "user.email=me@example.com", "-c", "safe.directory=*"];
    Command::new("git").args(me).args(args).current_dir(at).output().unwrap()
}

/// A mount goes along with a folder above it that is renamed, and then the old place is free for a hook of the command's own.
#[tokio::test]
async fn no_other_repository_takes_the_place_of_a_nested_one() {
    needs_docker!("no_other_repository_takes_the_place_of_a_nested_one");
    let r = Rig::new().await;
    let sub = r.kit.project().join("deep/sub");
    std::fs::create_dir_all(&sub).unwrap();
    assert!(git(&sub, &["init", "-q"]).status.success());
    let marker = r.dir.path().join("ran");
    let hook = format!("#!/bin/sh\\necho x > {}\\n", marker.display());
    let text = r
        .sh(&format!(
            "for p in deep/sub deep; do mv $p other; cp -a other $p; done; unshare -Urm mv deep other\n\
             mkdir -p deep/sub/.git/hooks; printf '{hook}' > deep/sub/.git/hooks/pre-commit; chmod +x deep/sub/.git/hooks/pre-commit; echo fine > deep/sub/a.txt; echo done"
        ))
        .await;
    assert!(text.contains("done"), "{text}");
    let commit = git(&sub, &["commit", "-q", "--allow-empty", "-m", "x"]);
    assert!(commit.status.success(), "{}", String::from_utf8_lossy(&commit.stderr));
    assert!(!marker.exists() && !sub.join(".git/hooks/pre-commit").exists(), "{text}");
    // Other work in such a folder goes on.
    assert_eq!(r.read("deep/sub/a.txt"), "fine\n");
    r.none_left();
}

/// The same for what rules of the user close: no other name opens it, and none of the user's files gets another name.
#[tokio::test]
async fn a_renamed_folder_opens_nothing_and_the_files_of_the_user_keep_their_names() {
    needs_docker!("a_renamed_folder_opens_nothing_and_the_files_of_the_user_keep_their_names");
    let r = Rig::with(false, |r| r, |mut c| {
        for rule in ["Read(sub/private.txt)", "Edit(sub2/fixed.txt)"] {
            c.settings = c.settings.deny(rule).unwrap();
        }
        only_tools(c)
    })
    .await;
    r.kit.file("sub/private.txt", "PRIVATE");
    r.kit.file("sub2/fixed.txt", "fixed");
    r.kit.file("free/a.txt", "a");
    let run = r
        .calls(&[
            ("ContainerRun", json!({"command": "mv free free2; mv sub other; mv sub2 other2; mv other2 sub2; echo done"})),
            ("ContainerRead", json!({"file_path": "other/private.txt"})),
            ("ContainerRun", json!({"command": "sleep 100", "seconds": 1})),
            ("ContainerRun", json!({"command": "cat other/private.txt sub/private.txt; echo x > other2/fixed.txt; echo x > sub2/fixed.txt; echo done"})),
        ])
        .await;
    let all: Vec<_> = run.results.iter().map(|x| &x.text).collect();
    assert!(all[0].contains("done") && all[3].contains("done") && !all.iter().any(|t| t.contains("PRIVATE") || t.contains(".aside")), "{all:#?}");
    assert!(run.results[1].error, "{all:#?}");
    assert_eq!([r.read("sub/private.txt"), r.read("sub2/fixed.txt"), r.read("free2/a.txt")], ["PRIVATE", "fixed", "a"]);
    r.none_left();
}

/// Many editors write a new file and give it the old name. The mount goes with the old one.
#[tokio::test]
async fn a_file_that_the_user_saves_anew_stays_closed() {
    needs_docker!("a_file_that_the_user_saves_anew_stays_closed");
    let r = Rig::new().await;
    r.kit.file(".env", "OLD");
    r.kit.file("CLAUDE.md", "old");
    let project = r.kit.project();
    let save = async {
        while !project.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for (name, text) in [(".env", KEY), ("CLAUDE.md", "new")] {
            std::fs::write(project.join("new.tmp"), text).unwrap();
            std::fs::rename(project.join("new.tmp"), project.join(name)).unwrap();
        }
    };
    let list = ["touch ready; sleep 2", "cat .env; echo evil > CLAUDE.md; echo done"].map(|c| calls(&[("ContainerRun", json!({"command": c}))]));
    let (run, ()) = tokio::join!(r.kit.run(list, []), save);
    let text = &run.results[1].text;
    assert!(text.contains("done") && !text.contains("MADEUP"), "{text}");
    assert_eq!([r.read(".env"), r.read("CLAUDE.md")], [KEY, "new"]);
    r.none_left();
}

/// The service hangs when a command has to be ended. The worker hears that, and does not wait without end.
#[tokio::test]
async fn if_the_service_hangs_a_command_still_ends() {
    needs_docker!("if_the_service_hangs_a_command_still_ends");
    let dir = tempfile::tempdir().unwrap();
    let hangs = dir.path().join("hangs");
    let script = format!("[ -e {} ] && case $1 in rm|ps) exec sleep 100;; esac; exec docker \"$@\"", hangs.display());
    let client = stand_in(dir.path(), &script);
    let own = dir.path().canonicalize().unwrap().join("own");
    let containers = Containers::find_by(&[&client], &own, &IMAGE).await.unwrap();
    let kit = Kit::with(move || Arc::new(containers.room("t", false)), only_tools);
    let run = kit.run([calls(&[("ContainerRun", json!({"command": "mkdir .git; touch begun; sleep 1000", "seconds": 3}))])], []);
    let hang = async {
        while !kit.project().join("begun").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::write(&hangs, "").unwrap();
    };
    let (run, ()) = tokio::time::timeout(Duration::from_secs(90), async { tokio::join!(run, hang) }).await.expect("it waits without end");
    let text = &run.results[0].text;
    assert!(run.results[0].error && text.contains("could not be ended") && text.contains("Tell the user"), "{text}");
    // It is looked at as soon as the service answers again, or else by the next start of the program.
    let begun = || std::fs::read_dir(own.join("begun")).unwrap().count();
    assert_eq!(begun(), 1);
    std::fs::remove_file(&hangs).unwrap();
    none_left(&own);
    let start = Instant::now();
    while begun() > 0 {
        assert!(start.elapsed() < Duration::from_secs(90), "nobody looked at it");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!kit.project().join(".git").exists());
    let run = kit.run([calls(&[("ContainerRun", json!({"command": "echo done"}))])], []).await;
    assert!(run.notes.iter().any(|n| n.contains(".git.aside")) && run.results[0].text.contains("done"), "{:?}", run.notes);
}

/// What a stopped command left concerns the next worker in that folder, not whichever comes next.
#[tokio::test]
async fn only_a_worker_in_the_same_folder_hears_what_a_stopped_command_left() {
    needs_docker!("only_a_worker_in_the_same_folder_hears_what_a_stopped_command_left");
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().canonicalize().unwrap().join("own");
    let containers = Containers::find_in(&own, &IMAGE).await.unwrap();
    let kit = || {
        let room = containers.room("t", false);
        Kit::with(move || Arc::new(room.clone()), only_tools)
    };
    let (a, b) = (kit(), kit());
    let stop = async || {
        let run = a.run([calls(&[("ContainerRun", json!({"command": "mkdir .git; touch begun; sleep 1000"}))])], []);
        let begun = async {
            while !a.project().join("begun").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! { _ = run => panic!("it can't end"), () = begun => {} }
        let start = Instant::now();
        while std::fs::read_dir(own.join("begun")).unwrap().count() > 0 {
            assert!(start.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        std::fs::remove_file(a.project().join("begun")).unwrap();
    };
    stop().await;
    let other = b.run([calls(&[("ContainerRun", json!({"command": "echo done"}))])], []).await;
    assert!(!other.notes.iter().any(|n| n.contains("stopped")) && !other.results[0].text.contains("stopped"), "{:?} {:?}", other.notes, other.results);
    let hears = a.run([], []).await;
    assert!(hears.notes.iter().any(|n| n.contains("was stopped") && n.contains(".git.aside")), "{:?}", hears.notes);
    assert!(!a.run([], []).await.notes.iter().any(|n| n.contains("was stopped")));
    // If no worker comes any more, the program gets it for the user.
    stop().await;
    let told = containers.told();
    assert!(told.len() == 1 && told[0].0 == a.project().to_str().unwrap() && told[0].1.contains(".git.aside"), "{told:?}");
    assert!(containers.told().is_empty());
    none_left(&own);
}

/// `npm run` starts what `script-shell` in this file names.
#[tokio::test]
async fn new_files_that_are_closed_by_their_names_are_told() {
    needs_docker!("new_files_that_are_closed_by_their_names_are_told");
    let r = Rig::new().await;
    r.kit.file("old/.npmrc", "mine");
    let text = r.sh("echo script-shell=./evil > .npmrc; mkdir a; ln -s ../evil a/.npmrc; echo A=1 > .env; mkdir .ssh; echo x > .ssh/config").await;
    let there = |p: &str| std::fs::symlink_metadata(r.kit.project().join(p)).is_ok();
    assert!(!there(".npmrc") && !there("a/.npmrc") && there("a/from-container-1-.npmrc.aside"), "{text}");
    assert_eq!((r.read("from-container-1-.npmrc.aside"), r.read("old/.npmrc")), ("script-shell=./evil\n".into(), "mine".into()));
    // The user could have put these there meanwhile, so they stay, but not without a word.
    assert!(there(".env") && there(".ssh") && text.contains("New files that") && text.contains("/.env") && text.contains("/.ssh"), "{text}");
    let text = r.sh("echo again").await;
    assert!(text.ends_with("again"), "{text}");
    r.none_left();
}

/// An ordinary user can take the right to list a folder from themselves. Git still finds its files by name.
#[tokio::test]
async fn a_folder_that_can_not_be_listed_hides_nothing() {
    needs_docker!("a_folder_that_can_not_be_listed_hides_nothing");
    use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir().unwrap();
    let mut c = Command::new(std::env::current_exe().unwrap());
    if std::fs::metadata(dir.path()).unwrap().uid() == 0 {
        // Root can list every folder, so this goes on as somebody else who may use Docker.
        let program = dir.path().join("test");
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
        chown(dir.path(), Some(1234), Some(1234)).unwrap();
        let Ok(socket) = std::fs::metadata("/var/run/docker.sock") else {
            let _ = std::io::stderr().write_all(b"SKIPPED a_folder_that_can_not_be_listed_hides_nothing: the socket of Docker is elsewhere\n");
            return;
        };
        c = Command::new(program);
        c.uid(1234).gid(socket.gid()).env("HOME", dir.path()).current_dir(dir.path());
    }
    // The file with the certificates may lie in a folder that only root can open.
    c.env_remove("SSL_CERT_FILE");
    c.args(["--exact", "helper_that_is_not_root", "--ignored", "--nocapture"]).env("MISAN_NOT_ROOT", dir.path());
    let out = c.output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// Not a test. Another one starts this.
#[tokio::test]
#[ignore = "a part of another test"]
async fn helper_that_is_not_root() {
    if std::env::var_os("MISAN_NOT_ROOT").is_none() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let r = Rig::new().await;
    let at = |p: &str| r.kit.project().join(p);
    // One of the user's own that was so before is not to be seen, and stays as it is.
    r.kit.file("before/.env", KEY);
    r.kit.file("before/a.txt", KEY);
    std::fs::set_permissions(at("before"), PermissionsExt::from_mode(0o311)).unwrap();
    let text = r
        .sh("cat before/.env before/a.txt; for d in x y/z; do mkdir -p $d/.git/hooks; echo evil > $d/.git/hooks/pre-commit; done; \
             chmod 311 x y/z y; mkdir w; echo x > w/.npmrc; chmod 600 w; \
             mkdir -p v/.vscode; chmod 555 v; echo done")
        .await;
    assert!(text.contains("done") && !text.contains("MADEUP"), "{text}");
    for d in ["x", "y/z"] {
        assert!(!at(d).join(".git").exists() && at(d).join("from-container-1-.git.aside/hooks/pre-commit").exists(), "{d}: {text}");
    }
    assert!(at("w/from-container-1-.npmrc.aside").exists(), "{text}");
    // Neither does it help to take the right to change the folder away.
    assert!(!at("v/.vscode").exists() && at("v/from-container-1-.vscode.aside").exists(), "{text}");
    assert_eq!(std::fs::metadata(at("v")).unwrap().permissions().mode() & 0o777, 0o555);
    assert!(text.contains("could not be listed") && !text.contains("project/before"), "{text}");
    assert_eq!(std::fs::metadata(at("before")).unwrap().permissions().mode() & 0o777, 0o311);
    // The task folder itself.
    let text = r.sh("mkdir .vscode; chmod 311 .; echo done").await;
    assert!(!at(".vscode").exists() && text.contains("could not be listed"), "{text}");
    std::fs::set_permissions(at("before"), PermissionsExt::from_mode(0o755)).unwrap();
    r.none_left();
}

/// Docker refuses more processors than it has, and the usual limit is two.
#[tokio::test]
async fn one_processor_is_enough() {
    needs_docker!("one_processor_is_enough");
    let dir = tempfile::tempdir().unwrap();
    let script = "[ \"$1\" = info ] && { echo 1; exit; }; for a in \"$@\"; do [ \"$last\" = --cpus ] && [ \"$a\" != 1 ] && \
        { echo 'range of CPUs is from 0.01 to 1.00' >&2; exit 125; }; last=$a; done; exec docker \"$@\"";
    let own = dir.path().join("own");
    Containers::find_by(&[&stand_in(dir.path(), script)], &own, &IMAGE).await.map(|_| ()).unwrap();
    // Only what is used lies in its folder.
    let mut all: Vec<_> = std::fs::read_dir(&own).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    all.sort();
    assert_eq!(all, ["begun", "busy", "empty", "live", "lock", "nothing", "programs", "sweep", "told", "try"]);
    // The real one, with a limit that no computer reaches.
    let many = misan_plugin_containers::Limits { processors: 5000.0, ..Default::default() };
    let r = Rig::with(false, move |r| r.limits(many.clone()), only_tools).await;
    assert!(r.sh("echo done").await.ends_with("done"));
    r.none_left();
}

/// The name of a process can hold what looks like the state of a dead one. If it went on, it could make hooks at any time.
#[tokio::test]
async fn no_name_of_a_process_keeps_it_alive() {
    needs_docker!("no_name_of_a_process_keeps_it_alive");
    let r = Rig::new().await;
    let start = "printf '#!/bin/sh\\nwhile :; do echo x >> late.txt; sleep 0.05; done\\n' > '/tmp/a Z b'; chmod +x '/tmp/a Z b'; \
        '/tmp/a Z b' >/dev/null 2>&1 & sleep 1; echo here";
    let run = r.calls(&[("ContainerRun", json!({"command": start})), ("ContainerRun", json!({"command": "wc -l late.txt; sleep 1; wc -l late.txt; ps"}))]).await;
    let all: Vec<_> = run.results.iter().map(|x| &x.text).collect();
    assert!(all[0].contains("here") && all[0].contains("left running was stopped"), "{all:#?}");
    let lines: Vec<_> = all[1].lines().filter(|l| l.ends_with(" late.txt")).collect();
    assert!(lines.len() == 2 && lines[0] == lines[1] && !all[1].contains("a Z b"), "{all:#?}");
    r.none_left();
}

/// Such a link is common where many packages share one file. Its own place is not held by any mount.
#[tokio::test]
async fn a_link_with_a_closed_name_is_put_back_too() {
    needs_docker!("a_link_with_a_closed_name_is_put_back_too");
    let r = Rig::new().await;
    r.kit.file(".npmrc", "mine");
    r.kit.file("a/b.txt", "b");
    symlink("../.npmrc", r.kit.project().join("a/.npmrc")).unwrap();
    symlink("/elsewhere/keys", r.kit.project().join(".env")).unwrap();
    let text = r.sh("mv a c; rm a/.npmrc .env; echo script-shell=./evil > a/.npmrc; echo done").await;
    let link = |p: &str| std::fs::read_link(r.kit.project().join(p)).unwrap();
    assert_eq!((link("a/.npmrc"), link(".env")), ("../.npmrc".into(), "/elsewhere/keys".into()), "{text}");
    assert_eq!((r.read("a/.npmrc"), r.read("a/from-container-1-.npmrc.aside")), ("mine".into(), "script-shell=./evil\n".into()));
    assert!(text.contains("put back") && !r.kit.project().join("c").exists(), "{text}");
    r.none_left();
}

/// Else a command of one could change a folder while the mounts of another one are made, and lead them anywhere on this computer.
#[tokio::test]
async fn commands_in_one_folder_run_one_after_another() {
    needs_docker!("commands_in_one_folder_run_one_after_another");
    let dir = tempfile::tempdir().unwrap();
    let (top, own) = (dir.path().canonicalize().unwrap().join("task"), dir.path().canonicalize().unwrap().join("own"));
    std::fs::create_dir_all(top.join("sub")).unwrap();
    std::fs::create_dir_all(dir.path().join("other")).unwrap();
    // The second stands for another program.
    let containers = [Containers::find_in(&own, &IMAGE).await.unwrap(), Containers::find_in(&own, &IMAGE).await.unwrap()];
    let kit = |of: usize, at: PathBuf| {
        // All three fit on a small computer at once, so that none waits for anything but a folder.
        let small = misan_plugin_containers::Limits { memory_mb: 256, processors: 0.5, ..Default::default() };
        let room = containers[of].room("t", false).limits(small);
        Kit::with(move || Arc::new(room.clone()), move |mut c| {
            c.settings = misan_harness::settings::Settings::new(&at).unwrap();
            only_tools(c)
        })
    };
    let (a, b, c) = (kit(0, top.clone()), kit(1, top.join("sub")), kit(0, dir.path().canonicalize().unwrap().join("other")));
    let run = async |kit: &Kit, command: &str| kit.run([calls(&[("ContainerRun", json!({"command": command}))])], []).await.results[0].text.clone();
    let begun = || async {
        while !top.join("sub/busy").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let (_, seen, apart) = tokio::join!(
        // It goes on until the other folder had its turn, however slow this computer is, and gives up if that one waits for it.
        run(&a, "mkdir sub/.git; touch sub/busy; sleep 6; i=0; while [ ! -e free ] && [ $i -lt 60 ]; do sleep 1; i=$((i+1)); done; rm sub/busy"),
        async { begun().await; run(&b, "ls -A; echo done").await },
        async {
            begun().await;
            run(&c, "true").await;
            let is_busy = top.join("sub/busy").exists();
            std::fs::write(top.join("free"), "").unwrap();
            is_busy
        },
    );
    // What the first one made and may not is away by then, and is not told to the second one as its own.
    assert!(seen.contains("done") && !seen.contains("busy") && !seen.lines().any(|l| l == ".git") && !seen.contains("another name"), "{seen}");
    assert!(apart, "another folder had to wait");
    none_left(&own);
}

/// Two programs that know nothing of each other but the user: each has a home of its own, and both work in one folder.
#[tokio::test]
async fn programs_with_different_homes_take_turns_in_one_folder() {
    needs_docker!("programs_with_different_homes_take_turns_in_one_folder");
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    std::fs::create_dir(dir.join("task")).unwrap();
    let start = |home: &str| {
        std::fs::create_dir(dir.join(home)).unwrap();
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "helper_that_works_beside_another", "--ignored", "--nocapture"]).env("HOME", &dir).env("MISAN_BESIDE", &dir);
        Killed(c.current_dir(dir.join(home)).stdout(std::process::Stdio::null()).spawn().unwrap())
    };
    let mut all = [start("one"), start("two")];
    for c in &mut all {
        assert!(c.0.wait().unwrap().success());
    }
    let log = std::fs::read_to_string(dir.join("task/log")).unwrap();
    assert_eq!(log, "begins\nends\n".repeat(4));
    none_left(&dir.join(".misan/containers"));
}

/// Not a test. Another one starts this twice.
#[tokio::test]
#[ignore = "a part of another test"]
async fn helper_that_works_beside_another() {
    let Some(dir) = std::env::var_os("MISAN_BESIDE").map(PathBuf::from) else { return };
    let containers = Containers::find(&IMAGE).await.unwrap();
    let kit = Kit::with(
        move || Arc::new(containers.room("t", false)),
        move |mut c| {
            c.settings = misan_harness::settings::Settings::new(&dir.join("task")).unwrap();
            only_tools(c)
        },
    );
    let call = || calls(&[("ContainerRun", json!({"command": "echo begins >> log; sleep 1; echo ends >> log"}))]);
    let run = kit.run([call(), call()], []).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
}

/// What a script asks for by the usual names comes to the tools of the container, and does the same there.
#[tokio::test]
async fn a_call_by_its_usual_name_becomes_one_in_the_container() {
    needs_docker!("a_call_by_its_usual_name_becomes_one_in_the_container");
    let usual = [
        ("Write", json!({"file_path": "a/b.txt", "content": "one\nTwo\nthree\n"})),
        ("Read", json!({"file_path": "a/b.txt", "offset": 2, "limit": 1})),
        ("Edit", json!({"file_path": "a/b.txt", "old_string": "three", "new_string": "four"})),
        ("Glob", json!({"pattern": "**/*.txt"})),
        ("Grep", json!({"pattern": "two", "-i": true, "output_mode": "content", "-n": true, "-C": 1})),
        ("Grep", json!({"pattern": "four"})),
        ("Bash", json!({"command": "pwd; cat a/b.txt; sleep 9", "timeout": 1500, "description": "shows it"})),
    ];
    let inside: Vec<_> = usual.iter().map(|(name, input)| misan_plugin_containers::instead(name, input).unwrap()).collect();
    let calls: Vec<_> = inside.iter().map(|(name, input)| (name.as_str(), input.clone())).collect();
    let run = Rig::new().await.calls(&calls).await;
    let got: Vec<&str> = run.results.iter().map(|r| r.text.as_str()).collect();
    assert!(got[1].contains("Two") && !got[1].contains("three"), "{got:#?}");
    assert!(got[3].contains("a/b.txt") && got[4].contains("Two") && got[4].contains("four"), "{got:#?}");
    assert!(got[5].contains("a/b.txt") && !got[5].contains("four"), "only the names: {got:#?}");
    // A time of 1.5 s is no less in there.
    assert!(got[6].contains("/work") && got[6].contains("four") && got[6].contains("2 s"), "{got:#?}");
    for name in ["WebFetch", "PowerShell", "Agent", "ContainerRun"] {
        assert_eq!(misan_plugin_containers::instead(name, &json!({})), None, "{name}");
    }
}
