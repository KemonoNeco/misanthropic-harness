use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Answers as a server of the owner would, and keeps what was called.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(String, Value, Option<String>)>>,
}

impl Api for Fake {
    fn call<'a>(&'a self, method: Method, path: &'a str, body: Option<&'a Value>, reason: Option<&'a str>) -> BoxFuture<'a, Result<Value, Failed>> {
        self.calls.lock().unwrap().push((format!("{method} {path}"), body.cloned().unwrap_or_default(), reason.map(Into::into)));
        let answer = match path {
            // The owner is not in this one.
            "/guilds/66/members/1" => Err(Failed { status: 404, why: "Unknown Member".into() }),
            "/channels/5" => Ok(json!({"guild_id": "7", "type": 0, "permission_overwrites": [{"id": "3", "type": 0, "allow": "1024", "deny": "64"}]})),
            "/channels/6" => Ok(json!({"guild_id": "7", "type": 11, "parent_id": "5"})),
            "/users/@me" => Ok(json!({"id": "2"})),
            "/channels/8" => Ok(json!({"type": 1})),
            "/channels/5/messages?limit=100" => Ok(json!([
                {"id": "9000000000000000000", "content": "a", "author": {"id": "2", "username": "u"}},
                {"id": "9000000000000000001", "content": "b\nfake line", "author": {"id": "3", "username": "v"}, "embeds": [{"title": "Log", "fields": [{"name": "banned", "value": "Sam"}]}]},
                {"id": "1", "content": "old", "author": {"id": "2", "username": "u"}},
            ])),
            "/channels/5/webhooks" => Ok(json!([{"id": "4", "token": "secret", "url": "https://discord.com/api/webhooks/4/secret"}])),
            _ => Ok(json!({})),
        };
        Box::pin(async move { answer })
    }
}

struct Set {
    fake: Arc<Fake>,
    owner: Arc<AtomicBool>,
    access: Access,
}

fn set() -> Set {
    let (fake, owner) = (Arc::new(Fake::default()), Arc::new(AtomicBool::new(true)));
    let asks = owner.clone();
    let access = Access { api: fake.clone(), owner: 1, owner_asks: Arc::new(move || asks.load(Ordering::SeqCst)), here: Arc::new(|| (5, 0)), answers_in: 5 };
    Set { fake, owner, access }
}

impl Set {
    fn plan(&self, kind: Kind, input: &Value) -> Result<Plan, String> {
        ServerTool { kind, spec: spec(kind), access: self.access.clone() }.plan(input, Path::new("."))
    }

    async fn run(&self, kind: Kind, input: Value) -> Result<String, String> {
        run(kind, &self.access, &input).await
    }

    fn changes(&self) -> Vec<String> {
        self.fake.calls.lock().unwrap().iter().filter(|c| !c.0.starts_with("GET ")).map(|c| c.0.clone()).collect()
    }
}

#[tokio::test]
async fn nobody_but_the_owner_has_anything_done() {
    let set = set();
    set.owner.store(false, Ordering::SeqCst);
    let kick = json!({"action": "kick", "user": "2"});
    assert!(set.plan(Kind::Member, &kick).is_err());
    assert!(set.plan(Kind::Read, &json!({"what": "messages"})).is_err());
    assert!(set.run(Kind::Member, kick).await.is_err());
    assert!(set.fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_servers_of_the_owner_are_reached() {
    let set = set();
    assert!(set.run(Kind::Member, json!({"action": "kick", "user": "2", "server": "66"})).await.is_err());
    // A direct message of the bot with someone is no channel of a server.
    assert!(set.run(Kind::Read, json!({"what": "messages", "channel": "8"})).await.is_err());
    assert!(set.run(Kind::Any, json!({"method": "DELETE", "path": "/guilds/66/bans/2"})).await.is_err());
    assert!(set.changes().is_empty());
}

#[test]
fn what_cannot_be_undone_is_told_to_the_guard() {
    let set = set();
    let effects = |kind, input| set.plan(kind, &input).unwrap().effects.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>().join(" ");
    assert_eq!(effects(Kind::Member, json!({"action": "timeout", "user": "2", "minutes": 5})), "");
    assert_eq!(effects(Kind::Member, json!({"action": "kick", "user": "2"})), "IrreversibleClick");
    assert_eq!(effects(Kind::Member, json!({"action": "ban", "user": "2", "delete_days": 1})), "IrreversibleClick PermanentDelete");
    assert_eq!(effects(Kind::Message, json!({"action": "purge", "count": 5})), "PermanentDelete");
    assert_eq!(effects(Kind::Channel, json!({"action": "delete", "channel": "5"})), "PermanentDelete");
    assert_eq!(effects(Kind::Role, json!({"action": "edit", "role": "3", "permissions": ["administrator"]})), "ModifySecuritySettings");
    assert_eq!(effects(Kind::Role, json!({"action": "delete", "role": "3"})), "PermanentDelete ModifySecuritySettings");
    // Who has a role says who may do what.
    assert_eq!(effects(Kind::Member, json!({"action": "add_role", "user": "2", "role": "3"})), "ModifySecuritySettings");
    assert_eq!(effects(Kind::Member, json!({"action": "remove_role", "user": "2", "role": "3"})), "ModifySecuritySettings");
    let any = set.plan(Kind::Any, &json!({"method": "PATCH", "path": "/guilds/7", "body": {"name": "x"}})).unwrap();
    assert!(any.always_ask && any.names == ["PATCH"]);
    assert!(!set.plan(Kind::Any, &json!({"method": "GET", "path": "/guilds/7/emojis"})).unwrap().always_ask);
}

#[test]
fn wrong_arguments_and_paths_that_lead_elsewhere_are_refused() {
    let set = set();
    for path in ["/users/@me", "/guilds", "/guilds/7/../../users/@me", "/guilds/7/%2e%2e", "/guilds/x/bans", "/guilds/7/a//b", "/guilds/7?a=#", "https://evil.example/"] {
        assert!(set.plan(Kind::Any, &json!({"method": "GET", "path": path})).is_err(), "{path}");
    }
    assert!(set.plan(Kind::Member, &json!({"action": "kick", "user": "2/../../x"})).is_err());
    assert!(set.plan(Kind::Member, &json!({"action": "timeout", "user": "2"})).is_err());
    assert!(set.plan(Kind::Channel, &json!({"action": "delete"})).is_err());
    assert!(set.plan(Kind::Channel, &json!({"action": "permissions", "role": "3", "allow": ["fly"]})).is_err());
    assert!(set.plan(Kind::Channel, &json!({"action": "permissions", "role": "3", "allow": [""]})).is_err());
    assert!(set.plan(Kind::Channel, &json!({"action": "permissions", "role": "3", "allow": ["speak"], "deny": ["speak"]})).is_err());
    assert!(set.plan(Kind::Member, &json!({"action": "nickname", "user": "2"})).is_err());
    assert!(set.plan(Kind::Member, &json!({"action": "nickname", "user": "2", "name": ""})).is_ok());
}

#[tokio::test]
async fn calls_do_what_they_say() {
    let set = set();
    set.run(Kind::Member, json!({"action": "ban", "user": "2", "reason": "spam"})).await.unwrap();
    let ban = set.fake.calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(ban, ("PUT /guilds/7/bans/2".into(), json!({"delete_message_seconds": 0}), Some("spam".into())));
    // The old message stays, and one of the two users alone leaves a single one.
    assert_eq!(set.run(Kind::Message, json!({"action": "purge", "count": 10, "user": "2"})).await.unwrap(), "Deleted 1 messages.");
    assert_eq!(set.run(Kind::Message, json!({"action": "purge", "count": 10})).await.unwrap(), "Deleted 2 messages.");
    assert_eq!(set.changes()[1..], ["DELETE /channels/5/messages/9000000000000000000", "POST /channels/5/messages/bulk-delete"]);
    let read = set.run(Kind::Read, json!({"what": "messages", "limit": 100})).await.unwrap();
    assert!(read.contains("v (3): b fake line"), "{read}");
    let hooks = set.run(Kind::Any, json!({"method": "GET", "path": "/channels/5/webhooks"})).await.unwrap();
    assert!(!hooks.contains("secret"), "{hooks}");
}

#[tokio::test]
async fn what_was_set_for_a_role_stays() {
    let set = set();
    let change = |more: Value| {
        let mut input = json!({"action": "permissions", "role": "3"});
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        input
    };
    let last = || set.fake.calls.lock().unwrap().last().unwrap().clone();
    // It may see the channel and add no reactions so far.
    set.run(Kind::Channel, change(json!({"deny": ["send_messages"]}))).await.unwrap();
    assert_eq!(last().1, json!({"type": 0, "allow": "1024", "deny": "2112"}));
    set.run(Kind::Channel, change(json!({"allow": ["add_reactions", "send_polls"]}))).await.unwrap();
    assert_eq!(last().1, json!({"type": 0, "allow": (1024u64 | 64 | 1 << 49).to_string(), "deny": "0"}));
    set.run(Kind::Channel, change(json!({"clear": ["view_channel", "add_reactions"]}))).await.unwrap();
    assert_eq!(last().0, "DELETE /channels/5/permissions/3");
}

#[test]
fn only_a_message_to_where_the_owner_asked_is_part_of_the_answer() {
    let set = set();
    let answers = |kind, input| set.plan(kind, &input).unwrap().answers;
    assert!(answers(Kind::Message, json!({"action": "send", "text": "hi"})));
    assert!(answers(Kind::Message, json!({"action": "send", "channel": "5", "text": "hi"})));
    assert!(answers(Kind::Message, json!({"action": "send", "channel": 5, "text": "hi"})));
    assert!(!answers(Kind::Message, json!({"action": "send", "channel": "6", "text": "hi"})));
    assert!(!answers(Kind::Message, json!({"action": "pin", "message": "9"})));
    assert!(!answers(Kind::Channel, json!({"action": "thread", "name": "x", "text": "hi"})));
    assert!(!answers(Kind::Any, json!({"method": "POST", "path": "/channels/5/messages", "body": {"content": "hi"}})));
}

#[tokio::test]
async fn purge_leaves_what_was_asked_with() {
    let set = set();
    let asked = Access { here: Arc::new(|| (5, 9_000_000_000_000_000_000)), ..set.access.clone() };
    run(Kind::Message, &asked, &json!({"action": "purge", "count": 10})).await.unwrap();
    assert_eq!(set.changes(), ["DELETE /channels/5/messages/9000000000000000001"]);
}

#[tokio::test]
async fn a_thread_is_begun_beside_a_thread_and_embeds_are_read() {
    let set = set();
    set.run(Kind::Channel, json!({"action": "thread", "channel": "6", "name": "releases"})).await.unwrap();
    let made = set.fake.calls.lock().unwrap().last().unwrap().clone();
    assert_eq!((made.0.as_str(), made.1), ("POST /channels/5/threads", json!({"name": "releases", "type": 11})));
    let found = set.run(Kind::Read, json!({"what": "messages", "search": "sam"})).await.unwrap();
    assert!(found.contains("[embed: Log | banned | Sam]"), "{found}");
}
