//! A home with goals, and a client that stands in for Claude Code and Codex.
#![allow(dead_code)]

use misan_database::testing::{ask, bring_programs};
use misan_database::{Database, Place, Server};
use misan_plugin_clearance::Clearance;
use misan_plugin_goals::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Is in all that no client may see.
pub const MARKER: &str = "QUARTZITE";
pub const LONG: Duration = Duration::from_secs(60);

pub struct World {
    pub home: tempfile::TempDir,
    /// The projects lie in here.
    pub around: tempfile::TempDir,
    pub place: Place,
    pub goals: Goals,
    pub clearance: Clearance,
}

/// The program itself, which uses the home beside the bridge.
pub fn world() -> World {
    world_of("sessions")
}

/// With another name for the folder of the sessions, as `misan` takes it.
pub fn world_of(sessions: &str) -> World {
    let (home, around) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let database = home.path().join(format!("{sessions}-database"));
    if !database.exists() {
        // Else it would fetch PostgreSQL.
        bring_programs(&database).unwrap();
    }
    let server = Server::start(&database, &|_| {}).unwrap();
    let place = Place::own(Arc::new(server));
    let db = Database::open(place.clone()).unwrap();
    let goals = Goals::open(&db).unwrap();
    let clearance = Clearance::open(&db, "clearance", Some(&home.path().join("clearance")), &[home.path().to_path_buf()]).unwrap();
    World { home, around, place, goals, clearance }
}

impl World {
    pub fn home(&self) -> PathBuf {
        self.home.path().canonicalize().unwrap()
    }

    /// A folder with this name, beside the other ones.
    pub fn folder(&self, name: &str) -> PathBuf {
        let folder = self.around.path().canonicalize().unwrap().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    pub fn clear(&self, folder: &Path) {
        self.clearance.allow("Anthropic", folder).unwrap();
    }

    /// A goal that is worked on, with a check as its proof.
    pub fn goal(&self, project: &Path, title: &str) -> Task {
        let check = Proof::Check { tool: "Bash".into(), command: "cargo test".into(), time: LONG };
        let id = self.goals.add(&NewTask {
            alone: false, outside: false, network: false,
            by: misan_database::random(),
            project: project.to_str().unwrap().into(),
            title: title.into(),
            goals: vec![(format!("{title}: all tests pass"), check)],
            criteria: vec![],
            frozen: vec![],
            budget: Budget::default(),
            reads: vec![],
        });
        let task = self.goals.task(id.unwrap(), "agent").unwrap().unwrap();
        self.sql(&format!("UPDATE goal_tasks SET state = 'paused', began = clock_timestamp() WHERE id = {}", task.id()));
        task
    }

    /// What an agent wrote that had read in these folders.
    pub fn node(&self, task: &Task, kind: Kind, text: &str, folders: &[&Path], calls: &[i64]) -> i64 {
        let folders = folders.iter().map(|f| f.to_path_buf()).collect();
        let new = NewNode { folders, calls: calls.to_vec(), ..NewNode::new(&misan_database::random(), kind, text) };
        task.add(&new).unwrap().0
    }

    /// A call as the harness saves it.
    pub fn call(&self, task: &Task, command: &str, output: &str, folders: &[&Path]) -> i64 {
        let folders: Vec<String> = folders.iter().map(|f| f.to_str().unwrap().into()).collect();
        let (id, by, input) = (task.id().0, misan_database::random(), json!({ "command": command }).to_string());
        let sql = "INSERT INTO goal_calls(task, by, session, tool, input, output, ran, folders) VALUES($1, $2, 's1', 'Bash', $3, $4, TRUE, $5) RETURNING id";
        self.db().work(|w| Ok::<_, Error>(w.rows(sql, &[&id, &by, &input, &output, &folders])?[0].get(0))).unwrap()
    }

    pub fn db(&self) -> Database {
        Database::open(self.place.clone()).unwrap()
    }

    pub fn sql(&self, sql: &str) {
        self.db().work(|w| w.run(sql, &[])).unwrap();
    }

    /// Everything in all tables.
    pub fn tables(&self) -> Vec<String> {
        let all = "SELECT relname::text FROM pg_class WHERE relnamespace = 'misan'::regnamespace AND relkind = 'r' ORDER BY relname";
        let whole = |t: &String| ask(&self.place, &format!("SELECT '{t} ' || coalesce(json_agg(t ORDER BY t::text), '[]')::text FROM misan.{t} t")).remove(0);
        ask(&self.place, all).iter().map(whole).collect()
    }

    /// As the user does it by hand.
    pub fn allow_changes(&self, text: &str) {
        std::fs::create_dir_all(self.home().join("bridge")).unwrap();
        std::fs::write(self.home().join("bridge/settings.json"), text).unwrap();
    }

    pub fn record(&self) -> String {
        let all = std::fs::read_dir(self.home().join("record")).into_iter().flatten();
        all.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect()
    }

    pub fn client(&self, whom: &str) -> Client {
        Client::new(&self.home(), whom)
    }
}

pub fn bridge(home: &Path, whom: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan-bridge"));
    c.arg("--home").arg(home).args(["--for", whom]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

pub struct Client {
    pub child: Child,
    pub input: Option<ChildStdin>,
    lines: Receiver<String>,
    id: i64,
    /// All that it ever got.
    pub got: String,
}

impl Client {
    pub fn new(home: &Path, whom: &str) -> Client {
        Client::of(bridge(home, whom))
    }

    pub fn of(mut command: Command) -> Client {
        let mut child = command.spawn().unwrap();
        let (tell, lines) = channel();
        let out = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || out.lines().map_while(Result::ok).try_for_each(|l| tell.send(l)));
        // What it says there is for the user, and nothing of others may be in it either.
        let mut errors = child.stderr.take().unwrap();
        std::thread::spawn(move || std::io::copy(&mut errors, &mut std::io::stderr()));
        Client { input: child.stdin.take(), child, lines, id: 0, got: String::new() }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        let input = self.input.as_mut().unwrap();
        input.write_all(bytes).and_then(|()| input.write_all(b"\n")).and_then(|()| input.flush()).unwrap();
    }

    /// The next line that it writes.
    pub fn hear(&mut self) -> Value {
        let line = self.lines.recv_timeout(LONG).expect("no answer");
        self.got += &line;
        self.got.push('\n');
        serde_json::from_str(&line).expect("a line that is no JSON")
    }

    /// Nothing comes for a while.
    pub fn is_quiet(&mut self) -> bool {
        matches!(self.lines.recv_timeout(Duration::from_millis(300)), Err(RecvTimeoutError::Timeout))
    }

    pub fn asks(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string().as_bytes());
        let answer = self.hear();
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    /// The text of a tool, and whether it is an error.
    pub fn call(&mut self, tool: &str, input: Value) -> (String, bool) {
        let answer = self.asks("tools/call", json!({"name": tool, "arguments": input}));
        let result = &answer["result"];
        (result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{answer}")).into(), result["isError"] == true)
    }

    pub fn reads(&mut self, tool: &str, input: Value) -> String {
        let (text, is_error) = self.call(tool, input);
        assert!(!is_error, "{text}");
        text
    }

    pub fn fails(&mut self, tool: &str, input: Value) -> String {
        let (text, is_error) = self.call(tool, input);
        assert!(is_error, "{text}");
        text
    }

    /// Whether the bridge ends within this time.
    pub fn ends(&mut self, most: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < most {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.input.take());
        if !self.ends(LONG) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Of the server in this home, if it runs.
pub fn server(home: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(home.join("sessions-database/data/postmaster.pid")).ok()?;
    text.lines().next()?.trim().parse().ok().filter(|p| runs(*p))
}

/// Whether there is a process with this number that has not ended.
pub fn runs(pid: u32) -> bool {
    if cfg!(windows) {
        let done = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
        return String::from_utf8_lossy(&done.stdout).contains(&pid.to_string());
    }
    let done = Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
    let state = String::from_utf8_lossy(&done.stdout).trim().to_string();
    !state.is_empty() && !state.starts_with('Z')
}
