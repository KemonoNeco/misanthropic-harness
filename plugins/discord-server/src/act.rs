//! What the tools change.

use crate::{bits, call, channel, id, needed, server, text, Access, Kind};
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use serde_json::{json, Map, Value};

/// Discord deletes no messages older than this in one go.
const BULK_DAYS: i64 = 14;
/// The first second of 2015, from which ids of Discord count in milliseconds.
const EPOCH: i64 = 1_420_070_400_000;

fn color(input: &Value) -> Result<Option<u32>, String> {
    let Some(text) = text(input, "color") else { return Ok(None) };
    let hex = text.trim_start_matches('#');
    u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6).map(Some).ok_or_else(|| "color is such as #ff8800.".into())
}

fn within(input: &Value, name: &str, least: u64, most: u64) -> Result<Option<u64>, String> {
    match &input[name] {
        Value::Null => Ok(None),
        v => v.as_u64().filter(|n| (least..=most).contains(n)).map(Some).ok_or_else(|| format!("{name} is a number from {least} to {most}.")),
    }
}

fn required(input: &Value, name: &str) -> Result<(), String> {
    text(input, name).map(drop).ok_or_else(|| format!("This needs {name}."))
}

fn kind_number(input: &Value) -> Result<Option<u64>, String> {
    Ok(Some(match text(input, "kind") {
        None => return Ok(None),
        Some("text") => 0,
        Some("voice") => 2,
        Some("category") => 4,
        Some("announcement") => 5,
        Some("stage") => 13,
        Some("forum") => 15,
        Some(_) => return Err("kind is text, voice, category, announcement, forum or stage.".into()),
    }))
}

/// Whether the arguments of a call are all right, before anyone is asked about it.
pub fn check(kind: Kind, input: &Value) -> Result<(), String> {
    ["server", "channel", "user", "member", "role", "message", "category"].iter().try_for_each(|n| id(input, n).map(drop))?;
    let action = input["action"].as_str().unwrap_or_default();
    match (kind, action) {
        (Kind::Member, "timeout") => {
            needed(input, "user")?;
            within(input, "minutes", 1, 40_320)?.map(drop).ok_or_else(|| "This needs minutes.".into())
        }
        (Kind::Member, "ban") => {
            needed(input, "user")?;
            within(input, "delete_days", 0, 7).map(drop)
        }
        (Kind::Member, "untimeout" | "kick" | "unban") => needed(input, "user").map(drop),
        (Kind::Member, "nickname") => {
            needed(input, "user")?;
            // Without it, one that was forgotten would take the nickname away.
            input["name"].as_str().map(drop).ok_or_else(|| "This needs name. An empty one takes the nickname away.".into())
        }
        (Kind::Member, "add_role" | "remove_role") => needed(input, "user").and(needed(input, "role")).map(drop),
        (Kind::Message, "send") => {
            required(input, "text")?;
            if text(input, "text").is_some_and(|t| t.chars().count() > 2_000) {
                return Err("Discord takes at most 2000 characters.".into());
            }
            Ok(())
        }
        (Kind::Message, "delete" | "pin" | "unpin") => needed(input, "message").map(drop),
        (Kind::Message, "purge") => within(input, "count", 1, 100)?.map(drop).ok_or_else(|| "This needs count.".into()),
        (Kind::Channel, "create") => {
            required(input, "name")?;
            within(input, "slowmode", 0, 21_600)?;
            kind_number(input).map(drop)
        }
        (Kind::Channel, "edit") => within(input, "slowmode", 0, 21_600).map(drop),
        // The channel that is meant by default is the one in which the owner talks, which is too easy to lose.
        (Kind::Channel, "delete") => needed(input, "channel").map(drop),
        (Kind::Channel, "thread") => {
            required(input, "name")?;
            if text(input, "text").is_some_and(|t| t.chars().count() > 2_000) {
                return Err("Discord takes at most 2000 characters.".into());
            }
            Ok(())
        }
        (Kind::Channel, "invite") => within(input, "hours", 0, 168).and(within(input, "uses", 0, 100)).map(drop),
        (Kind::Channel, "permissions") => {
            if id(input, "role")?.is_some() == id(input, "member")?.is_some() {
                return Err("This needs role or member, and not both.".into());
            }
            if bits(input, "allow")? & bits(input, "deny")? != 0 {
                return Err("A permission can't be both in allow and in deny.".into());
            }
            bits(input, "clear").map(drop)
        }
        (Kind::Role, "create" | "edit" | "delete") => {
            if action != "create" {
                needed(input, "role")?;
            }
            color(input).and(bits(input, "permissions")).map(drop)
        }
        _ => Err(format!("There is no action {action:?} here.")),
    }
}

/// The call in words, for the question to the owner.
pub fn says(kind: Kind, input: &Value) -> String {
    let what = match kind {
        Kind::Member => "a member",
        Kind::Message => "messages",
        Kind::Channel => "a channel",
        _ => "a role",
    };
    let all = input.as_object().into_iter().flatten().filter(|(n, _)| *n != "action");
    let each = all.map(|(n, v)| format!("{n}: {}", v.to_string().chars().take(200).collect::<String>())).collect::<Vec<_>>();
    format!("In Discord, {} ({what}). {}", input["action"].as_str().unwrap_or_default(), each.join(", "))
}

/// The id that a message had at this time.
fn id_at(time: Timestamp) -> u64 {
    ((time.as_millisecond() - EPOCH).max(0) as u64) << 22
}

async fn purge(access: &Access, at: &str, input: &Value, reason: Option<&str>) -> Result<String, String> {
    let count = input["count"].as_u64().unwrap_or(0) as usize;
    let user = id(input, "user")?;
    let (here, asked) = (access.here)();
    // Where the owner asked, the newest are their request and what the bot said to it since, such as its question about this very call.
    let asked = Some(asked).filter(|m| *m != 0 && at == here.to_string());
    let bot = match asked {
        Some(_) => call(access, Method::GET, "/users/@me", None, None).await?["id"].as_str().map(String::from),
        None => None,
    };
    let oldest = id_at(Timestamp::now() - SignedDuration::from_hours(BULK_DAYS * 24 - 1));
    let (mut before, mut all) = (None::<String>, vec![]);
    'pages: for _ in 0..10 {
        let older = before.as_ref().map(|b| format!("&before={b}")).unwrap_or_default();
        let page = call(access, Method::GET, &format!("/channels/{at}/messages?limit=100{older}"), None, None).await?;
        let page = page.as_array().cloned().unwrap_or_default();
        for m in &page {
            let found = m["id"].as_str().unwrap_or_default();
            let number = found.parse::<u64>().ok();
            if all.len() == count || number.is_some_and(|n| n < oldest) {
                break 'pages;
            }
            if asked.zip(number).is_some_and(|(asked, n)| n == asked || n > asked && bot.is_some() && m["author"]["id"].as_str() == bot.as_deref()) {
                continue;
            }
            if user.as_deref().is_none_or(|u| m["author"]["id"].as_str() == Some(u)) && !found.is_empty() {
                all.push(found.to_string());
            }
        }
        before = page.last().and_then(|m| m["id"].as_str()).map(String::from);
        if page.len() < 100 {
            break;
        }
    }
    match all.as_slice() {
        [] => return Ok("There was nothing to delete.".into()),
        // Discord wants at least two in one go.
        [one] => call(access, Method::DELETE, &format!("/channels/{at}/messages/{one}"), None, reason).await?,
        many => call(access, Method::POST, &format!("/channels/{at}/messages/bulk-delete"), Some(&json!({"messages": many})), reason).await?,
    };
    Ok(format!("Deleted {} messages.", all.len()))
}

pub async fn run(kind: Kind, access: &Access, input: &Value) -> Result<String, String> {
    check(kind, input)?;
    let action = input["action"].as_str().unwrap_or_default();
    let reason = text(input, "reason");
    let act = |method: Method, path: String, body: Option<Value>| async move { call(access, method, &path, body.as_ref(), reason).await };
    let done = Ok("Done.".to_string());
    match kind {
        Kind::Member => {
            let (at, user) = (server(access, input).await?, needed(input, "user")?);
            let member = format!("/guilds/{at}/members/{user}");
            match action {
                "timeout" => {
                    let until = Timestamp::now() + SignedDuration::from_mins(input["minutes"].as_i64().unwrap_or(0));
                    // Discord takes no more than 28 days, counted by its own clock.
                    let until = until.min(Timestamp::now() + SignedDuration::from_hours(28 * 24) - SignedDuration::from_mins(1));
                    act(Method::PATCH, member, Some(json!({"communication_disabled_until": until.to_string()}))).await?;
                }
                "untimeout" => drop(act(Method::PATCH, member, Some(json!({"communication_disabled_until": null}))).await?),
                "nickname" => drop(act(Method::PATCH, member, Some(json!({"nick": text(input, "name")}))).await?),
                "kick" => drop(act(Method::DELETE, member, None).await?),
                "ban" => {
                    let seconds = input["delete_days"].as_u64().unwrap_or(0) * 24 * 60 * 60;
                    act(Method::PUT, format!("/guilds/{at}/bans/{user}"), Some(json!({"delete_message_seconds": seconds}))).await?;
                }
                "unban" => drop(act(Method::DELETE, format!("/guilds/{at}/bans/{user}"), None).await?),
                _ => {
                    let method = if action == "add_role" { Method::PUT } else { Method::DELETE };
                    act(method, format!("{member}/roles/{}", needed(input, "role")?), None).await?;
                }
            }
            done
        }
        Kind::Message => {
            let mut input = input.clone();
            if action == "send" && id(&input, "channel")?.is_none() {
                input["channel"] = access.answers_in.to_string().into();
            }
            let input = &input;
            let (at, _) = channel(access, input).await?;
            match action {
                "send" => {
                    let body = json!({"content": text(input, "text"), "allowed_mentions": {"parse": []}});
                    let sent = act(Method::POST, format!("/channels/{at}/messages"), Some(body)).await?;
                    let sent = sent["id"].as_str().unwrap_or("?");
                    // Else the answer often says the same once more.
                    let again = if at == access.answers_in.to_string() { " It is in this channel, so don't say it again in your answer." } else { "" };
                    Ok(format!("Sent, as message {sent}.{again}"))
                }
                "purge" => purge(access, &at, input, reason).await,
                _ => {
                    let message = needed(input, "message")?;
                    let (method, path) = match action {
                        "delete" => (Method::DELETE, format!("/channels/{at}/messages/{message}")),
                        "pin" => (Method::PUT, format!("/channels/{at}/pins/{message}")),
                        _ => (Method::DELETE, format!("/channels/{at}/pins/{message}")),
                    };
                    act(method, path, None).await?;
                    done
                }
            }
        }
        Kind::Channel => {
            let mut body = Map::new();
            let mut put = |name: &str, value: Value| {
                if !value.is_null() {
                    body.insert(name.into(), value);
                }
            };
            put("name", json!(text(input, "name")));
            put("topic", input["topic"].clone());
            put("parent_id", json!(id(input, "category")?));
            put("rate_limit_per_user", input["slowmode"].clone());
            put("nsfw", input["nsfw"].clone());
            if action == "create" {
                put("type", json!(kind_number(input)?.unwrap_or(0)));
                let at = server(access, input).await?;
                let made = act(Method::POST, format!("/guilds/{at}/channels"), Some(Value::Object(body))).await?;
                return Ok(format!("Made channel {}.", made["id"].as_str().unwrap_or("?")));
            }
            let (at, _) = channel(access, input).await?;
            match action {
                "edit" => {
                    put("archived", input["archived"].clone());
                    put("locked", input["locked"].clone());
                    if body.is_empty() {
                        return Err("Say what to change.".into());
                    }
                    act(Method::PATCH, format!("/channels/{at}"), Some(Value::Object(body))).await?;
                }
                "delete" => drop(act(Method::DELETE, format!("/channels/{at}"), None).await?),
                "thread" => {
                    let mut at = at;
                    let mut found = act(Method::GET, format!("/channels/{at}"), None).await?;
                    // One is begun in a channel, and not in another thread.
                    if matches!(found["type"].as_u64(), Some(10..=12)) {
                        at = found["parent_id"].as_str().ok_or("That thread is in no channel.")?.to_string();
                        found = act(Method::GET, format!("/channels/{at}"), None).await?;
                    }
                    let name = text(input, "name");
                    let body = match found["type"].as_u64() {
                        // A forum or media channel.
                        Some(15 | 16) => {
                            let first = text(input, "text").ok_or("A thread in a forum needs text, which its first post says.")?;
                            json!({"name": name, "message": {"content": first, "allowed_mentions": {"parse": []}}})
                        }
                        Some(5) => json!({"name": name, "type": 10}),
                        _ => json!({"name": name, "type": 11}),
                    };
                    let made = act(Method::POST, format!("/channels/{at}/threads"), Some(body)).await?;
                    return Ok(format!("Began thread {}.", made["id"].as_str().unwrap_or("?")));
                }
                "invite" => {
                    let body = json!({"max_age": input["hours"].as_u64().unwrap_or(24) * 3600, "max_uses": input["uses"].as_u64().unwrap_or(0)});
                    let made = act(Method::POST, format!("/channels/{at}/invites"), Some(body)).await?;
                    return Ok(format!("https://discord.gg/{}", made["code"].as_str().unwrap_or("?")));
                }
                _ => {
                    let (member, who) = match id(input, "member")? {
                        Some(member) => (1, member),
                        None => (0, needed(input, "role")?),
                    };
                    let (mut allow, mut deny, clear) = (bits(input, "allow")?, bits(input, "deny")?, bits(input, "clear")?);
                    let path = format!("/channels/{at}/permissions/{who}");
                    if allow | deny | clear != 0 {
                        // Discord replaces all of what is set for them, so what was set before is read and kept.
                        let found = act(Method::GET, format!("/channels/{at}"), None).await?;
                        let before = found["permission_overwrites"].as_array().into_iter().flatten().find(|o| o["id"].as_str() == Some(&who));
                        let was = |name: &str| before.and_then(|o| o[name].as_str()).and_then(|b| b.parse::<u64>().ok()).unwrap_or(0);
                        (allow, deny) = (was("allow") & !(deny | clear) | allow, was("deny") & !(allow | clear) | deny);
                    }
                    if allow == 0 && deny == 0 {
                        act(Method::DELETE, path, None).await?;
                    } else {
                        act(Method::PUT, path, Some(json!({"type": member, "allow": allow.to_string(), "deny": deny.to_string()}))).await?;
                    }
                }
            }
            done
        }
        _ => {
            let at = server(access, input).await?;
            if action == "delete" {
                act(Method::DELETE, format!("/guilds/{at}/roles/{}", needed(input, "role")?), None).await?;
                return done;
            }
            let mut body = Map::new();
            let mut put = |name: &str, value: Value| {
                if !value.is_null() {
                    body.insert(name.into(), value);
                }
            };
            put("name", json!(text(input, "name")));
            put("color", json!(color(input)?));
            put("hoist", input["hoist"].clone());
            put("mentionable", input["mentionable"].clone());
            if !input["permissions"].is_null() {
                put("permissions", json!(bits(input, "permissions")?.to_string()));
            } else if action == "create" {
                // Else Discord gives it what everyone may do.
                put("permissions", json!("0"));
            }
            if action == "create" {
                let made = act(Method::POST, format!("/guilds/{at}/roles"), Some(Value::Object(body))).await?;
                return Ok(format!("Made role {}.", made["id"].as_str().unwrap_or("?")));
            }
            act(Method::PATCH, format!("/guilds/{at}/roles/{}", needed(input, "role")?), Some(Value::Object(body))).await?;
            done
        }
    }
}
