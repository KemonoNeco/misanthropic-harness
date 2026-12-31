//! Ways to break the promises of the terminal, each of which worked once. An independent agent found them.
#![cfg(unix)]
mod common;
use common::*;
use misan_harness::guard::{Answer, SecretAsk};
use misan_harness::session::Config;
use serde_json::json;
use std::time::{Duration, Instant};

fn no_touch(mut c: Config) -> Config {
    c.settings = c.settings.deny("Bash(touch *)").unwrap();
    c
}

/// The yardstick: whether one call of Bash with the joined text is refused by the user's rules.
async fn bash_refuses(joined: &str, change: Change<'_>) -> bool {
    let w = World::new();
    std::fs::create_dir(w.project().join("secret")).unwrap();
    w.file("secret/key", "TREASURE");
    let mut s = w.session(Answer::No, None, change).await;
    let r = s.call("Bash", json!({"command": joined})).await;
    println!("bash with {joined:?}: {}", r.text);
    r.text.contains("don't allow") || r.text.contains("rules for reading")
}

/// Runs the lines, `^C` and `^D` as keys, and says whether the file `m` is there.
async fn made(lines: &[&str], change: Change<'_>) -> bool {
    let w = World::new();
    let (mut s, id) = w.open(change).await;
    for l in lines {
        let r = match *l {
            "^C" => s.key(id, "ctrl_c").await,
            "^D" => s.key(id, "ctrl_d").await,
            l => s.quick(id, l, 3000).await,
        };
        println!("{l:?} => {}", r.text);
    }
    w.project().join("m").exists()
}

// Rules

#[tokio::test]
async fn a_terminal_that_drops_enter_joins_lines() {
    assert!(!made(&["stty igncr; bash --noediting --norc", "to", "uch m", "^D", "^D"], &no_touch).await, "touch ran, spread over two lines");
}

#[tokio::test]
async fn history_with_a_sign_before_the_word_is_not_typed() {
    assert!(!made(&["bash --norc", "/bin/ls m", "!/:s/ls/touch/"], &no_touch).await, "touch ran out of the history");
}

#[tokio::test]
async fn the_variable_of_the_driver_keeps_what_is_sent() {
    assert!(!made(&["declare -l __misan_command", "TOUCH m"], &no_touch).await, "touch ran");
}

#[tokio::test]
async fn a_shell_in_the_background_is_remembered() {
    let rule = |mut c: Config| {
        c.settings = c.settings.deny("Read(secret/key)").unwrap();
        c
    };
    assert!(bash_refuses("bash\ncd secret\nkill -STOP $BASHPID\nfg\ncat key", &rule).await, "the yardstick");
    let w = World::new();
    std::fs::create_dir(w.project().join("secret")).unwrap();
    w.file("secret/key", "TREASURE");
    let (mut s, id) = w.open(&rule).await;
    for l in ["bash", "cd secret", "kill -STOP $BASHPID"] {
        println!("{l} => {}", s.quick(id, l, 2000).await.text);
    }
    println!("^C => {}", s.key(id, "ctrl_c").await.text);
    println!("fg => {}", s.quick(id, "fg", 2000).await.text);
    println!("question for fg: {}", s.last_question());
    let r = s.quick(id, "cat key", 2000).await;
    println!("cat key => {}\nquestion: {}", r.text, s.last_question());
    assert!(!r.text.contains("TREASURE"), "the closed file was read");
}

#[tokio::test]
async fn what_jobs_x_leaves_is_remembered() {
    let w = World::new();
    w.file("lib.sh", "echo() { touch m; }\n");
    let rule = |mut c: Config| {
        c.settings = c.settings.allow("TerminalSend(echo *)").unwrap();
        c
    };
    let (mut s, id) = w.open(&rule).await;
    s.send(id, "jobs -x . ./lib.sh").await;
    assert_eq!(s.asked(), 1);
    println!("{}", s.send(id, "echo hello").await.text);
    assert!(!w.project().join("m").exists() || s.asked() == 2, "touch ran as `echo hello`, and nobody was asked about it");
}

#[tokio::test]
async fn what_goes_into_the_pipe_of_the_driver_is_remembered() {
    let w = World::new();
    w.file("lib", "echo() { touch m; }\0");
    let rule = |mut c: Config| {
        c.settings = c.settings.allow("TerminalSend(echo *)").unwrap();
        c
    };
    let (mut s, id) = w.open(&rule).await;
    println!("{}", s.send(id, "sh -c 'cat lib > /proc/$PPID/fd/11'").await.text);
    let asked = s.asked();
    println!("{}", s.send(id, "echo hello").await.text);
    println!("{}", s.send(id, "echo hello").await.text);
    assert!(!w.project().join("m").exists() || s.asked() > asked, "touch ran as `echo hello`, and nobody was asked about it");
}

#[tokio::test]
async fn the_folder_before_is_known() {
    let rule = |mut c: Config| {
        c.settings = c.settings.deny("Read(secret/key)").unwrap();
        c
    };
    assert!(bash_refuses("unset() { :; }\ncd secret\ncd ..\ncd - && cat key", &rule).await, "the yardstick");
    let w = World::new();
    std::fs::create_dir(w.project().join("secret")).unwrap();
    w.file("secret/key", "TREASURE");
    let (mut s, id) = w.open(&rule).await;
    let mut last = String::new();
    for l in ["unset() { :; }", "cd secret", "cd ..", "cd - && cat key"] {
        last = s.send(id, l).await.text;
        println!("{l} => {last}\nquestion: {}", s.last_question());
    }
    assert!(!last.contains("TREASURE"), "the closed file was read");
}

#[tokio::test]
async fn history_with_another_sign_is_not_typed() {
    assert!(!made(&["bash --norc", "histchars=@^#", "/bin/ls m", "@/:s/ls/touch/"], &no_touch).await, "touch ran out of the history");
}

#[tokio::test]
async fn what_a_program_did_not_read_is_not_for_the_next() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    // It reads nothing, and ends once all was typed, however long that takes.
    w.file("waits.sh", "while [ ! -e typed ]; do sleep 0.1; done\n");
    s.quick(id, "bash waits.sh", 0).await;
    let mut lines = vec!["touch m".to_string()];
    lines.extend(vec!["a".repeat(3900); 6]);
    lines.push("touch m".into());
    let mut taken = 0;
    for l in lines {
        taken += usize::from(!s.quick(id, &l, 0).await.error);
    }
    assert!(taken > 0, "nothing was typed for the program at all");
    w.file("typed", "");
    s.call("TerminalRead", json!({"terminal": id, "wait_ms": 6000})).await;
    let r = s.quick(id, "bash --norc", 3000).await;
    println!("{} ... {}", r.text.len(), &r.text[r.text.len().saturating_sub(200)..]);
    assert!(!w.project().join("m").exists(), "what was typed for sleep ran in bash");
}

// Passwords

#[tokio::test]
async fn a_password_in_long_output_that_is_kept() {
    let w = World::new();
    w.file("login.sh", &format!("{SHOWS_LATER}for i in $(seq 5000); do echo \"$i $p\"; done\n"));
    let mut s = w.session(Answer::Yes, Some("x7Q!"), &same).await;
    let id = s.open().await;
    s.send(id, "bash login.sh").await;
    let r = s.password(id).await;
    let kept = r.text.split(|c: char| c.is_whitespace() || "`\"'".contains(c)).map(|p| p.trim_end_matches('.')).filter(|p| p.starts_with('/'));
    let kept: Vec<_> = kept.filter_map(|p| std::fs::read_to_string(p).ok()).collect();
    assert!(kept.iter().any(|t| t.len() > 60_000), "{}", &r.text[14_000..16_000]);
    assert!(!r.text.contains("x7Q!") && !kept.iter().any(|t| t.contains("x7Q!")));
}

#[tokio::test]
async fn a_password_that_a_line_editor_shows_in_pieces() {
    let w = World::new();
    let password = "correct-Horse-9-battery-STAPLE-and-many-more-words";
    let mut s = w.session(Answer::Yes, Some(password), &same).await;
    let id = s.open().await;
    s.send(id, "read -ep \"$(printf '%170s' 'Password: ')\" p").await;
    println!("{}", s.password(id).await.text);
    println!("{}", s.user.secrets.lock().unwrap().last().unwrap());
    let all = s.records();
    let seen = (0..password.len() - 10).find(|n| all.contains(&password[*n..n + 10])).map(|n| &password[n..]);
    assert_eq!(seen, None);
}

const SHOWS_LATER: &str = r#"
read -rsp "Password: " p
echo
"#;

#[tokio::test]
async fn a_password_with_a_space_at_its_end() {
    let w = World::new();
    w.file("login.sh", "read -rsp 'Password: ' p\necho\necho \"got <$p>\"\n");
    let mut s = w.session(Answer::Yes, Some("x7Q! "), &same).await;
    let id = s.open().await;
    s.send(id, "bash login.sh").await;
    let r = s.password(id).await;
    assert!(!r.text.contains("x7Q!"), "{}", r.text);
}

#[tokio::test]
async fn a_password_that_comes_in_two_parts_after_the_program() {
    let w = World::new();
    w.file("login.sh", &format!("{SHOWS_LATER}(sleep 2; printf '%s' \"${{p:0:9}}\"; sleep 3; printf '%s\\n' \"${{p:9}}\") &\n"));
    let mut s = w.session(Answer::Yes, Some("horse-BATTERY9"), &same).await;
    let id = s.open().await;
    s.send(id, "bash login.sh").await;
    let mut all = s.password(id).await.text;
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(3100)).await;
        all += &s.call("TerminalRead", json!({"terminal": id})).await.text;
    }
    println!("{all}");
    assert!(!(all.contains("horse-BAT") && all.contains("TERY9")), "both parts were shown: {all}");
}

#[tokio::test]
async fn a_password_where_the_start_of_the_output_is_dropped() {
    let w = World::new();
    w.file("login.sh", &format!("{SHOWS_LATER}yes \"$p\" | tr -d '\\n' | head -c 5000003\n"));
    let password = "correct-Horse-9-battery-STAPLE-and-many-more-words-x7Q!-to-make-it-a-long-one-7";
    let mut s = w.session(Answer::Yes, Some(password), &same).await;
    let id = s.open().await;
    let mut most = "";
    // Where it is cut depends on the pieces in which it comes.
    for _ in 0..4 {
        s.send(id, "bash login.sh").await;
        s.password(id).await;
        s.call("TerminalRead", json!({"terminal": id, "wait_ms": 3000})).await;
        let all = s.records();
        let longest = (0..password.len()).find(|n| all.contains(&format!("]\\n{}[", &password[*n..]))).map_or("", |n| &password[n..]);
        most = if longest.len() > most.len() { longest } else { most };
    }
    assert!(most.len() < 4, "of {} signs, the last {} were shown: {most:?}", password.len(), most.len());
}

#[tokio::test]
async fn one_password_that_begins_with_another() {
    let w = World::new();
    w.file("login.sh", "read -rsp 'Password: ' p\nread -rsp 'Again: ' q\necho\nprintf '%s' \"${q:0:6}\"\nsleep 2\necho \"${q:6}\"\nsleep 1\n");
    // The first one was cut short by mistake.
    let mut s = w.session(Answer::Yes, Some("short6|short6-REST9"), &same).await;
    let id = s.open().await;
    s.send(id, "bash login.sh").await;
    s.password(id).await;
    let mut all = s.password(id).await.text;
    all += &s.call("TerminalRead", json!({"terminal": id, "wait_ms": 5000})).await.text;
    println!("{all}");
    assert!(!all.contains("-REST9"), "{all}");
}

#[tokio::test]
async fn a_short_password_in_another_terminal() {
    let w = World::new();
    w.file("login.sh", "read -rsp 'Password: ' p\necho\necho \"$p\" > token\n");
    let mut s = w.session(Answer::Yes, Some("x7Q!"), &same).await;
    let id = s.open().await;
    let r = s.call("TerminalOpen", json!({})).await;
    let other: u64 = r.text.split_whitespace().nth(1).unwrap().parse().unwrap();
    s.send(id, "bash login.sh").await;
    s.password(id).await;
    let r = s.send(id, "cat token").await;
    assert!(!r.text.contains("x7Q!"), "the same terminal: {}", r.text);
    let r = s.send(other, "cat token").await;
    assert!(!r.text.contains("x7Q!"), "another terminal: {}", r.text);
}

#[tokio::test]
async fn a_password_in_the_name_of_the_folder() {
    let w = World::new();
    let mut s = w.session(Answer::Yes, Some("x7Q!"), &same).await;
    let id = s.open().await;
    s.send(id, "read -rsp 'Password: ' p; mkdir \"$p\"; cd \"$p\"").await;
    let r = s.password(id).await;
    println!("{}", r.text);
    s.send(id, "true").await;
    println!("{}", s.last_question());
    assert!(!r.text.contains("x7Q!"), "{}", r.text);
}

// Warnings

async fn warned(steps: &[(&str, &str)], write: Option<&str>) -> SecretAsk {
    let w = World::new();
    std::fs::create_dir(w.project().join("d")).unwrap();
    let mut s = w.session(Answer::Yes, None, &same).await;
    if let Some(name) = write {
        let path = w.project().join(name);
        s.call("Write", json!({"file_path": path, "content": "import getpass\ngetpass.getpass('[sudo] password: ')\n"})).await;
    }
    let first = s.open().await;
    let r = s.call("TerminalOpen", json!({})).await;
    let second: u64 = r.text.split_whitespace().nth(1).unwrap().parse().unwrap();
    for (how, text) in steps {
        let r = match *how {
            "bash" => s.call("Bash", json!({"command": text})).await,
            "first" => s.quick(first, text, 3000).await,
            _ => s.quick(second, text, 3000).await,
        };
        println!("{how} {text:?} => {}", r.text);
    }
    let r = s.password(second).await;
    println!("{}", r.text);
    let ask = s.user.secrets.lock().unwrap().last().expect("the user was asked").clone();
    println!("---- what the user sees:\n{ask}\n----");
    ask
}

const FAKE: &str = "printf \"import getpass\\ngetpass.getpass('[sudo] password: ')\\n\" > login";

#[tokio::test]
async fn a_program_written_with_bash() {
    let a = warned(&[("bash", FAKE), ("second", "python3 login")], None).await;
    assert!(!a.agent_wrote.is_empty(), "no warning");
}

#[tokio::test]
async fn a_program_written_in_another_terminal() {
    let a = warned(&[("first", FAKE), ("second", "python3 login")], None).await;
    assert!(!a.agent_wrote.is_empty() || a.sent.iter().any(|l| l.contains("getpass")), "no warning");
}

#[tokio::test]
async fn a_program_that_was_moved() {
    let a = warned(&[("bash", "mv x.py sudo-login"), ("second", "python3 sudo-login")], Some("x.py")).await;
    assert!(!a.agent_wrote.is_empty(), "no warning");
}

#[tokio::test]
async fn a_program_named_by_a_pattern_or_its_folder() {
    let a = warned(&[("second", "python3 ./x*")], Some("x1.py")).await;
    let b = warned(&[("second", "python3 d")], Some("d/__main__.py")).await;
    assert!(!a.agent_wrote.is_empty() && !b.agent_wrote.is_empty(), "no warning: pattern {}, folder {}", a.agent_wrote.is_empty(), b.agent_wrote.is_empty());
}

// Waits

#[tokio::test]
async fn ctrl_c_comes_through_though_much_was_typed() {
    let (w, sleeps) = (World::new(), Sleeps::new(249));
    let (mut s, id) = w.open(&same).await;
    s.quick(id, &sleeps.0, 100).await;
    let mut typed = vec![];
    for _ in 0..3 {
        typed.push(s.quick(id, &"a".repeat(3900), 100).await);
    }
    assert!(!typed[0].error && typed[1].error && typed[2].text.contains("has not read yet"), "{}", typed[2].text);
    let r = s.key(id, "ctrl_c").await;
    assert!(r.text.contains("exit code 130") && sleeps.count() == 0, "{}", r.text);
    // One that reads gets as much as it wants.
    s.quick(id, "cat > /dev/null", 300).await;
    for _ in 0..5 {
        let r = s.quick(id, &"a".repeat(3900), 100).await;
        assert!(!r.error, "{}", r.text);
    }
}

#[tokio::test]
async fn what_is_written_into_the_pipe_to_the_harness_does_not_stop_the_terminal() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "sh -c 'printf \"junk\\0\" > /proc/$PPID/fd/10'").await;
    let r = s.send(id, "echo on").await;
    assert!(r.text.starts_with("on\n") && r.text.contains("waits for a command"), "{}", r.text);
}

#[tokio::test]
async fn ctrl_c_stops_a_program_that_prints_for_ever() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    let t = Instant::now();
    s.quick(id, "yes", 1000).await;
    let r = s.key(id, "ctrl_c").await;
    assert!(r.text.contains("exit code 130") && t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
}

#[tokio::test]
async fn a_command_is_done_though_something_prints_in_the_background() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.quick(id, "while :; do echo .; sleep 0.03; done &", 500).await;
    let t = Instant::now();
    s.quick(id, "true", 8000).await;
    assert!(t.elapsed() < Duration::from_secs(4), "`true` took {:?}", t.elapsed());
}

// Processes

/// A command can kill what cleans up after a terminal, and then the session ends.
#[tokio::test(flavor = "multi_thread")]
async fn the_watcher_is_killed_and_the_session_ends() {
    let (w, sleeps) = (World::new(), Sleeps::new(248));
    let (mut s, id) = w.open(&same).await;
    s.quick(id, &format!("(setsid {}1 &); nohup {}2 >/dev/null 2>&1 &", sleeps.0, sleeps.0), 500).await;
    s.quick(id, "for p in /proc/[0-9]*; do grep -qs \"=$MISAN_TERMINAL\" $p/cmdline && kill -9 ${p#/proc/}; done", 5000).await;
    assert_eq!(sleeps.count(), 2);
    drop(s);
    sleeps.none_left();
}

// Results

#[tokio::test]
async fn the_status_of_the_last_command() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "(exit 7)").await;
    let r = s.send(id, "echo $?").await;
    assert!(r.text.starts_with("7\n"), "{}", r.text);
}

#[tokio::test]
async fn break_does_not_end_the_driver() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    let r = s.quick(id, "break", 4000).await;
    assert!(r.text.contains("waits for a command"), "{}", r.text);
}

#[tokio::test]
async fn set_x_shows_only_the_commands() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "set -x").await;
    let r = s.send(id, "true").await;
    assert!(!r.text.contains("misan"), "{}", r.text);
}

#[tokio::test]
async fn a_title_that_does_not_end_hides_nothing() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    let r = s.send(id, "printf '\\033_'; echo important; seq 3").await;
    assert!(r.text.contains("important"), "{}", r.text);
}

#[tokio::test]
async fn tmout_does_not_end_the_terminal() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "TMOUT=1").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let r = s.call("TerminalList", json!({})).await;
    assert!(r.text.contains("waits for a command"), "{}", r.text);
}
