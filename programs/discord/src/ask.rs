//! Questions of the guard, as buttons in the thread. Only a click by the owner counts, by their user id.

use crate::media::Emoji;
use crate::poll::Poll;
use crate::text::{exact, length, line, MOST};
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk, Why};
use misan_harness::settings::display;
use misan_assistant::host::Cause;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

/// How long the owner has to answer. The thread waits meanwhile.
const WAIT: Duration = Duration::from_secs(10 * 60);

/// The same for work of the owner, who can be away for a while.
const WORK_WAIT: Duration = Duration::from_secs(60 * 60);

/// What the owner is told when a program in a terminal asks for a password.
const NO_PASSWORD: &str = "A program that I run asks for a password. Please never send me one here: a password in Discord would stay there. So the program \
    gets none, and this step has to be done at the computer itself.";

/// Questions for one message. Each pings the owner, and someone could else have them called again and again.
const QUESTIONS: usize = 3;

/// What the bot needs of Discord, so that tests can do without.
pub trait Channel: Send + Sync {
    fn post<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Posts a question that mentions the owner, with a button for yes and one for no that carry this id.
    fn ask<'a>(&'a self, thread: u64, owner: u64, text: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Posts a question that mentions the owner, with these labels to pick one of, or several.
    fn choose<'a>(&'a self, thread: u64, owner: u64, text: &'a str, id: &'a str, labels: &'a [String], many: bool) -> BoxFuture<'a, Result<(), String>>;
    fn poll<'a>(&'a self, thread: u64, poll: &'a Poll) -> BoxFuture<'a, Result<(), String>>;
    /// Posts a message that is to change. Gives its id.
    fn draft<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<u64, String>>;
    fn edit<'a>(&'a self, thread: u64, message: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    fn delete(&self, thread: u64, message: u64) -> BoxFuture<'_, Result<(), String>>;
    /// Posts a message that pings this one person.
    fn remind<'a>(&'a self, thread: u64, who: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// The direct messages of this person.
    fn direct(&self, who: u64) -> BoxFuture<'_, Result<u64, String>>;
    /// Puts a reaction on a message.
    fn react<'a>(&'a self, channel: u64, message: u64, emoji: &'a Emoji) -> BoxFuture<'a, Result<(), String>>;
    fn sticker(&self, thread: u64, id: u64) -> BoxFuture<'_, Result<(), String>>;
    fn file<'a>(&'a self, thread: u64, name: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), String>>;
}

#[derive(Debug, PartialEq)]
pub enum Clicked {
    NotOwner,
    /// Nobody waits for the answer any more.
    Over,
    Answered,
}

/// What the owner answered.
#[derive(Debug, PartialEq)]
enum Reply {
    /// By the places of the answers.
    Picked(Vec<usize>),
    Said(String),
}

/// The open questions of all threads.
pub struct Desk {
    owner: u64,
    channel: Arc<dyn Channel>,
    open: Mutex<HashMap<String, oneshot::Sender<Reply>>>,
    /// How many questions there were in each thread for the message that it is at.
    asked: Mutex<HashMap<u64, usize>>,
    /// Buttons of an earlier run stay in the channel. Their ids must not fit a new question.
    run: u128,
    next: AtomicU64,
}

/// Takes a question off the desk when nobody waits for it any more, such as when the turn was stopped.
struct Open<'a>(&'a Desk, String);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.open().remove(&self.1);
    }
}

impl Desk {
    pub fn new(owner: u64, channel: Arc<dyn Channel>) -> Desk {
        let run = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        Desk { owner, channel, open: Mutex::default(), asked: Mutex::default(), run, next: AtomicU64::new(0) }
    }

    fn open(&self) -> MutexGuard<'_, HashMap<String, oneshot::Sender<Reply>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Someone clicked on a button of this question. `who` has to come from Discord itself.
    pub fn click(&self, who: u64, id: &str, yes: bool) -> Clicked {
        self.pick(who, id, vec![usize::from(yes)])
    }

    /// The same for a question with several answers, by their places.
    pub fn pick(&self, who: u64, id: &str, picked: Vec<usize>) -> Clicked {
        self.reply(who, id, Reply::Picked(picked))
    }

    /// An answer in their own words. For a call, that is a no with the reason.
    pub fn say(&self, who: u64, id: &str, text: &str) -> Clicked {
        self.reply(who, id, Reply::Said(text.into()))
    }

    fn reply(&self, who: u64, id: &str, reply: Reply) -> Clicked {
        if who != self.owner {
            return Clicked::NotOwner;
        }
        match self.open().remove(id).map(|to| to.send(reply)) {
            Some(Ok(())) => Clicked::Answered,
            _ => Clicked::Over,
        }
    }

    /// A thread turns to a new message.
    pub fn turn(&self, thread: u64) {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).remove(&thread);
    }

    /// Counts a question, if there is room for one more. Says so in the thread when the first is left out.
    fn may_ask(&self, thread: u64) -> bool {
        let n = {
            let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            let n = asked.entry(thread).or_default();
            *n += 1;
            *n
        };
        if n == QUESTIONS + 1 {
            let left_out = format!("-# I ask my owner at most {QUESTIONS} questions for each message, so I left out the rest.");
            // Beside the work, since that can take minutes while there is no network.
            let channel = self.channel.clone();
            tokio::spawn(async move {
                if let Err(e) = channel.post(thread, &left_out).await {
                    eprintln!("Could not post in {thread}: {e}");
                }
            });
        }
        n <= QUESTIONS
    }

    pub fn channel(&self) -> &Arc<dyn Channel> {
        &self.channel
    }

    /// `free` says that it is for the owner's own work, so nobody else can have them called again and again.
    async fn ask(&self, thread: u64, q: &Question, work: bool, free: bool) -> Answer {
        if !free && !self.may_ask(thread) {
            return Answer::Nobody;
        }
        let text = match work.then(|| plain(q)).flatten().or_else(|| shown(q)) {
            None if work => self.with_file(thread, q).await,
            text => text,
        };
        let Some(text) = text else {
            let why = format!("A {} call needs the owner's yes, but it is too long to show here, so it did not run.", q.tool);
            let _ = self.channel.post(thread, &why).await;
            return Answer::Nobody;
        };
        let id = format!("{:x}-{}", self.run, self.next.fetch_add(1, Ordering::Relaxed));
        let (to, answer) = oneshot::channel();
        self.open().insert(id.clone(), to);
        let _open = Open(self, id.clone());
        if let Err(e) = self.channel.ask(thread, self.owner, &text, &id).await {
            eprintln!("A question could not be posted: {e}");
            return Answer::Nobody;
        }
        match tokio::time::timeout(if work { WORK_WAIT } else { WAIT }, answer).await {
            Ok(Ok(Reply::Picked(p))) if p == [1] => Answer::Yes,
            Ok(Ok(Reply::Said(why))) if !why.is_empty() => Answer::NoBecause(why),
            Ok(Ok(_)) => Answer::No,
            Ok(Err(_)) => Answer::Nobody,
            Err(_) => Answer::Late,
        }
    }
}

impl Desk {
    /// Posts a call that is too long for a message as a file, right above the question about it.
    async fn with_file(&self, thread: u64, q: &Question) -> Option<String> {
        let mut all = format!("{}\n", q.tool);
        for (name, value) in q.input.as_object()? {
            let value = value.as_str().map_or_else(|| value.to_string(), String::from);
            all += &format!("\n===== {name} =====\n{}\n", visible(&value));
        }
        if let Some(says) = &q.says {
            all += &format!("\n===== what it does =====\n{}\n", visible(says));
        }
        let leads = leads(q);
        if !leads.is_empty() {
            all += &format!("\n===== where it really leads =====\n{}\n", visible(&leads.join("\n")));
        }
        self.channel.file(thread, "call.txt", all.into_bytes()).await.map_err(|e| eprintln!("A call could not be posted: {e}")).ok()?;
        let mut text = format!("May I run **{}**? It is too long to show here: **call.txt** above has all of it.", q.tool);
        for name in ["file_path", "description"] {
            if let Some(v) = q.input[name].as_str() {
                text += &format!("\n{name}: `{}`", exact(&line(v, 300)));
            }
        }
        // Many or long paths don't fit into the message, but they are in the file.
        let short = |p: &String| format!("\nIt really leads to: `{}`", exact(&line(p, 200)));
        text.extend(leads.iter().take(3).map(short));
        if leads.len() > 3 {
            text += &format!("\nIt leads to {} more places, which are in the file.", leads.len() - 3);
        }
        Some(text + &about(q))
    }

    /// Has the owner choose. Gives the labels that they picked.
    async fn choose(&self, thread: u64, c: &Choice, work: bool, free: bool) -> Option<String> {
        if !free && !self.may_ask(thread) {
            return None;
        }
        let mut text = c.question.trim().to_string();
        for o in c.options.iter().filter(|o| !o.description.trim().is_empty()) {
            text += &format!("\n- **{}**: {}", line(&o.label, 75), line(&o.description, 200));
        }
        // Discord takes no longer labels. Two that look the same can't be told apart.
        let labels: Vec<String> = c.options.iter().map(|o| line(&o.label, 75)).collect();
        if length(&text) > MOST || labels.iter().enumerate().any(|(n, l)| l.is_empty() || labels[..n].contains(l)) {
            return None;
        }
        let id = format!("{:x}-{}", self.run, self.next.fetch_add(1, Ordering::Relaxed));
        let (to, answer) = oneshot::channel();
        self.open().insert(id.clone(), to);
        let _open = Open(self, id.clone());
        if let Err(e) = self.channel.choose(thread, self.owner, &text, &id, &labels, c.multi_select).await {
            eprintln!("A question could not be posted: {e}");
            return None;
        }
        let picked = tokio::time::timeout(if work { WORK_WAIT } else { WAIT }, answer).await.ok()?.ok()?;
        let picked = match picked {
            Reply::Picked(p) => p,
            Reply::Said(text) => return (!text.is_empty()).then_some(text),
        };
        let all: Vec<&str> = picked.iter().filter_map(|n| labels.get(*n)).map(String::as_str).collect();
        (!all.is_empty()).then(|| all.join(", "))
    }
}

/// Text in which nothing hides: signs that can't be seen, or that turn the text around, are written out.
fn visible(text: &str) -> String {
    let plain = |c: char| matches!(c, '\n' | '\t' | ' ') || c.is_ascii_graphic() || c.is_alphanumeric();
    text.replace("\r\n", "\n").chars().map(|c| if plain(c) { c.to_string() } else { format!("\\u{{{:x}}}", c as u32) }).collect()
}

/// The same for a code block, which it can't end.
fn in_block(text: &str) -> String {
    visible(text).replace("```", "\\u{60}\\u{60}\\u{60}")
}

/// The whole call as it reads best, or nothing if it does not fit or could look like something else.
pub(crate) fn plain(q: &Question) -> Option<String> {
    let mut text = format!("May I run **{}**?", q.tool);
    for (name, value) in q.input.as_object()? {
        let value = value.as_str().map_or_else(|| value.to_string(), String::from);
        if value.contains("```") || visible(&value) != value || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        text += &format!("\n{name}:\n```\n{value}\n```");
    }
    if let Some(says) = &q.says {
        text += &format!("\n```\n{}\n```", in_block(says));
    }
    text += &(shown_leads(q) + &about(q));
    (length(&text) <= MOST).then_some(text)
}

/// Where the call leads, unless it says so itself: the real files behind links and short names.
fn leads(q: &Question) -> Vec<String> {
    let said: Vec<&str> = q.input.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str()).collect();
    q.paths.iter().map(|p| display(p)).filter(|p| !said.contains(&p.as_str())).collect()
}

fn shown_leads(q: &Question) -> String {
    leads(q).iter().map(|p| format!("\nIt really leads to: `{}`", exact(p))).collect()
}

/// What else the owner has to know: what is known of its effects, why they are asked, and who else had a say.
fn about(q: &Question) -> String {
    let mut text = String::new();
    if !q.effects.is_empty() {
        text += &format!("\nKnown effects: **{:?}**", q.effects);
    }
    text += match q.why {
        Why::DeclinedBefore => "\n**You declined this same call before.**",
        Why::AskRule => "\nOne of your rules says to ask.",
        Why::ReviewerStuck => "\nThe reviewer blocked too much, so you decide.",
        Why::NoVerdict => "\nThe reviewer gave no clear answer.",
        _ => "",
    };
    // Discord shows these with the names that they have now, and pings nobody. A number alone says nothing, and a name can hold another number.
    if q.tool.starts_with("Discord") {
        for (field, mark) in [("user", "@"), ("member", "@"), ("role", "@&"), ("channel", "#"), ("category", "#")] {
            // The tools take a number as well as a text.
            let id = &q.input[field];
            let id = id.as_u64().map(|n| n.to_string()).or_else(|| id.as_str().map(|t| t.trim().into())).filter(|id| is_id(id));
            text.extend(id.map(|id| format!("\n{field}: <{mark}{id}>")));
        }
        // An address has them behind what they are, such as `/guilds/1/bans/2`.
        let parts: Vec<_> = q.input["path"].as_str().unwrap_or_default().split(['/', '?']).collect();
        for pair in parts.windows(2).filter(|p| is_id(p[1])) {
            let (field, mark) = match pair[0] {
                "members" | "bans" | "users" | "recipients" | "thread-members" => ("user", "@"),
                "roles" => ("role", "@&"),
                "channels" => ("channel", "#"),
                _ => continue,
            };
            text += &format!("\n{field}: <{mark}{}>", pair[1]);
        }
    }
    if q.heard_others {
        text += "\nPeople other than you, or web pages, had a say in this conversation. The call can be what they wanted.";
    }
    text
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit())
}

/// The whole call, or nothing if it does not fit: nobody should agree to what they can't see.
pub(crate) fn shown(q: &Question) -> Option<String> {
    let mut text = format!("May I run **{}** with exactly this?\n```json\n{}\n```", q.tool, exact(&q.input.to_string()));
    if let Some(says) = &q.says {
        text += &format!("\n```\n{}\n```", in_block(says));
    }
    text += &(shown_leads(q) + &about(q));
    (length(&text) <= MOST).then_some(text)
}

/// The way from the session of one thread to the owner.
pub struct Owner {
    pub desk: Arc<Desk>,
    pub thread: u64,
    /// Whether this is work of the owner, see [`Setup::work`](misan_assistant::host::Setup::work).
    pub work: bool,
    pub cause: Cause,
}

impl Owner {
    /// Whether this is the owner's own work. Others are heard in a thread for work, too.
    fn is_free(&self, agent: Option<&str>) -> bool {
        self.work && (self.cause)(agent) == self.desk.owner
    }
}

impl Approver for Owner {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(self.desk.ask(self.thread, q, self.work, self.is_free(q.agent.as_deref())))
    }
    /// Nobody types a password over a chat, where it would stay. The owner hears why the program gets none.
    fn secret<'a>(&'a self, _: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async {
            if let Err(e) = self.desk.channel.post(self.thread, NO_PASSWORD).await {
                eprintln!("Could not post in {}: {e}", self.thread);
            }
            None
        })
    }
    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            let mut all = vec![];
            for q in questions {
                all.push(self.desk.choose(self.thread, q, self.work, self.is_free(None)).await?);
            }
            Some(all)
        })
    }
}
