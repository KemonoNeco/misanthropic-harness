//! `misan-discord`: the bot as a program.

use misan_discord::ask::{Channel, Desk};
use misan_discord::bot::{intents, Bot, Posts};
use misan_discord::limits::Limits;
use misan_discord::media::Loader;
use misan_discord::rooms::{Rooms, Setup};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::Model;
use serenity::all::{Client, GatewayError, HttpBuilder};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const HELP: &str = "\
misan-discord --owner ID --channel ID --model NAME [options]

  --owner ID        your Discord user id. Only what this account writes and clicks is trusted
  --channel ID      a channel in which a mention of the bot begins a thread. Can be repeated
  --token-env NAME  the environment variable with the token of the bot (default: DISCORD_TOKEN)

  --model NAME      the model to use
  --url URL         an OpenAI-style service (default: http://127.0.0.1:11434/v1)
  --api KIND        responses or chat, whichever the service has (default: responses)
  --key-env NAME    the environment variable that holds the key for the service
  --window TOKENS   how much the model can hold
  --claude          Claude through its own API, if built with the feature `claude`

  --project DIR     a folder that the agent can read. Everyone in the channel can have it read out
  --media DIR       a folder with pictures, GIFs, videos and other files that the agent can post
  --web             lets the agent load web pages. You are asked each time
  --about FILE      your own instructions for the agent, such as what the channel is for
  --per-hour N      messages of one person in an hour, but for you (default: 20)
  --per-day N       messages of all others together in a day (default: 500)
  --data DIR        where conversations are saved (default: .misan-discord in your home folder)
  -h, --help        this text";

type Failed = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
struct Args {
    owner: Option<u64>,
    channels: Vec<u64>,
    token_env: Option<String>,
    model: Option<String>,
    url: Option<String>,
    api: Option<String>,
    key_env: Option<String>,
    window: Option<u64>,
    claude: bool,
    project: Option<PathBuf>,
    media: Option<PathBuf>,
    web: bool,
    about: Option<PathBuf>,
    per_hour: Option<usize>,
    per_day: Option<usize>,
    data: Option<PathBuf>,
    help: bool,
}

fn number<T: std::str::FromStr>(name: &str, value: String) -> Result<T, String> {
    value.parse().map_err(|_| format!("{name} needs a number, not {value:?}."))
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
                "--api" => a.api = Some(value()?),
                "--key-env" => a.key_env = Some(value()?),
                "--window" => a.window = Some(number(&name, value()?)?),
                "--claude" => a.claude = true,
                "--project" => a.project = Some(value()?.into()),
                "--media" => a.media = Some(value()?.into()),
                "--web" => a.web = true,
                "--about" => a.about = Some(value()?.into()),
                "--per-hour" => a.per_hour = Some(number(&name, value()?)?),
                "--per-day" => a.per_day = Some(number(&name, value()?)?),
                "--data" => a.data = Some(value()?.into()),
                "-h" | "--help" => a.help = true,
                _ => return Err(format!("There is no option {name}. --help shows them all.")),
            }
        }
        if a.help {
            return Ok(a);
        }
        if a.owner.is_none() || a.channels.is_empty() || a.model.is_none() {
            return Err("--owner, --channel and --model are needed. --help shows all options.".into());
        }
        if a.claude && (a.url.is_some() || a.api.is_some() || a.key_env.is_some()) {
            return Err("--claude does not go with --url, --api or --key-env.".into());
        }
        Ok(a)
    }

    fn model(&self, key: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
        let name = self.model.as_deref().unwrap_or_default();
        if self.claude {
            return claude(name, self.window);
        }
        let api = match self.api.as_deref() {
            None | Some("responses") => Api::Responses,
            Some("chat") => Api::ChatCompletions,
            Some(other) => return Err(format!("--api is responses or chat, not {other}.").into()),
        };
        let mut model = Http::new(api, self.url.as_deref().unwrap_or("http://127.0.0.1:11434/v1"), name);
        if let Some(key) = key {
            model = model.key(key);
        }
        if let Some(tokens) = self.window {
            model = model.window(tokens);
        }
        Ok(Arc::new(model))
    }
}

#[cfg(feature = "claude")]
fn claude(name: &str, window: Option<u64>) -> Result<Arc<dyn Model>, Failed> {
    let mut model = misan_harness::model::claude::Claude::new(anthropic::Client::from_env()?, name);
    if let Some(tokens) = window {
        model = model.window(tokens);
    }
    Ok(Arc::new(model))
}

#[cfg(not(feature = "claude"))]
fn claude(_: &str, _: Option<u64>) -> Result<Arc<dyn Model>, Failed> {
    Err("This program was built without the feature `claude`.".into())
}

/// Takes a key out of the variables of this program.
fn take(var: &str) -> Result<(String, String), String> {
    let key = std::env::var(var).map_err(|_| format!("The variable {var} is not set."))?;
    std::env::remove_var(var);
    Ok((var.into(), key.trim().into()))
}

async fn run(args: Args, token: (String, String), key: Option<(String, String)>) -> Result<(), Failed> {
    let owner = args.owner.unwrap_or_default();
    let model = args.model(key.as_ref().map(|(_, k)| k.as_str()))?;
    let data = args.data.clone().or_else(|| std::env::home_dir().map(|h| h.join(".misan-discord"))).ok_or("Say with --data where to save.")?;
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
    let posts: Arc<dyn Channel> = Arc::new(Posts(Arc::new(http)));
    let desk = Arc::new(Desk::new(owner, posts.clone()));
    let secret = token.1.clone();
    let keys = [Some(token), key].into_iter().flatten().collect();
    let rooms = Rooms::open(Setup { owner, model, data, project: args.project, media: args.media, web: args.web, about, keys }, desk.clone())?;
    let limits = Mutex::new(Limits::new(args.per_hour.unwrap_or(20), args.per_day.unwrap_or(500)));
    let bot = Bot { owner, channels: args.channels.into_iter().collect(), rooms, desk, posts, limits, me: OnceLock::new(), loader: Loader::new()?, extras: Mutex::default() };
    let mut client = Client::builder(&secret, intents()).event_handler(bot).await?;
    tokio::select! {
        ended = client.start() => match ended {
            Err(serenity::Error::Gateway(GatewayError::DisallowedGatewayIntents)) => {
                Err("Discord did not let the bot read messages. Turn on \"Message Content Intent\" for it in the developer portal, under Bot.".into())
            }
            ended => Ok(ended?),
        },
        // Each step is saved as it happens, so nothing has to be done here.
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

fn start() -> Result<(), Failed> {
    let args = Args::read(std::env::args().skip(1))?;
    if args.help {
        println!("{HELP}");
        return Ok(());
    }
    // Before there are other threads, which could read the variables at the same time.
    let token = take(args.token_env.as_deref().unwrap_or("DISCORD_TOKEN"))?;
    let key = args.key_env.as_deref().map(take).transpose()?;
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(args, token, key))
}

fn main() -> ExitCode {
    match start() {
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
        assert!(read("--help").unwrap().help);
    }
}
