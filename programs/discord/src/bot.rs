//! The connection to Discord.

use crate::ask::{Channel, Clicked, Desk};
use crate::commands::{self, Command};
use crate::front::{Came, Rooms};
use crate::limits::{Limits, May};
use crate::media::{Emoji, Extras, Loader, Media, EACH};
use crate::poll::Poll;
use crate::switch::Switch;
use crate::text::{length, line, messages, MOST};
use futures::future::BoxFuture;
use misan_assistant::host::{Readers, Said, Show};
use misan_assistant::Keep;
use misan_plugin_gpu_pause::Pause;
use serenity::all::{
    Attachment, ActionRowComponent, AutoArchiveDuration, ButtonStyle, CreateInputText, CreateModal, CreatePoll, CreatePollAnswer, InputTextStyle, ModalInteraction, ComponentInteractionDataKind, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption, EditMessage, GetMessages, MessageFlags, ChannelId, ComponentInteraction, Context, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton,
    CommandDataOptionValue, CommandInteraction, CommandOptionType, CreateCommand, CreateCommandOption, CreateInteractionResponse,
    CreateInteractionResponseFollowup, CreateInteractionResponseMessage, CreateMessage, EditInteractionResponse, CreateThread, EmojiId, EventHandler, GatewayIntents, Guild, GuildId, Http,
    HttpError, Interaction, Message, MessageReference, MessageReferenceKind, MessageType, Nonce, Reaction, ReactionType, Ready, Sticker, StickerFormatType, StickerId, StickerItem, UserId,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Messages from right before a mention that the agent gets to see.
const EARLIER: u8 = 20;

pub fn intents() -> GatewayIntents {
    GatewayIntents::GUILDS | GatewayIntents::GUILD_EMOJIS_AND_STICKERS | GatewayIntents::GUILD_MESSAGES | GatewayIntents::DIRECT_MESSAGES | GatewayIntents::MESSAGE_CONTENT
        | GatewayIntents::GUILD_MESSAGE_REACTIONS | GatewayIntents::DIRECT_MESSAGE_REACTIONS
}

/// Whether this is a thumb up or down, of any color.
fn thumb(sign: &ReactionType) -> Option<bool> {
    let ReactionType::Unicode(sign) = sign else { return None };
    match sign.chars().next()? {
        '\u{1f44d}' => Some(true),
        '\u{1f44e}' => Some(false),
        _ => None,
    }
}

/// Whether the owner says what they think of an answer.
fn is_feedback(text: &str) -> bool {
    commands::read(text).is_some_and(|(c, _)| matches!(c.name, "good" | "bad"))
}

/// How long to wait each time before a message is sent again that did not get through, such as while there is no network.
const AGAIN: [Duration; 5] = [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(30), Duration::from_secs(120), Duration::from_secs(300)];

/// Whether the same message can still get through. What Discord refused, it refuses again.
fn may_pass(e: &serenity::Error) -> bool {
    match e {
        serenity::Error::Http(HttpError::UnsuccessfulRequest(r)) => r.status_code.is_server_error() || r.status_code.as_u16() == 429,
        serenity::Error::Http(HttpError::Request(_)) => true,
        _ => false,
    }
}

/// How long Discord gets for a request that others wait for. Its library sets no limit.
const SOON: Duration = Duration::from_secs(20);

/// What came of it in that time, if anything did.
async fn soon<T>(work: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::time::timeout(SOON, work).await.ok()
}

/// Keeps the newest message of a place, whichever of two is noted first. Gives the one before.
fn newer(all: &Mutex<HashMap<u64, u64>>, at: u64, message: u64) -> Option<u64> {
    let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
    let before = all.get(&at).copied();
    all.insert(at, before.map_or(message, |b| b.max(message)));
    before
}

/// Sends a message, also if that takes some tries.
async fn send(http: &Http, at: ChannelId, message: CreateMessage) -> Result<(), serenity::Error> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    // By this number, Discord knows one that it took although no reply came back.
    let since = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let message = message.nonce(Nonce::String(format!("{since:x}-{:x}", LAST.fetch_add(1, Ordering::Relaxed)))).enforce_nonce(true);
    let mut waits = AGAIN.iter();
    loop {
        let Err(e) = at.send_message(http, message.clone()).await else { return Ok(()) };
        match waits.next().filter(|_| may_pass(&e)) {
            Some(wait) => {
                eprintln!("Could not post in {at}, so it is tried again: {e}");
                tokio::time::sleep(*wait).await;
            }
            None => return Err(e),
        }
    }
}

/// Posts through the API of Discord. Nothing that the bot posts pings anyone, but for a question to the owner.
pub struct Posts {
    http: Arc<Http>,
    /// Texts whose last parts did not get through, so that only those are sent if someone tries again.
    begun: Mutex<Vec<Begun>>,
}

struct Begun {
    thread: u64,
    text: String,
    /// How many parts are done, and whether Discord refused one of them.
    done: usize,
    lost: bool,
    since: Instant,
}

/// After this time, the same text is a new one.
const SAME: Duration = Duration::from_secs(60 * 60);

impl Posts {
    pub fn new(http: Arc<Http>) -> Posts {
        Posts { http, begun: Mutex::default() }
    }

    fn begun(&self) -> MutexGuard<'_, Vec<Begun>> {
        self.begun.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes what is known of an earlier try with this text.
    fn earlier(&self, thread: u64, text: &str) -> (usize, bool) {
        let mut all = self.begun();
        all.retain(|b| b.since.elapsed() < SAME);
        let at = all.iter().position(|b| b.thread == thread && b.text == text);
        at.map(|at| all.remove(at)).map_or((0, false), |b| (b.done, b.lost))
    }
}

impl Channel for Posts {
    fn post<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (at, new) = (ChannelId::new(thread), |part: &str| CreateMessage::new().content(part).allowed_mentions(CreateAllowedMentions::new()));
            let parts = messages(text);
            let (from, lost) = self.earlier(thread, text);
            let mut refused = vec![];
            for (n, part) in parts.iter().enumerate().skip(from) {
                match send(&self.http, at, new(part)).await {
                    Ok(()) => {}
                    // The rest would not get through now either.
                    Err(e) if may_pass(&e) => {
                        if n > 0 {
                            self.begun().push(Begun { thread, text: text.into(), done: n, lost: lost || !refused.is_empty(), since: Instant::now() });
                        }
                        return Err(e.to_string());
                    }
                    Err(e) => refused.push(e.to_string()),
                }
            }
            if refused.len() == parts.len() && !parts.is_empty() {
                return Err(refused.remove(0));
            }
            // Done all the same, since whoever tries it again would post the other parts twice.
            if lost || !refused.is_empty() {
                eprintln!("Could not post a part in {at}: {}", refused.join(", "));
                let _ = send(&self.http, at, new("-# Discord did not take a part of this.")).await;
            }
            Ok(())
        })
    }

    fn ask<'a>(&'a self, thread: u64, owner: u64, text: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let button = |kind: &str, label: &str, style| CreateButton::new(format!("{kind}:{id}")).label(label).style(style);
            let buttons = vec![button("yes", "Allow once", ButtonStyle::Success), button("no", "Don't allow", ButtonStyle::Danger), button("say", "No, because…", ButtonStyle::Secondary)];
            let message = CreateMessage::new()
                .content(format!("<@{owner}> {text}"))
                .allowed_mentions(CreateAllowedMentions::new().users([UserId::new(owner)]))
                .components(vec![CreateActionRow::Buttons(buttons)]);
            ChannelId::new(thread).send_message(&self.http, message).await.map(drop).map_err(|e| e.to_string())
        })
    }

    fn choose<'a>(&'a self, thread: u64, owner: u64, text: &'a str, id: &'a str, labels: &'a [String], many: bool) -> BoxFuture<'a, Result<(), String>> {
        let each = labels.iter().enumerate();
        let row = if many {
            let options = each.map(|(n, l)| CreateSelectMenuOption::new(l, n.to_string())).collect();
            let menu = CreateSelectMenu::new(format!("menu:{id}"), CreateSelectMenuKind::String { options });
            CreateActionRow::SelectMenu(menu.min_values(1).max_values(labels.len().min(25) as u8))
        } else {
            CreateActionRow::Buttons(each.map(|(n, l)| CreateButton::new(format!("{n}:{id}")).label(l).style(ButtonStyle::Primary)).collect())
        };
        let own = CreateActionRow::Buttons(vec![CreateButton::new(format!("say:{id}")).label("Something else…").style(ButtonStyle::Secondary)]);
        let to = CreateAllowedMentions::new().users([UserId::new(owner)]);
        let message = CreateMessage::new().content(format!("<@{owner}> {text}")).allowed_mentions(to).components(vec![row, own]);
        Box::pin(async move { ChannelId::new(thread).send_message(&self.http, message).await.map(drop).map_err(|e| e.to_string()) })
    }

    fn poll<'a>(&'a self, thread: u64, p: &'a Poll) -> BoxFuture<'a, Result<(), String>> {
        let answers = p.answers.iter().map(|a| CreatePollAnswer::new().text(a)).collect();
        let poll = CreatePoll::new().question(&p.question).answers(answers).duration(Duration::from_secs(p.hours * 60 * 60));
        let poll = if p.several { poll.allow_multiselect() } else { poll };
        let message = CreateMessage::new().poll(poll);
        Box::pin(async move { ChannelId::new(thread).send_message(&self.http, message).await.map(drop).map_err(|e| e.to_string()) })
    }

    fn draft<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<u64, String>> {
        // It goes away again, so nobody should be called for it.
        let message = CreateMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new()).flags(MessageFlags::SUPPRESS_NOTIFICATIONS);
        Box::pin(async move { ChannelId::new(thread).send_message(&self.http, message).await.map(|m| m.id.get()).map_err(|e| e.to_string()) })
    }

    fn edit<'a>(&'a self, thread: u64, message: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        let new = EditMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new());
        Box::pin(async move { ChannelId::new(thread).edit_message(&self.http, message, new).await.map(drop).map_err(|e| e.to_string()) })
    }

    fn delete(&self, thread: u64, message: u64) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { ChannelId::new(thread).delete_message(&self.http, message).await.map_err(|e| e.to_string()) })
    }

    fn remind<'a>(&'a self, thread: u64, who: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        let to = CreateAllowedMentions::new().users([UserId::new(who)]);
        let message = CreateMessage::new().content(format!("⏰ <@{who}> {text}")).allowed_mentions(to);
        Box::pin(async move { ChannelId::new(thread).send_message(&self.http, message).await.map(drop).map_err(|e| e.to_string()) })
    }

    fn direct(&self, who: u64) -> BoxFuture<'_, Result<u64, String>> {
        Box::pin(async move {
            match tokio::time::timeout(Duration::from_secs(20), UserId::new(who).create_dm_channel(&self.http)).await {
                Ok(Ok(c)) => Ok(c.id.get()),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("Discord did not answer in 20 seconds".into()),
            }
        })
    }

    fn react<'a>(&'a self, channel: u64, message: u64, emoji: &'a Emoji) -> BoxFuture<'a, Result<(), String>> {
        let emoji = match emoji.clone() {
            Emoji::Unicode(text) => ReactionType::Unicode(text),
            Emoji::Custom { id, name, animated } => ReactionType::Custom { animated, id: EmojiId::new(id), name: Some(name) },
        };
        Box::pin(async move { ChannelId::new(channel).create_reaction(&self.http, message, emoji).await.map_err(|e| e.to_string()) })
    }

    fn sticker(&self, thread: u64, id: u64) -> BoxFuture<'_, Result<(), String>> {
        let message = CreateMessage::new().add_sticker_id(StickerId::new(id));
        Box::pin(async move { ChannelId::new(thread).send_message(&self.http, message).await.map(drop).map_err(|e| e.to_string()) })
    }

    fn file<'a>(&'a self, thread: u64, name: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), String>> {
        let message = CreateMessage::new().add_file(CreateAttachment::bytes(bytes, name));
        Box::pin(async move { ChannelId::new(thread).send_message(&self.http, message).await.map(drop).map_err(|e| e.to_string()) })
    }
}

/// What came with a message, and where to load it.
struct Found {
    what: String,
    picture: Option<String>,
    text: Option<String>,
    /// What it says, if nothing has to be loaded for that.
    says: Option<String>,
}

impl Found {
    fn new((what, picture): (String, Option<String>)) -> Found {
        Found { what, picture, text: None, says: None }
    }
}

/// What came with a message, and where a picture of it is, if there is one.
fn media_of(m: &Message) -> Vec<Found> {
    // A message that was passed on has its media in the original.
    let passed_on = m.message_snapshots.iter();
    // Its text is by whoever wrote it, and not by the one who passed it on.
    let texts = passed_on.clone().filter(|s| !s.content.trim().is_empty()).map(|s| Found {
        what: "message that was passed on".into(), picture: None, text: None, says: Some(s.content.clone()),
    });
    let files = m.attachments.iter().chain(passed_on.clone().flat_map(|s| &s.attachments)).map(of_file);
    let stickers = m.sticker_items.iter().map(|s| Found::new((format!("sticker \"{}\"", line(&s.name, 40)), picture_of(s))));
    // Such as a GIF that was picked from Discord's list, which is a link.
    let links = m.embeds.iter().chain(passed_on.flat_map(|s| &s.embeds)).filter_map(|e| {
        let still = e.thumbnail.as_ref().and_then(|t| t.proxy_url.clone()).or(e.image.as_ref().and_then(|i| i.proxy_url.clone()))?;
        Some(Found::new((format!("preview of the link {}", line(e.url.as_deref().unwrap_or("in the message"), 200)), Some(still))))
    });
    texts.chain(files.chain(stickers).chain(links).take(EACH)).collect()
}

/// Discord has GIF stickers on its other server alone, which the library does not know.
fn picture_of(s: &StickerItem) -> Option<String> {
    match s.format_type {
        StickerFormatType::Gif => Some(format!("https://media.discordapp.net/stickers/{}.gif", s.id)),
        _ => s.image_url(),
    }
}

fn of_file(a: &Attachment) -> Found {
    let kind = a.content_type.as_deref().unwrap_or("file").split(['/', ';']).next().unwrap_or("file");
    let mut what = format!("{} \"{}\", {} KB", line(kind, 20), line(&a.filename, 80), a.size.div_ceil(1000));
    if let Some(s) = a.duration_secs {
        what += &format!(", {s:.0} seconds");
    }
    if let Some(about) = &a.description {
        what += &format!(", described as \"{}\"", line(about, 300));
    }
    let picture = match kind {
        "image" => Some(a.url.clone()),
        // Discord makes a still of a video.
        "video" => Some(format!("{}{}format=jpeg", a.proxy_url, if a.proxy_url.contains('?') { "&" } else { "?" })),
        _ => None,
    };
    // Discord calls some kinds of text by other names, or by none.
    let ends = |all: &[&str]| all.iter().any(|e| a.filename.to_ascii_lowercase().ends_with(e));
    let is_text = kind == "text" || ends(&[".md", ".json", ".jsonl", ".log", ".csv", ".toml", ".yaml", ".yml", ".xml", ".rs", ".py", ".js", ".ts", ".sh", ".ps1", ".sql", ".ini"]);
    Found { what, picture, text: is_text.then(|| a.url.clone()), says: None }
}

fn emojis<'a>(all: impl Iterator<Item = &'a serenity::all::Emoji>) -> Vec<Emoji> {
    let usable = all.filter(|e| e.available);
    let mut all: Vec<_> = usable.map(|e| (e.name.clone(), e.id.get(), e.animated)).collect();
    all.sort();
    all.into_iter().map(|(name, id, animated)| Emoji::Custom { id, name, animated }).collect()
}

fn stickers<'a>(all: impl Iterator<Item = &'a Sticker>) -> Vec<(String, u64)> {
    let mut all: Vec<_> = all.filter(|s| s.available).map(|s| (s.name.clone(), s.id.get())).collect();
    all.sort();
    all
}

/// How long it holds whether the owner is in a server. They can join later, or leave.
const HOME: Duration = Duration::from_secs(5 * 60);

pub struct Bot {
    pub owner: u64,
    /// Where it talks. If this is empty, that is in all channels of the servers that the owner is in, too.
    pub channels: Mutex<HashSet<u64>>,
    /// Keeps them once the owner changed them with a command.
    pub channels_file: PathBuf,
    /// Whether the owner is in a server, and when that was asked. Anyone could else add the bot to theirs, and have it talk there.
    pub homes: Mutex<HashMap<GuildId, (bool, Instant)>>,
    /// The newest message by someone in each channel.
    pub newest: Mutex<HashMap<u64, u64>>,
    pub rooms: Arc<Rooms>,
    pub desk: Arc<Desk>,
    pub posts: Arc<dyn Channel>,
    pub limits: Mutex<Limits>,
    pub switch: Switch,
    /// On while the graphics card is needed by something else.
    pub pause: Pause,
    /// Talks in threads that a message in a channel begins, and not in the channel itself.
    pub threads: bool,
    /// Leaves messages in a channel alone that do not mention the bot.
    pub only_mentions: bool,
    /// The last message in a channel that each conversation there has heard.
    pub heard: Mutex<HashMap<u64, u64>>,
    pub me: OnceLock<UserId>,
    pub loader: Loader,
    /// What each server has.
    pub extras: Mutex<HashMap<GuildId, Arc<Extras>>>,
}

/// A question with room for the answer below it.
fn line_ends(question: &str) -> String {
    if question.chars().count() > 1_700 { "The question".into() } else { question.into() }
}

/// Whether a person wrote this. Other bots could keep this one talking for ever, and a webhook can take any name. Discord also
/// tells of things in messages, such as of a new name of a thread, with that name as their text.
fn is_by_a_person(m: &Message) -> bool {
    !m.author.bot && m.webhook_id.is_none() && matches!(m.kind, MessageType::Regular | MessageType::InlineReply)
}

/// The text without the mentions of the bot.
fn without_mention(text: &str, me: UserId) -> String {
    text.replace(&format!("<@{me}>"), "").replace(&format!("<@!{me}>"), "").trim().into()
}

/// Does what the owner said about a tool or server of agents, and gives what to post. They can agree to a text here, so all of it has to
/// be seen as it is: what Discord would cut or show in another way comes as a file.
pub(crate) async fn brought(posts: &dyn Channel, at: u64, keep: &Keep, name: &'static str, rest: &str) -> String {
    let (all, rest) = (keep.clone(), rest.to_string());
    // It reads and writes files.
    let work = move || if name == "tools" { all.for_tools(&rest) } else { all.for_servers(&rest) };
    let said = tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into())).unwrap_or_else(|e| e);
    as_it_is(posts, at, said).await.unwrap_or_else(|e| {
        keep.was_not_shown();
        e
    })
}

/// A text that can hold what others wrote, so that Discord makes nothing of it. A long one is posted as a file. What to say then, or why
/// it did not work.
pub(crate) async fn as_it_is(posts: &dyn Channel, at: u64, said: String) -> Result<String, String> {
    if length(&said) <= MOST && !said.contains("```") {
        return Ok(format!("```\n{said}\n```"));
    }
    let done = posts.file(at, "text.txt", said.into_bytes()).await;
    done.map(|()| "**text.txt** has all of it.".into()).map_err(|e| format!("The text is too long for a message, and a file could not be posted: {e}"))
}

impl Bot {
    fn channels(&self) -> MutexGuard<'_, HashSet<u64>> {
        self.channels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the bot is there for this channel.
    async fn talks_in(&self, ctx: &Context, at: u64, guild: Option<GuildId>) -> bool {
        let Some(guild) = guild else { return false };
        let of = |all: &HashSet<u64>| all.is_empty().then_some(()).ok_or(all.contains(&at));
        if let Err(is) = of(&self.channels()) {
            return is;
        }
        let known = self.homes.lock().unwrap_or_else(PoisonError::into_inner).get(&guild).copied();
        if let Some((is, _)) = known.filter(|(_, at)| at.elapsed() < HOME) {
            return is;
        }
        let is = match soon(ctx.http.get_member(guild, UserId::new(self.owner))).await {
            Some(Ok(_)) => true,
            Some(Err(serenity::Error::Http(e))) if e.status_code().is_some_and(|c| c.as_u16() == 404) => false,
            // Discord can't be asked right now.
            _ => return known.is_some_and(|(is, _)| is),
        };
        self.homes.lock().unwrap_or_else(PoisonError::into_inner).insert(guild, (is, Instant::now()));
        is
    }

    /// Shows or changes where the bot talks.
    fn change_channels(&self, at: u64, is_direct: bool, rest: &str) -> String {
        // Its own threads belong to the channel that they were begun in.
        let at = self.rooms.channel_of(at).unwrap_or(at);
        let new = match rest.to_ascii_lowercase().as_str() {
            "" => {
                let all: Vec<_> = self.channels().iter().map(|c| format!("<#{c}>")).collect();
                let now = if all.is_empty() { "in all channels of the server that I can see".into() } else { all.join(", ") };
                return format!("I talk here: {now}. `!channels all` or `!channels this` changes it.");
            }
            "all" => HashSet::new(),
            "this" if is_direct => return "Write that in a channel. I always talk with you here.".into(),
            "this" => HashSet::from([at]),
            _ => return "Say `!channels all` or `!channels this`.".into(),
        };
        if let Err(e) = serde_json::to_vec(&new).map_err(std::io::Error::from).and_then(|b| std::fs::write(&self.channels_file, b)) {
            eprintln!("The channels could not be saved: {e}");
            return "That did not work. The log of the bot says why.".into();
        }
        let all = new.is_empty();
        *self.channels() = new;
        if all { "I now talk in all channels of the server that I can see.".into() } else { format!("I now only talk in <#{at}>.") }
    }

    /// Posts an answer in a channel. If others wrote meanwhile, it says which message it is for.
    async fn answer(&self, ctx: &Context, m: &Message, text: &str) {
        let at = m.channel_id;
        let is_newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner).get(&at.get()) == Some(&m.id.get());
        for (n, part) in messages(text).into_iter().enumerate() {
            let new = CreateMessage::new().content(part).allowed_mentions(CreateAllowedMentions::new());
            // It can have been deleted meanwhile.
            let to = MessageReference::new(MessageReferenceKind::Default, at).message_id(m.id).fail_if_not_exists(false);
            let new = if n == 0 && !is_newest { new.reference_message(to) } else { new };
            if let Err(e) = send(&ctx.http, at, new).await {
                eprintln!("Could not post in {at}: {e}");
            }
        }
    }

    fn change_extras(&self, guild: GuildId, change: impl FnOnce(&mut Extras)) {
        change(Arc::make_mut(self.extras.lock().unwrap_or_else(PoisonError::into_inner).entry(guild).or_default()));
    }

    async fn load(&self, found: Vec<Found>) -> Vec<Media> {
        futures::future::join_all(found.into_iter().map(|f| async move {
            let mut picture = match f.picture {
                Some(url) => self.loader.picture(&url).await,
                None => Err("it is no picture".into()),
            };
            let mut text = f.says;
            if let Some(url) = f.text {
                match self.loader.text(&url).await {
                    Ok(t) => text = Some(t),
                    Err(why) => picture = Err(why),
                }
            }
            Media { what: f.what, picture, text }
        }))
        .await
    }

    async fn post(&self, to: u64, text: &str) {
        if let Err(e) = self.posts.post(to, text).await {
            eprintln!("Could not post in {to}: {e}");
        }
    }

    /// Whether this program can do that command.
    fn offers(&self, c: &Command) -> bool {
        match c.name {
            "on" | "off" => self.switch.off.is_some(),
            "model" => self.switch.picked.is_some(),
            "effort" => self.rooms.efforts(),
            "auto" => self.rooms.works(),
            "learned" | "undo-learned" => self.rooms.learns(),
            "tasks" => self.rooms.has_tasks(),
            "tools" | "mcp" => self.rooms.has_brought(),
            "traffic" => self.rooms.has_traffic(),
            "goal" | "decisions" => self.rooms.assistant().is_some(),
            _ => true,
        }
    }

    /// Does a command of the owner. Gives what to post, if anything.
    pub(crate) async fn command(&self, at: u64, in_private: bool, in_thread: bool, c: &Command, rest: &str) -> String {
        if !self.offers(c) {
            return format!("I was started without what `!{}` needs.", c.name);
        }
        if c.in_thread && !in_thread {
            return "Write that in one of my threads, since it is about the conversation there.".into();
        }
        let readers = if in_private { Readers::Owner } else { Readers::Others };
        let was = self.switch.is_on();
        let failed = |e: std::io::Error| {
            eprintln!("Could not switch the model: {e}");
            "That did not work. The log of the bot says why.".to_string()
        };
        match c.name {
            "help" => {
                let each = commands::ALL.iter().filter(|c| self.offers(c)).map(|c| {
                    let takes = if c.takes.is_empty() { String::new() } else { format!(" {}", c.takes) };
                    format!("- `!{}{takes}` {}", c.name, c.about)
                });
                format!("Only you can use these, with `!` or `/`:\n{}", each.collect::<Vec<_>>().join("\n"))
            }
            "status" => {
                let model = self.switch.model().unwrap_or(self.rooms.model_name());
                let how = match self.pause.program() {
                    _ if !was => ", turned off".into(),
                    // Only in private, since it says what its owner does.
                    Some(program) if in_private => format!(", waits until the graphics card is free. {program} needs it"),
                    Some(_) => ", waits until the graphics card is free".into(),
                    None => String::new(),
                };
                let head = format!("Model: {model}{how}");
                // It asks the database.
                let rooms = self.rooms.clone();
                let status = if in_thread { tokio::task::spawn_blocking(move || rooms.status(at)).await.ok() } else { None };
                status.map_or(head.clone(), |s| format!("{head}\n{s}"))
            }
            "auto" => {
                // The history of decisions is in the database, which can take its time.
                let (rooms, rest) = (self.rooms.clone(), rest.to_string());
                tokio::task::spawn_blocking(move || rooms.auto(&rest)).await.unwrap_or_else(|_| "That did not work.".into())
            }
            "learned" => self.rooms.learned(readers, None),
            "undo-learned" => self.rooms.learned(readers, Some(rest)),
            "tasks" => self.rooms.tasks(readers, rest),
            "tools" | "mcp" => match self.rooms.brought(readers) {
                Ok(keep) => brought(self.posts.as_ref(), at, keep, c.name, rest).await,
                Err(why) => why,
            },
            "traffic" => {
                let (rooms, rest) = (self.rooms.clone(), rest.to_string());
                tokio::task::spawn_blocking(move || rooms.traffic(readers, &rest)).await.unwrap_or_else(|_| "That did not work.".into())
            }
            "decisions" if readers == Readers::Others => self.rooms.decisions(readers, rest),
            "decisions" => {
                let (rooms, rest) = (self.rooms.clone(), rest.to_string());
                let said = tokio::task::spawn_blocking(move || rooms.decisions(readers, &rest)).await.unwrap_or_else(|_| "That did not work.".into());
                as_it_is(self.posts.as_ref(), at, said).await.unwrap_or_else(|e| e)
            }
            "goal" => {
                let said = self.rooms.goal(readers, rest).await;
                as_it_is(self.posts.as_ref(), at, said).await.unwrap_or_else(|e| e)
            }
            "channels" => self.change_channels(at, in_private, rest),
            "on" if was && self.pause.is_on() => "I'm on, but the graphics card is busy. I go on by myself when it's free.".into(),
            "on" if was => "I'm on already.".into(),
            "on" => self.switch.turn(true).map_or_else(failed, |()| "I'm turning on. That can take a minute or two.".into()),
            "off" if !was => "I'm off already. `!on` turns me on again.".into(),
            "off" => {
                let done = self.switch.turn(false).map_or_else(failed, |()| "I'm turning off. `!on` turns me on again.".into());
                self.rooms.stop_all();
                done
            }
            "model" if rest.is_empty() => {
                let now = self.switch.model();
                let all = self.switch.models.iter().map(|m| if Some(m.as_str()) == now { format!("- **{m}** (in use)") } else { format!("- {m}") });
                format!("{}\n`!model NAME` changes to another one.", all.collect::<Vec<_>>().join("\n"))
            }
            "model" => match self.switch.known(rest) {
                None => format!("I don't have that model. There are: {}", self.switch.models.join(", ")),
                Some(new) if self.switch.model() == Some(new) => format!("I'm using {new} already."),
                Some(new) => {
                    let then = if was { "That can take a minute or two." } else { "I'm off, so it loads after `!on`." };
                    let done = self.switch.pick(new).map_or_else(failed, |()| format!("I'm changing to {new}. {then}"));
                    self.rooms.stop_all();
                    done
                }
            },
            // The model does the work of these.
            "compact" | "continue" if !was => "I'm turned off right now. `!on` turns me on.".into(),
            "compact" | "continue" if self.pause.is_on() => "The graphics card is busy right now. Try again when it's free.".into(),
            name => self.rooms.command(at, name, rest).await,
        }
    }

    /// Whether this is where the bot talks without being mentioned: one of its threads, the direct messages of its owner, or a
    /// channel in which it talks like everyone else.
    fn is_room(&self, at: u64, by: u64, guild: Option<GuildId>, open: bool) -> bool {
        open || self.rooms.knows(at, &self.channels()) || (guild.is_none() && by == self.owner)
    }

    /// The owner works in direct messages and in channels, too.
    fn settle(&self, at: u64, by: u64, guild: Option<GuildId>, open: bool) {
        let (is_direct, server) = (guild.is_none() && by == self.owner, guild.map(GuildId::get));
        let kept = if open || is_direct {
            self.rooms.keep_direct(at, server)
        } else if server.is_some() {
            self.rooms.settle(at, server)
        } else {
            Ok(())
        };
        if let Err(e) = kept {
            eprintln!("The conversation in {at} could not be saved: {e}");
        }
    }

    /// A slash command of Discord.
    async fn slash(&self, ctx: &Context, i: &CommandInteraction) {
        let (at, by) = (i.channel_id.get(), i.user.id.get());
        let here = self.talks_in(ctx, at, i.guild_id).await;
        let open = here && !self.threads;
        let in_thread = self.is_room(at, by, i.guild_id, open);
        if by == self.owner {
            self.settle(at, by, i.guild_id, open);
        }
        let refused = match commands::ALL.iter().find(|c| c.name == i.data.name) {
            _ if by != self.owner => Err("Only my owner can use my commands. Mention me to talk with me."),
            Some(c) if in_thread || here || c.name == "channels" => Ok(c),
            Some(_) => Err("I only work in my channels and their threads."),
            None => Err("I don't know this command."),
        };
        let c = match refused {
            Ok(c) => c,
            Err(why) => {
                let only_them = CreateInteractionResponseMessage::new().content(why).ephemeral(true);
                let _ = i.create_response(&ctx.http, CreateInteractionResponse::Message(only_them)).await;
                return;
            }
        };
        if let Err(e) = i.defer(&ctx.http).await {
            eprintln!("Could not take a command: {e}");
            return;
        }
        let rest = i.data.options.first().and_then(|o| if let CommandDataOptionValue::String(s) = &o.value { Some(s.trim()) } else { None });
        let said = self.command(at, i.guild_id.is_none(), in_thread, c, rest.unwrap_or_default()).await;
        let said = if said.trim().is_empty() { "Done.".into() } else { said };
        for (n, part) in messages(&said).into_iter().enumerate() {
            let none = CreateAllowedMentions::new();
            let sent = match n {
                0 => i.edit_response(&ctx.http, EditInteractionResponse::new().content(part.clone()).allowed_mentions(none)).await.map(drop),
                _ => i.create_followup(&ctx.http, CreateInteractionResponseFollowup::new().content(part.clone()).allowed_mentions(none)).await.map(drop),
            };
            // Discord only waits 15 minutes for these, and a turn can take longer.
            if sent.is_err() {
                self.post(at, &part).await;
            }
        }
    }

    /// The owner put a thumb on a message, or took it back. If that is an answer of the bot, it is what they think of it.
    async fn rated(&self, ctx: &Context, r: &Reaction, is_there: bool) {
        let Some(good) = thumb(&r.emoji).filter(|_| r.user_id.is_some_and(|by| by.get() == self.owner)) else { return };
        let at = r.channel_id.get();
        if !self.is_room(at, self.owner, r.guild_id, !self.threads && self.talks_in(ctx, at, r.guild_id).await) {
            return;
        }
        match r.message(&ctx.http).await {
            Ok(m) if Some(&m.author.id) == self.me.get() => {
                let posted = std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(m.timestamp.unix_timestamp()).unwrap_or(0));
                self.rooms.rates(at, &m.content, posted, is_there.then_some(good), good).await;
            }
            Ok(_) => {}
            Err(e) => eprintln!("A thumb in {at} could not be noted: {e}"),
        }
    }

    async fn hear(&self, ctx: &Context, m: &Message) {
        let Some(me) = self.me.get().filter(|_| is_by_a_person(m)) else { return };
        let (at, by) = (m.channel_id.get(), m.author.id.get());
        let text = without_mention(&m.content, *me);
        let command = commands::read(&text).filter(|_| by == self.owner);
        // Before anything is awaited, so that the messages stay in the order in which they came.
        let mut place = self.rooms.line_up(at, by);
        let here = self.talks_in(ctx, at, m.guild_id).await;
        // There, the bot talks like everyone else.
        let open = here && !self.threads;
        let in_thread = self.is_room(at, by, m.guild_id, open);
        if let Some((c, rest)) = command.filter(|(c, _)| in_thread || here || c.name == "channels") {
            drop(place);
            self.settle(at, by, m.guild_id, open);
            let answer = self.command(at, m.guild_id.is_none(), in_thread, c, rest).await;
            return self.post(at, &answer).await;
        }
        let mentioned = m.mentions.iter().any(|u| u.id == *me);
        let called = here && (mentioned || !self.only_mentions);
        if !called && (open || !in_thread) {
            return;
        }
        self.settle(at, by, m.guild_id, open);
        newer(&self.newest, at, m.id.get());
        // Nobody who just talks in the channel wants to hear about the bot.
        let is_for_me = mentioned || !open;
        let found = media_of(m);
        if text.is_empty() && found.is_empty() {
            if mentioned && here {
                drop(place);
                self.post(at, "Mention me together with your question.").await;
            }
            return;
        }
        // What just goes on in a channel is not answered hours later, and counts for no limit. The next message that is heard brings the end of
        // it along.
        if self.pause.is_on() && !is_for_me && by != self.owner {
            return;
        }
        if by != self.owner {
            let may = self.limits.lock().unwrap_or_else(PoisonError::into_inner).take(by, Instant::now());
            if let May::No(why) = may {
                if let Some(why) = why.filter(|_| is_for_me) {
                    drop(place);
                    self.post(at, why).await;
                }
                return;
            }
        }
        if !self.switch.is_on() {
            if is_for_me || by == self.owner {
                drop(place);
                self.post(at, "I'm turned off right now. My owner can turn me on with `!on`.").await;
            }
            return;
        }
        let earlier = if in_thread && !open { String::new() } else { self.earlier(ctx, m, at).await };
        // Heard at the next step, without waiting for the end.
        if in_thread && by == self.owner && found.is_empty() && self.rooms.steer(at, &text, &earlier, &place).await {
            drop(place);
            let _ = m.react(&ctx.http, ReactionType::Unicode("📨".into())).await;
            return;
        }
        let thread = if in_thread {
            at
        } else {
            let new = CreateThread::new(if text.is_empty() { "Media".into() } else { line(&text, 80) }).auto_archive_duration(AutoArchiveDuration::OneDay);
            match soon(m.channel_id.create_thread_from_message(&ctx.http, m.id, new)).await.unwrap_or_else(|| Err(serenity::Error::Other("Discord did not answer"))) {
                Ok(t) => t.id.get(),
                Err(e) => {
                    eprintln!("Could not begin a thread in {at}: {e}");
                    return self.post(at, "I can't begin a thread here. The log of the bot says why.").await;
                }
            }
        };
        if !in_thread {
            // From here on, what else comes in the channel is another conversation. In the new one, this message is the first.
            place = self.rooms.line_up(thread, by);
            if let Err(e) = self.rooms.keep(thread, at, Some(m.guild_id.map_or(0, GuildId::get))) {
                eprintln!("The thread {thread} could not be saved: {e}");
            }
        }
        // Shows that the message was seen, also while others are before it. In a channel, typing says enough.
        let seen = ReactionType::Unicode("👀".into());
        if !open {
            let _ = soon(m.react(&ctx.http, seen.clone())).await;
        }
        // Nobody types and then says nothing, each time that someone else speaks.
        let types = async {
            if !is_for_me && by != self.owner {
                std::future::pending::<()>().await;
            }
            loop {
                self.pause.wait().await;
                let typing = ChannelId::new(thread).start_typing(&ctx.http);
                self.pause.begins().await;
                typing.stop();
            }
        };
        let guild = m.guild_id.unwrap_or_default();
        let extras = self.extras.lock().unwrap_or_else(PoisonError::into_inner).get(&guild).cloned().unwrap_or_default();
        // Loaded once it is this message's turn, so that the next one can't overtake it.
        let message = (at, m.id.get());
        let came = Box::pin(async move { Came { message, extras, media: self.load(found).await } });
        let show = if open { Show::Steps } else { Show::All };
        let said = Said { place: Some(place), earlier, show, by, name: m.author.display_name(), text: &text, came };
        // Typing also stops when it is dropped.
        let (answer, is_none) = tokio::select! {
            answer = self.rooms.hear(thread, said) => answer,
            _ = types => unreachable!("it waits for ever"),
        };
        if is_none && !is_for_me && by != self.owner {
            return;
        }
        if open {
            return self.answer(ctx, m, &answer).await;
        }
        let _ = m.delete_reaction(&ctx.http, None, seen).await;
        self.post(thread, &answer).await;
    }

    /// What people wrote in the channel right before a message, as far as this conversation did not hear it. What the owner said about answers is for no model.
    async fn earlier(&self, ctx: &Context, m: &Message, key: u64) -> String {
        let last = newer(&self.heard, key, m.id.get()).filter(|_| !self.threads);
        let before = soon(m.channel_id.messages(&ctx.http, GetMessages::new().before(m.id).limit(EARLIER))).await.and_then(Result::ok).unwrap_or_default();
        let by_people = before.iter().rev().filter(|m| last.is_none_or(|l| m.id.get() > l) && is_by_a_person(m) && !m.content.trim().is_empty() && !(m.author.id.get() == self.owner && is_feedback(&self.me.get().map_or(m.content.clone(), |me| without_mention(&m.content, *me)))));
        // Nobody else can look like the owner by their name.
        let name = |m: &Message| if m.author.id.get() == self.owner { "[the owner]".into() } else { line(m.author.display_name(), 40).replace('[', "(") };
        by_people.map(|m| format!("{}: {}", name(m), line(&m.content, 400))).collect::<Vec<_>>().join("\n")
    }

    /// The owner answered a question in their own words.
    async fn said(&self, ctx: &Context, m: &ModalInteraction) {
        let Some(("say", id)) = m.data.custom_id.split_once(':') else { return };
        let fields = m.data.components.iter().flat_map(|r| &r.components);
        let text = fields.filter_map(|f| if let ActionRowComponent::InputText(t) = f { t.value.clone() } else { None }).collect::<String>();
        let new = CreateInteractionResponseMessage::new;
        let response = match self.desk.say(m.user.id.get(), id, text.trim()) {
            Clicked::NotOwner => CreateInteractionResponse::Message(new().content("Only my owner can answer this.").ephemeral(true)),
            how => {
                let end = if how == Clicked::Over { "Nobody waits for this answer any more.".into() } else { format!("Answered: {}", line(&text, 200)) };
                let was = m.message.as_ref().map(|m| line_ends(&m.content)).unwrap_or_default();
                CreateInteractionResponse::UpdateMessage(new().content(format!("{was}\n**{end}**")).components(vec![]).allowed_mentions(CreateAllowedMentions::new()))
            }
        };
        if let Err(e) = m.create_response(&ctx.http, response).await {
            eprintln!("Could not show an answer: {e}");
        }
    }

    async fn click(&self, ctx: &Context, c: &ComponentInteraction) {
        let values = if let ComponentInteractionDataKind::StringSelect { values } = &c.data.kind { values.as_slice() } else { &[] };
        if let Some(("say", id)) = c.data.custom_id.split_once(':') {
            let (response, label) = match c.user.id.get() == self.owner {
                false => (Some("Only my owner can answer this."), ""),
                true => (None, if c.message.content.contains("May I run") { "No, because" } else { "Your answer" }),
            };
            let response = match response {
                Some(why) => CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(why).ephemeral(true)),
                None => {
                    let field = CreateInputText::new(InputTextStyle::Paragraph, label, "text").max_length(1_000);
                    CreateInteractionResponse::Modal(CreateModal::new(format!("say:{id}"), "In your own words").components(vec![CreateActionRow::InputText(field)]))
                }
            };
            if let Err(e) = c.create_response(&ctx.http, response).await {
                eprintln!("Could not ask for an answer: {e}");
            }
            return;
        }
        let (picked, id) = match c.data.custom_id.split_once(':') {
            Some(("yes", id)) => (vec![1], id),
            Some(("no", id)) => (vec![0], id),
            Some(("menu", id)) => (values.iter().filter_map(|v| v.parse().ok()).collect(), id),
            Some((n, id)) => match n.parse() {
                Ok(n) => (vec![n], id),
                Err(_) => return,
            },
            _ => return,
        };
        let end = match c.data.custom_id.split_once(':') {
            Some(("yes", _)) => "Allowed once.",
            Some(("no", _)) => "Not allowed.",
            _ => "Answered.",
        };
        let new = CreateInteractionResponseMessage::new;
        let done = |end: &str| {
            let text = format!("{}\n**{end}**", c.message.content);
            CreateInteractionResponse::UpdateMessage(new().content(text).components(vec![]).allowed_mentions(CreateAllowedMentions::new()))
        };
        let response = match self.desk.pick(c.user.id.get(), id, picked) {
            Clicked::NotOwner => CreateInteractionResponse::Message(new().content("Only my owner can answer this.").ephemeral(true)),
            Clicked::Over => done("Nobody waits for this answer any more."),
            Clicked::Answered => done(end),
        };
        if let Err(e) = c.create_response(&ctx.http, response).await {
            eprintln!("Could not show an answer: {e}");
        }
    }
}

#[serenity::async_trait]
impl EventHandler for Bot {
    async fn ready(&self, ctx: Context, ready: Ready) {
        let _ = self.me.set(ready.user.id);
        let all = commands::ALL.iter().filter(|c| self.offers(c)).map(|c| {
            let new = CreateCommand::new(c.name).description(c.about);
            if c.takes.is_empty() {
                return new;
            }
            let needed = !c.takes.starts_with('[');
            new.add_option(CreateCommandOption::new(CommandOptionType::String, "text", c.takes.trim_matches(['[', ']'])).required(needed))
        });
        if let Err(e) = serenity::all::Command::set_global_commands(&ctx.http, all.collect()).await {
            eprintln!("The slash commands could not be set up, so only those with ! work: {e}");
        }
        println!("{} is there.", line(&ready.user.name, 40));
    }

    async fn guild_create(&self, _: Context, g: Guild, _: Option<bool>) {
        self.change_extras(g.id, |e| (e.emojis, e.stickers) = (emojis(g.emojis.values()), stickers(g.stickers.values())));
    }

    async fn guild_emojis_update(&self, _: Context, guild: GuildId, now: HashMap<EmojiId, serenity::all::Emoji>) {
        self.change_extras(guild, |e| e.emojis = emojis(now.values()));
    }

    async fn guild_stickers_update(&self, _: Context, guild: GuildId, now: HashMap<StickerId, Sticker>) {
        self.change_extras(guild, |e| e.stickers = stickers(now.values()));
    }

    async fn message(&self, ctx: Context, m: Message) {
        self.hear(&ctx, &m).await;
    }

    async fn reaction_add(&self, ctx: Context, r: Reaction) {
        self.rated(&ctx, &r, true).await;
    }

    async fn reaction_remove(&self, ctx: Context, r: Reaction) {
        self.rated(&ctx, &r, false).await;
    }

    async fn interaction_create(&self, ctx: Context, i: Interaction) {
        match i {
            Interaction::Component(c) => self.click(&ctx, &c).await,
            Interaction::Modal(m) => self.said(&ctx, &m).await,
            Interaction::Command(c) => self.slash(&ctx, &c).await,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(more: serde_json::Value) -> Message {
        let mut all = json!({
            "id": "3", "channel_id": "4", "author": {"id": "2", "username": "u", "discriminator": "0", "avatar": null}, "content": "",
            "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "embeds": [], "pinned": false, "type": 0, "attachments": []
        });
        all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        serde_json::from_value(all).unwrap()
    }

    #[test]
    fn what_the_owner_says_of_an_answer_is_known_among_other_messages() {
        assert!(is_feedback("!bad style too long") && is_feedback(&without_mention("<@7> !good", UserId::new(7))));
        assert!(!is_feedback("that is bad") && !is_feedback("!badly done") && !is_feedback("!stop"));
    }

    #[test]
    fn a_thumb_of_any_color_is_one() {
        let is = |t: &str| thumb(&ReactionType::Unicode(t.into()));
        assert_eq!([is("\u{1f44d}"), is("\u{1f44e}\u{1f3fd}"), is("\u{1f440}"), is("")], [Some(true), Some(false), None, None]);
    }

    #[test]
    fn only_what_people_write_is_heard() {
        let is = |more| is_by_a_person(&message(more));
        assert!(is(json!({})) && is(json!({"type": 19})));
        // The new name of a thread, a pinned message, a webhook, and another bot.
        assert!(!is(json!({"type": 4, "content": "Solved"})) && !is(json!({"type": 6})) && !is(json!({"webhook_id": "9"})));
        assert!(!is(json!({"author": {"id": "2", "username": "u", "discriminator": "0", "avatar": null, "bot": true}})));
    }

    #[test]
    fn media_is_found_in_a_message() {
        let file = |name: &str, kind: &str| json!({
            "id": "5", "filename": name, "size": 2500, "content_type": kind, "url": format!("https://cdn.discordapp.com/{name}?ex=1"),
            "proxy_url": format!("https://media.discordapp.net/{name}?ex=1")
        });
        let m = message(json!({
            "attachments": [file("a.png", "image/png"), file("b.mp4", "video/mp4"), file("c.txt", "text/plain; charset=utf-8")],
            "sticker_items": [{"id": "9", "name": "wave", "format_type": 1}]
        }));
        let all: Vec<_> = media_of(&m).into_iter().map(|f| (f.what, f.picture, f.text)).collect();
        assert_eq!(all[0], ("image \"a.png\", 3 KB".into(), Some("https://cdn.discordapp.com/a.png?ex=1".into()), None));
        assert_eq!(all[1].1.as_deref(), Some("https://media.discordapp.net/b.mp4?ex=1&format=jpeg"));
        assert_eq!(all[2], ("text \"c.txt\", 3 KB".into(), None, Some("https://cdn.discordapp.com/c.txt?ex=1".into())));
        assert!(all[3].0 == "sticker \"wave\"" && all[3].1.as_ref().unwrap().contains("/9.png"), "{all:?}");
        let all = media_of(&message(json!({"sticker_items": [{"id": "9", "name": "wave", "format_type": 4}]})));
        assert_eq!(all[0].picture.as_deref(), Some("https://media.discordapp.net/stickers/9.gif"));
    }

    #[test]
    fn the_text_of_a_message_that_was_passed_on_is_kept_apart() {
        let of = json!({"message": {"content": "Meet at 8", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "mentions": [], "attachments": [], "embeds": [], "type": 0, "flags": 0}});
        let all = media_of(&message(json!({"message_snapshots": [of.clone()]})));
        assert!(all.len() == 1 && all[0].what.contains("passed on") && all[0].says.as_deref() == Some("Meet at 8"));
        // It takes the place of no picture.
        let files: Vec<_> = (0..5).map(|n| json!({"id": "5", "filename": format!("{n}.png"), "size": 1, "content_type": "image/png", "url": "u", "proxy_url": "u"})).collect();
        let mut of = of;
        of["message"]["attachments"] = json!(files);
        assert_eq!(media_of(&message(json!({"message_snapshots": [of]}))).iter().filter(|f| f.picture.is_some()).count(), EACH);
    }

    /// Answers with these states, one for each request, and gives the requests back.
    fn discord(states: &'static [u16]) -> (Http, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let http = serenity::all::HttpBuilder::new("t").proxy(format!("http://{}", server.local_addr().unwrap())).ratelimiter_disabled(true).build();
        let answers = std::thread::spawn(move || {
            let answer = |state: &u16| {
                let (mut to, _) = server.accept().unwrap();
                let (mut got, mut part) = (String::new(), [0; 4096]);
                while !got.contains("\r\n\r\n") || !got.trim_end().ends_with('}') {
                    let n = to.read(&mut part).unwrap();
                    assert!(n > 0, "{got}");
                    got += &String::from_utf8_lossy(&part[..n]);
                }
                let body = if *state == 200 { serde_json::to_string(&message(json!({}))).unwrap() } else { json!({"code": 0, "message": "no"}).to_string() };
                write!(to, "HTTP/1.1 {state} X\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
                got.split_once("\r\n\r\n").unwrap().1.to_string()
            };
            states.iter().map(answer).collect()
        });
        (http, answers)
    }

    #[tokio::test]
    async fn a_message_that_does_not_get_through_is_sent_again() {
        let (http, answers) = discord(&[503, 200]);
        assert_eq!(Posts::new(Arc::new(http)).post(4, "hello").await, Ok(()));
        // As the same message, so that nobody reads it twice.
        let sent = answers.join().unwrap();
        assert!(sent[0].contains("hello") && sent[0].contains("\"enforce_nonce\":true") && sent[0] == sent[1], "{sent:?}");
        // Not one that Discord does not want.
        let (http, answers) = discord(&[403]);
        assert!(Posts::new(Arc::new(http)).post(4, "hello").await.is_err());
        answers.join().unwrap();
    }

    #[tokio::test]
    async fn a_part_that_discord_refuses_does_not_take_the_others_along() {
        let long = format!("{}{}{}", "one ".repeat(475), "two ".repeat(475), "end");
        let (http, answers) = discord(&[200, 403, 200, 200]);
        assert_eq!(Posts::new(Arc::new(http)).post(4, &long).await, Ok(()));
        let sent = answers.join().unwrap();
        assert!(sent[1].contains("two") && sent[2].contains("\"end\"") && sent[3].contains("did not take a part"), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_parts_that_are_missing_are_sent_again() {
        let long = format!("{}{}", "one ".repeat(475), "two");
        // The second part fails each time, and the text is tried again later.
        let (http, answers) = discord(&[200, 503, 503, 503, 503, 503, 503, 200]);
        let posts = Posts::new(Arc::new(http));
        assert!(posts.post(4, &long).await.is_err());
        assert_eq!(posts.post(4, &long).await, Ok(()));
        let sent = answers.join().unwrap();
        assert_eq!((sent.len(), sent.iter().filter(|s| s.contains("one ")).count()), (8, 1));
    }

    #[test]
    fn only_the_newest_message_is_kept() {
        let all = Mutex::default();
        assert_eq!([5, 7, 6].map(|m| newer(&all, 1, m)), [None, Some(5), Some(7)]);
        assert_eq!(newer(&all, 1, 8), Some(7));
    }

    #[test]
    fn only_the_mention_of_the_bot_goes() {
        assert_eq!(without_mention("<@7> hi <@8>", UserId::new(7)), "hi <@8>");
        assert_eq!(without_mention("<@!7>", UserId::new(7)), "");
    }
}
