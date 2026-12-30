//! What an attack on the line for containers found, with a real service, and what held in it.
//! More of them, which need private parts, are in the module `attack_line` at the end of `src/engine.rs`.
#![cfg(unix)]

use misan_harness::settings::Settings;
use misan_plugin_containers::{Containers, Limits, TOOLS};
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const IMAGE: &str = "alpine:3";

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn ours(own: &Path) -> Vec<String> {
    docker(&["ps", "-a", "-q", "--filter", &format!("label=misan.place={}", own.display())]).lines().map(String::from).collect()
}

fn none_left(own: &Path) {
    let start = Instant::now();
    while !ours(own).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(60), "left: {:?}", ours(own));
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn count(own: &Path, of: &str) -> usize {
    std::fs::read_dir(own.join(of)).unwrap().count()
}

fn kit(containers: &Containers, at: &Path, limits: Limits) -> Kit {
    let (room, at) = (containers.room("attack", false).limits(limits), at.to_path_buf());
    std::fs::create_dir_all(&at).unwrap();
    Kit::with(move || Arc::new(room.clone()), move |mut c| {
        c.settings = Settings::new(&at).unwrap();
        c.tools = Some(TOOLS.iter().map(|t| t.to_string()).collect());
        c
    })
}

/// Runs the first command, and while its container is idle afterwards, measures what that holds: the note of it, and what the service counts
/// without what can be given back, in MB. The second command of the session waits outside for that, since another one holds the folder.
async fn idle(limits: Limits, prepare: impl Fn(&Path), command: &str) -> (u64, u64, String) {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let (own, task) = (dir.join("own"), dir.join("task"));
    let containers = Containers::find_in(&own, IMAGE).await.unwrap();
    none_left(&own);
    std::fs::create_dir_all(&task).unwrap();
    prepare(&task);
    let k = kit(&containers, &task, limits);
    // Keeps the second command waiting while the first one's container is idle.
    let blocker = own.join("busy").join(format!("{}.0", std::fs::read_dir(own.join("programs")).unwrap().next().unwrap().unwrap().file_name().to_str().unwrap()));
    let command = format!("{command}; echo said $?; touch done");
    let run = k.run([calls(&[("ContainerRun", json!({"command": command, "seconds": 300}))]), calls(&[("ContainerRun", json!({"command": "true"}))])], []);
    let look = async {
        while !task.join("done").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::write(&blocker, json!({"folder": task, "memory_mb": 1, "processors": 0.1}).to_string()).unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        let noted = std::fs::read_dir(own.join("live")).unwrap().map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().parse::<u64>().unwrap()).sum();
        let id = &ours(&own)[0];
        let ps = docker(&["top", id, "-o", "pid,args"]);
        let at = "/sys/fs/cgroup/memory";
        let said = docker(&["exec", id, "sh", "-c", &format!("cat {at}/memory.usage_in_bytes; grep -E '^total_(in)?active_file' {at}/memory.stat; df -m /tmp /dev/shm")]);
        let used: u64 = said.lines().next().unwrap().parse().unwrap();
        let back: u64 = said.lines().filter(|l| l.contains("active_file")).map(|l| l.rsplit(' ').next().unwrap().parse::<u64>().unwrap()).sum();
        std::fs::remove_file(&blocker).unwrap();
        (noted, (used - back) >> 20, format!("{ps}\n{said}"))
    };
    let (run, got) = tokio::join!(run, look);
    println!("the command said: {}", run.results[0].text);
    println!("noted {} MB, holds {} MB\n{}", got.0, got.1, got.2);
    drop(k);
    none_left(&own);
    got
}

fn small() -> Limits {
    Limits { memory_mb: 1024, temporary_mb: 16, ..Limits::default() }
}

/// Docker gives each container 64 MB there, also a read-only one.
#[tokio::test]
async fn an_idle_container_holds_no_more_than_noted_by_dev_shm() {
    let (noted, holds, _) = idle(small(), |_| (), "dd if=/dev/zero of=/dev/shm/x bs=1M count=64").await;
    assert!(holds <= noted + 10, "noted {noted} MB, holds {holds} MB");
}

/// Empty files take nothing of the size of `/tmp`, but memory of the system.
#[tokio::test]
async fn an_idle_container_holds_no_more_than_noted_by_empty_files() {
    let (noted, holds, _) = idle(small(), |_| (), "mkdir /tmp/d; (cd /tmp/d; seq 1 300000 | xargs touch)").await;
    assert!(holds <= noted + 10, "noted {noted} MB, holds {holds} MB");
}

/// Shared memory of System V stays without any process.
#[tokio::test]
async fn an_idle_container_holds_no_more_than_noted_by_shared_memory() {
    let program = |at: &Path| {
        let c = "#include <sys/shm.h>\n#include <string.h>\nint main(){int i=shmget(IPC_PRIVATE,700<<20,0600);if(i<0)return 1;char*p=shmat(i,0,0);if(p==(void*)-1)return 2;memset(p,1,700<<20);return 0;}";
        std::fs::write(at.join("a.c"), c).unwrap();
        assert!(Command::new("gcc").args(["-static", "-o", "a", "a.c"]).current_dir(at).status().unwrap().success());
    };
    let (noted, holds, _) = idle(small(), program, "./a").await;
    assert!(holds <= noted + 10, "noted {noted} MB, holds {holds} MB");
}

/// For Docker a 0 is no limit.
#[tokio::test]
async fn a_limit_of_nothing_for_tmp_is_a_limit() {
    let (noted, holds, _) = idle(Limits { temporary_mb: 0, ..small() }, |_| (), "dd if=/dev/zero of=/tmp/x bs=1M count=300").await;
    assert!(holds <= noted + 10, "noted {noted} MB, holds {holds} MB");
}

/// Two sessions, each with a program that wants all the memory there is. Each has its own limit.
#[tokio::test]
async fn holds_two_hogs_end_alone() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let own = dir.join("own");
    let containers = Containers::find_in(&own, IMAGE).await.unwrap();
    let l = || Limits { memory_mb: 300, ..Limits::default() };
    let kits = [kit(&containers, &dir.join("a"), l()), kit(&containers, &dir.join("b"), l())];
    let hog = || calls(&[("ContainerRun", json!({"command": "echo begins; tail -c 2000000000 /dev/zero | wc -c; echo $?", "seconds": 60}))]);
    let (a, b) = tokio::join!(kits[0].run([hog()], []), kits[1].run([hog()], []));
    println!("{}\n{}", a.results[0].text, b.results[0].text);
    drop(kits);
    none_left(&own);
}

/// Calls that are dropped at any moment, in folders that hold each other, by two programs. None runs beside another one, and nothing is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn holds_dropped_at_any_moment() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let (own, log) = (dir.join("own"), dir.join("t/a/b/log"));
    std::fs::create_dir_all(dir.join("t/a/b")).unwrap();
    let all = [Containers::find_in(&own, IMAGE).await.unwrap(), Containers::find_in(&own, IMAGE).await.unwrap()];
    let one = async |i: usize| {
        let (at, to) = [("t", "a/b/log"), ("t/a", "b/log"), ("t/a/b", "log")][i % 3];
        for n in 0..6 {
            let k = kit(&all[i % 2], &dir.join(at), Limits { memory_mb: 200, ..Limits::default() });
            let command = format!("for j in 1 2 3 4 5 6 7 8; do echo {i}-{n} >> {to}; sleep 0.05; done");
            let call = || calls(&[("ContainerRun", json!({"command": command}))]);
            let ms = 150 + ((i * 7919 + n * 104_729) % 2_800) as u64;
            let _ = tokio::time::timeout(Duration::from_millis(ms), k.run([call()], [])).await;
        }
    };
    tokio::join!(one(0), one(1), one(2), one(3));
    let start = Instant::now();
    while ["busy", "live", "begun"].iter().any(|f| count(&own, f) > 0) || !ours(&own).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(90), "{:?} {:?}", ["busy", "live", "begun"].map(|f| count(&own, f)), ours(&own));
        std::thread::sleep(Duration::from_millis(100));
    }
    let text = std::fs::read_to_string(log).unwrap();
    let mut blocks: Vec<&str> = text.lines().collect();
    blocks.dedup();
    let mut once = blocks.clone();
    once.sort();
    once.dedup();
    println!("{} commands got to run, notes gone after {:?}", once.len(), start.elapsed());
    assert_eq!(once.len(), blocks.len(), "two ran at once: {blocks:?}");
}

/// Programs that are killed at any moment. The next one finds nothing left, and gets the folder.
#[tokio::test]
async fn holds_killed_at_any_moment() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let own = dir.join("own");
    std::fs::create_dir_all(dir.join("task")).unwrap();
    for i in 0..24u64 {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "helper_that_is_killed", "--ignored"]).env("MISAN_ATTACK", &dir).stdout(std::process::Stdio::null());
        let mut c = c.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(400 + i * 90));
        c.kill().unwrap();
        c.wait().unwrap();
    }
    let containers = Containers::find_in(&own, IMAGE).await.unwrap();
    none_left(&own);
    let k = kit(&containers, &dir.join("task"), Limits::default());
    let start = Instant::now();
    let run = k.run([calls(&[("ContainerRun", json!({"command": "echo fine"}))])], []).await;
    assert!(run.results[0].text.contains("fine") && start.elapsed() < Duration::from_secs(20), "{:?}", run.results[0].text);
    drop((run, k));
    none_left(&own);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(["programs", "busy", "live", "begun"].map(|f| count(&own, f)), [1, 0, 0, 0]);
    println!("got as far as running: {}", std::fs::read_to_string(dir.join("task/log")).unwrap_or_default().lines().count());
}

/// Not a test. Another one starts and kills this.
#[tokio::test]
#[ignore = "a part of another test"]
async fn helper_that_is_killed() {
    let Some(dir) = std::env::var_os("MISAN_ATTACK").map(PathBuf::from) else { return };
    let containers = Containers::find_in(&dir.join("own"), IMAGE).await.unwrap();
    let k = kit(&containers, &dir.join("task"), Limits::default());
    let call = || calls(&[("ContainerRun", json!({"command": "echo x >> log; sleep 0.2"}))]);
    k.run([call(), call(), call(), call(), call(), call(), call()], []).await;
}
