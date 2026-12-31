//! `misan-discord`: the bot as a program.

use misan_assistant::host::{Setup, Thinks};
use misan_assistant::connect::{Connection, Kind, OLLAMA};
use misan_assistant::bring::take_over;
use misan_assistant::search::{self, Service};
use misan_assistant::services::Services;
use misan_assistant::{Choices, Part};
use misan_discord::ask::{Channel, Desk};
use misan_discord::bot::{intents, Bot, Posts};
use misan_discord::front::{Discord, Rooms, SERVICE};
use misan_discord::limits::Limits;
use misan_discord::media::Loader;
use misan_discord::reach;
use misan_discord::switch::Switch;
use misan_harness::local::Reach;
use misan_harness::model::http::Sizes;
use misan_harness::model::Model;
use misan_harness::tools::mcp::Server;
use misan_plugin_discord_server::Rest;
use misan_import::{option_name, Wanted};
use misan_plugin_gpu_pause::Pause;
use serenity::all::{Client, GatewayError, HttpBuilder};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const HELP: &str = "\
misan-discord --owner ID --model NAME [options]

  --owner ID        your Discord user id. Only what this account writes and clicks is trusted
  --channel ID      a channel that the bot talks in. Can be repeated. Without one, it talks in all channels of the servers that you are in, too
  --token-env NAME  the environment variable with the token of the bot (default: DISCORD_TOKEN)

  --model NAME      the model to use
  --url URL         an OpenAI-style service (default: http://127.0.0.1:11434/v1)
  --api KIND        responses or chat, whichever the service has, or ollama for Ollama's own (default: responses).
                    Only with ollama does --window set how much the model holds there, and whoever waits for an answer goes before
                    what the bot does by itself
  --check           with --api ollama: load the model, try a tool call, show the real context, the speed and how much of
                    the model is on the graphics card, and end. Needs neither an owner nor a token
  --key-env NAME    the environment variable that holds the key for the service
  --window TOKENS   how much the model can hold (default: what the service says, which llama.cpp does.
                    With --picked it is not asked, since the models can differ)
  --price IN,CACHED,OUT
                    what a million tokens of the model cost in dollars. A model at a service only works on goals if this is known
  --claude          Claude through its own API, if built with the feature `claude`

  --project DIR     a folder that the agent can read. Everyone in the channel can have it read out
  --only-mentions   answers in a channel only if the bot is mentioned
  --threads         begins a thread for each message that it answers in a channel, and talks there
  --mcp FILE        MCP servers for that work, as {\"mcpServers\": {\"name\": {\"command\": ..., \"args\": [...], \"env\": {...}}}} or with \"url\" and \"headers\"
  --work DIR        works in this folder, with all tools of the harness:
                    commands, files, web pages, sub-agents, memory. You are asked with buttons before anything that needs your yes,
                    unless !auto is on. The agent is told to do so for you alone, but others in a channel talk to the same agent
  --no-server-tools  leaves out the tools with which it moderates and looks after your servers, which it has with --work
  --off PART        a part of the assistant for that folder that you don't want, such as character, skills or reviews. Can be repeated
  --trust-reviews   what it learns from going over a conversation counts at once, also from what others wrote there. Without this,
                    it waits until you agree
  --quiet FROM-TO   the hours in which it does not work by itself on long tasks and what it finds useful (default: 23-8).
                    --off tasks or --off initiative ends either
  --allow RULE      what may run there without asking, such as \"Bash(git status)\". Can be repeated
  --browser on|off  lets the agent use a browser there, with a profile of its own beside its conversations. Yours is not touched. This
                    starts the MCP server of Playwright, which needs Node.js and Chrome, and is fetched once. Off without this
  --media DIR       a folder with pictures, GIFs, videos and other files that the agent can post
  --web             lets the agent load web pages. You are asked each time.
                    To let it search the web too, with --work or --web, set a service in search.json in the folder for the data:
                    {\"service\": \"searxng\", \"url\": \"http://127.0.0.1:8888\"} for a server of your own, or
                    {\"service\": \"brave\", \"key_env\": \"NAME OF THE VARIABLE WITH THE KEY\"}. You are asked here too
  --about FILE      your own instructions for the agent, such as what the channel is for
  --per-hour N      messages of one person in an hour, but for you (default: 20)
  --per-day N       messages of all others together in a day (default: 500)
  --switch FILE     lets you turn the model off and on with !off and !on. The file is there while it is off, and whatever runs
                    the model has to stop and start it by that
  --gpu-pause FILE  the model waits while another program, such as a game, needs the graphics card, and goes on by itself. The file is there
                    meanwhile, and whatever runs the model has to stop and start it by that. For a model on this computer, on Windows
                    with an NVIDIA card
  --picked FILE     lets you change the model with !model. The file holds the name of the one in use, and whatever runs the
                    models has to follow it. All of them have to answer to the name in --model
  --choice NAME     a model for !model. Can be repeated
  --effort LEVEL    how much the model can be told to think with !effort, the least first. Can be repeated
  --local-only WHAT on: only models on this computer are asked, and search services and MCP servers elsewhere are not used. HOST[:PORT],... is the
                    same, with these other computers that you trust as much. It is remembered for the next start and all
                    conversations, and only off lifts it. What is said still goes over Discord
  --home DIR        the home of your assistant, with all that it knows and its conversations (default with --work: .misan-assistant in
                    your home folder, the same as that of misan-assistant). So here you talk with the same assistant as in its
                    window. What it learns says where that was, such as discord:dm:USER or discord:server:SERVER:USER, and in a
                    server it only recalls what it learned there, unless you ask it for more. What it learned in --data before is
                    taken over once
  --data DIR        where the bot keeps its own files, such as which conversation goes on in which channel, and reminders (default:
                    .misan-discord in your home folder). Without --work, the conversations are here too. Their database is a
                    PostgreSQL server of this program, which the first start fetches once (about 30 MB)
  --database DIR    where that lies, if it can't be started beside the conversations. It is remembered with them. A home that has one keeps it. Or the address
                    of a server that you run on this computer, such as postgresql://me@localhost:5432/misan. With another --owner, or
                    with and without --work, it has to be another database there
  --database-password-env NAME
                    the environment variable that holds the password for that server. The address must not have it
  --accept-database goes on with a database that is not the one that was there so far, and only does that. Then the service has to be
                    cleared anew for what the assistant knows, with misan-assistant
  -h, --help        this text";

type Failed = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
struct Args {
    owner: Option<u64>,
    channels: Vec<u64>,
    token_env: Option<String>,
    model: Option<String>,
    url: Option<String>,
    api: Option<Kind>,
    check: bool,
    key_env: Option<String>,
    window: Option<u64>,
    price: Option<String>,
    /// What the service says that its model can hold.
    sizes: Sizes,
    claude: bool,
    project: Option<PathBuf>,
    only_mentions: bool,
    threads: bool,
    work: Option<PathBuf>,
    mcp: Option<PathBuf>,
    no_server_tools: bool,
    allow: Vec<String>,
    browser: bool,
    off: Vec<Part>,
    trust_reviews: bool,
    quiet: Option<(u8, u8)>,
    media: Option<PathBuf>,
    web: bool,
    about: Option<PathBuf>,
    per_hour: Option<usize>,
    per_day: Option<usize>,
    switch: Option<PathBuf>,
    gpu_pause: Option<PathBuf>,
    picked: Option<PathBuf>,
    choices: Vec<String>,
    efforts: Vec<String>,
    reach: Option<Reach>,
    data: Option<PathBuf>,
    home: Option<PathBuf>,
    database: Option<String>,
    /// The variable with the password for a database at an address.
    password_env: Option<String>,
    accept_database: bool,
    help: bool,
}

fn number<T: std::str::FromStr>(name: &str, value: String) -> Result<T, String> {
    value.parse().map_err(|_| format!("{name} needs a number, not {value:?}."))
}

/// Two hours of the day, such as 23-8.
fn hours(text: &str) -> Result<(u8, u8), String> {
    let hour = |t: &str| t.trim().parse().ok().filter(|h| *h < 24);
    text.split_once('-').and_then(|(a, b)| Some((hour(a)?, hour(b)?))).ok_or(format!("--quiet needs two hours such as 23-8, not {text:?}."))
}

/// Zero is no id, and the library for Discord does not take it.
fn id(name: &str, value: String) -> Result<u64, String> {
    number(name, value).and_then(|n| if n == 0 { Err(format!("{name} needs an id of Discord.")) } else { Ok(n) })
}

impl Args {
    fn read(mut from: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut a = Args::default();
        while let Some(name) = from.next() {
            let mut value = || from.next().ok_or(format!("{name} needs a value."));
            match name.as_str() {
                "--owner" => a.owner = Some(id(&name, value()?)?),
                "--channel" => a.channels.push(id(&name, value()?)?),
                "--token-env" => a.token_env = Some(value()?),
                "--model" => a.model = Some(value()?),
                "--url" => a.url = Some(value()?),
                "--api" => a.api = Some(value()?.parse()?),
                "--check" => a.check = true,
                "--key-env" => a.key_env = Some(value()?),
                "--window" => a.window = Some(number(&name, value()?)?),
                "--price" => {
                    let price = value()?;
                    Choices::default().priced(Some(&price))?;
                    a.price = Some(price);
                }
                "--claude" => a.claude = true,
                "--project" => a.project = Some(value()?.into()),
                "--only-mentions" => a.only_mentions = true,
                "--threads" => a.threads = true,
                "--work" => a.work = Some(value()?.into()),
                "--mcp" => a.mcp = Some(value()?.into()),
                "--no-server-tools" => a.no_server_tools = true,
                "--off" => {
                    let part = value()?;
                    let names = || Part::ALL.map(|(n, _)| n).join(", ");
                    a.off.push(Part::ALL.iter().find(|(n, _)| *n == part).ok_or_else(|| format!("There is no part {part}, only: {}.", names()))?.1);
                }
                "--trust-reviews" => a.trust_reviews = true,
                "--quiet" => a.quiet = Some(hours(&value()?)?),
                "--allow" => a.allow.push(value()?),
                "--browser" => {
                    a.browser = misan_assistant::wants_browser(&value()?)?;
                    if let Some(why) = misan_harness::tools::browser::missing().filter(|_| a.browser) {
                        return Err(why);
                    }
                }
                "--media" => a.media = Some(value()?.into()),
                "--web" => a.web = true,
                "--about" => a.about = Some(value()?.into()),
                "--per-hour" => a.per_hour = Some(number(&name, value()?)?),
                "--per-day" => a.per_day = Some(number(&name, value()?)?),
                "--switch" => a.switch = Some(value()?.into()),
                "--gpu-pause" => a.gpu_pause = Some(value()?.into()),
                "--picked" => a.picked = Some(value()?.into()),
                "--effort" => a.efforts.push(value()?),
                "--choice" => a.choices.push(value()?),
                "--local-only" => a.reach = Some(value()?.parse()?),
                "--data" => a.data = Some(value()?.into()),
                "--home" => a.home = Some(value()?.into()),
                "--database" => a.database = Some(value()?),
                "--database-password-env" => a.password_env = Some(value()?),
                "--accept-database" => a.accept_database = true,
                "-h" | "--help" => a.help = true,
                _ => return Err(format!("There is no option {}. --help shows them all.", option_name(&name))),
            }
        }
        if a.help {
            return Ok(a);
        }
        if a.check && a.api != Some(Kind::Ollama) {
            return Err("--check needs --api ollama.".into());
        }
        if a.model.is_none() || (a.owner.is_none() && !a.check) {
            return Err("--owner and --model are needed. --help shows all options.".into());
        }
        if a.claude && (a.url.is_some() || a.api.is_some() || a.key_env.is_some()) {
            return Err("--claude does not go with --url, --api or --key-env.".into());
        }
        if a.gpu_pause.is_some() && a.port().is_none() {
            return Err("--gpu-pause needs a --url with a port on this computer, such as http://127.0.0.1:8080/v1.".into());
        }
        Ok(a)
    }

    /// Where a model on this computer answers.
    fn port(&self) -> Option<u16> {
        let url = reqwest::Url::parse(self.url.as_deref()?).ok()?;
        url.host_str().filter(|h| ["127.0.0.1", "localhost", "[::1]"].contains(h)).and(url.port())
    }

    fn model(&self, key: Option<&str>, effort: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
        if self.claude {
            return claude(self.model.as_deref().unwrap_or_default(), self.window, effort);
        }
        Ok(self.choices().held(Connection { effort, ..self.service(key) }.model()))
    }

    /// What decides which service the model belongs to.
    fn choices(&self) -> Choices {
        let (url, api) = ((!self.claude).then(|| self.url().into()), (!self.claude).then(|| self.api()));
        Choices { model: self.model.clone(), url, api, reach: self.reach.clone(), ..Choices::default() }
    }

    fn api(&self) -> Kind {
        self.api.unwrap_or(Kind::Responses)
    }

    fn url(&self) -> &str {
        let usual = if self.api() == Kind::Ollama { OLLAMA } else { "http://127.0.0.1:11434/v1" };
        self.url.as_deref().unwrap_or(usual)
    }

    fn service<'a>(&'a self, key: Option<&'a str>) -> Connection<'a> {
        let model = self.model.as_deref().unwrap_or_default();
        Connection { kind: self.api(), url: self.url(), model, key, window: self.window, effort: None, sizes: &self.sizes }
    }

    /// The folder for the data.
    fn data(&self) -> Result<PathBuf, String> {
        self.data.clone().or_else(|| std::env::home_dir().map(|h| h.join(".misan-discord"))).ok_or("Say with --data where to save.".into())
    }

    /// The home of the assistant that works.
    fn home(&self) -> Result<Option<PathBuf>, String> {
        if self.work.is_none() {
            return if self.home.is_some() { Err("--home is for the assistant that works, so it needs --work.".into()) } else { Ok(None) };
        }
        let usual = || std::env::home_dir().map(|h| h.join(misan_assistant::USUAL)).ok_or("Say with --home where the assistant keeps everything.".to_string());
        let home = self.home.clone().map_or_else(usual, Ok)?;
        std::path::absolute(home).map(Some).map_err(|e| e.to_string())
    }

    /// Does what asks the service before there is any conversation, held as those are.
    async fn under<T>(&self, work: impl std::future::Future<Output = T>) -> T {
        let choices = Choices { url: Some(self.url().into()), model: self.model.clone(), reach: self.reach.clone(), ..Choices::default() };
        choices.under(work).await
    }

    /// Asks the service how much the model can hold, as far as the user lets it be asked, now or at an earlier start. Gives the folder
    /// for the data.
    async fn begin(&mut self, key: Option<&str>) -> Result<PathBuf, Failed> {
        let data = self.data()?;
        self.reach = reach::remembered(&data, self.reach.take())?;
        // Or what they said last in the window.
        if let Some(home) = self.home()?.filter(|_| self.reach.is_none()) {
            self.reach = Choices::read(&home)?.reach;
        }
        // Not if another model can take its place at the same service, since the size would then be that of the first.
        if !self.claude && self.picked.is_none() && !self.check {
            self.under(self.service(key).find_size()).await;
        }
        Ok(data)
    }
}

#[cfg(feature = "claude")]
fn claude(name: &str, window: Option<u64>, effort: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
    let mut model = misan_harness::model::claude::Claude::new(anthropic::Client::from_env()?, name);
    if let Some(tokens) = window {
        model = model.window(tokens);
    }
    if let Some(level) = effort {
        model = model.effort(level);
    }
    Ok(Arc::new(model))
}

#[cfg(not(feature = "claude"))]
fn claude(_: &str, _: Option<u64>, _: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
    Err("This program was built without the feature `claude`.".into())
}

/// MCP servers, in the form that most programs have them in.
fn servers(file: &std::path::Path) -> Result<Vec<Server>, Failed> {
    #[derive(serde::Deserialize)]
    struct All {
        #[serde(rename = "mcpServers")]
        all: std::collections::BTreeMap<String, One>,
    }
    #[derive(serde::Deserialize)]
    struct One {
        command: Option<String>,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
        url: Option<String>,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
    }
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let all: All = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", file.display()))?;
    let one = |(name, s): (String, One)| match (s.command, s.url) {
        (Some(program), None) => Ok(s.env.iter().fold(Server::command(&name, &program, s.args), |to, (k, v)| to.with(k, v))),
        (None, Some(url)) => Ok(s.headers.iter().fold(Server::url(&name, &url), |to, (k, v)| to.with(k, v))),
        _ => Err(format!("The MCP server {name} needs either a command or a url.").into()),
    };
    all.all.into_iter().map(one).collect()
}

/// Takes a key out of the variables of this program.
fn take(var: &str) -> Result<(String, String), String> {
    let key = std::env::var(var).map_err(|_| format!("The variable {var} is not set."))?;
    std::env::remove_var(var);
    Ok((var.into(), key.trim().into()))
}

/// Tests the connection to the model, with as much thinking as the bot begins with.
async fn check(mut args: Args, key: Option<(String, String)>) -> Result<(), Failed> {
    let key = key.map(|(_, k)| k);
    args.begin(key.as_deref()).await?;
    println!("{}", args.under(args.service(key.as_deref()).check()).await?);
    Ok(())
}

/// What was in the environment, and is there no more.
struct Taken {
    token: (String, String),
    key: Option<(String, String)>,
    database: Wanted,
    search: Option<Service>,
    services: Services,
}

impl Taken {
    fn of(args: &Args) -> Result<Taken, Failed> {
        let data = args.data()?;
        let found = search::read(&data, |name| std::env::var(name).ok())?;
        let home = args.home()?;
        // What can't be used here is no reason not to talk.
        let mut services = match &home {
            Some(h) => Services::read(h, &args.choices(), Some(&|t: &str| eprintln!("{t}")))?,
            None => Services::default(),
        };
        // Who judges calls here is up to auto mode.
        services.reviewers = None;
        let token = take(args.token_env.as_deref().unwrap_or("DISCORD_TOKEN"))?;
        let key = args.key_env.as_deref().map(take).transpose()?;
        let owner = args.owner.unwrap_or_default();
        services.forget_variables(&args.choices());
        let database = Setup::wanted(&data, owner, args.work.is_some(), home.as_deref(), args.database.as_deref(), args.password_env.as_deref())?;
        // Only now, since it can be the same variable as that of the model.
        let search = found.map(|(service, variable)| {
            variable.iter().for_each(|v| std::env::remove_var(v));
            service
        });
        if search.as_ref().is_some_and(|s| s.lacks_key()) {
            eprintln!("The bot can't search the web, since the variable that search.json names has no key in it.");
        }
        Ok(Taken { token, key, database, search, services })
    }
}

async fn run(mut args: Args, taken: Taken) -> Result<(), Failed> {
    let Taken { token, key, database, search, services } = taken;
    let home = args.home()?;
    let owner = args.owner.unwrap_or_default();
    let port = args.port();
    let secret_key = key.as_ref().map(|(_, k)| k.clone());
    let data = args.begin(secret_key.as_deref()).await?;
    let model = args.model(secret_key.as_deref(), None)?;
    // All levels are made once here, so that none can fail later.
    let levels: Vec<_> = args.efforts.iter().map(|l| Ok((l.clone(), args.model(secret_key.as_deref(), Some(l))?))).collect::<Result<_, Failed>>()?;
    let (efforts, usual) = (args.efforts.clone(), model.clone());
    let thinks: Thinks = Box::new(move |l| levels.iter().find(|(name, _)| name == l).map_or(&usual, |(_, m)| m).clone());
    let about = args.about.as_ref().map(std::fs::read_to_string).transpose()?.unwrap_or_default();
    let http = HttpBuilder::new(&token.1).build();
    // The library tries for ever without a word if this does not work.
    match tokio::time::timeout(Duration::from_secs(20), http.get_current_user()).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) if matches!(&e, serenity::Error::Http(h) if h.status_code().is_some_and(|c| c.as_u16() == 401)) => {
            return Err("Discord does not know this token. Copy it again from the developer portal, under Bot.".into())
        }
        Ok(Err(e)) => return Err(format!("Discord can't be reached: {e}").into()),
        Err(_) => return Err("Discord can't be reached: it did not answer in 20 seconds.".into()),
    }
    let http = Arc::new(http);
    let posts: Arc<dyn Channel> = Arc::new(Posts::new(http.clone()));
    let desk = Arc::new(Desk::new(owner, posts.clone()));
    let secret = token.1.clone();
    let server_tools = (args.work.is_some() && !args.no_server_tools).then(|| Rest::new(&token.1)).transpose()?;
    let servers_api = server_tools.map(|r| Arc::new(r) as Arc<dyn misan_plugin_discord_server::Api>);
    let keys = [Some(token), key].into_iter().flatten().collect();
    let choices = args.choices();
    // It is the same assistant as in the window, so what the user chose there about its work holds here too. The model is that of the options here.
    let there = home.as_deref().map(Choices::read).transpose()?.unwrap_or_default();
    let off = args.off.into_iter().chain(there.off).collect();
    let choices = Choices { window: args.window, sizes: args.sizes, off, passed: args.trust_reviews, quiet: args.quiet.or(there.quiet), browser: args.browser, working: there.working, key_files: there.key_files, handover: there.handover, dollars_a_month: there.dollars_a_month, ..choices }.priced(args.price.as_deref())?;
    let channels_file = data.join("channels.json");
    let channels = match std::fs::read(&channels_file) {
        Ok(b) => serde_json::from_slice(&b)?,
        Err(_) => args.channels.into_iter().collect(),
    };
    let pause = Pause::default();
    let discord = Discord::new(desk.clone(), owner, data.clone(), args.media, servers_api, about, pause.clone())?;
    let setup = Setup { owner, model, data, home, database, project: args.project, work: args.work, mcp: args.mcp.as_ref().map(|f| servers(f)).transpose()?.unwrap_or_default(), choices, key: secret_key, allow: args.allow, web: args.web, keys, thinks: Some(thinks), efforts, pause: pause.clone() };
    // Before the bot is there for anyone, since the first time takes a while.
    let tell = |t: &str| eprintln!("{t}");
    let base = if args.accept_database { setup.accept(&tell) } else { setup.start(&tell) }.map_err(|e| match e.kind() {
        std::io::ErrorKind::Other => format!("{e} (--database puts the database into another folder)"),
        _ => e.to_string(),
    })?;
    // Said once, it must not hold for whatever comes later, as it would if the option stayed where the bot is started.
    if args.accept_database {
        return Ok(());
    }
    // Once it had a home of its own here.
    if setup.home.is_some() {
        let (old, new) = (setup.own_home(), base.home().to_path_buf());
        if let Err(e) = take_over(&old, &base, SERVICE, owner, &tell) {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return Err(e.into());
            }
            eprintln!("What the assistant learned in {} could not all be taken over into {}. The next start tries it again: {e}", old.display(), new.display());
        }
    }
    let rooms = Rooms::open(setup, Arc::new(discord), &base)?.with_services(services);
    let rooms = Arc::new(match search {
        Some(s) => rooms.with_search(s),
        None => rooms,
    });
    if let Some(a) = rooms.assistant() {
        let service = a.service().unwrap_or_default();
        for folder in a.missing(None)?.1 {
            eprintln!("{service} may not see what the assistant learned in {}, so it can't talk in the threads where it works. This allows it: {}", folder.display(), a.to_clear(&service, &folder));
        }
    }
    // While the model is off, nothing begins by itself.
    let (host, off) = (rooms.clone(), args.switch.clone());
    let card = args.gpu_pause.clone().zip(port);
    let watched = pause.clone();
    let limits = Mutex::new(Limits::new(args.per_hour.unwrap_or(20), args.per_day.unwrap_or(500)));
    let bot = Bot { owner, channels: Mutex::new(channels), channels_file, homes: Mutex::default(), newest: Mutex::default(), rooms, desk, posts, limits, switch: Switch { off: args.switch, picked: args.picked, models: args.choices }, pause, threads: args.threads, only_mentions: args.only_mentions, heard: Mutex::default(), me: OnceLock::new(), loader: Loader::new()?, extras: Mutex::default() };
    let mut client = Client::builder(&secret, intents()).event_handler(bot).await?;
    let ends = host.clone();
    let done = tokio::select! {
        ended = client.start() => match ended {
            Err(serenity::Error::Gateway(GatewayError::DisallowedGatewayIntents)) => {
                Err("Discord did not let the bot read messages. Turn on \"Message Content Intent\" for it in the developer portal, under Bot.".into())
            }
            ended => Ok(ended?),
        },
        () = host.run(move || off.as_ref().is_some_and(|f| f.exists())) => Ok(()),
        () = async {
            match card {
                Some((file, port)) => watched.watch(port, file).await,
                None => std::future::pending().await,
            }
        } => Ok(()),
        // Each step is saved as it happens, so nothing has to be done here.
        _ = tokio::signal::ctrl_c() => Ok(()),
        // Also if a service manager ends it, else its database would go on.
        () = misan_assistant::told_to_end() => Ok(()),
    };
    // Those who work on a goal come to rest.
    ends.close().await;
    done
}

fn start() -> Result<(), Failed> {
    let args = Args::read(std::env::args().skip(1))?;
    if args.help {
        println!("{HELP}");
        return Ok(());
    }
    // Before there are other threads, which could read the variables at the same time.
    let runtime = || tokio::runtime::Builder::new_multi_thread().enable_all().build();
    if args.check {
        let key = args.key_env.as_deref().map(take).transpose()?;
        return runtime()?.block_on(check(args, key));
    }
    let taken = Taken::of(&args)?;
    let runtime = runtime()?;
    let done = runtime.block_on(run(args, taken));
    // A conversation takes ten seconds at most to save its last step. A database that doesn't answer holds up the end no longer.
    runtime.shutdown_timeout(Duration::from_secs(15));
    done
}

fn main() -> ExitCode {
    misan_harness::with_room(all)
}

fn all() -> ExitCode {
    let done = start();
    // Before anything is printed, which fails if the terminal is gone.
    misan_assistant::let_go();
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Args, String> {
        Args::read(text.split_whitespace().map(String::from))
    }

    #[test]
    fn it_does_not_start_without_an_owner_or_with_a_wrong_one() {
        assert!(read("--channel 2 --model m").is_err());
        assert!(read("--owner 0 --channel 2 --model m").is_err());
        assert!(read("--owner me --channel 2 --model m").is_err());
        let a = read("--owner 1 --channel 2 --channel 3 --model m").unwrap();
        assert!(a.owner == Some(1) && a.channels == [2, 3] && !a.web && a.project.is_none());
        assert!(read("--help").unwrap().help && !a.accept_database);
        assert!(read("--owner 1 --model m --price 1,0.1,2").unwrap().price.is_some() && read("--owner 1 --model m --price much").is_err());
        assert!(read("--owner 1 --model m --accept-database").unwrap().accept_database);
        let e = read("--database=postgresql://ann:zebra@localhost/x").err().unwrap();
        assert!(e.contains("--database") && !e.contains("zebra"), "{e}");
    }

    /// So it is the same assistant as in the window.
    #[test]
    fn with_work_it_uses_the_home_of_the_assistant() {
        let home = |more: &str| read(&format!("--owner 1 --model m {more}")).unwrap().home();
        assert_eq!(home("").unwrap(), None);
        assert_eq!(home("--work w").unwrap(), std::env::home_dir().map(|h| h.join(misan_assistant::USUAL)));
        assert!(home("--work w --home other").unwrap().unwrap().ends_with("other"));
        assert!(home("--home other").is_err());
    }

    #[test]
    fn local_models_only_is_what_the_user_said_or_an_error() {
        assert_eq!(read("--owner 1 --model m").unwrap().reach, None);
        let on = read("--owner 1 --model m --local-only box:80").unwrap().reach;
        assert!(matches!(on, Some(Reach::LocalOnly(l)) if l.also() == ["box:80"]));
        assert_eq!(read("--owner 1 --model m --local-only off").unwrap().reach, Some(Reach::Anywhere));
        assert!(read("--owner 1 --model m --local-only http://box").is_err());
    }

    /// The program asks for the size of the model before it looks at any saved conversation.
    #[tokio::test]
    async fn the_switch_of_an_earlier_start_already_holds_for_the_size_of_the_model() {
        let l = std::net::TcpListener::bind((misan_testkit::elsewhere(), 0)).unwrap();
        l.set_nonblocking(true).unwrap();
        let data = tempfile::tempdir().unwrap();
        let begin = |more: &str| {
            let usual = format!("--owner 1 --model m --url http://{}/v1 --data {}", l.local_addr().unwrap(), data.path().display());
            let mut a = read(&format!("{usual} {more}")).unwrap();
            async move {
                a.begin(None).await.unwrap();
                a.reach
            }
        };
        for more in ["--local-only on", ""] {
            assert!(matches!(begin(more).await, Some(Reach::LocalOnly(_))), "{more}");
            assert!(l.accept().is_err(), "somebody was there: {more}");
        }
        for more in ["--local-only off", ""] {
            assert_eq!(begin(more).await, Some(Reach::Anywhere));
            assert!(l.accept().is_ok(), "else this shows nothing: {more}");
            while l.accept().is_ok() {}
        }
    }

    #[test]
    fn only_a_model_on_this_computer_can_give_way_to_a_game() {
        let with = |url: &str| read(&format!("--owner 1 --model m --gpu-pause busy {url}"));
        assert_eq!(with("--url http://127.0.0.1:8080/v1").unwrap().port(), Some(8080));
        assert!(["", "--url https://example.com/v1", "--url http://192.168.0.2:8080/v1"].iter().all(|u| with(u).is_err()));
    }

    /// Each level of thinking has a connection of its own. All of them get what the user chose.
    #[tokio::test]
    async fn ollamas_own_interface_gets_the_window_as_the_size_of_its_context() {
        let model = misan_testkit::stand_in::Ollama::new();
        let a = read(&format!("--owner 1 --model m --api ollama --window 9000 --url {}/v1", model.url)).unwrap();
        for effort in [None, Some("low")] {
            let m = a.model(None, effort).unwrap();
            assert_eq!(m.window(), Some(9_000));
            let messages = [misan_harness::model::Message::User("hi".into())];
            let ask = misan_harness::model::Request { system: "", tools: &[], messages: &messages, max_output: None };
            m.reply(ask, &mut |_| {}).await.unwrap();
        }
        model.check_settings(9_000);
        assert_eq!(model.asked()[1]["think"], "low");
        assert_eq!(read("--owner 1 --model m --api ollama").unwrap().url(), OLLAMA);
        assert!(read("--owner 1 --model m --api smoke").is_err() && read("--model m --api ollama --check").is_ok());
        assert_eq!(read("--owner 1 --model m").unwrap().api(), Kind::Responses);
    }
}
