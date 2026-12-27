//! What [`DiscordRead`](super::Kind::Read) shows. Names and texts are by others.

use crate::{call, channel, id, needed, server, text, Access, PERMISSIONS};
use reqwest::Method;
use serde_json::Value;

/// Pages of 100 messages that a search goes through.
const PAGES: usize = 10;

pub fn check(input: &Value) -> Result<(), String> {
    ["server", "channel", "user", "before"].iter().try_for_each(|n| id(input, n).map(drop))?;
    match input["what"].as_str().unwrap_or_default() {
        "member" => needed(input, "user").map(drop),
        "servers" | "server" | "channels" | "roles" | "members" | "messages" | "pins" | "bans" | "audit_log" | "invites" | "threads" => Ok(()),
        _ => Err("what is servers, server, channels, roles, members, member, messages, pins, bans, audit_log, invites or threads.".into()),
    }
}

/// One line, so that nobody can make up further lines with a name.
fn flat(text: &str, most: usize) -> String {
    text.chars().take(most).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn plain(v: &Value, most: usize) -> String {
    flat(v.as_str().unwrap_or_default(), most)
}

/// The texts of embeds, in which webhooks and other bots often say all they have to say.
fn embeds(m: &Value) -> Vec<&str> {
    let each = m["embeds"].as_array().into_iter().flatten().flat_map(|e| {
        let fields = e["fields"].as_array().into_iter().flatten().flat_map(|f| [&f["name"], &f["value"]]);
        [&e["author"]["name"], &e["title"], &e["description"]].into_iter().chain(fields).chain([&e["footer"]["text"]])
    });
    each.filter_map(Value::as_str).filter(|t| !t.is_empty()).collect()
}

fn user(u: &Value) -> String {
    let name = if u["global_name"].is_string() { &u["global_name"] } else { &u["username"] };
    format!("{} ({})", plain(name, 40), plain(&u["id"], 20))
}

fn member(m: &Value) -> String {
    let nick = m["nick"].as_str().map(|_| format!(", called {}", plain(&m["nick"], 40))).unwrap_or_default();
    let roles: Vec<_> = m["roles"].as_array().into_iter().flatten().map(|r| plain(r, 20)).collect();
    let mut line = format!("{}{nick}; username {}; roles: {}", user(&m["user"]), plain(&m["user"]["username"], 40), if roles.is_empty() { "none".into() } else { roles.join(" ") });
    if let Some(until) = m["communication_disabled_until"].as_str() {
        line += &format!("; timed out until {until}");
    }
    if m["user"]["bot"].as_bool() == Some(true) {
        line += "; a bot";
    }
    line
}

fn message(m: &Value) -> String {
    let mut said = plain(&m["content"], 600);
    let embedded = embeds(m);
    if !embedded.is_empty() {
        said += &format!(" [embed: {}]", flat(&embedded.join(" | "), 600));
    }
    for f in m["attachments"].as_array().into_iter().flatten() {
        said += &format!(" [file: {}]", plain(&f["filename"], 60));
    }
    for s in m["sticker_items"].as_array().into_iter().flatten() {
        said += &format!(" [sticker: {}]", plain(&s["name"], 40));
    }
    let when: String = plain(&m["timestamp"], 16);
    format!("{} [{when}] {}: {}", plain(&m["id"], 20), user(&m["author"]), said.trim())
}

fn channel_line(c: &Value) -> String {
    let kind = match c["type"].as_u64().unwrap_or(0) {
        0 => "text",
        2 => "voice",
        4 => "category",
        5 => "announcement",
        10..=12 => "thread",
        13 => "stage",
        15 => "forum",
        _ => "channel",
    };
    let parent = c["parent_id"].as_str().map(|p| format!(", in {p}")).unwrap_or_default();
    let topic = c["topic"].as_str().filter(|t| !t.is_empty()).map(|_| format!(": {}", plain(&c["topic"], 200))).unwrap_or_default();
    format!("{} {kind} \"{}\"{parent}{topic}", plain(&c["id"], 20), plain(&c["name"], 100))
}

fn lines(all: &Value, most: usize, each: impl Fn(&Value) -> String) -> String {
    let all = all.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut text = all.iter().take(most).map(each).collect::<Vec<_>>().join("\n");
    if all.len() > most {
        text += &format!("\n[{} more are left out.]", all.len() - most);
    }
    if text.is_empty() { "There are none.".into() } else { text }
}

fn role_line(r: &Value) -> String {
    let bits: u64 = r["permissions"].as_str().and_then(|p| p.parse().ok()).unwrap_or(0);
    let may: Vec<_> = PERMISSIONS.iter().enumerate().filter(|(n, p)| !p.is_empty() && bits & (1 << n) != 0).map(|(_, p)| *p).collect();
    format!("{} \"{}\", position {}; may: {}", plain(&r["id"], 20), plain(&r["name"], 100), r["position"], may.join(" "))
}

async fn messages(access: &Access, input: &Value, at: &str, most: usize) -> Result<String, String> {
    let search = text(input, "search").map(str::to_lowercase);
    let (mut before, mut found) = (id(input, "before")?, vec![]);
    for _ in 0..if search.is_some() { PAGES } else { 1 } {
        let size = if search.is_some() { 100 } else { most };
        let older = before.as_ref().map(|b| format!("&before={b}")).unwrap_or_default();
        let page = call(access, Method::GET, &format!("/channels/{at}/messages?limit={size}{older}"), None, None).await?;
        let page = page.as_array().cloned().unwrap_or_default();
        let fits = |m: &Value| {
            search.as_ref().is_none_or(|q| {
                let author = &m["author"];
                [&m["content"], &author["username"], &author["global_name"]].iter().any(|v| v.as_str().is_some_and(|v| v.to_lowercase().contains(q)))
                    || embeds(m).iter().any(|v| v.to_lowercase().contains(q))
                    || author["id"].as_str() == Some(q)
            })
        };
        found.extend(page.iter().filter(|m| fits(m)).take(most - found.len()).map(message));
        before = page.last().and_then(|m| m["id"].as_str()).map(String::from);
        if found.len() >= most || page.len() < size || before.is_none() {
            break;
        }
    }
    found.reverse();
    Ok(if found.is_empty() { "No messages.".into() } else { found.join("\n") })
}

pub async fn run(access: &Access, input: &Value) -> Result<String, String> {
    let what = input["what"].as_str().unwrap_or_default();
    let most = input["limit"].as_u64().unwrap_or(30).clamp(1, 100) as usize;
    let get = |path: String| async move { call(access, Method::GET, &path, None, None).await };
    match what {
        "servers" => {
            let all = get("/users/@me/guilds?limit=200".into()).await?;
            let mut mine = vec![];
            for g in all.as_array().into_iter().flatten() {
                let Some(at) = g["id"].as_str() else { continue };
                match access.api.call(Method::GET, &format!("/guilds/{at}/members/{}", access.owner), None, None).await {
                    Ok(_) => mine.push(format!("{at} \"{}\"", plain(&g["name"], 100))),
                    Err(e) if e.status == 404 => {}
                    Err(e) => mine.push(format!("[{at} is left out: Discord did not say whether your owner is in it: {}]", e.why)),
                }
            }
            Ok(if mine.is_empty() { "There are none.".into() } else { mine.join("\n") })
        }
        "messages" => {
            let (at, _) = channel(access, input).await?;
            messages(access, input, &at, most).await
        }
        "pins" => {
            let (at, _) = channel(access, input).await?;
            Ok(lines(&get(format!("/channels/{at}/pins")).await?, most, message))
        }
        _ => {
            let at = server(access, input).await?;
            Ok(match what {
                "server" => {
                    let g = get(format!("/guilds/{at}?with_counts=true")).await?;
                    format!(
                        "{at} \"{}\"; owned by user {}; about {} members, {} online; verification level {}; description: {}",
                        plain(&g["name"], 100), plain(&g["owner_id"], 20), g["approximate_member_count"], g["approximate_presence_count"], g["verification_level"], plain(&g["description"], 300)
                    )
                }
                // There are never more than 500.
                "channels" => lines(&get(format!("/guilds/{at}/channels")).await?, 500, channel_line),
                "threads" => lines(&get(format!("/guilds/{at}/threads/active")).await?["threads"], most, channel_line),
                "roles" => lines(&get(format!("/guilds/{at}/roles")).await?, 250, role_line),
                "member" => member(&get(format!("/guilds/{at}/members/{}", needed(input, "user")?)).await?),
                "members" => {
                    let path = match text(input, "search") {
                        Some(q) => format!("/guilds/{at}/members/search?limit={most}&query={}", percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC)),
                        None => format!("/guilds/{at}/members?limit={most}"),
                    };
                    lines(&get(path).await?, most, member)
                }
                "bans" => lines(&get(format!("/guilds/{at}/bans?limit={most}")).await?, most, |b| format!("{}: {}", user(&b["user"]), plain(&b["reason"], 200))),
                "audit_log" => {
                    let log = get(format!("/guilds/{at}/audit-logs?limit={most}")).await?;
                    lines(&log["audit_log_entries"], most, |e| {
                        format!("action {} by user {} on {}: {}", e["action_type"], plain(&e["user_id"], 20), plain(&e["target_id"], 20), plain(&e["reason"], 200))
                    })
                }
                _ => lines(&get(format!("/guilds/{at}/invites")).await?, most, |i| {
                    format!("{} to channel {}, used {} times, by {}", plain(&i["code"], 20), plain(&i["channel"]["id"], 20), i["uses"], user(&i["inviter"]))
                }),
            })
        }
    }
}
