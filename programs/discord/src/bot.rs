//! The connection to Discord.

use crate::ask::{Channel, Clicked, Desk};
use crate::limits::{Limits, May};
use crate::media::{Emoji, Extras, Loader, Media, EACH};
use crate::rooms::{Rooms, Said};
use crate::text::{line, messages};
use futures::future::BoxFuture;
use serenity::all::{
    Attachment, AutoArchiveDuration, ButtonStyle, ChannelId, ComponentInteraction, Context, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, CreateThread, EmojiId, EventHandler, GatewayIntents, Guild, GuildId, Http,
    Interaction, Message, MessageType, ReactionType, Ready, Sticker, StickerFormatType, StickerId, StickerItem, UserId,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// What the owner writes to stop the work in a thread.
const STOP: &str = "!stop";

pub fn intents() -> GatewayIntents {
    GatewayIntents::GUILDS | GatewayIntents::GUILD_EMOJIS_AND_STICKERS | GatewayIntents::GUILD_MESSAGES | GatewayIntents::MESSAGE_CONTENT
}

/// Posts through the API of Discord. Nothing that the bot posts pings anyone, but for a question to the owner.
pub struct Posts(pub Arc<Http>);

impl Channel for Posts {
    fn post<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for part in messages(text) {
                let message = CreateMessage::new().content(part).allowed_mentions(CreateAllowedMentions::new());
                ChannelId::new(thread).send_message(&self.0, message).await.map_err(|e| e.to_string())?;
            }
            Ok(())
        })
    }

    fn ask<'a>(&'a self, thread: u64, owner: u64, text: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let button = |kind: &str, label: &str, style| CreateButton::new(format!("{kind}:{id}")).label(label).style(style);
            let buttons = vec![button("yes", "Allow once", ButtonStyle::Success), button("no", "Don't allow", ButtonStyle::Danger)];
            let message = CreateMessage::new()
                .content(format!("<@{owner}> {text}"))
                .allowed_mentions(CreateAllowedMentions::new().users([UserId::new(owner)]))
                .components(vec![CreateActionRow::Buttons(buttons)]);
            ChannelId::new(thread).send_message(&self.0, message).await.map(drop).map_err(|e| e.to_string())
        })
    }

    fn react<'a>(&'a self, channel: u64, message: u64, emoji: &'a Emoji) -> BoxFuture<'a, Result<(), String>> {
        let emoji = match emoji.clone() {
            Emoji::Unicode(text) => ReactionType::Unicode(text),
            Emoji::Custom { id, name, animated } => ReactionType::Custom { animated, id: EmojiId::new(id), name: Some(name) },
        };
        Box::pin(async move { ChannelId::new(channel).create_reaction(&self.0, message, emoji).await.map_err(|e| e.to_string()) })
    }

    fn sticker(&self, thread: u64, id: u64) -> BoxFuture<'_, Result<(), String>> {
        let message = CreateMessage::new().add_sticker_id(StickerId::new(id));
        Box::pin(async move { ChannelId::new(thread).send_message(&self.0, message).await.map(drop).map_err(|e| e.to_string()) })
    }

    fn file<'a>(&'a self, thread: u64, name: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), String>> {
        let message = CreateMessage::new().add_file(CreateAttachment::bytes(bytes, name));
        Box::pin(async move { ChannelId::new(thread).send_message(&self.0, message).await.map(drop).map_err(|e| e.to_string()) })
    }
}

/// What came with a message, and where a picture of it is, if there is one.
fn media_of(m: &Message) -> Vec<(String, Option<String>)> {
    // A message that was passed on has its media in the original.
    let passed_on = m.message_snapshots.iter();
    let files = m.attachments.iter().chain(passed_on.clone().flat_map(|s| &s.attachments)).map(of_file);
    let stickers = m.sticker_items.iter().map(|s| (format!("sticker \"{}\"", line(&s.name, 40)), picture_of(s)));
    // Such as a GIF that was picked from Discord's list, which is a link.
    let links = m.embeds.iter().chain(passed_on.flat_map(|s| &s.embeds)).filter_map(|e| {
        let still = e.thumbnail.as_ref().and_then(|t| t.proxy_url.clone()).or(e.image.as_ref().and_then(|i| i.proxy_url.clone()))?;
        Some((format!("preview of the link {}", line(e.url.as_deref().unwrap_or("in the message"), 200)), Some(still)))
    });
    files.chain(stickers).chain(links).take(EACH).collect()
}

/// Discord has GIF stickers on its other server alone, which the library does not know.
fn picture_of(s: &StickerItem) -> Option<String> {
    match s.format_type {
        StickerFormatType::Gif => Some(format!("https://media.discordapp.net/stickers/{}.gif", s.id)),
        _ => s.image_url(),
    }
}

fn of_file(a: &Attachment) -> (String, Option<String>) {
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
    (what, picture)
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

pub struct Bot {
    pub owner: u64,
    /// Where a mention begins a thread.
    pub channels: HashSet<u64>,
    pub rooms: Rooms,
    pub desk: Arc<Desk>,
    pub posts: Arc<dyn Channel>,
    pub limits: Mutex<Limits>,
    pub me: OnceLock<UserId>,
    pub loader: Loader,
    /// What each server has.
    pub extras: Mutex<HashMap<GuildId, Arc<Extras>>>,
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

impl Bot {
    fn change_extras(&self, guild: GuildId, change: impl FnOnce(&mut Extras)) {
        change(Arc::make_mut(self.extras.lock().unwrap_or_else(PoisonError::into_inner).entry(guild).or_default()));
    }

    async fn load(&self, found: Vec<(String, Option<String>)>) -> Vec<Media> {
        futures::future::join_all(found.into_iter().map(|(what, url)| async move {
            let picture = match url {
                Some(url) => self.loader.picture(&url).await,
                None => Err("it is no picture".into()),
            };
            Media { what, picture }
        }))
        .await
    }

    async fn post(&self, to: u64, text: &str) {
        if let Err(e) = self.posts.post(to, text).await {
            eprintln!("Could not post in {to}: {e}");
        }
    }

    async fn hear(&self, ctx: &Context, m: &Message) {
        let Some(me) = self.me.get().filter(|_| is_by_a_person(m)) else { return };
        let (at, by) = (m.channel_id.get(), m.author.id.get());
        let in_thread = self.rooms.knows(at, &self.channels);
        if !in_thread && !(self.channels.contains(&at) && m.mentions.iter().any(|u| u.id == *me)) {
            return;
        }
        let text = without_mention(&m.content, *me);
        let found = media_of(m);
        if by == self.owner && text == STOP {
            if !self.rooms.stop(by, at) {
                self.post(at, "There is nothing to stop here.").await;
            }
            return;
        }
        let is_empty = text.is_empty() && found.is_empty();
        if is_empty && in_thread {
            return;
        }
        if by != self.owner {
            let may = self.limits.lock().unwrap_or_else(PoisonError::into_inner).take(by, Instant::now());
            if let May::No(why) = may {
                if let Some(why) = why {
                    self.post(at, why).await;
                }
                return;
            }
        }
        if is_empty {
            return self.post(at, "Mention me together with your question, and I answer in a thread.").await;
        }
        let thread = if in_thread {
            at
        } else {
            let new = CreateThread::new(if text.is_empty() { "Media".into() } else { line(&text, 80) }).auto_archive_duration(AutoArchiveDuration::OneDay);
            match m.channel_id.create_thread_from_message(&ctx.http, m.id, new).await {
                Ok(t) => t.id.get(),
                Err(e) => {
                    eprintln!("Could not begin a thread in {at}: {e}");
                    return self.post(at, "I can't begin a thread here. The log of the bot says why.").await;
                }
            }
        };
        if !in_thread {
            if let Err(e) = self.rooms.keep(thread, at) {
                eprintln!("The thread {thread} could not be saved: {e}");
            }
        }
        let typing = ChannelId::new(thread).start_typing(&ctx.http);
        let guild = m.guild_id.unwrap_or_default();
        let extras = self.extras.lock().unwrap_or_else(PoisonError::into_inner).get(&guild).cloned().unwrap_or_default();
        // Loaded once it is this message's turn, so that the next one can't overtake it.
        let media = Box::pin(self.load(found));
        let said = Said { by, name: m.author.display_name(), text: &text, message: (at, m.id.get()), media, extras };
        let answer = self.rooms.hear(thread, said).await;
        typing.stop();
        self.post(thread, &answer).await;
    }

    async fn click(&self, ctx: &Context, c: &ComponentInteraction) {
        let (yes, id) = match c.data.custom_id.split_once(':') {
            Some(("yes", id)) => (true, id),
            Some(("no", id)) => (false, id),
            _ => return,
        };
        let new = CreateInteractionResponseMessage::new;
        let done = |end: &str| {
            let text = format!("{}\n**{end}**", c.message.content);
            CreateInteractionResponse::UpdateMessage(new().content(text).components(vec![]).allowed_mentions(CreateAllowedMentions::new()))
        };
        let response = match self.desk.click(c.user.id.get(), id, yes) {
            Clicked::NotOwner => CreateInteractionResponse::Message(new().content("Only my owner can answer this.").ephemeral(true)),
            Clicked::Over => done("Nobody waits for this answer any more."),
            Clicked::Answered => done(if yes { "Allowed once." } else { "Not allowed." }),
        };
        if let Err(e) = c.create_response(&ctx.http, response).await {
            eprintln!("Could not show an answer: {e}");
        }
    }
}

#[serenity::async_trait]
impl EventHandler for Bot {
    async fn ready(&self, _: Context, ready: Ready) {
        let _ = self.me.set(ready.user.id);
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

    async fn interaction_create(&self, ctx: Context, i: Interaction) {
        if let Interaction::Component(c) = i {
            self.click(&ctx, &c).await;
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
        let all = media_of(&m);
        assert_eq!(all[0], ("image \"a.png\", 3 KB".into(), Some("https://cdn.discordapp.com/a.png?ex=1".into())));
        assert_eq!(all[1].1.as_deref(), Some("https://media.discordapp.net/b.mp4?ex=1&format=jpeg"));
        assert_eq!(all[2], ("text \"c.txt\", 3 KB".into(), None));
        assert!(all[3].0 == "sticker \"wave\"" && all[3].1.as_ref().unwrap().contains("/9.png"), "{all:?}");
        let all = media_of(&message(json!({"sticker_items": [{"id": "9", "name": "wave", "format_type": 4}]})));
        assert_eq!(all[0].1.as_deref(), Some("https://media.discordapp.net/stickers/9.gif"));
    }

    #[test]
    fn only_the_mention_of_the_bot_goes() {
        assert_eq!(without_mention("<@7> hi <@8>", UserId::new(7)), "hi <@8>");
        assert_eq!(without_mention("<@!7>", UserId::new(7)), "");
    }
}
