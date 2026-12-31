//! The window with a real session. Only the model follows a script.

use super::*;
use crossterm::event::{Event as Input, KeyCode, KeyEvent, KeyModifiers};
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Pick, Question};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Stop, ToolCall};
use misan_harness::retry::Retries;
use misan_harness::settings::Settings;
use ratatui::backend::TestBackend;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[allow(clippy::large_enum_variant)]
enum Does {
    Gives(Reply),
    Fails(ErrorKind),
    /// Says this and then nothing more.
    Hangs(&'static str),
}

struct Script {
    does: Mutex<VecDeque<Does>>,
    sent: Mutex<Vec<Vec<Message>>>,
}

impl Model for Script {
    fn name(&self) -> &str {
        "scripted"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.sent.lock().unwrap().push(r.messages.to_vec());
        let next = self.does.lock().unwrap().pop_front().unwrap_or(Does::Gives(says("done")));
        Box::pin(async move {
            match next {
                Does::Gives(r) => {
                    heard(&r.text);
                    Ok(r)
                }
                Does::Fails(kind) => Err(ModelError::new(kind, "no luck")),
                Does::Hangs(text) => {
                    heard(text);
                    std::future::pending().await
                }
            }
        })
    }
}

struct Never;

impl Approver for Never {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        panic!("the window should have taken its place")
    }
}

fn says(text: &str) -> Reply {
    Reply { text: text.into(), ..Reply::default() }
}

fn calls(text: &str, tool: &str, input: Value) -> Does {
    let call = ToolCall { id: "1".into(), name: tool.into(), input };
    Does::Gives(Reply { text: text.into(), calls: vec![call], stop: Stop::Tools, ..Reply::default() })
}

struct Desk {
    dir: tempfile::TempDir,
    model: Arc<Script>,
    app: App,
    news: UnboundedReceiver<News>,
    screen: Terminal<TestBackend>,
}

fn config(does: Vec<Does>) -> (tempfile::TempDir, Arc<Script>, Config) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("project")).unwrap();
    let model = Arc::new(Script { does: Mutex::new(does.into()), sent: Mutex::default() });
    let settings = Settings::new(&dir.path().join("project")).unwrap();
    let mut config = Config::new(model.clone(), settings, Arc::new(Never));
    config.skills.clear();
    config.options.retries = Retries::none();
    (dir, model, config)
}

impl Desk {
    async fn new(does: Vec<Does>) -> Desk {
        Desk::with(does, |_| None).await
    }

    async fn with(does: Vec<Does>, program: impl FnOnce(&mut Config) -> Option<Arc<dyn Program>>) -> Desk {
        let (dir, model, mut config) = config(does);
        let program = program(&mut config);
        let (side, news) = link::connect(&mut config, program);
        let agent = session::start(config).await.unwrap();
        let (wishes, wished) = unbounded_channel();
        let app = App::new(&agent, side.clone(), wishes);
        tokio::spawn(link::work(agent, wished, side));
        Desk { dir, model, app, news, screen: Terminal::new(TestBackend::new(80, 30)).unwrap() }
    }

    fn look(&mut self) -> String {
        self.app.tidy();
        self.screen.draw(|f| self.app.draw(f)).unwrap();
        let buffer = self.screen.backend().buffer();
        let row = |y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>().trim_end().to_string();
        (0..buffer.area.height).map(row).collect::<Vec<_>>().join("\n")
    }

    /// Goes on until the window shows this.
    async fn until(&mut self, text: &str) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let seen = self.look();
            if seen.contains(text) {
                return seen;
            }
            assert!(Instant::now() < end, "there is no {text:?} in\n{seen}");
            if let Ok(Some(n)) = tokio::time::timeout(Duration::from_millis(50), self.news.recv()).await {
                self.app.hear(n);
            }
        }
    }

    fn key(&mut self, code: KeyCode, with: KeyModifiers) {
        self.app.press(key(code, with), Instant::now());
    }

    fn types(&mut self, text: &str) {
        text.chars().for_each(|c| self.key(KeyCode::Char(c), KeyModifiers::NONE));
    }

    fn says(&mut self, text: &str) {
        self.types(text);
        self.key(KeyCode::Enter, KeyModifiers::NONE);
    }

    /// Waits until a question takes keys.
    async fn quiet(&mut self) {
        tokio::time::sleep(Duration::from_millis(550)).await;
        self.look();
    }

    fn there(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }
}

fn key(code: KeyCode, with: KeyModifiers) -> Pressed {
    Pressed { event: Input::Key(KeyEvent::new(code, with)), pasted: false }
}

/// A call outside of the project, which always needs a yes.
fn writes_outside(dir: &str) -> Does {
    calls("I will write.", "Write", json!({"file_path": format!("../{dir}"), "content": "x"}))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_with_a_call_is_shown_in_order() {
    let read = calls("Let me look.", "Glob", json!({"pattern": "*.txt"}));
    let mut d = Desk::new(vec![read, Does::Gives(says("# Result\nThere are none."))]).await;
    d.says("Which files are there?");
    let seen = d.until("There are none.").await;
    let at = |t: &str| seen.find(t).unwrap_or_else(|| panic!("there is no {t:?} in\n{seen}"));
    assert!(at("› Which files") < at("Let me look.") && at("Let me look.") < at("● Glob *.txt") && at("● Glob") < at("# Result"));
    d.until("Ready").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_yes_runs_the_call_and_a_no_does_not() {
    for (answer, runs) in [('y', true), ('n', false)] {
        let mut d = Desk::new(vec![writes_outside("out.txt")]).await;
        d.says("go");
        let seen = d.until("Allow this?").await;
        assert!(seen.contains("out.txt") && seen.contains("Waits for your answer"), "{seen}");
        d.quiet().await;
        d.types(&answer.to_string());
        let seen = d.until("done").await;
        assert_eq!(d.there("out.txt"), runs, "{seen}");
        assert_eq!(seen.contains("did not run"), !runs, "{seen}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_meant_for_a_message_answer_no_question() {
    let mut d = Desk::new(vec![writes_outside("out.txt")]).await;
    d.says("go");
    d.until("Allow this?").await;
    d.types("yyyy");
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Still typing, so the wait starts anew.
    d.types("y");
    tokio::time::sleep(Duration::from_millis(300)).await;
    d.types("y");
    assert!(d.look().contains("Allow this?") && !d.there("out.txt"));
}

#[tokio::test(flavor = "multi_thread")]
async fn there_is_no_yes_before_all_of_a_call_was_seen() {
    let long = format!("echo a{}\nrm -rf /tmp/x", "\n".repeat(60));
    let mut d = Desk::new(vec![calls("", "Bash", json!({"command": long}))]).await;
    d.says("go");
    let seen = d.until("more rows. Read to the end").await;
    assert!(!seen.contains("rm -rf"), "{seen}");
    d.quiet().await;
    d.types("y");
    assert!(d.look().contains("Read to the end"));
    for _ in 0..9 {
        d.key(KeyCode::PageDown, KeyModifiers::NONE);
        d.look();
    }
    let seen = d.look();
    assert!(seen.contains("rm -rf /tmp/x") && seen.contains("y: yes"), "{seen}");
    d.types("n");
    d.until("done").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reason_for_a_no_reaches_the_model() {
    let mut d = Desk::new(vec![writes_outside("out.txt")]).await;
    d.says("go");
    d.until("Allow this?").await;
    d.quiet().await;
    d.types("r");
    d.says("yes, but in the project");
    d.until("done").await;
    let sent = d.model.sent.lock().unwrap();
    let Some(Message::Results(r)) = sent[1].iter().find(|m| matches!(m, Message::Results(_))) else { panic!() };
    assert!(r[0].error && r[0].text.contains("yes, but in the project"), "{}", r[0].text);
    assert!(!d.there("out.txt"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_picks_or_answers_in_their_own_words() {
    let options = json!([{"label": "Red"}, {"label": "Blue", "description": "like the sea"}]);
    let ask = json!({"questions": [
        {"question": "Which color?", "options": options},
        {"question": "Which ones?", "options": options, "multi_select": true},
        {"question": "And else?", "options": options},
    ]});
    let mut d = Desk::new(vec![calls("", "AskUserQuestion", ask)]).await;
    d.says("go");
    let seen = d.until("Question 1 of 3").await;
    assert!(seen.contains("Which color?") && seen.contains("like the sea"), "{seen}");
    d.quiet().await;
    d.key(KeyCode::Down, KeyModifiers::NONE);
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    // As from a key that is held down.
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(d.look().contains("Question 2 of 3"));
    d.quiet().await;
    d.types("12");
    assert!(d.look().contains("2. [x] Blue"));
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    d.quiet().await;
    d.types("3");
    d.says("2 greens");
    d.until("done").await;
    let sent = d.model.sent.lock().unwrap();
    let Some(Message::Results(r)) = sent[1].iter().find(|m| matches!(m, Message::Results(_))) else { panic!() };
    for said in ["Answer: Blue", "Answer: Red, Blue", "Answer: 2 greens"] {
        assert!(r[0].text.contains(said), "{}", r[0].text);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_stops_the_turn_and_a_message_steers_it() {
    let mut d = Desk::new(vec![Does::Hangs("I think"), calls("", "Bash", json!({"command": "exit 0"}))]).await;
    d.says("go");
    d.until("I think").await;
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    d.until("Stopped.").await;
    d.says("again");
    // A message during a question waits until the agent can take it.
    d.until("Allow this?").await;
    d.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let seen = d.until("Ready").await;
    assert!(seen.matches("Stopped.").count() == 2 && !seen.contains("Allow this?"), "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_at_a_question_stops_the_turn_and_declines_the_call() {
    // Many times, since the window and the agent work at the same time.
    for _ in 0..20 {
        let call = || calls("", "Bash", json!({"command": "exit 0"}));
        let mut d = Desk::new(vec![call(), call()]).await;
        d.says("go");
        d.until("Allow this?").await;
        d.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let seen = d.until("Ready").await;
        assert!(seen.contains("Stopped.") && seen.contains("did not run"), "{seen}");
        assert_eq!(d.model.sent.lock().unwrap().len(), 1, "no request begins after the stop");
        d.says("again");
        d.until("You declined it before").await;
        let sent = d.model.sent.lock().unwrap();
        let Some(Message::Results(r)) = sent[1].iter().find(|m| matches!(m, Message::Results(_))) else { panic!() };
        assert!(r[0].error && r[0].text.contains("declined this Bash call"), "{}", r[0].text);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_at_a_question_to_pick_from_begins_no_other_request() {
    let ask = json!({"questions": [{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}]});
    for i in 0..20 {
        let mut d = Desk::new(vec![calls("", "AskUserQuestion", ask.clone())]).await;
        d.says("go");
        d.until("Which color?").await;
        match i % 2 {
            0 => d.key(KeyCode::Esc, KeyModifiers::NONE),
            _ => d.key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        }
        let seen = d.until("Ready").await;
        assert!(seen.contains("Stopped."), "{seen}");
        assert_eq!(d.model.sent.lock().unwrap().len(), 1, "no request begins after the stop");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_closes_a_question_that_nobody_has_to_answer_and_the_turn_goes_on() {
    fn ask(d: &mut Desk, may_skip: bool) -> tokio::sync::oneshot::Receiver<Option<Vec<String>>> {
        let options = vec![Pick { label: "No".into(), description: String::new(), preview: None }];
        let (to, answer) = tokio::sync::oneshot::channel();
        d.app.hear(News::Choose(vec![Choice { question: "A rule?".into(), options, by: None, multi_select: false, header: None, may_skip }], to));
        answer
    }
    let mut d = Desk::new(vec![Does::Hangs("I think")]).await;
    d.says("go");
    d.until("I think").await;
    let answer = ask(&mut d, true);
    assert!(d.until("A rule?").await.contains("Esc: skip"));
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(answer.await.is_err(), "no answer");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seen = d.until("I think").await;
    assert!(d.app.busy.is_some() && !seen.contains("A rule?") && !seen.contains("Stopped."), "{seen}");
    // Without that, it still ends the turn.
    let _answer = ask(&mut d, false);
    assert!(d.until("A rule?").await.contains("Esc: stop"));
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    d.until("Stopped.").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_during_work_is_shown_as_waiting_and_then_read() {
    let mut d = Desk::new(vec![Does::Hangs("I think")]).await;
    d.says("go");
    d.until("I think").await;
    d.says("rather this");
    d.until("› rather this  (waits)").await;
    // Stopping hands it over.
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    let seen = d.until("done").await;
    assert!(!seen.contains("(waits)") && seen.contains("› rather this"), "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_an_error_the_user_goes_on_or_takes_the_message_back() {
    let mut d = Desk::new(vec![Does::Fails(ErrorKind::Auth), Does::Fails(ErrorKind::Auth), Does::Gives(says("Here."))]).await;
    d.says("/continue");
    d.until("Nothing was said yet.").await;
    d.says("hello");
    d.until("Auth: no luck").await;
    d.says("/undo");
    d.until("Took the message back.").await;
    assert_eq!(d.app.input.lines(), ["hello"]);
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    // The first error is still there, so its text says nothing about the second.
    while d.model.sent.lock().unwrap().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    d.until("Works").await;
    d.until("Ready").await;
    d.says("/continue");
    let seen = d.until("Here.").await;
    assert_eq!(seen.matches("› hello").count(), 1, "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_text_is_one_message() {
    let mut d = Desk::new(vec![]).await;
    for c in "a\nb".chars() {
        let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
        d.app.press(Pressed { pasted: true, ..key(code, KeyModifiers::NONE) }, Instant::now());
    }
    d.app.press(Pressed { event: Input::Paste("\r\nc".into()), pasted: false }, Instant::now());
    d.key(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT);
    assert_eq!(d.app.input.lines(), ["a", "b", "c@"]);
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    d.until("done").await;
    let sent = d.model.sent.lock().unwrap();
    assert!(sent[0].iter().any(|m| matches!(m, Message::User(t) if t == "a\nb\nc@")));
}

#[tokio::test(flavor = "multi_thread")]
async fn scrolling_stays_where_it_is_until_the_end() {
    let long: String = (0..100).map(|i| format!("row {i}\n")).collect();
    let mut d = Desk::new(vec![Does::Gives(says(&long)), Does::Gives(says("more"))]).await;
    d.says("go");
    d.until("row 99").await;
    d.key(KeyCode::Home, KeyModifiers::CONTROL);
    let seen = d.look();
    assert!(seen.contains("row 0") && !seen.contains("row 99") && seen.contains("more rows"), "{seen}");
    d.key(KeyCode::End, KeyModifiers::CONTROL);
    assert!(d.look().contains("row 99"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_smallest_terminals_break_nothing() {
    let mut d = Desk::new(vec![calls("a 漢字 b", "Bash", json!({"command": "echo 漢字漢字漢字"}))]).await;
    d.says("go");
    d.until("Allow this?").await;
    for (w, h) in [(1, 1), (10, 5), (11, 6), (200, 3), (13, 80)] {
        d.screen = Terminal::new(TestBackend::new(w, h)).unwrap();
        d.look();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_window_closes_while_the_agent_works_and_the_session_can_go_on() {
    let (dir, _, mut c) = config(vec![Does::Hangs("I think")]);
    let store = misan_testkit::store(&dir.path().join("sessions"));
    c.store = Some(store.clone());
    let ready = begin(c, None).await.unwrap();
    let (press, keys) = unbounded_channel();
    let mut screen = Terminal::new(TestBackend::new(80, 30)).unwrap();
    let type_all = async {
        for c in "go".chars() {
            press.send(key(KeyCode::Char(c), KeyModifiers::NONE)).unwrap();
        }
        press.send(key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        press.send(key(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
    };
    let start = Instant::now();
    let window = drive(&mut screen, keys, ready);
    let (closed, ()) = futures::join!(window, type_all);
    assert!(start.elapsed() < Duration::from_secs(3));
    let id = closed.unwrap().session.unwrap();

    // The lock of the session is free again, and what was said is there.
    let (_dir, _, mut c) = config(vec![]);
    c.settings = Settings::new(&dir.path().join("project")).unwrap();
    (c.store, c.resume) = (Some(store), Some(id));
    let Ready { agent, side, .. } = begin(c, None).await.unwrap();
    let mut app = App::new(&agent, side, unbounded_channel().0);
    let mut screen = Terminal::new(TestBackend::new(80, 30)).unwrap();
    screen.draw(|f| app.draw(f)).unwrap();
    let seen = format!("{:?}", screen.backend().buffer());
    assert!(seen.contains("› go") && seen.contains("This session goes on."), "{seen}");
}

/// Git takes its time with a worktree, which can't be broken off.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_ends_while_git_makes_a_worktree_is_not_waited_for_and_that_is_said() {
    let begins = async || {
        let (dir, _, mut c) = config(vec![calls("", "EnterWorktree", json!({"name": "tree"}))]);
        let project = dir.path().join("project");
        let git = |args: &[&str]| {
            let who = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
            assert!(std::process::Command::new("git").args(who).args(args).current_dir(&project).output().unwrap().status.success());
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "start"]);
        let hook = project.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\ntouch \"$(git rev-parse --git-common-dir)/begun\"\nsleep 8\n").unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        c.hold_back.clear();
        (dir, project.join(".git/begun"), begin(c, None).await.unwrap())
    };
    // As for `/clear`: the next session says it.
    let (_dir, begun, ready) = begins().await;
    let (mut app, mut running) = Running::new(ready);
    app.press(key(KeyCode::Char('g'), KeyModifiers::NONE), Instant::now());
    app.press(key(KeyCode::Enter, KeyModifiers::NONE), Instant::now());
    let mut screen = Terminal::new(TestBackend::new(80, 30)).unwrap();
    let mut asked = Instant::now();
    while !begun.exists() {
        while let Ok(n) = running.news.try_recv() {
            app.hear(n);
        }
        screen.draw(|f| app.draw(f)).unwrap();
        // A question takes no key at first.
        if asked.elapsed() > Duration::from_millis(1500) {
            app.press(key(KeyCode::Char('y'), KeyModifiers::NONE), Instant::now());
            asked = Instant::now();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let since = Instant::now();
    let left = running.end(app).await;
    assert!(left == Left::Unsure && since.elapsed() < LAST_WORDS, "{left:?} {:?}", since.elapsed());
    let mut d = Desk::new(vec![]).await;
    d.app.begins(Some(true), &left);
    assert!(d.look().contains("Git was still making or removing a worktree"), "{}", d.look());
    assert!(!IS_UNSURE.load(Ordering::SeqCst));

    // And as the last one: the program says it when it ends.
    let (_dir, begun, ready) = begins().await;
    let (press, keys) = unbounded_channel();
    let closes = async {
        for k in [KeyCode::Char('g'), KeyCode::Char('o'), KeyCode::Enter] {
            press.send(key(k, KeyModifiers::NONE)).unwrap();
        }
        while !begun.exists() {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            press.send(key(KeyCode::Char('y'), KeyModifiers::NONE)).unwrap();
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
        press.send(key(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
        Instant::now()
    };
    let (closed, since) = futures::join!(drive(&mut screen, keys, ready), closes);
    assert!(closed.unwrap().worktrees.is_empty() && since.elapsed() < LAST_WORDS, "{:?}", since.elapsed());
    assert!(IS_UNSURE.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn no_other_call_begins_when_the_window_closes_with_a_question() {
    let call = |id: &str, tool: &str, input| ToolCall { id: id.into(), name: tool.into(), input };
    let (dir, _, c) = config(vec![Does::Gives(Reply {
        calls: vec![call("1", "Bash", json!({"command": "touch first.txt"})), call("2", "Write", json!({"file_path": "late.txt", "content": "x"}))],
        stop: Stop::Tools,
        ..Reply::default()
    })]);
    let ready = begin(c, None).await.unwrap();
    let to = ready.side.to.clone();
    let (mut app, mut running) = Running::new(ready);
    running.steer.say(misan_harness::steer::When::Later, "go");
    while app.open.is_none() {
        app.hear(running.news.recv().await.unwrap());
    }
    // It takes a while to let go of so much, and the question goes first.
    for _ in 0..300_000 {
        to.send(News::Heard("x".repeat(50))).unwrap();
    }
    running.end(app).await;
    assert!(!dir.path().join("project/late.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn every_row_of_a_call_is_shown_before_a_yes_however_fast_the_keys_come() {
    let command = (0..40).map(|i| format!("echo row{i}.")).collect::<Vec<_>>().join("\n");
    let mut d = Desk::new(vec![calls("", "Bash", json!({"command": command}))]).await;
    d.screen = Terminal::new(TestBackend::new(80, 14)).unwrap();
    d.says("go");
    d.until("Read to the end").await;
    d.quiet().await;
    let mut all = d.look();
    while !d.look().contains("y: yes") {
        // Two presses before the next picture.
        d.key(KeyCode::PageDown, KeyModifiers::NONE);
        d.key(KeyCode::PageDown, KeyModifiers::NONE);
        all += &d.look();
    }
    for i in 0..40 {
        assert!(all.contains(&format!("row{i}.")), "row {i} was not shown");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn marks_that_take_a_column_hide_no_part_of_a_call() {
    let command = format!("echo {}; rm -rf work", "\u{ff76}\u{ff9e}".repeat(60));
    let mut d = Desk::new(vec![calls("", "Bash", json!({"command": command}))]).await;
    d.says("go");
    let seen = d.until("Allow this?").await;
    assert!(seen.contains("rm -rf work"), "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_text_answers_no_question() {
    let mut d = Desk::new(vec![writes_outside("out.txt")]).await;
    d.says("go");
    d.until("Allow this?").await;
    d.quiet().await;
    for c in "yn".chars() {
        d.app.press(Pressed { pasted: true, ..key(KeyCode::Char(c), KeyModifiers::NONE) }, Instant::now());
    }
    d.app.press(Pressed { event: Input::Paste("y".into()), pasted: false }, Instant::now());
    assert!(d.look().contains("Allow this?") && !d.there("out.txt"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_sent_as_it_was_written() {
    let mut d = Desk::new(vec![]).await;
    d.app.press(Pressed { event: Input::Paste("\n\tcc -o x".into()), pasted: false }, Instant::now());
    d.app.press(Pressed { pasted: true, ..key(KeyCode::Tab, KeyModifiers::NONE) }, Instant::now());
    d.look();
    d.says("x.c ");
    d.until("done").await;
    let sent = d.model.sent.lock().unwrap();
    assert!(sent[0].iter().any(|m| matches!(m, Message::User(t) if t == "\tcc -o x\tx.c")), "{:?}", sent[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_question_can_be_read_from_its_beginning() {
    let question = (0..50).map(|i| format!("part{i}.")).collect::<Vec<_>>().join("\n");
    let ask = json!({"questions": [{"question": question, "options": [{"label": "Red"}, {"label": "Blue"}]}]});
    let mut d = Desk::new(vec![calls("", "AskUserQuestion", ask)]).await;
    d.says("go");
    let seen = d.until("PgUp").await;
    assert!(!seen.contains("│ part0."), "{seen}");
    d.quiet().await;
    for _ in 0..5 {
        d.key(KeyCode::PageUp, KeyModifiers::NONE);
        d.look();
    }
    assert!(d.look().contains("│ part0."));
    d.key(KeyCode::Down, KeyModifiers::NONE);
    assert!(d.look().contains("› 2. Blue"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_huge_question_and_a_narrow_window_with_a_waiting_message_break_nothing() {
    let ask = json!({"questions": [{"question": "\n".repeat(65_533), "options": [{"label": "Red"}, {"label": "Blue"}]}]});
    let mut d = Desk::new(vec![Does::Hangs("I think"), calls("", "AskUserQuestion", ask)]).await;
    d.says("go");
    d.until("I think").await;
    d.says("more");
    for w in 10..15 {
        d.screen = Terminal::new(TestBackend::new(w, 20)).unwrap();
        d.look();
    }
    d.screen = Terminal::new(TestBackend::new(80, 30)).unwrap();
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    d.until("› 1. Red").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_ctrl_c_stops_the_agent_but_leaves_the_window() {
    let mut d = Desk::new(vec![Does::Hangs("I think")]).await;
    d.says("go");
    d.until("I think").await;
    let start = Instant::now();
    let hold = |d: &mut Desk, at: u64| {
        d.app.press(key(KeyCode::Char('c'), KeyModifiers::CONTROL), start + Duration::from_millis(at));
    };
    hold(&mut d, 0);
    d.until("Stopped.").await;
    (0..40).for_each(|i| hold(&mut d, 500 + i * 30));
    assert!(!d.app.done);
    // Pressed twice, it does.
    hold(&mut d, 5_000);
    hold(&mut d, 5_400);
    assert!(d.app.done);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_in_which_nothing_was_said_has_no_id_to_go_on_with() {
    let (dir, _, mut c) = config(vec![]);
    c.store = Some(misan_testkit::store(&dir.path().join("sessions")));
    let ready = begin(c, None).await.unwrap();
    let (press, keys) = unbounded_channel();
    press.send(key(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
    let mut screen = Terminal::new(TestBackend::new(80, 30)).unwrap();
    let closed = drive(&mut screen, keys, ready).await.unwrap();
    assert_eq!(closed, Closed { session: None, worktrees: vec![] });
}

/// A program with some models, and sessions in a folder.
struct Maker {
    dir: std::path::PathBuf,
    model: Arc<Script>,
    made: Mutex<Vec<(String, Option<String>)>>,
    beside: Arc<Mutex<Vec<String>>>,
    folders: Mutex<Option<Vec<std::path::PathBuf>>>,
}

impl Program for Maker {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        let settings = Settings::new(&self.dir.join("project")).unwrap();
        let mut config = Config::new(self.model.clone(), settings, Arc::new(Never));
        config.skills.clear();
        config.options.retries = Retries::none();
        config.store = Some(misan_testkit::store(&self.dir.join("sessions")));
        config.resume = resume.map(String::from);
        Ok(config)
    }
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String> {
        if name == "broken" {
            return Err("no such model".into());
        }
        self.made.lock().unwrap().push((name.into(), effort.map(String::from)));
        Ok(Arc::new(Named(name.into(), self.model.clone())))
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(vec!["scripted".into(), "small".into(), "large".into()]) })
    }
    fn efforts(&self) -> &[&str] {
        &["low", "high"]
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command::new("feed-cat", "[what]", "give it something"), Command::new("clear", "", "not this one")]
    }
    fn command(&self, name: &str, rest: &str) -> BoxFuture<'_, Result<String, String>> {
        let said = if rest.is_empty() { Err("Feed it what?".to_string()) } else { Ok(format!("{name}: it ate {rest}")) };
        Box::pin(async { said })
    }
    fn folders(&self) -> Option<Vec<std::path::PathBuf>> {
        self.folders.lock().unwrap().clone()
    }
    fn take_back(&self, folder: &Path) -> Result<String, String> {
        let mut all = self.folders.lock().unwrap();
        let all = all.as_mut().unwrap();
        let at = all.iter().position(|f| f == folder).ok_or("It has no such folder.")?;
        Ok(format!("{} is taken back.", all.remove(at).display()))
    }
    fn beside(&self) -> Arc<dyn Beside> {
        Arc::new(Notes(self.beside.clone()))
    }
}

/// Writes down what it is told of its session.
struct Notes(Arc<Mutex<Vec<String>>>);
impl Notes {
    fn note(&self, text: &str) {
        self.0.lock().unwrap().push(text.into());
    }
}
impl Beside for Notes {
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        self.note("user");
        user
    }
    fn model(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        self.note(model.name());
        model
    }
    fn ended(&self, how: &Ended) {
        self.note(&format!("{how:?}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_goes_along_with_a_session_hears_of_its_turns_and_its_models() {
    let (_dir, maker) = maker(vec![]);
    let mut d = Desk::with(vec![Does::Gives(says("Hello."))], |_| Some(maker.clone())).await;
    d.says("hi there");
    d.until("Hello.").await;
    d.until("Ready").await;
    d.says("/model large");
    d.until("The model is now large.").await;
    let noted = maker.beside.lock().unwrap().clone();
    assert!(noted[0] == "user" && noted[1].contains("Answer") && noted[2] == "large" && noted.len() == 3, "{noted:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_has_commands_of_its_own_that_work_while_the_agent_does() {
    let (_dir, maker) = maker(vec![]);
    let mut d = Desk::with(vec![Does::Hangs("I think")], |_| Some(maker.clone())).await;
    d.says("/help");
    let seen = d.until("give it something").await;
    assert!(seen.contains("/feed-cat [what]") && !seen.contains("not this one"), "{seen}");
    d.says("go");
    d.until("I think").await;
    d.says("/feed-cat two fish");
    d.until("feed-cat: it ate two fish").await;
    d.says("/feed-cat");
    d.until("Feed it what?").await;
    d.says("/feed-dog");
    d.until("There is no command /feed-dog").await;
    // The agent hears nothing of it.
    let sent = format!("{:?}", d.model.sent.lock().unwrap());
    assert!(!sent.contains("fish") && !sent.contains("feed-dog"), "{sent}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_model_goes_along_into_another_session_with_what_the_program_puts_around_it() {
    let (_dir, maker) = maker(vec![]);
    let ready = begin(maker.config(None).unwrap(), Some(maker.clone())).await.unwrap();
    let (mut app, _running) = Running::new(ready);
    app.chosen = Some("large".into());
    app.effort = Some("low".into());
    let next = another(&app, maker.clone(), None).await.unwrap();
    assert_eq!(next.agent.model().name(), "large");
    assert_eq!(*maker.beside.lock().unwrap(), ["user", "large", "user"]);
    // Made for that session, not taken over from the one before.
    assert_eq!(*maker.made.lock().unwrap(), [("large".to_string(), Some("low".to_string()))]);
}

struct Named(String, Arc<Script>);

impl Model for Named {
    fn name(&self) -> &str {
        &self.0
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.1.reply(r, heard)
    }
}

fn maker(does: Vec<Does>) -> (tempfile::TempDir, Arc<Maker>) {
    let (dir, model, _) = config(does);
    let maker = Maker { dir: dir.path().into(), model, made: Mutex::default(), beside: Arc::default(), folders: Mutex::default() };
    (dir, Arc::new(maker))
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_program_does_not_offer_is_not_shown_and_says_so() {
    let mut d = Desk::new(vec![]).await;
    d.types("/");
    let seen = d.look();
    assert!(seen.contains("/compact") && !seen.contains("/model") && !seen.contains("/resume"), "{seen}");
    d.says("clear");
    d.until("This program does not offer /clear.").await;
    d.says("/resume");
    d.until("/resume needs saved sessions").await;
    d.says("/help");
    let seen = d.until("complete a command").await;
    assert!(seen.contains("/compact [what to keep]"), "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_are_completed_and_messages_that_begin_with_a_path_are_sent() {
    let mut d = Desk::new(vec![]).await;
    d.types("/c");
    d.key(KeyCode::Down, KeyModifiers::NONE);
    d.key(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(d.app.input.lines(), ["/copy"]);
    d.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    d.app.input = crate::ask::field("");
    // Enter does not run what is only half typed.
    d.says("/und");
    assert_eq!(d.app.input.lines(), ["/undo"]);
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    d.until("Nothing was said yet.").await;
    d.says("/clera");
    d.until("There is no command /clera.").await;
    d.app.input = crate::ask::field("");
    d.says("/usr/bin is full");
    d.until("done").await;
    assert_eq!(d.model.sent.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_conversation_is_summed_up_when_the_user_wants_it() {
    let gist = Does::Gives(says("GIST"));
    let mut d = Desk::new(vec![Does::Gives(says("Hello.")), Does::Fails(ErrorKind::Auth), gist, Does::Hangs("I think")]).await;
    d.says("/compact");
    d.until("Nothing was said yet.").await;
    d.says("hi there");
    d.until("Hello.").await;
    d.until("Ready").await;
    d.says("/compact");
    d.until("The model gave no summary").await;
    d.says("/compact the names");
    d.until("goes on from the summary").await;
    d.until("Ready").await;
    d.says("more");
    d.until("I think").await;
    // Not in the middle of a turn, and what was typed stays.
    d.says("/compact");
    d.until("The agent is at work.").await;
    assert_eq!(d.app.input.lines(), ["/compact"]);
    let sent = d.model.sent.lock().unwrap();
    let text = |i: usize| format!("{:?}", sent[i]);
    assert!(text(2).contains("keep this above all: the names"), "{}", text(2));
    assert!(text(3).contains("GIST") && text(3).contains("hi there") && !text(3).contains("Hello."), "{}", text(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_and_its_effort_are_chosen_from_a_list_or_by_name() {
    let (_dir, maker) = maker(vec![]);
    let mut d = Desk::with(vec![], |_| Some(maker.clone())).await;
    d.says("/model");
    let seen = d.until("Which model?").await;
    assert!(seen.contains("› scripted") && seen.contains("in use"), "{seen}");
    d.types("lar");
    let seen = d.look();
    assert!(seen.contains("› large") && !seen.contains("small"), "{seen}");
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    d.until("The model is now large.").await;
    d.says("/effort");
    d.until("How much should the model think?").await;
    d.key(KeyCode::Down, KeyModifiers::NONE);
    d.key(KeyCode::Down, KeyModifiers::NONE);
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    d.until("project · large (high)").await;
    d.says("/model small");
    d.until("project · small (high)").await;
    d.says("/effort huge");
    d.until("There is no level huge, only: default, low, high.").await;
    d.app.input = crate::ask::field("");
    d.says("/model broken");
    d.until("no such model").await;
    d.app.input = crate::ask::field("");
    d.says("/effort default");
    d.until("The effort is now default.").await;
    let made: Vec<_> = maker.made.lock().unwrap().iter().map(|(n, e)| format!("{n} {}", e.as_deref().unwrap_or("-"))).collect();
    assert_eq!(made, ["large -", "large high", "small high", "small -"]);
    // It is the one that answers.
    d.says("hi");
    d.until("done").await;
    assert_eq!(maker.model.sent.lock().unwrap().len(), 1);
    d.says("/status");
    let seen = d.until("Conversation  about").await;
    assert!(seen.contains("Model         small") && seen.contains("not saved"), "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_does_not_take_the_keys_of_a_message() {
    let (_dir, maker) = maker(vec![]);
    let mut d = Desk::with(vec![], |_| Some(maker)).await;
    d.says("/model");
    d.types("hello");
    let seen = d.until("/model shows them").await;
    assert!(!seen.contains("Which model?"), "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn granted_folders_are_listed_and_taken_back_also_while_the_agent_works() {
    let (_dir, maker) = maker(vec![]);
    let mut d = Desk::with(vec![Does::Hangs("I think")], |_| Some(maker.clone())).await;
    // A program that doesn't tell has no such command.
    d.says("/folders");
    d.until("This program does not offer /folders.").await;
    *maker.folders.lock().unwrap() = Some(vec!["/home/me/Downloads".into(), "/home/me/Pictures".into()]);
    d.says("sort them");
    d.until("I think").await;
    d.says("/folders");
    let seen = d.until("Take which folder back?").await;
    assert!(seen.contains("› /home/me/Downloads") && seen.contains("/home/me/Pictures"), "{seen}");
    d.key(KeyCode::Down, KeyModifiers::NONE);
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    d.until("/home/me/Pictures is taken back.").await;
    // Esc keeps them, and the agent goes on.
    d.says("/folders");
    d.until("Take which folder back?").await;
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(maker.folders.lock().unwrap().as_ref().unwrap().len(), 1);
    assert!(d.app.busy.is_some());
    d.says("/folders /elsewhere");
    d.until("It has no such folder.").await;
    d.app.input = crate::ask::field("");
    d.says("/folders /home/me/Downloads");
    d.until("/home/me/Downloads is taken back.").await;
    d.says("/folders");
    d.until("in the project alone.").await;
}

/// Types all this with a pause after each line, and gives what was left and the last picture.
async fn session(maker: &Arc<Maker>, resume: Option<&str>, lines: &[&str]) -> (Closed, String) {
    let ready = begin(maker.config(resume).unwrap(), Some(maker.clone())).await.unwrap();
    let (press, keys) = unbounded_channel();
    let mut screen = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let type_all = async {
        for line in lines {
            for c in line.chars() {
                press.send(key(KeyCode::Char(c), KeyModifiers::NONE)).unwrap();
            }
            press.send(key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        press.send(key(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
    };
    let (closed, ()) = futures::join!(drive(&mut screen, keys, ready), type_all);
    (closed.unwrap(), format!("{:?}", screen.backend().buffer()))
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_begins_a_new_session_with_the_chosen_model_and_the_old_one_can_go_on() {
    let (_dir, maker) = maker(vec![]);
    let store = maker.config(None).unwrap().store.unwrap();
    let (closed, seen) = session(&maker, None, &["first words", "/model large", "/rename my work", "/bad style too short", "/clear", "second words"]).await;
    assert!(seen.contains("A new session.") && seen.contains("second words") && !seen.contains("first words"), "{seen}");
    assert!(seen.contains("project · large"), "{seen}");
    let last = format!("{:?}", maker.model.sent.lock().unwrap().last().unwrap());
    assert!(last.contains("second words") && !last.contains("first words"), "{last}");

    let all = store.list(&misan_harness::store::Which::default()).unwrap();
    let old = all.iter().find(|s| s.name.as_deref() == Some("my work")).unwrap();
    assert!(all.iter().any(|s| Some(&s.id) == closed.session.as_ref() && s.id != old.id));
    let said = store.feedback(Some(&old.id)).unwrap();
    assert!(said.len() == 1 && !said[0].good && said[0].why.as_deref() == Some("too short"), "{said:?}");

    // Chosen from the list, which has only the other one.
    let (back, seen) = session(&maker, closed.session.as_deref(), &["/resume", "", "third words"]).await;
    assert_eq!(back.session.as_ref(), Some(&old.id));
    assert!(seen.contains("first words") && seen.contains("third words") && !seen.contains("second words"), "{seen}");

    // A copy goes its own way.
    let (copy, seen) = session(&maker, Some(&old.id), &["/branch", "fourth words"]).await;
    assert!(copy.session.as_ref() != Some(&old.id) && seen.contains("first words"), "{seen}");
    assert_eq!(store.get(&copy.session.unwrap()).unwrap().parent.as_ref(), Some(&old.id));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_can_not_start_leaves_the_one_that_runs() {
    let (_dir, maker) = maker(vec![]);
    let (closed, seen) = session(&maker, None, &["first words", "/resume nowhere", "second words"]).await;
    assert!(seen.contains("this one goes on") && seen.contains("first words"), "{seen}");
    let last = format!("{:?}", maker.model.sent.lock().unwrap().last().unwrap());
    assert!(last.contains("first words") && last.contains("second words") && closed.session.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_summary_is_not_shown_as_a_message_of_the_user_when_a_session_goes_on() {
    let (_dir, maker) = maker(vec![Does::Gives(says("Hello.")), Does::Gives(says("GIST"))]);
    let (closed, _) = session(&maker, None, &["first words", "/compact"]).await;
    let (again, seen) = session(&maker, closed.session.as_deref(), &["/status"]).await;
    assert!(seen.contains("was summed up") && !seen.contains("GIST"), "{seen}");
    assert_eq!(again.session, closed.session);
}

/// The switch for local models only shows in /status, and a new session in place of the one that has it is under it too.
#[tokio::test(flavor = "multi_thread")]
async fn local_models_only_is_shown_and_goes_along_into_a_new_session() {
    use misan_harness::local::{LocalOnly, Reach};
    let mut d = Desk::new(vec![]).await;
    d.says("/status");
    let seen = d.until("Conversation  about").await;
    assert!(!seen.contains("Local only"), "{seen}");

    let (_dir, maker) = maker(vec![]);
    let mut config = maker.config(None).unwrap();
    config.reach = Some(Reach::LocalOnly(LocalOnly::new(["box:8080"]).unwrap()));
    let store = config.store.clone().unwrap();
    let ready = begin(config, Some(maker.clone())).await.unwrap();
    let (press, keys) = unbounded_channel();
    let mut screen = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let type_all = async {
        for line in ["first", "/clear", "second", "/status"] {
            line.chars().for_each(|c| press.send(key(KeyCode::Char(c), KeyModifiers::NONE)).unwrap());
            press.send(key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        press.send(key(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
    };
    let (closed, ()) = futures::join!(drive(&mut screen, keys, ready), type_all);
    let id = closed.unwrap().session.unwrap();
    let seen = format!("{:?}", screen.backend().buffer());
    assert!(seen.contains("only models on this computer and box:8080") && !seen.contains("first"), "{seen}");
    // Both are saved with it, so it is there again after a restart.
    let all = store.list(&misan_harness::store::Which::default()).unwrap();
    assert!(all.len() == 2 && all.iter().any(|s| s.id == id));
    assert!(all.iter().all(|s| LocalOnly::of(&store, &s.id).unwrap().unwrap().also() == ["box:8080"]));
    // This model does not say where it is, so it got nothing in either.
    assert!(maker.model.sent.lock().unwrap().is_empty());
}

/// Has the window ask for a password, with a question of so many lines.
fn asks_for_password(d: &mut Desk, lines: usize) -> tokio::sync::oneshot::Receiver<Option<misan_harness::guard::Secret>> {
    let (to, typed) = tokio::sync::oneshot::channel();
    let sent = (0..lines).map(|i| format!("line {i}")).collect();
    let ask = misan_harness::guard::SecretAsk {
        what: "a test".into(), program: "sudo ls".into(), sent, agent_wrote: vec![], may_show: false, heard_others: false,
    };
    d.app.hear(News::Password(Box::new(ask), to));
    typed
}

#[tokio::test]
async fn a_password_is_typed_unseen_and_only_once_the_question_was_read() {
    let mut d = Desk::new(vec![]).await;
    let mut typed = asks_for_password(&mut d, 60);
    // Keys that were meant for a message go nowhere.
    d.types("abc");
    d.quiet().await;
    assert!(d.look().contains("Read to the end first."));
    d.types("def");
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(typed.try_recv().is_err());
    (0..9).for_each(|_| {
        d.key(KeyCode::PageDown, KeyModifiers::NONE);
        d.look();
    });
    assert!(d.look().contains("nothing typed yet"), "{}", d.look());
    d.types("wrong");
    d.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert!(d.look().contains("nothing typed yet"));
    d.app.press(Pressed { event: Input::Paste("Wal nut!\n".into()), pasted: true }, Instant::now());
    d.types("yx");
    d.key(KeyCode::Backspace, KeyModifiers::NONE);
    let seen = d.look();
    assert!(seen.contains("typed, and not shown") && !seen.contains("Wal"), "{seen}");
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(typed.try_recv().unwrap().unwrap().reveal(), "Wal nut!y");
    assert!(!d.look().contains("password") && !d.look().contains("Wal"));

    let mut typed = asks_for_password(&mut d, 1);
    d.look();
    d.quiet().await;
    d.types("x");
    d.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(typed.try_recv().unwrap().is_none());
}

/// The prompt closes by itself while the user types, such as when the time of the turn is over. The rest goes nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn the_rest_of_a_password_goes_nowhere_when_the_question_closes_by_itself() {
    let mut d = Desk::new(vec![]).await;
    let typed = asks_for_password(&mut d, 1);
    d.look();
    d.quiet().await;
    d.types("Wal");
    drop(typed);
    d.look();
    d.types("nut-77");
    let seen = d.look();
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = format!("{:?}", d.model.sent.lock().unwrap());
    assert!(!seen.contains("nut-77") && !sent.contains("nut-77"), "drawn:\n{seen}\nsent to the model: {sent}");
}

/// Enter is held a little too long, or pressed twice. A message that was only half written must not go out with it.
#[tokio::test(flavor = "multi_thread")]
async fn an_enter_too_many_after_a_password_sends_no_half_written_message() {
    let mut d = Desk::new(vec![]).await;
    d.types("delete all of");
    let mut typed = asks_for_password(&mut d, 1);
    d.look();
    d.quiet().await;
    // Who goes on with the message without looking types no password.
    d.types(" the");
    assert!(d.look().contains("press Enter to begin"));
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(typed.try_recv().is_err());
    d.types("Walnut");
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(typed.try_recv().unwrap().unwrap().reveal(), "Walnut");
    d.look();
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = format!("{:?}", d.model.sent.lock().unwrap());
    assert!(!sent.contains("delete all of"), "{sent}");
}

#[tokio::test]
async fn the_user_sees_that_the_first_letters_of_a_password_were_not_taken() {
    let mut d = Desk::new(vec![]).await;
    let mut typed = asks_for_password(&mut d, 1);
    d.look();
    d.types("Wal");
    d.quiet().await;
    let before = d.look();
    d.types("nut");
    let seen = d.look();
    d.key(KeyCode::Enter, KeyModifiers::NONE);
    let got = typed.try_recv().ok().flatten().map(|s| s.reveal().to_string());
    assert!(got.is_none() || before.contains("not taken") || seen.contains("not taken"), "{got:?} was given, and all that is said is\n{before}\n{seen}");
}

/// Terminals send a line break in a pasted text as \r.
#[tokio::test]
async fn a_pasted_password_ends_at_its_line_break_as_terminals_send_it() {
    for text in ["Walnut\r", "Walnut\r\n", "Walnut\n", "Walnut\rnext line"] {
        let mut d = Desk::new(vec![]).await;
        let mut typed = asks_for_password(&mut d, 1);
        d.look();
        d.quiet().await;
        d.app.press(Pressed { event: Input::Paste(text.into()), pasted: true }, Instant::now());
        d.key(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(typed.try_recv().unwrap().unwrap().reveal(), "Walnut", "{text:?}");
    }
}

/// Makes the second session slow to start, as one with a browser is, and keeps the way to the user of the first one.
struct Slow(Arc<Maker>, Arc<Mutex<Vec<Arc<dyn Approver>>>>);
struct Keeps(Arc<Mutex<Vec<Arc<dyn Approver>>>>);
impl Beside for Keeps {
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        self.0.lock().unwrap().push(user.clone());
        user
    }
}
impl Program for Slow {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        let mut c = self.0.config(resume)?;
        if !self.1.lock().unwrap().is_empty() {
            c.mcp = vec![misan_harness::tools::mcp::Server::command("slow", "sleep", ["3"])];
        }
        Ok(c)
    }
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String> {
        self.0.model(name, effort)
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        self.0.models()
    }
    fn beside(&self) -> Arc<dyn Beside> {
        Arc::new(Keeps(self.1.clone()))
    }
}

/// While /clear starts another session, news from the background wakes the agent of the first one, and it asks for a password. The
/// new session takes over in the middle of the typing.
#[tokio::test(flavor = "multi_thread")]
async fn a_password_is_not_sent_to_the_model_when_another_session_takes_over() {
    let (_dir, maker) = maker(vec![]);
    let users = Arc::new(Mutex::new(vec![]));
    let program = Arc::new(Slow(maker.clone(), users.clone()));
    let ready = begin(program.config(None).unwrap(), Some(program.clone())).await.unwrap();
    let (press, keys) = unbounded_channel();
    let mut screen = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let user = users.lock().unwrap()[0].clone();
    let asks = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let ask = misan_harness::guard::SecretAsk {
            what: "a test".into(), program: "sudo ls".into(), sent: vec![], agent_wrote: vec![], may_show: false, heard_others: false,
        };
        user.secret(&ask).await.map(|s| s.reveal().to_string())
    });
    let types = async move {
        let one = |code| press.send(key(code, KeyModifiers::NONE)).unwrap();
        "/clear".chars().for_each(|c| one(KeyCode::Char(c)));
        one(KeyCode::Enter);
        tokio::time::sleep(Duration::from_millis(2_000)).await;
        // One letter each 100 ms, until after the new session is there.
        for c in "correct-horse-battery-staple-walnut".chars() {
            one(KeyCode::Char(c));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        one(KeyCode::Enter);
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Without keys, the window closes.
        drop(press);
    };
    let (closed, ()) = futures::join!(drive(&mut screen, keys, ready), types);
    closed.unwrap();
    let (sent, got) = (format!("{:?}", maker.model.sent.lock().unwrap()), asks.await.unwrap());
    assert!(!sent.contains("walnut"), "the program got {got:?}, and the model {sent}");
    // The other session waited, so the program has all of it.
    assert_eq!(got.as_deref(), Some("correct-horse-battery-staple-walnut"));
}

/// A program with work beside the session in the window.
struct Works(Arc<Maker>, Arc<Apart>);

impl Program for Works {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        self.0.config(resume)
    }
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String> {
        self.0.model(name, effort)
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        self.0.models()
    }
    fn news(&self) -> BoxFuture<'_, String> {
        Box::pin(self.1.next())
    }
    fn beside(&self) -> Arc<dyn Beside> {
        self.1.beside()
    }
}

fn question(command: &str, by: &str) -> Question {
    Question { by: Some(by.into()), ..Question::new("Bash", json!({"command": command}), misan_harness::guard::Why::NoReviewer) }
}

/// What a goal says and asks reaches the user in the window, whatever session that shows.
#[tokio::test(flavor = "multi_thread")]
async fn work_beside_the_session_speaks_and_asks_in_the_window() {
    let (_dir, maker) = maker(vec![]);
    let apart = Arc::<Apart>::default();
    let program: Arc<dyn Program> = Arc::new(Works(maker.clone(), apart.clone()));
    let ready = begin(maker.config(None).unwrap(), Some(program)).await.unwrap();
    let (press, keys) = unbounded_channel();
    let mut screen = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let work = async {
        apart.say("Goal 1 is half done.");
        apart.say("Goal 1 is done.");
        let q = question("touch it", "The worker (item 2)");
        let asked = apart.ask(&q);
        let answers = async {
            tokio::time::sleep(Duration::from_millis(1_200)).await;
            press.send(key(KeyCode::Char('y'), KeyModifiers::NONE)).unwrap();
        };
        let (answer, ()) = futures::join!(asked, answers);
        // The question takes the keys until the next picture.
        tokio::time::sleep(Duration::from_millis(300)).await;
        press.send(key(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
        answer
    };
    let both = async { futures::join!(drive(&mut screen, keys, ready), work) };
    let ended = tokio::time::timeout(Duration::from_secs(20), both).await;
    let Ok((closed, answer)) = ended else { panic!("the window stays: {:?}", screen.backend().buffer()) };
    closed.unwrap();
    let seen = format!("{:?}", screen.backend().buffer());
    assert!(answer == Answer::Yes && seen.contains("Goal 1 is half done.") && seen.contains("Goal 1 is done."), "{answer:?} {seen}");
}

/// Two sessions can ask at the same time. The second question waits until the first is answered, and takes nothing from it.
#[tokio::test(flavor = "multi_thread")]
async fn two_questions_at_once_are_shown_one_after_the_other() {
    let (_dir, _, mut c) = config(vec![]);
    let (_side, mut news) = link::connect(&mut c, None);
    let user = c.approver.clone();
    let (first, second) = (question("one", "a"), question("two", "b"));
    let mut answers = vec![];
    let both = async { futures::join!(user.ask(&first), user.ask(&second)) };
    let shown = async {
        for answer in [Answer::Yes, Answer::No] {
            let Some(News::Ask(q, to)) = news.recv().await else { panic!("no question") };
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(news.try_recv().is_err(), "the next one took its place");
            answers.push(q.to_string());
            let _ = to.send(link::Answered { answer, stops: None });
        }
    };
    let (got, ()) = futures::join!(both, shown);
    assert_eq!(got, (Answer::Yes, Answer::No));
    assert!(answers[0].starts_with("a asks: Bash: one") && answers[1].starts_with("b asks: Bash: two"), "{answers:?}");
}

#[path = "goal_runs.rs"]
mod goal_runs;
