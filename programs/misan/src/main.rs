//! `misan`: a session of the harness in the terminal, or without a window for one task.

mod goals;

use futures::future::BoxFuture;
use misan_database::Database;
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::http::{Api, Http, Sizes};
use misan_harness::model::ollama::Ollama;
use misan_harness::model::{Asker, Model};
use misan_harness::session::{self, Config};
use misan_harness::record::{Recorder, Summary};
use misan_harness::requests::Requests;
use misan_harness::settings::{display, Settings};
use misan_harness::store::{Store, Which};
use misan_harness::tools::browser;
use misan_plugin_clearance::Clearance;
use misan_plugin_crew::Setup;
use misan_import::{has_home, option_name, Opened, Wanted};
use misan_plugin_git_ai::GitAi;
use misan_plugin_keep::Keep;
use misan_plugin_scripts::Scripts;
use misan_plugin_search::{settings, Service};
use misan_plugin_terminal::Terminals;
use misan_plugin_traffic::Recording;
use misan_tui::{Command, Program};
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long the end of the program waits for whoever still uses the database.
const LETS_GO: Duration = Duration::from_secs(5);

const HELP: &str = "\
misan --model NAME [options]              a session in a window
misan goal WHAT --model NAME [options]    a goal that agents work on until it is reached, without a window. In the window,
                                          /goal does the same. misan goal help shows what there is
misan clear SERVICE DIR --sessions DIR    the models of --crew at this service may see what is in this folder. unclear takes that back

  --model NAME      the model to use
  --url URL         an OpenAI-style service (default: http://127.0.0.1:11434/v1)
  --api KIND        responses or chat, whichever the service has, or ollama for Ollama's own (default: responses).
                    Only with ollama does --window set how much the model holds there
  --check           with --api ollama: load the model, try a tool call, show the real context, the speed and how much of
                    the model is on the graphics card, and end
  --key-env NAME    the environment variable that holds the key for the service
  --effort LEVEL    how much the model thinks: none, minimal, low, medium, high or xhigh, and with --claude
                    low, medium, high, xhigh or max. Not every model knows them (default: the service chooses)
  --window TOKENS   how much the model can hold (default: what the service says, which llama.cpp does)
  --claude          Claude through its own API, if built with the feature `claude`
  --price IN,CACHED,OUT
                    what a million tokens of the model cost in dollars, such as 0.28,0.03,0.42, with those from its cache in the
                    middle, or left out. A goal needs it if the model costs money
  --dollars-a-month N
                    what all goals in the same database can cost together in a month (default: 50). Another folder for
                    --sessions has a database of its own, unless --database names the same, and so a count of its own
  --crew FILE       who works on goals: several models, how many at once, a manager, and containers for their commands. Without
                    this, the one model does all. The docs of plugins/crew show the file
  --project DIR     the folder to work in (default: this one)
  --allow RULE      calls to allow without asking, such as \"Bash(cargo test *)\". Can be repeated
  --sessions DIR    save sessions in this folder, which must lie outside the project. Their database is a PostgreSQL server
                    of this program, in the folder beside it with \"-database\" at the end of its name. The first start
                    fetches it once, which are about 30 MB
  --database DIR    put this database into another folder, such as when it can't be started there. Also outside the project,
                    and remembered with the sessions. Or the address of a server that you run on this computer, such as
                    postgresql://me@localhost:5432/misan
  --database-password-env NAME
                    the environment variable that holds the password for that server. The address must not have it
  --continue        go on with the newest session of this project
  --resume ID       go on with this session
  --record DIR      keep a record in this folder, which must lie outside the project: what was said and done, and how
                    fast the model was. Known keys are left out
  --stats DIR       show how fast the models in such a record were, how much came from their cache, the tokens of each role
                    and how often each tool ran and failed, and end
  --requests DAYS   keep each request to a model as it goes out, with the reply, for so many days (1 to 365), in
                    .misan/requests in your own folder. Keys are left out, but all else is in there. Off without this. Each
                    start deletes what is too old
  --traffic DAYS    record web requests for so many days (1 to 365), those of the program itself and those of commands that go
                    through its proxy. Needs --sessions, and lies beside them in the folder with \"-traffic\" at the end. Keys,
                    cookies and passwords are taken out. /traffic in the window shows them. Off without this. It is no
                    protection: a program that ignores the proxy is not recorded, and nothing says so
  --local-only WHAT on: only models on this computer are asked, and MCP servers elsewhere are not used. HOST[:PORT],...
                    is the same, with these other computers that you trust as much. It is saved with the session, and
                    only off lifts it, or another list widens it, for the session that the program begins with
  --browser on|off  let the agent use a browser, with a profile of its own in .misan/browser in your own folder. Yours is not
                    touched. This starts the MCP server of Playwright, which needs Node.js and Chrome, and is fetched once.
                    You are asked about each step that does something, unless a rule allows it, but not about looks at the open
                    page. Agents of a goal each get an empty profile for that time, so your sign-ins are not there. Off without this
  -p, --print TASK  no window: do this task, print the answer and end. Nobody is asked, so what
                    needs a yes does not run
  -h, --help        this text

Goals need --sessions, which also holds them. With another computer in --url, name it in --local-only too if asking it costs
nothing. Else it counts as one that costs money: then give --price, and each goal a limit, such as --money 5.
For goal set and goal suggest, each of these can be an option, or a line below the goal, such as check: cargo test

To let the agent search the web, set a service in .misan/search.json in your own folder: {\"service\": \"searxng\", \"url\":
\"http://127.0.0.1:8888\"} for a server of your own, or {\"service\": \"brave\", \"key_env\": \"NAME OF THE VARIABLE WITH THE KEY\"}.
You are asked before each search.

The agent can write tools for itself and propose MCP servers. You are asked about each. In the window, /tools and /mcp show
them, remove them, and keep a yes of yours for later sessions. They lie in .misan in your own folder.
It can also open terminals, for programs that ask questions. You are asked about each line, and only you type passwords.
";

/// How many minutes the user's clock is ahead of UTC. A month of costs begins with theirs.
fn utc_offset() -> i32 {
    jiff::ZonedDateTime::now().offset().seconds() / 60
}
/// Where Ollama is, as others would name it in --url.
const OLLAMA: &str = "http://127.0.0.1:11434/v1";

type Failed = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
struct Args {
    model: Option<String>,
    url: Option<String>,
    api: Option<String>,
    key_env: Option<String>,
    key: Option<String>,
    effort: Option<String>,
    window: Option<u64>,
    price: Option<misan_plugin_budget::Price>,
    /// The most in dollars for a month.
    month: Option<u64>,
    claude: bool,
    check: bool,
    project: Option<PathBuf>,
    allow: Vec<String>,
    sessions: Option<PathBuf>,
    database: Option<String>,
    /// The variable with the password for a database at an address.
    password_env: Option<String>,
    /// What these two say, once the variable is out of the environment.
    wanted: Wanted,
    /// Searches the web, if the user set that up.
    search: Option<Service>,
    record: Option<PathBuf>,
    stats: Option<PathBuf>,
    /// For how many days requests are kept.
    requests: Option<u16>,
    /// For how many days web requests are recorded.
    traffic: Option<u16>,
    /// What was recorded, once for the whole program.
    recording: OnceLock<Recording>,
    newest: bool,
    resume: Option<String>,
    print: Option<String>,
    reach: Option<Reach>,
    browser: bool,
    help: bool,
    /// What the service says that its models can hold.
    sizes: Sizes,
    /// The sessions, once for the whole program: its server ends with it.
    opened: OnceLock<Opened>,
    /// Where requests are kept, or were before.
    kept: Option<Requests>,
    /// What the user wants with their goals, with the parts of a goal that are options.
    goal: Option<(String, Vec<(String, String)>)>,
    /// The tools and MCP servers of agents, once for the whole program. Nothing if the user's own folder is not known.
    keep: Option<Keep>,
    /// The file that says who works on goals, and what stands in it.
    crew: Option<PathBuf>,
    setup: Setup,
    /// What tells git-ai which model changed a file, once for the whole program.
    git_ai: GitAi,
    /// A service and a folder that it may see, or may not any more.
    clear: Option<(String, PathBuf, bool)>,
}

impl Args {
    fn read(mut from: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut a = Args { keep: own_folder().map(Keep::new), ..Args::default() };
        let mut from = from.by_ref().peekable();
        if from.next_if(|w| w == "goal").is_some() {
            let words: Vec<_> = std::iter::from_fn(|| from.next_if(|w| !w.starts_with("--") && w != "-h")).collect();
            a.goal = Some((words.join(" "), vec![]));
        }
        if let Some(which) = from.next_if(|w| w == "clear" || w == "unclear") {
            let mut word = || from.next_if(|w| !w.starts_with('-')).ok_or(format!("After {which} come a service and a folder."));
            a.clear = Some((word()?, word()?.into(), which == "clear"));
        }
        while let Some(name) = from.next() {
            let mut value = || from.next().ok_or(format!("{name} needs a value."));
            if let (Some((_, parts)), Some(part)) = (&mut a.goal, name.strip_prefix("--").and_then(goals::part)) {
                parts.push((part.into(), if part == "look" { String::new() } else { value()? }));
                continue;
            }
            match name.as_str() {
                "--model" => a.model = Some(value()?),
                "--url" => a.url = Some(value()?),
                "--api" => a.api = Some(value()?),
                "--key-env" => a.key_env = Some(value()?),
                "--effort" => a.effort = Some(value()?),
                "--window" => a.window = Some(value()?.parse().map_err(|_| "--window needs a number of tokens.")?),
                "--price" => a.price = Some(misan_plugin_budget::Price::dollars(&value()?)?),
                "--dollars-a-month" => a.month = Some(value()?.parse().map_err(|_| "--dollars-a-month needs a whole number.")?),
                "--claude" => a.claude = true,
                "--check" => a.check = true,
                "--crew" => a.crew = Some(value()?.into()),
                "--project" => a.project = Some(value()?.into()),
                "--allow" => a.allow.push(value()?),
                "--sessions" => a.sessions = Some(value()?.into()),
                "--database" => a.database = Some(value()?),
                "--database-password-env" => a.password_env = Some(value()?),
                "--record" => a.record = Some(value()?.into()),
                "--stats" => a.stats = Some(value()?.into()),
                "--requests" => a.requests = Some(misan_tui::requests::days(&value()?)?),
                "--traffic" => a.traffic = Some(misan_plugin_traffic::setting::read_days(&value()?)?),
                "--continue" => a.newest = true,
                "--resume" => a.resume = Some(value()?),
                "--local-only" => a.reach = Some(value()?.parse()?),
                "--browser" => a.browser = misan_tui::browser(&value()?)?,
                "-p" | "--print" => a.print = Some(value()?),
                "-h" | "--help" => a.help = true,
                _ => return Err(format!("There is no option {}. --help shows them all.", option_name(&name))),
            }
        }
        if a.sessions.is_none() && (a.newest || a.resume.is_some()) {
            return Err("To go on with a session, say with --sessions where they are.".into());
        }
        if a.sessions.is_none() && (a.database.is_some() || a.password_env.is_some()) {
            return Err("--database is for saved sessions, so say with --sessions where they are.".into());
        }
        let helps = a.help || a.goal.as_ref().is_some_and(|(text, _)| text == "help");
        a.help = helps;
        if a.sessions.is_none() && a.traffic.is_some() && !helps {
            return Err("Web requests are recorded in the database of the sessions, so say with --sessions where they are.".into());
        }
        if a.goal.is_some() && !helps && a.sessions.is_none() {
            return Err("Goals are kept with the sessions, so say with --sessions where they are.".into());
        }
        if a.clear.is_some() && a.sessions.is_none() {
            return Err("What a service may see is kept with the sessions, so say with --sessions where they are.".into());
        }
        if a.goal.is_some() && (a.print.is_some() || a.newest || a.resume.is_some()) {
            return Err("A goal has sessions of its own, so it goes with neither -p, --continue nor --resume.".into());
        }
        if a.claude && (a.url.is_some() || a.api.is_some() || a.key_env.is_some()) {
            return Err("--claude does not go with --url, --api or --key-env.".into());
        }
        if a.check && !a.is_ollama() {
            return Err("--check needs --api ollama.".into());
        }
        if let Some(level) = a.effort.as_ref().filter(|l| !a.levels().contains(&l.as_str())) {
            return Err(format!("There is no effort {level}, only: {}.", a.levels().join(", ")));
        }
        Ok(a)
    }

    fn levels(&self) -> &'static [&'static str] {
        if self.claude { &["low", "medium", "high", "xhigh", "max"] } else { &["none", "minimal", "low", "medium", "high", "xhigh"] }
    }

    /// Takes the keys out of the variables of this program, since the commands of the agent get those. Only the names of the
    /// variables that the user gave say that they are keys. The same with the password of the database.
    fn take_key(&mut self) -> Result<(), String> {
        let found = own_folder().map(|f| settings::read(&f, |name| std::env::var(name).ok())).transpose()?.flatten();
        if let Some(folder) = &self.sessions {
            let taken = Wanted::take(folder, self.database.as_deref(), self.password_env.as_deref());
            self.wanted = taken.map_err(|e| e.to_string())?;
        }
        let value = |var: &str| std::env::var(var).map_err(|_| format!("The variable {var} is not set."));
        if let Some(file) = &self.crew {
            // Without the name, since somebody may have put the key itself there.
            self.setup = Setup::read(file, &mut |var| std::env::var(var).map_err(|_| "a variable that key_env names is not set".into()))?;
        }
        self.key = self.key_env.as_deref().map(value).transpose()?;
        // Claude reads its own ones again for each model. Its commands don't get them anyway.
        let of_claude = |var: &str| self.claude && ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"].iter().any(|v| var.eq_ignore_ascii_case(v));
        for var in self.key_env.iter().chain(self.setup.keys().keys()).filter(|v| !of_claude(v)) {
            std::env::remove_var(var);
        }
        // Only now, since it can be the same one.
        if let Some((service, key)) = found {
            key.iter().for_each(|var| std::env::remove_var(var));
            self.search = Some(service);
        }
        Ok(())
    }

    /// Which service may see what, for the models of --crew.
    fn clearance(&self, db: &misan_database::Database) -> Result<Clearance, Failed> {
        let own = self.sessions.iter().cloned().collect::<Vec<_>>();
        Ok(Clearance::open(db, "clearance", None, &own)?)
    }

    /// What the user types to clear this folder for this service.
    fn clears(&self, service: &str, clear: &Path) -> String {
        let at = |option: &str, value: Option<String>| value.map(|v| format!(" {option} \"{v}\"")).unwrap_or_default();
        let sessions = at("--sessions", self.sessions.as_deref().map(display));
        let database = at("--database", self.database.clone()) + &at("--database-password-env", self.password_env.clone());
        format!("misan clear {service} \"{}\"{sessions}{database}", display(clear))
    }

    fn is_ollama(&self) -> bool {
        self.api.as_deref() == Some("ollama")
    }

    fn ollama(&self, name: &str, effort: Option<&str>) -> Ollama {
        let mut model = Ollama::new(self.url.as_deref().unwrap_or("http://127.0.0.1:11434"), name).sizes(&self.sizes);
        if let Some(key) = &self.key {
            model = model.key(key);
        }
        if let Some(tokens) = self.window {
            model = model.context(tokens);
        }
        // Else its requests would wait here for each other.
        if let Some(most) = self.setup.local_at_once() {
            model = model.parallel(most);
        }
        if let Some(level) = effort {
            model = model.effort(level);
        }
        model
    }

    fn service(&self, name: &str) -> Result<Http, Failed> {
        let api = match self.api.as_deref() {
            None | Some("responses") => Api::Responses,
            Some("chat") => Api::ChatCompletions,
            Some(other) => return Err(format!("--api is responses, chat or ollama, not {other}.").into()),
        };
        let mut model = Http::new(api, self.url.as_deref().unwrap_or(OLLAMA), name);
        if let Some(key) = &self.key {
            model = model.key(key);
        }
        if let Some(tokens) = self.window.or_else(|| self.sizes.of(name)) {
            model = model.window(tokens);
        }
        Ok(model)
    }

    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
        if self.claude {
            return claude(name, self.window, effort, None);
        }
        if self.is_ollama() {
            return Ok(Arc::new(self.ollama(name, effort)));
        }
        let model = self.service(name)?;
        Ok(Arc::new(match effort {
            Some(level) => model.effort(level),
            None => model,
        }))
    }

    async fn models(&self) -> Result<Vec<String>, Failed> {
        if self.claude {
            return claude_models().await;
        }
        if self.is_ollama() {
            return Ok(self.ollama("", None).models().await?);
        }
        Ok(self.sizes.models(&self.service("")?).await?)
    }

    /// Asks the service how much the model can hold, unless the user said so. Ollama is asked then too, since the model may hold
    /// less than the user wants.
    async fn find_size(&self) -> Result<(), Failed> {
        if let Some(name) = self.model.as_ref().filter(|_| self.is_ollama()) {
            self.ollama(name, None).find_size().await;
            return Ok(());
        }
        if let (Some(name), None, false) = (&self.model, self.window, self.claude) {
            self.sizes.find(&self.service(name)?).await;
        }
        Ok(())
    }

    /// The saved sessions in this folder. The first call can take a while and tell of it, so it comes before the window.
    fn store(&self, folder: &Path, project: &Path) -> Result<Store, Failed> {
        if let Some(all) = self.opened.get() {
            return Ok(all.store.clone());
        }
        let real = misan_database::real(project)?;
        self.opens(folder, Some(&real))
    }

    /// Opens them. Without a project, no agent works anywhere, so they can lie where they are.
    fn opens(&self, folder: &Path, project: Option<&Path>) -> Result<Store, Failed> {
        let (sessions, database) = misan_import::locate(folder, &self.wanted)?;
        // A session refuses that too, but only once a whole server is set up there.
        if let Some(f) = [Some(&*sessions), database.folder()].into_iter().flatten().find(|f| project.is_some_and(|p| f.starts_with(p))) {
            return Err(format!("Saved sessions and their database must not lie in the project, but {} does.", display(f)).into());
        }
        let tell = |t: &str| eprintln!("{}", shown(t.into(), std::io::stderr()));
        let all = misan_import::open_wanted(folder, &self.wanted, &tell, |all| {
            // A server is easily named for two programs. The assistant would go over what was said here.
            if database.folder().is_none() && has_home(&all.place)? {
                let why = format!("The database at {database} belongs to the assistant. Make one of its own for these sessions.");
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, why));
            }
            Ok(())
        }).map_err(|e| {
            // What is in the way there, such as rights or a name that PostgreSQL can't take, may not be so elsewhere.
            let more = if e.kind() == std::io::ErrorKind::Other { " (--database puts the database into another folder)" } else { "" };
            format!("{e}{more}")
        })?;
        let store = &self.opened.get_or_init(|| all).store;
        self.keep.iter().for_each(|k| k.notes_in(store));
        Ok(store.clone())
    }

    /// The web requests that are recorded, or were before. The sessions have to be open.
    fn recording(&self) -> Result<Recording, Failed> {
        if let Some(r) = self.recording.get() {
            return Ok(r.clone());
        }
        let (folder, opened) = self.sessions.as_ref().zip(self.opened.get()).ok_or("Web requests are recorded in the database of the sessions, which are not open.")?;
        let mut name = std::path::absolute(folder)?.into_os_string();
        name.push("-traffic");
        let new = Recording::for_days(&Database::open(opened.place.clone())?, Path::new(&name), self.traffic)?;
        Ok(self.recording.get_or_init(|| new).clone())
    }

    /// The saved session to go on with. `resume` goes before what the options say.
    fn which(&self, store: &Store, project: &Path, resume: Option<&str>, newest: bool) -> Result<Option<String>, Failed> {
        if resume.is_some() || !newest {
            return Ok(resume.map(String::from));
        }
        let which = Which { project: Some(project.into()), most: 1, ..Which::default() };
        let newest = store.list(&which)?.into_iter().next();
        Ok(Some(newest.ok_or("There is no saved session of this project.")?.id))
    }

    /// The switch for local models only, for what is asked before the session is there.
    fn local_only(&self) -> Result<Option<LocalOnly>, Failed> {
        match (&self.reach, &self.sessions) {
            (Some(Reach::LocalOnly(l)), _) => Ok(Some(l.clone())),
            (None, Some(folder)) if self.newest || self.resume.is_some() => {
                let settings = Settings::new(self.project.as_deref().unwrap_or(Path::new(".")))?;
                let store = self.store(folder, settings.project())?;
                let id = self.which(&store, settings.project(), self.resume.as_deref(), self.newest)?;
                Ok(id.map(|id| LocalOnly::of(&store, &id)).transpose()?.flatten())
            }
            _ => Ok(None),
        }
    }

    /// The folder to work in.
    fn project(&self) -> &Path {
        self.project.as_deref().unwrap_or(Path::new("."))
    }

    /// `resume` goes before what the options say.
    fn config(&self, resume: Option<&str>, newest: bool) -> Result<Config, Failed> {
        let name = self.model.as_deref().ok_or("Say with --model which model to use. --help shows all options.")?;
        let mut config = self.config_in(self.project(), self.model(name, self.effort.as_deref())?, false)?;
        if let Some(keep) = self.keep_for(self.project()) {
            keep.joins(&mut config);
        }
        if let Some(store) = &config.store {
            config.resume = self.which(store, config.settings.project(), resume, newest)?;
        }
        Ok(config)
    }

    /// What agents bring into the sessions of this project. Nothing if the project would hold it.
    fn keep_for(&self, project: &Path) -> Option<&Keep> {
        self.keep.as_ref().filter(|_| !holds_own(project))
    }

    /// A new session with this model in this folder, still without what [`Args::keep_for`] gives it. For a goal, whatever else its agents have comes from
    /// the crew, which knows where each works.
    fn config_in(&self, project: &Path, model: Arc<dyn Model>, for_goal: bool) -> Result<Config, Failed> {
        let mut settings = Settings::new(project)?;
        for rule in &self.allow {
            settings = settings.allow(rule)?;
        }
        if let (Some(var), Some(key)) = (&self.key_env, &self.key) {
            settings.hide_key(var, key);
        }
        self.setup.keys().iter().for_each(|(var, key)| settings.hide_key(var, key));
        if let Some(file) = &self.crew {
            // It says who gets the project, and at what price.
            settings.guard(file);
        }
        if let Some((var, password)) = self.wanted.secret() {
            settings.hide_key(var, password);
        }
        if let Some(own) = own_folder() {
            settings = closed(settings, &own.join("engine"))?;
            // It says who gets what is searched for, and a key.
            settings.guard(&own.join(settings::FILE));
        }
        self.keep.iter().for_each(|k| k.keeps_from(&mut settings));
        if let Some(folder) = kept_in() {
            settings = misan_tui::requests::keeps_from(settings, &folder)?;
        }
        if let Some(home) = self.sessions.as_deref().map(std::path::absolute).transpose()?.as_deref().and_then(Path::parent) {
            // It says whether Claude Code and Codex may change these goals through `misan-bridge`, whose home this is.
            settings.close(&home.join("bridge").join("settings.json"));
        }
        let recorder = self.record.as_deref().map(|folder| recorder(folder, &mut settings)).transpose()?;
        let mut config = Config::new(model, settings, Arc::new(Nobody));
        // What may be tested is up to the user alone, in each session.
        config.plugins.extend(misan_plugin_security::Targets::of_user().map(|t| t.keeper()));
        config.plugins.push(Arc::new(self.git_ai.clone()));
        config.record = recorder.unwrap_or_else(Recorder::off);
        config.reach = self.reach.clone();
        config.requests = self.kept.clone();
        if let Some(s) = &self.search {
            s.offer(&mut config);
        }
        // Then the project could bring along tools that count as the user's, or programs that npx starts for the browser.
        let is_inside = holds_own(config.settings.project());
        match own_folder().map(|f| f.join("browser")) {
            Some(_) if self.browser && is_inside => {
                return Err("There can be no browser in this project, since your own folder .misan lies in it. Start in another folder.".into());
            }
            Some(folder) if self.browser => {
                if let Some(why) = browser::missing() {
                    return Err(why.into());
                }
                if for_goal { browser::keeps_from(&mut config.settings, &folder)? } else { browser::add(&mut config, &folder)? }
            }
            // Another session may have one.
            Some(folder) => browser::keeps_from(&mut config.settings, &folder)?,
            None if self.browser => return Err("There can be no browser, since your own folder is not known.".into()),
            None => {}
        }
        if !for_goal {
            config.plugins.push(Arc::new(Scripts));
            config.plugins.push(Arc::new(Terminals));
        }
        if let Some(folder) = &self.sessions {
            config.store = Some(self.store(folder, config.settings.project())?);
            self.recording()?.offer(&mut config)?;
        }
        Ok(config)
    }
}

/// Where this program keeps things of the user, whatever the project is.
fn own_folder() -> Option<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute()).map(|h| h.join(".misan"))
}

/// Whether the user's own folder lies in this project.
fn holds_own(project: &Path) -> bool {
    own_folder().is_some_and(|own| real(&own).starts_with(real(project)))
}

/// Where a path leads, also if its end is not there yet.
fn real(path: &Path) -> PathBuf {
    misan_database::real(path).unwrap_or_else(|_| path.into())
}

/// Where requests to models are kept, if the user wants that.
fn kept_in() -> Option<PathBuf> {
    own_folder().map(|f| f.join("requests"))
}

/// Keeps the agent away from the model server, whose settings `misan-engine` has in this folder. It holds whatever the user allows.
fn closed(mut settings: Settings, folder: &Path) -> Result<Settings, Failed> {
    // The second names what the server starts besides itself.
    ["server.json", "started.json"].iter().for_each(|file| settings.close(&folder.join(file)));
    // This also holds with the folder where it lies. By itself it only shows its help.
    for command in ["misan-engine *", "misan-engine.exe *"] {
        for tool in ["Bash", "PowerShell"] {
            settings = settings.deny(&format!("{tool}({command})"))?;
        }
    }
    Ok(settings)
}

/// A record in this folder, which the agent can't change without a question.
fn recorder(folder: &Path, settings: &mut Settings) -> Result<Recorder, Failed> {
    let folder = std::path::absolute(folder)?;
    // Before it is made. What there is of it already can be a link into the project.
    let there = folder.ancestors().find_map(|a| Some((a, a.canonicalize().ok()?)));
    let real = there.map_or(folder.clone(), |(a, real)| real.join(folder.strip_prefix(a).unwrap_or(Path::new(""))));
    let project = settings.project().canonicalize()?;
    if real.starts_with(&project) {
        return Err(format!("The record must not lie in the project, but {} does.", display(&folder)).into());
    }
    // Then each change in the project would count as one to the record.
    if project.starts_with(&real) {
        return Err(format!("The project lies in {}. The record needs a folder of its own, such as {}.", display(&folder), display(&folder.join("record"))).into());
    }
    settings.guard(&real);
    Ok(Recorder::to(&real)?)
}

#[cfg(feature = "claude")]
fn claude(name: &str, window: Option<u64>, effort: Option<&str>, key: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
    let client = key.map_or_else(anthropic::Client::from_env, anthropic::Client::new)?;
    let mut model = misan_harness::model::claude::Claude::new(client, name);
    if let Some(tokens) = window {
        model = model.window(tokens);
    }
    if let Some(level) = effort {
        model = model.effort(level);
    }
    Ok(Arc::new(model))
}

#[cfg(feature = "claude")]
async fn claude_models() -> Result<Vec<String>, Failed> {
    Ok(misan_harness::model::claude::Claude::new(anthropic::Client::from_env()?, "").models().await?)
}

#[cfg(not(feature = "claude"))]
fn claude(_: &str, _: Option<u64>, _: Option<&str>, _: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
    Err("This program was built without the feature `claude`.".into())
}

#[cfg(not(feature = "claude"))]
async fn claude_models() -> Result<Vec<String>, Failed> {
    Err("This program was built without the feature `claude`.".into())
}

impl Program for Args {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        let mut config = self.config(resume, false).map_err(|e| e.to_string())?;
        // What the user said is about the session that the program began with, and new ones. So it does not lift the switch for another
        // one that they open from there, nor does it widen its list.
        config.reach.take_if(|r| *r == Reach::Anywhere);
        if let (Some(Reach::LocalOnly(said)), Some(id), Some(store)) = (&config.reach, &config.resume, &config.store) {
            let own = LocalOnly::of(store, id).map_err(|e| e.to_string())?;
            config.reach = Some(Reach::LocalOnly(own.map_or(said.clone(), |own| own.and(said))));
        }
        Ok(config)
    }
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String> {
        self.model(name, effort).map_err(|e| e.to_string())
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { self.models().await.map_err(|e| e.to_string()) })
    }
    fn efforts(&self) -> &[&str] {
        self.levels()
    }
    fn effort(&self) -> Option<String> {
        self.effort.clone()
    }
    fn commands(&self) -> Vec<Command> {
        if self.keep.is_some() { vec![misan_tui::own::TOOLS, misan_tui::own::SERVERS] } else { vec![] }
    }
    fn command(&self, name: &str, rest: &str) -> BoxFuture<'_, Result<String, String>> {
        let (keep, name, rest) = (self.keep.clone(), name.to_string(), rest.to_string());
        Box::pin(async move {
            // It reads and writes files.
            let work = move || match (&keep, name.as_str()) {
                (Some(k), "tools") => k.for_tools(&rest),
                (Some(k), "mcp") => k.for_servers(&rest),
                _ => Err(format!("This program does not offer /{name}.")),
            };
            tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into()))
        })
    }
}

/// Without a window there is no one to ask. The window puts itself in the place of this.
struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

/// What others wrote must not act on a terminal. A file or another program gets it as it is.
fn shown(text: String, on: impl IsTerminal) -> String {
    if on.is_terminal() { misan_tui::clean(&text) } else { text }
}

/// Does this work, held to the switch if there is one.
async fn under<T>(local: &Option<LocalOnly>, work: impl Future<Output = T>) -> T {
    match local {
        Some(l) => l.hold(work).await,
        None => work.await,
    }
}

/// Deletes the kept requests whose time is over, and keeps new ones if the user wants that. Afterwards it says what went wrong.
async fn run(mut args: Args) -> Result<ExitCode, Failed> {
    match kept_in() {
        Some(folder) => args.kept = misan_tui::requests::open(&folder, args.requests)?,
        None if args.requests.is_some() => return Err("Requests can't be kept, since your own folder is not known.".into()),
        None => {}
    }
    let kept = args.kept.clone();
    // Also what no session asks, such as --check.
    let done = Asker { requests: kept.clone(), ..Asker::default() }.asks(work(args)).await;
    if let Some(what) = kept.and_then(|k| k.trouble()) {
        eprintln!("{}", shown(what, std::io::stderr()));
    }
    done
}

/// Lets a service see what is in a folder, or takes that back.
fn clears(args: &Args) -> Result<String, Failed> {
    let (service, folder, may) = args.clear.as_ref().ok_or("There is nothing to clear.")?;
    let sessions = args.sessions.as_deref().ok_or("Say with --sessions where the sessions are.")?;
    args.opens(sessions, None)?;
    let place = args.opened.get().ok_or("The sessions are not open.")?.place.clone();
    let (lists, service, folder) = (args.clearance(&misan_database::Database::open(place)?)?, misan_plugin_crew::meant(service), std::path::absolute(folder)?);
    if *may {
        lists.allow(&service, &folder)?;
        return Ok(format!("{service} may see what is in {}.", display(&folder)));
    }
    let was = lists.take_back(&service, &folder)?;
    let real = folder.canonicalize().unwrap_or(folder.clone());
    // It can still be seen as a part of another one.
    if let Some(around) = lists.cleared()?.remove(&service).into_iter().flatten().find(|f| real.starts_with(f)) {
        return Err(format!("{service} may still see {}, as a part of {}. Take that back, and clear the folders in it that you want.", display(&folder), display(&around)).into());
    }
    match was {
        true => Ok(format!("{service} may not see {} any more.", display(&folder))),
        false => Err(format!("{} is not cleared for {service} by itself.", display(&folder)).into()),
    }
}

async fn work(args: Args) -> Result<ExitCode, Failed> {
    if args.clear.is_some() {
        let said = tokio::task::spawn_blocking(move || clears(&args)).await??;
        println!("{}", shown(said, std::io::stdout()));
        return Ok(ExitCode::SUCCESS);
    }
    if args.check {
        let name = args.model.as_deref().ok_or("Say with --model which model to check.")?;
        let model = args.ollama(name, args.effort.as_deref());
        let found = under(&args.local_only()?, model.check()).await?;
        println!("{}", shown(found.to_string(), std::io::stdout()));
        return Ok(ExitCode::SUCCESS);
    }
    under(&args.local_only()?, args.find_size()).await?;
    if args.goal.is_some() {
        return goals::alone(args).await;
    }
    let config = args.config(args.resume.as_deref(), args.newest)?;
    let Some(task) = args.print.clone() else {
        let window = goals::Window::open(args).await?;
        let closed = misan_tui::run_with(config, window.clone()).await;
        window.ends().await;
        let closed = closed?;
        if let Some(id) = closed.session {
            // Not with a macro that breaks the program if the terminal is gone.
            let _ = writeln!(std::io::stdout(), "To go on with this session: --resume {id}");
        }
        for folder in closed.worktrees {
            let _ = writeln!(std::io::stdout(), "The agent was still in the worktree {}.", folder.display());
        }
        return Ok(ExitCode::SUCCESS);
    };
    let mut agent = session::start(config).await?;
    // The commands of the agent don't hear Ctrl+C on Unix. They end when the agent goes away.
    let mut hears = |_: &str| {};
    let ended = tokio::select! {
        ended = agent.say(&task, &mut hears) => Some(ended),
        _ = tokio::signal::ctrl_c() => None,
        () = misan_tui::told_to_end() => None,
    };
    let Some(ended) = ended else {
        drop(agent);
        return Err("Stopped.".into());
    };
    let ended = ended?;
    if let Some(folder) = agent.worktree() {
        eprintln!("The agent was still in the worktree {}.", folder.display());
    }
    match ended {
        Ended::Answer(text) => {
            writeln!(std::io::stdout(), "{}", shown(text, std::io::stdout()))?;
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("The task did not come to an end: {other:?}").into()),
    }
}

fn start() -> Result<ExitCode, Failed> {
    let mut args = Args::read(std::env::args().skip(1))?;
    if args.help {
        println!("{}", if args.goal.is_some() { goals::help() } else { HELP.into() });
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(folder) = &args.stats {
        let figures = Summary::read(folder).map_err(|e| format!("The record in {} can't be read: {e}", display(folder)))?;
        println!("{}", shown(figures.to_string(), std::io::stdout()));
        return Ok(ExitCode::SUCCESS);
    }
    // Before there are other threads, which could read the variables at the same time.
    args.take_key()?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let done = runtime.block_on(run(args));
    misan_tui::finish(runtime);
    done
}

fn main() -> ExitCode {
    misan_harness::with_room(all)
}

fn all() -> ExitCode {
    let done = start();
    // A thread can still use the database, whose server would else go on. Before anything is printed, which fails without a terminal.
    misan_database::all_let_go(LETS_GO);
    done.unwrap_or_else(|e| {
        eprintln!("{}", shown(e.to_string(), std::io::stderr()));
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use misan_harness::model::{Heard, ModelError, Reply, Request, Stop, ToolCall};

    fn read(args: &[&str]) -> Result<Args, String> {
        Args::read(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn the_key_is_not_left_for_commands() {
        std::env::set_var("MISAN_TEST_PLAIN", "some words");
        let mut a = read(&["--key-env", "MISAN_TEST_PLAIN"]).unwrap();
        a.take_key().unwrap();
        assert_eq!(a.key.as_deref(), Some("some words"));
        assert!(std::env::var_os("MISAN_TEST_PLAIN").is_none() && a.take_key().is_err());
    }

    #[test]
    fn traffic_is_only_recorded_if_the_user_says_so_and_where() {
        assert!(read(&["--model", "m", "--sessions", "s"]).unwrap().traffic.is_none());
        assert_eq!(read(&["--traffic", "3", "--sessions", "s"]).unwrap().traffic, Some(3));
        assert!(read(&["--traffic", "3"]).err().unwrap().contains("--sessions"));
        assert!(read(&["--traffic", "0", "--sessions", "s"]).err().unwrap().contains("1 to 365"));
    }

    #[test]
    fn requests_are_kept_for_as_many_days_as_the_user_says_and_not_without() {
        assert!(read(&["--model", "m"]).unwrap().requests.is_none());
        assert_eq!(read(&["--requests", "7"]).unwrap().requests, Some(7));
        for wrong in ["0", "366", "-1", "a week", "99999999999", ""] {
            assert!(read(&["--requests", wrong]).err().unwrap().contains("1 to 365"), "{wrong}");
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("requests");
        assert!(misan_tui::requests::open(&folder, None).unwrap().is_none() && !folder.exists());
        assert!(misan_tui::requests::open(&folder, Some(1)).unwrap().unwrap().is_on() && folder.is_dir());
        // Without the switch, it only deletes.
        std::fs::write(folder.join("until-1000-1-1-1.jsonl"), "old").unwrap();
        assert!(!misan_tui::requests::open(&folder, None).unwrap().unwrap().is_on());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    /// Reading the options makes nothing on the disk, and the browser is only there if the user says so.
    #[test]
    fn a_browser_is_there_only_if_the_user_says_so_and_what_agents_bring_has_its_commands() {
        assert!(!read(&["--model", "m"]).unwrap().browser && read(&["--browser", "on"]).unwrap().browser);
        assert!(!read(&["--browser", "off"]).unwrap().browser && read(&["--browser", "yes"]).is_err());
        let dir = tempfile::tempdir().unwrap();
        let mut a = read(&["--model", "m", "--window", "9000", "--project", dir.path().to_str().unwrap()]).unwrap();
        let c = a.config(None, false).unwrap();
        assert!(c.mcp_add && c.mcp.iter().all(|s| s.name != "browser"));
        a.keep = Some(Keep::new(dir.path().join("own")));
        let names: Vec<_> = Program::commands(&a).iter().map(|c| c.name).collect();
        assert_eq!(names, ["tools", "mcp"]);
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let said = |name: &str, rest: &str| runtime.block_on(Program::command(&a, name, rest));
        assert!(said("tools", "").unwrap().contains("no tool") && said("mcp", "").unwrap().contains("no MCP server"));
        assert!(said("mcp", "keep x").is_err() && said("other", "").is_err() && !dir.path().join("own").exists());
    }

    #[test]
    fn ollama_gets_the_window_as_the_size_of_its_context() {
        let a = read(&["--model", "m", "--api", "ollama", "--window", "9000", "--check"]).unwrap();
        assert!(a.check);
        assert_eq!(a.model("m", Some("low")).unwrap().window(), Some(9_000));
        // Without it, the harness has a size of its own, and never none.
        assert!(read(&["--api", "ollama"]).unwrap().model("m", None).unwrap().window().is_some());
        assert_eq!(read(&["--api", "chat"]).unwrap().model("m", None).unwrap().window(), None);
        assert!(read(&["--model", "m", "--check"]).is_err());
        let Err(e) = read(&["--api", "other"]).unwrap().model("m", None) else { panic!("there is no such interface") };
        assert!(e.to_string().contains("ollama"), "{e}");
    }

    /// Else the test says that all is well, and the first task fails with a model that can't think.
    #[tokio::test]
    async fn the_check_asks_with_the_effort_that_tasks_have() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            use std::io::Read;
            // It says no to everything, but only the second request is the chat. It says that it closes, else that request can go to the old line.
            let mut chat = String::new();
            for says in ["200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\n{}", "400 Bad\r\nconnection: close\r\ncontent-length: 35\r\n\r\n{\"error\":\"m does not support that\"}"] {
                let (mut s, _) = l.accept().unwrap();
                s.set_read_timeout(Some(std::time::Duration::from_secs(20))).unwrap();
                let (mut got, mut part) = (vec![], [0; 4096]);
                chat = loop {
                    let n = s.read(&mut part).unwrap();
                    got.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let long = head.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
                    if body.len() >= long.unwrap_or(0) {
                        break body.to_string();
                    }
                };
                s.write_all(format!("HTTP/1.1 {says}").as_bytes()).unwrap();
            }
            chat
        });
        let args = read(&["--model", "m", "--api", "ollama", "--url", &url, "--effort", "high", "--window", "9000", "--check"]).unwrap();
        let e = run(args).await.unwrap_err().to_string();
        assert!(e.contains("does not support that"), "{e}");
        let chat: serde_json::Value = serde_json::from_str(&served.join().unwrap()).unwrap();
        assert_eq!((&chat["think"], &chat["options"]["num_ctx"]), (&"high".into(), &9_000.into()));
    }

    /// Before there is a session, the switch already holds, also the one that a saved session has.
    #[tokio::test]
    async fn local_models_only_holds_for_what_is_asked_before_the_session() {
        let l = std::net::TcpListener::bind((misan_testkit::elsewhere(), 0)).unwrap();
        l.set_nonblocking(true).unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let dir = misan_testkit::home();
        let (project, sessions) = (dir.path().join("p"), dir.path().join("sessions"));
        std::fs::create_dir(&project).unwrap();
        let args = |more: &[&str]| {
            let usual = ["--model", "m", "--url", &url, "--project", project.to_str().unwrap(), "--sessions", sessions.to_str().unwrap()];
            read(&[&usual, more].concat())
        };
        let refused = |e: Failed| e.to_string().contains("only local models");
        for api in ["ollama", "chat"] {
            assert!(refused(run(args(&["--api", api, "--local-only", "on", "-p", "hi"]).unwrap()).await.unwrap_err()), "{api}");
            // Nobody says it again.
            assert!(refused(run(args(&["--api", api, "--continue", "-p", "hi"]).unwrap()).await.unwrap_err()), "{api}");
        }
        assert!(refused(run(args(&["--api", "ollama", "--local-only", "on", "--check"]).unwrap()).await.unwrap_err()));
        assert!(l.accept().is_err(), "somebody was there");
        // It reaches the size of the model at once when the user lifts it.
        let lifted = args(&["--api", "ollama", "--continue", "--local-only", "off"]).unwrap();
        assert_eq!(lifted.local_only().unwrap(), None);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), lifted.find_size()).await;
        assert!(l.accept().is_ok(), "else this shows nothing");
        for wrong in ["", "yes please", "http://box", "*"] {
            assert!(args(&["--local-only", wrong]).is_err(), "{wrong:?}");
        }
    }

    /// What the user said at the start is about that session and new ones. A saved one that they open from there keeps what it was
    /// saved with.
    #[tokio::test]
    async fn a_saved_session_opened_from_another_one_keeps_its_stricter_list() {
        let dir = misan_testkit::home();
        let (project, sessions) = (dir.path().join("p"), dir.path().join("sessions"));
        std::fs::create_dir(&project).unwrap();
        let args = |more: &[&str]| {
            let usual = ["--model", "m", "--url", "http://127.0.0.1:1/v1", "--project", project.to_str().unwrap(), "--sessions", sessions.to_str().unwrap()];
            read(&[&usual, more].concat()).unwrap()
        };
        // It keeps the server, which the others then use too.
        let first = args(&[]);
        let store = first.store(&sessions, &project).unwrap();
        // Nobody answers there, but only one in which something was said is kept.
        let begun = |local: &str| {
            let mut config = args(&["--local-only", local]).config(None, false).unwrap();
            config.options.retries = misan_harness::retry::Retries::none();
            async {
                let mut agent = session::start(config).await.unwrap();
                assert!(agent.say("hi", &mut |_| {}).await.is_err());
                agent.address().session().to_string()
            }
        };
        for (saved, said, then) in [
            ("on", "box:80", Some(vec![])), ("box:80,x", "box,y", Some(vec!["box:80"])), ("box", "on", Some(vec![])), ("off", "box:80", Some(vec!["box:80"])),
            ("on", "off", Some(vec![])), ("off", "off", None),
        ] {
            let id = begun(saved).await;
            let config = Program::config(&args(&["--local-only", said]), Some(&id)).unwrap();
            drop(session::start(config).await.unwrap());
            let now = LocalOnly::of(&store, &id).unwrap().map(|l| l.also());
            assert_eq!(now, then.map(|t| t.into_iter().map(String::from).collect()), "{saved}, then {said}");
        }
        // The one that the program begins with gets what the user says now.
        let id = begun("on").await;
        drop(session::start(args(&["--local-only", "box:80"]).config(Some(&id), false).unwrap()).await.unwrap());
        assert_eq!(LocalOnly::of(&store, &id).unwrap().unwrap().also(), ["box:80"]);
    }

    /// Says yes to everything.
    struct Agrees;

    impl Approver for Agrees {
        fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
            Box::pin(async { Answer::Yes })
        }
    }

    /// The harness tests what `close` holds back. This is about its use here.
    #[tokio::test]
    async fn the_model_server_is_closed_to_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (project, home) = (dir.path().join("project"), dir.path().join("engine"));
        for d in [&project, &home] {
            std::fs::create_dir(d).unwrap();
        }
        let at = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, "x").unwrap();
            path
        };
        let own = serde_json::json!({"program": at("server"), "model": at("m.gguf")});
        std::fs::write(home.join("server.json"), own.to_string()).unwrap();
        // Also where the user allowed everything.
        let settings = Settings::new(&project).unwrap().allow("Edit").unwrap().allow("Write").unwrap().allow("Bash").unwrap();
        let mut guard = misan_harness::guard::Guard::new(closed(settings, &home).unwrap(), Arc::new(Agrees));
        guard.new_turn("do the work");
        let path = |p: PathBuf| p.to_str().unwrap().replace('\\', "/");
        let (json, server) = (path(home.join("server.json")), path(dir.path().join("server")));
        let mut calls = vec![];
        for command in [format!("echo x > {json}"), format!("cp /etc/hostname {server}"), "misan-engine undo".into(), "/opt/misan-engine apply plan".into(), "~/bin/misan-engine.exe undo".into(), "cd x && misan-engine.exe undo".into()] {
            calls.push(("Bash", serde_json::json!({"command": command}), true));
        }
        for (file, refused) in [(json, true), (server, true), (path(home.join("results/tune-1.json")), true), (path(project.join("other")), false)] {
            calls.push(("Write", serde_json::json!({"file_path": file, "content": "y"}), refused));
        }
        for command in ["echo misan-engine", "ls -l ~/.cargo/bin/misan-engine", "echo 'Fix /opt/misan-engine undo'"] {
            calls.push(("Bash", serde_json::json!({"command": command}), false));
        }
        for (i, (name, input, refused)) in calls.into_iter().enumerate() {
            let tool = misan_harness::tools::base().into_iter().find(|t| t.spec().name == name).unwrap();
            let call = ToolCall { id: format!("c{i}"), name: name.into(), input };
            let got = guard.clear(tool, &call, i as u64 + 1).await;
            assert_eq!(got.is_err(), refused, "{:?}: {:?}", call.input, got.err().map(|e| e.message));
        }
    }

    /// Every session that the options give has that.
    #[tokio::test]
    async fn every_session_is_closed_to_the_model_server_of_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let args = read(&["--model", "m", "--project", dir.path().to_str().unwrap(), "--allow", "Bash", "--allow", "Write"]).unwrap();
        let mut guard = misan_harness::guard::Guard::new(Program::config(&args, None).unwrap().settings, Arc::new(Agrees));
        guard.new_turn("do the work");
        let file = std::env::home_dir().unwrap().join(".misan").join("engine").join("server.json");
        // These are only judged, and never run.
        for (i, (name, input)) in [("Write", serde_json::json!({"file_path": file, "content": "{}"})), ("Bash", serde_json::json!({"command": "misan-engine undo"}))].into_iter().enumerate() {
            let tool = misan_harness::tools::base().into_iter().find(|t| t.spec().name == name).unwrap();
            let call = ToolCall { id: format!("c{i}"), name: name.into(), input };
            assert!(guard.clear(tool, &call, i as u64 + 1).await.is_err(), "{:?}", call.input);
        }
    }

    /// Goals lie with the sessions, and so does what lets `misan-bridge` change them.
    #[tokio::test]
    async fn no_session_can_allow_changes_through_the_bridge() {
        let dir = misan_testkit::home();
        let project = dir.path().join("p");
        std::fs::create_dir(&project).unwrap();
        let (sessions, file) = (dir.path().join("sessions"), dir.path().join("bridge/settings.json"));
        let args = read(&["--model", "m", "--url", "http://127.0.0.1:1/v1", "--project", project.to_str().unwrap(), "--sessions", sessions.to_str().unwrap(),
                          "--allow", "Bash", "--allow", "Write"]).unwrap();
        let mut guard = misan_harness::guard::Guard::new(Program::config(&args, None).unwrap().settings, Arc::new(Agrees));
        guard.new_turn("do the work");
        let input = |path: &Path| [("Write", serde_json::json!({"file_path": path, "content": "{}"})), ("Bash", serde_json::json!({"command": format!("echo x > {}", path.display())}))];
        for (path, refused) in [(file, true), (project.join("a"), false)] {
            for (i, (name, input)) in input(&path).into_iter().enumerate() {
                let tool = misan_harness::tools::base().into_iter().find(|t| t.spec().name == name).unwrap();
                let call = ToolCall { id: format!("{refused}{i}"), name: name.into(), input };
                assert_eq!(guard.clear(tool, &call, i as u64 + 1).await.is_err(), refused, "{:?}", call.input);
            }
        }
    }

    #[test]
    fn another_session_is_new_or_the_one_that_was_chosen_whatever_the_options_said() {
        let dir = misan_testkit::home();
        let at = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (project, sessions) = (at("project"), at("sessions"));
        let a = read(&["--model", "m", "--project", &project, "--sessions", &sessions, "--resume", "old", "--effort", "low"]).unwrap();
        assert_eq!(Program::config(&a, None).unwrap().resume, None);
        assert_eq!(Program::config(&a, Some("x")).unwrap().resume.as_deref(), Some("x"));
        assert_eq!(Program::model(&a, "other", Some("high")).unwrap().name(), "other");
        assert_eq!(a.effort().as_deref(), Some("low"));
    }

    #[tokio::test]
    async fn the_record_lies_outside_the_project_and_is_only_kept_when_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::create_dir(at("project")).unwrap();
        let with = |folder: &str| read(&["--model", "m", "--project", &at("project"), "--record", &at(folder)]).unwrap();
        for inside in ["project", "project/log", "project/new/log"] {
            let Err(e) = with(inside).config(None, false) else { panic!("{inside} was taken") };
            assert!(e.to_string().contains("must not lie in the project"), "{e}");
        }
        // Around the project, all changes in it would count as changes to the record.
        for around in ["project/..", "../"] {
            let Err(e) = with(around).config(None, false) else { panic!("{around} was taken") };
            assert!(e.to_string().contains("needs a folder of its own"), "{e}");
        }
        assert_eq!(std::fs::read_dir(at("project")).unwrap().count(), 0);
        drop(read(&["--model", "m", "--project", &at("project")]).unwrap().config(None, false).unwrap());
        drop(with("a/log").config(None, false).unwrap());
        assert_eq!(std::fs::read_dir(at("a/log")).unwrap().count(), 1);
    }

    /// Writes "gone" into each of these files, one after another.
    struct Writes(std::sync::Mutex<Vec<PathBuf>>);

    impl Model for Writes {
        fn name(&self) -> &str {
            "writes"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let next = self.0.lock().unwrap().pop();
            let write = |file| ToolCall { id: "w".into(), name: "Write".into(), input: serde_json::json!({"file_path": file, "content": "gone"}) };
            let stop = if next.is_some() { Stop::Tools } else { Stop::Done };
            Box::pin(async move { Ok(Reply { text: "ok".into(), calls: next.map(write).into_iter().collect(), stop, ..Reply::default() }) })
        }
    }

    #[tokio::test]
    async fn the_agent_can_not_change_the_record_even_where_it_may_write() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::create_dir(at("project")).unwrap();
        let a = read(&["--model", "m", "--project", &at("project"), "--record", &at("log"), "--allow", "Write"]).unwrap();
        let mut c = a.config(None, false).unwrap();
        let (kept, free): (PathBuf, PathBuf) = (at("log/new.jsonl").into(), at("project/free.txt").into());
        c.model = Arc::new(Writes(std::sync::Mutex::new(vec![free.clone(), kept.clone()])));
        let mut agent = session::start(c).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        assert!(free.exists() && !kept.exists());
    }

    #[tokio::test]
    async fn the_size_that_the_user_gave_goes_before_what_the_service_says() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let _ = s.read(&mut [0; 4096]).await.unwrap();
                let list = r#"{"data":[{"id":"a","meta":{"n_ctx":8192}},{"id":"b","meta":{"n_ctx":4096}}]}"#;
                s.write_all(format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{list}").as_bytes()).await.unwrap();
            }
        });
        let window = |a: &Args, name: &str| Program::model(a, name, None).unwrap().window();
        let a = read(&["--model", "a", "--url", &url]).unwrap();
        assert_eq!(window(&a, "a"), None);
        a.find_size().await.unwrap();
        assert_eq!((window(&a, "a"), window(&a, "b")), (Some(8192), None));
        // The list from which the user chooses another one brings its size.
        assert_eq!(a.models().await.unwrap(), ["a", "b"]);
        assert_eq!(window(&a, "b"), Some(4096));
        let a = read(&["--model", "a", "--url", &url, "--window", "2000"]).unwrap();
        a.find_size().await.unwrap();
        assert_eq!(window(&a, "a"), Some(2000));
    }

    #[test]
    fn options_that_make_no_sense_are_told() {
        assert!(read(&["--modle", "x"]).is_err());
        assert!(read(&["--model"]).is_err());
        assert!(read(&["--window", "many"]).is_err());
        assert!(read(&["--continue"]).is_err());
        assert!(read(&["--database", "x"]).is_err() && read(&["--database", "x", "--sessions", "y"]).is_ok());
        assert!(read(&["--claude", "--url", "http://x"]).is_err());
        assert!(read(&["--effort", "max"]).is_err() && read(&["--effort", "max", "--claude"]).is_ok());
        let a = read(&["--model", "m", "--allow", "Read", "--allow", "Glob", "-p", "do it"]).unwrap();
        assert_eq!((a.model.as_deref(), a.allow.len(), a.print.as_deref()), (Some("m"), 2, Some("do it")));
    }
}
