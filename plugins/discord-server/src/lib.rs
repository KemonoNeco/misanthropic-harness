//! Tools with which an agent looks after Discord servers, through the account of its bot.
//!
//! - They only work while [`Access::owner_asks`] says that the owner of the bot is the one being answered. This is checked here,
//!   and not left to the instructions of the model.
//! - They only reach servers that the owner is a member of, and never direct messages.
//! - Reading needs no yes, if the program allows [`READING`]. All else is for the guard of the harness to decide, which also
//!   learns what is deleted for good, can't be taken back or changes who may do what.
//! - What Discord gives back is by others, like a web page.

mod act;
mod api;
mod read;
#[cfg(test)]
mod tests;

pub use api::{Api, Failed, Rest};

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::XEffect;
use misan_harness::tools::{Access as Touches, Output, Plan, Spec, Tool};
use reqwest::Method;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

/// Rules for the calls that only look, which a program can allow.
pub const READING: [&str; 2] = ["DiscordRead", "DiscordApi(GET)"];

/// What the tools of one conversation work for.
#[derive(Clone)]
pub struct Access {
    pub api: Arc<dyn Api>,
    pub owner: u64,
    /// Whether the message that is being answered is by the owner.
    pub owner_asks: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The channel and id of that message. The channel is meant if a call names none. The id is 0 if there is no message.
    pub here: Arc<dyn Fn() -> (u64, u64) + Send + Sync>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Read,
    Member,
    Message,
    Channel,
    Role,
    Any,
}

pub struct ServerTool {
    kind: Kind,
    spec: Spec,
    access: Access,
}

/// The permissions of Discord, in the order of their bits. An empty name is a bit that stands for none.
const PERMISSIONS: [&str; 53] = [
    "create_invite", "kick_members", "ban_members", "administrator", "manage_channels", "manage_server", "add_reactions",
    "view_audit_log", "priority_speaker", "stream", "view_channel", "send_messages", "send_tts", "manage_messages", "embed_links",
    "attach_files", "read_history", "mention_everyone", "external_emojis", "view_insights", "connect", "speak", "mute_members",
    "deafen_members", "move_members", "use_voice_activity", "change_nickname", "manage_nicknames", "manage_roles", "manage_webhooks",
    "manage_expressions", "use_commands", "request_to_speak", "manage_events", "manage_threads", "create_public_threads",
    "create_private_threads", "external_stickers", "send_in_threads", "use_activities", "moderate_members", "view_monetization_analytics",
    "use_soundboard", "create_expressions", "create_events", "external_sounds", "send_voice_messages", "", "set_voice_channel_status",
    "send_polls", "use_external_apps", "pin_messages", "bypass_slowmode",
];

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn of(kind: &str, about: &str) -> Value {
    json!({"type": kind, "description": about})
}

fn one_of(all: &[&str]) -> Value {
    json!({"type": "string", "enum": all})
}

fn names(about: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": format!("{about}. Names: {}", PERMISSIONS.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(", "))})
}

const ID: &str = "string";

fn spec(kind: Kind) -> Spec {
    let server = || of(ID, "Server id. Default: the one of this channel");
    let channel = || of(ID, "Channel or thread id. Default: this one");
    let reason = || of("string", "For the audit log of the server");
    match kind {
        Kind::Read => Spec::new(
            "DiscordRead",
            "Looks at a Discord server: its servers, settings, channels, roles, members, one member, the messages or pins of a channel, bans, the audit log, invites and threads.",
            schema(
                json!({
                    "what": one_of(&["servers", "server", "channels", "roles", "members", "member", "messages", "pins", "bans", "audit_log", "invites", "threads"]),
                    "server": server(),
                    "channel": channel(),
                    "user": of(ID, "For member: the user id"),
                    "search": of("string", "For members: how a name begins. For messages: text, a name or a user id that they must have"),
                    "limit": of("integer", "How many at most. Default: 30"),
                    "before": of(ID, "For messages: only those before this message id"),
                }),
                &["what"],
            ),
        ),
        Kind::Member => Spec::new(
            "DiscordMember",
            "Moderates a member of a server: timeout, untimeout, kick, ban, unban, nickname, add_role or remove_role.",
            schema(
                json!({
                    "action": one_of(&["timeout", "untimeout", "kick", "ban", "unban", "nickname", "add_role", "remove_role"]),
                    "user": of(ID, "User id"),
                    "server": server(),
                    "minutes": of("integer", "For timeout: 1 to 40320"),
                    "delete_days": of("integer", "For ban: also deletes their messages of this many days, 0 to 7. Default: 0"),
                    "role": of(ID, "For add_role and remove_role: the role id"),
                    "name": of("string", "For nickname: the new one. Empty takes it away"),
                    "reason": reason(),
                }),
                &["action", "user"],
            ),
        ),
        Kind::Message => Spec::new(
            "DiscordMessage",
            "Sends a message to another channel, or deletes, pins and unpins messages. purge deletes the newest ones of a channel, which works for those of the last 14 days. To answer here, just answer.",
            schema(
                json!({
                    "action": one_of(&["send", "delete", "purge", "pin", "unpin"]),
                    "channel": channel(),
                    "message": of(ID, "For delete, pin and unpin: the message id"),
                    "text": of("string", "For send. It pings nobody"),
                    "count": of("integer", "For purge: how many, 1 to 100"),
                    "user": of(ID, "For purge: only messages of this user"),
                    "reason": reason(),
                }),
                &["action"],
            ),
        ),
        Kind::Channel => Spec::new(
            "DiscordChannel",
            "Makes, changes or deletes channels, begins threads, makes invites, and sets what a role or member may do in a channel.",
            schema(
                json!({
                    "action": one_of(&["create", "edit", "delete", "thread", "invite", "permissions"]),
                    "text": of("string", "For thread in a forum: what its first post says"),
                    "channel": channel(),
                    "server": server(),
                    "name": of("string", "For create, edit and thread"),
                    "kind": one_of(&["text", "voice", "category", "announcement", "forum", "stage"]),
                    "topic": of("string", "For create and edit"),
                    "category": of(ID, "For create and edit: the category that it is in"),
                    "slowmode": of("integer", "Seconds between messages of one person, 0 to 21600"),
                    "nsfw": of("boolean", "For create and edit"),
                    "archived": of("boolean", "For edit of a thread"),
                    "locked": of("boolean", "For edit of a thread"),
                    "role": of(ID, "For permissions: the role id"),
                    "member": of(ID, "For permissions: the user id, if it is not for a role"),
                    "allow": names("For permissions: what they may then do there. What was set before stays. Without allow, deny and clear, all of it is removed"),
                    "deny": names("For permissions: what they may then not do there"),
                    "clear": names("For permissions: what is then set neither way"),
                    "hours": of("integer", "For invite: how long it lasts. Default: 24, 0 for ever"),
                    "uses": of("integer", "For invite: how often it can be used. Default: 0, without limit"),
                    "reason": reason(),
                }),
                &["action"],
            ),
        ),
        Kind::Role => Spec::new(
            "DiscordRole",
            "Makes, changes or deletes a role of a server. DiscordMember gives it to someone.",
            schema(
                json!({
                    "action": one_of(&["create", "edit", "delete"]),
                    "server": server(),
                    "role": of(ID, "For edit and delete: the role id"),
                    "name": of("string", "For create and edit"),
                    "color": of("string", "Such as #ff8800"),
                    "hoist": of("boolean", "Shown apart in the list of members"),
                    "mentionable": of("boolean", "Anyone can mention it"),
                    "permissions": names("All that the role may do, in place of what it may do now"),
                    "reason": reason(),
                }),
                &["action"],
            ),
        ),
        Kind::Any => Spec::new(
            "DiscordApi",
            "Any other call of Discord's REST API (v10) about a server or channel, such as emojis, events, automod, webhooks or server settings. Use the other Discord tools where they can do it.",
            schema(
                json!({
                    "method": one_of(&["GET", "POST", "PATCH", "PUT", "DELETE"]),
                    "path": of("string", "Begins with /guilds/ID or /channels/ID, such as /guilds/123/emojis. A query can follow"),
                    "body": of("object", "For POST, PATCH and PUT"),
                    "reason": reason(),
                }),
                &["method", "path"],
            ),
        ),
    }
}

/// The tools for one conversation.
pub fn tools(access: Access) -> Vec<ServerTool> {
    let all = [Kind::Read, Kind::Member, Kind::Message, Kind::Channel, Kind::Role, Kind::Any];
    all.into_iter().map(|kind| ServerTool { kind, spec: spec(kind), access: access.clone() }).collect()
}

/// An id of Discord, as text or as a number. It goes into addresses, so it can be digits alone.
fn id(input: &Value, name: &str) -> Result<Option<String>, String> {
    let text = match &input[name] {
        Value::Null => return Ok(None),
        Value::String(s) if s.trim().is_empty() => return Ok(None),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{name} must be an id of Discord, which is digits alone."));
    }
    Ok(Some(text))
}

fn needed(input: &Value, name: &str) -> Result<String, String> {
    id(input, name)?.ok_or_else(|| format!("This needs {name}."))
}

fn text<'a>(input: &'a Value, name: &str) -> Option<&'a str> {
    input[name].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The bits of these permissions, as Discord takes them.
fn bits(input: &Value, name: &str) -> Result<u64, String> {
    let Some(all) = input[name].as_array() else {
        return if input[name].is_null() { Ok(0) } else { Err(format!("{name} is a list of permissions.")) };
    };
    all.iter().try_fold(0, |bits, p| {
        let p = p.as_str().unwrap_or_default().trim().to_ascii_lowercase();
        let at = PERMISSIONS.iter().position(|n| !p.is_empty() && *n == p).ok_or_else(|| format!("There is no permission {p:?}."))?;
        Ok(bits | 1 << at)
    })
}

/// A path of [`Kind::Any`], which can't lead out of a server or a channel.
fn any_path(input: &Value) -> Result<(&str, &'static str, String), String> {
    let path = input["path"].as_str().unwrap_or_default();
    let wrong = || "path begins with /guilds/ID or /channels/ID, with plain words and ids after that.".to_string();
    let (way, query) = path.split_once('?').unwrap_or((path, ""));
    let mut parts = way.strip_prefix('/').ok_or_else(wrong)?.split('/');
    let top = match parts.next() {
        Some("guilds") => "guilds",
        Some("channels") => "channels",
        _ => return Err(wrong()),
    };
    let first = parts.next().filter(|p| (1..=20).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())).ok_or_else(wrong)?;
    // Without dots and escapes, no part can lead elsewhere.
    let plain = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_@".contains(&b));
    if !parts.all(plain) || !query.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=&".contains(&b)) {
        return Err(wrong());
    }
    Ok((path, top, first.into()))
}

fn method(input: &Value) -> Result<Method, String> {
    match input["method"].as_str().unwrap_or_default() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "PATCH" => Ok(Method::PATCH),
        "PUT" => Ok(Method::PUT),
        "DELETE" => Ok(Method::DELETE),
        _ => Err("method is GET, POST, PATCH, PUT or DELETE.".into()),
    }
}

impl Tool for ServerTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        if !(self.access.owner_asks)() {
            return Err("Only your owner can have you do this, and this message is not by them.".into());
        }
        let mut plan: Plan = Touches::Outside.into();
        let action = input["action"].as_str().unwrap_or_default();
        match self.kind {
            Kind::Read => {
                read::check(input)?;
                return Ok(plan);
            }
            Kind::Any => {
                any_path(input)?;
                let method = method(input)?;
                plan.names = vec![method.to_string()];
                if method != Method::GET {
                    // The harness can't tell what such a call does, so the owner sees it.
                    plan.always_ask = true;
                    plan.sends = Some(input["body"].to_string());
                    plan.says = Some(format!("A call of Discord's API: {method} {}", input["path"].as_str().unwrap_or_default()));
                    if method == Method::DELETE {
                        plan.effects = vec![XEffect::PermanentDelete];
                    }
                }
                return Ok(plan);
            }
            Kind::Member | Kind::Message | Kind::Channel | Kind::Role => act::check(self.kind, input)?,
        }
        plan.own_text = true;
        plan.says = Some(act::says(self.kind, input));
        plan.effects = match (self.kind, action) {
            (Kind::Member, "kick") => vec![XEffect::IrreversibleClick],
            (Kind::Member, "ban") if input["delete_days"].as_u64().unwrap_or(0) > 0 => vec![XEffect::IrreversibleClick, XEffect::PermanentDelete],
            (Kind::Member, "ban") => vec![XEffect::IrreversibleClick],
            (Kind::Message, "delete" | "purge") | (Kind::Channel, "delete") => vec![XEffect::PermanentDelete],
            (Kind::Role, "delete") => vec![XEffect::PermanentDelete, XEffect::ModifySecuritySettings],
            (Kind::Member, "add_role" | "remove_role") | (Kind::Channel, "permissions") => vec![XEffect::ModifySecuritySettings],
            (Kind::Role, "create" | "edit") if !input["permissions"].is_null() => vec![XEffect::ModifySecuritySettings],
            _ => vec![],
        };
        // What goes to others, for the guard to look for keys and private things in it.
        let sends: Vec<_> = ["text", "name", "topic", "reason"].iter().filter_map(|n| input[*n].as_str()).collect();
        plan.sends = (!sends.is_empty()).then(|| sends.join("\n"));
        // Who reads the channel of the message reads the answer to it too.
        plan.answers = self.kind == Kind::Message && action == "send" && id(input, "channel")?.is_none_or(|c| c.parse() == Ok((self.access.here)().0));
        // So it needs no yes and no reviewer, as the other ways to post here. A key in the text still does.
        if plan.answers {
            plan.access = Touches::Own;
        }
        Ok(plan)
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (kind, access, input) = (self.kind, self.access.clone(), job.input().clone());
        Box::pin(async move { run(kind, &access, &input).await.into() })
    }
}

/// Does a call. What the guard allowed can have been for someone else by now, so the owner is looked for again.
async fn run(kind: Kind, access: &Access, input: &Value) -> Result<String, String> {
    if !(access.owner_asks)() {
        return Err("Only your owner can have you do this.".into());
    }
    match kind {
        Kind::Read => read::run(access, input).await,
        Kind::Any => any(access, input).await,
        _ => act::run(kind, access, input).await,
    }
}

async fn call(access: &Access, method: Method, path: &str, body: Option<&Value>, reason: Option<&str>) -> Result<Value, String> {
    access.api.call(method, path, body, reason).await.map_err(|e| match e.status {
        0 => e.why,
        403 => format!("Discord did not allow it: {}. The bot lacks a permission for this, or its role is below theirs.", e.why),
        status => format!("Discord did not do it ({status}): {}", e.why),
    })
}

/// A server that these tools may reach: one that the owner is a member of.
async fn owners(access: &Access, server: String) -> Result<String, String> {
    match access.api.call(Method::GET, &format!("/guilds/{server}/members/{}", access.owner), None, None).await {
        Ok(_) => Ok(server),
        Err(e) if e.status == 404 => Err("Your owner is not in that server, so it is left alone.".into()),
        Err(e) => Err(format!("Discord did not say whether your owner is in that server: {}", e.why)),
    }
}

/// The channel that a call is about, with its server, which must be [one of the owner](owners).
async fn channel(access: &Access, input: &Value) -> Result<(String, String), String> {
    let at = id(input, "channel")?.unwrap_or_else(|| (access.here)().0.to_string());
    let found = call(access, Method::GET, &format!("/channels/{at}"), None, None).await?;
    let server = found["guild_id"].as_str().ok_or("That is not a channel of a server.")?.to_string();
    owners(access, server.clone()).await?;
    Ok((at, server))
}

/// The server that a call is about.
async fn server(access: &Access, input: &Value) -> Result<String, String> {
    match id(input, "server")? {
        Some(server) => owners(access, server).await,
        None => Ok(channel(access, &json!({})).await.map_err(|e| format!("{e} Name the server with its id."))?.1),
    }
}

/// Takes out what lets others act as the bot or a webhook.
fn hide_tokens(value: &mut Value) {
    match value {
        Value::Object(all) => {
            let webhook = all.contains_key("token");
            all.remove("token");
            if webhook {
                all.remove("url");
            }
            all.values_mut().for_each(hide_tokens);
        }
        Value::Array(all) => all.iter_mut().for_each(hide_tokens),
        Value::String(s) if s.contains("/api/webhooks/") => *s = "[an address of a webhook]".into(),
        _ => {}
    }
}

async fn any(access: &Access, input: &Value) -> Result<String, String> {
    let (path, top, first) = any_path(input)?;
    let method = method(input)?;
    match top {
        "guilds" => drop(owners(access, first).await?),
        _ => drop(channel(access, &json!({"channel": first})).await?),
    }
    let body = Some(&input["body"]).filter(|b| !b.is_null());
    let mut answer = call(access, method, path, body, text(input, "reason")).await?;
    hide_tokens(&mut answer);
    if answer.is_null() {
        return Ok("Done.".into());
    }
    let all = answer.to_string();
    let short: String = all.chars().take(12_000).collect();
    Ok(if short.len() < all.len() { format!("{short}\n[The rest is left out. Ask for less, such as with ?limit=.]") } else { short })
}
