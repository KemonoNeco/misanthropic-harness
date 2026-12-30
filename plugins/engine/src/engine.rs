//! Puts it all together: what `misan-engine` does.

use crate::bench::{changed, differences, requests_hash, Finding, Identity, LONGEST, NAME};
use crate::computer::Computer;
use crate::gguf::{self, Model};
use crate::home::{self, Change, Home, Settings, Step};
use crate::plan::{plan, shown, tries, Line, Now, Plan, State, Tries, Try};
use crate::servers::{need_mb, tokens, Aim, Answers, Facts, Options, Server, LITTLE};
use crate::tune::{same_room, recheck, tune, Broke, Effort, Lab, Look, Measured, Need, Outcome, Recheck, Report};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What tuning found, with everything that it depends on.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Tuned {
    pub at: jiff::Timestamp,
    /// With the settings from which it started.
    pub identity: Identity,
    pub report: Report,
}

/// The settings of the user, and all that is known about the server, the model and the computer.
pub struct Bench {
    pub home: Home,
    pub server: Box<dyn Server>,
    pub settings: Settings,
    pub facts: Facts,
    pub now: Now,
}

/// What changed since then. What nobody knew then and nobody knows now is left out, since measuring again would not help. For
/// two results that are to be compared, that is not enough.
fn news(then: &Identity, now: &Identity) -> Vec<String> {
    let unknown = differences(then, then);
    differences(then, now).into_iter().filter(|d| !unknown.contains(d)).collect()
}

impl Bench {
    /// Reads the settings and looks at the computer. The program is only asked for its version and its options.
    pub async fn open(home: Home, servers: Vec<Box<dyn Server>>) -> Result<Bench, String> {
        // First what is wrong with the settings, since a look takes a while.
        home.settings()?;
        Bench::open_on(home, servers, Computer::look().await).await
    }

    /// The same as if on this computer, for tests.
    #[doc(hidden)]
    pub async fn open_on(home: Home, servers: Vec<Box<dyn Server>>, computer: Computer) -> Result<Bench, String> {
        let settings = home.settings()?;
        let own = &settings.own;
        let names = servers.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ");
        let server = servers.into_iter().find(|s| s.name() == own.server);
        let server = server.ok_or_else(|| format!("There is no server {}, only: {names}.", own.server))?;
        let program = server.ask(&own.program, &own.model).await?;
        home.note_started(&program.starts)?;
        let weights = server.weights(&own.model)?;
        let model = match gguf::read(&weights) {
            Ok(m) => m,
            // Some servers have a format of their own.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData && weights.extension().is_none_or(|x| x != "gguf") => {
                let name = weights.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                Model { name, bytes: weights.metadata().map_or(0, |m| m.len()), ..Model::default() }
            }
            Err(e) => return Err(format!("The model {} can't be read: {e}.", misan_harness::settings::display(&weights))),
        };
        let model = server.whole(&own.model, model);
        let facts = Facts { computer, model, program };
        let now = home.now(&settings, &facts.program)?;
        Ok(Bench { home, server, settings, facts, now })
    }

    pub fn plan(&self) -> Plan {
        plan(self.server.as_ref(), &self.facts, &self.now)
    }

    pub fn tries(&self, also: &[String]) -> Result<Tries, String> {
        for name in also {
            if !self.server.optimizations().iter().any(|o| self.facts.program.same(name, o.option)) {
                return Err(format!("{name} is no setting that tuning knows."));
            }
        }
        Ok(tries(self.server.as_ref(), &self.facts, &self.now, also))
    }

    /// Why there is nothing to try, and what could be tried after a yes.
    pub fn nothing_to_try(&self, also: &[String]) -> Result<String, String> {
        let all = self.server.optimizations();
        let can_change: Vec<_> = all.iter().filter(|o| o.answers == Answers::CanChange).map(|o| o.option.to_string()).collect();
        let mut more: Vec<_> = self.tries(&can_change)?.all.into_iter().map(|t| format!("--also {}", t.option)).collect();
        more.dedup();
        let for_speed = |option: &str| all.iter().any(|o| o.option == option && o.aim != Aim::Nothing);
        let line = |l: Line| format!("  {}: {}", shown(&l.option, l.value.as_deref().unwrap_or_default()), l.why);
        let named = |option: &str| also.iter().any(|a| self.facts.program.same(a, option));
        let why = self.tries(also)?.not.into_iter().filter(|l| for_speed(&l.option) || named(&l.option)).map(line);
        // What tuning set already is not tried again, and `tries` says nothing about it.
        let set = |t: &Try| self.facts.program.set(&t.option, &self.now.tuned).is_some_and(|(_, value)| value == t.value);
        let untuned = tries(self.server.as_ref(), &self.facts, &Now { tuned: Options::new(), ..self.now.clone() }, also).all;
        let there = untuned.into_iter().filter(set);
        let there = there.map(|t| format!("  {}: Tuning found it faster, so it is set already.", shown(&t.option, &t.value)));
        let (first, last) = match &more[..] {
            [] => ("There is nothing to try.", None),
            more => (
                "Nothing is left to try but settings that can change answers, and those need your yes.",
                Some(format!("Name those that you agree to try, such as: misan-engine tune {}", more.join(" "))),
            ),
        };
        Ok(std::iter::once(first.to_string()).chain(why).chain(there).chain(last).collect::<Vec<_>>().join("\n"))
    }

    fn need(&self, options: &Options) -> Option<Need> {
        let server = self.server.as_ref();
        Some(Need { mb: need_mb(server, &self.facts, options)?, on_cards: server.on_cards(&self.facts, options) })
    }

    /// What a result with these settings depends on. The context is only known once the server ran with them.
    pub async fn identity(&self, options: &Options, context: Option<u64>) -> Result<Identity, String> {
        let own = self.settings.own.clone();
        let files = self.server.files(&own.model)?;
        let folder = self.home.folder.clone();
        // Reading a large file takes a while.
        let hashes = tokio::task::spawn_blocking(move || Ok::<_, String>((home::program(&own.program)?, Home::new(folder).model(&files)?)));
        let (program, model) = hashes.await.map_err(|e| e.to_string())??;
        Ok(Identity {
            server: self.server.name().into(),
            build: self.facts.program.build.clone(),
            program,
            model,
            computer: self.facts.computer.clone(),
            options: options.clone(),
            context: context.or(tokens(self.server.as_ref(), &self.facts, options)),
            requests: NAME.into(),
            requests_sha256: requests_hash(self.server.as_ref()),
        })
    }

    /// Why a start with these settings does not fit into what is free now.
    fn too_large(&self, options: &Options, look: &Look) -> Option<String> {
        let need = self.need(options)?;
        let free = look.free_for(need.mb, need.on_cards).filter(|free| *free < need.mb)?;
        let rest = if Some(free) < look.free_mb { " that it can use with these settings" } else { "" };
        Some(format!("The server needs about {} MB of memory, and only {free} MB are free{rest}. Nothing was started.", need.mb))
    }

    /// The same if only the length of a conversation is to blame, which the server chose itself. Then waiting does not help, but this
    /// says what does.
    fn talks_too_long(&self, options: &Options, look: &Look) -> Option<String> {
        let (server, facts, option) = (self.server.as_ref(), &self.facts, self.server.context());
        let why = self.too_large(options, look).filter(|_| look.busy.is_none() && tokens(server, facts, options).is_none())?;
        let with = |size: &str| {
            let rest = options.iter().filter(|(name, _)| !facts.program.same(name, option));
            rest.map(|(n, v)| (n.clone(), v.clone())).chain([(option.to_string(), size.to_string())]).collect::<Options>()
        };
        if self.too_large(&with(&LITTLE.to_string()), look).is_some() {
            return None;
        }
        let room = server.unsaid(facts, options);
        let begins = match facts.program.set(option, options) {
            Some((name, value)) => format!("With {}, it", shown(name, value)),
            None => format!("Without {option}, it"),
        };
        // The plan only sets it if you did not.
        let planned = self.plan().options.get(option).cloned().filter(|size| *size != "0" && self.too_large(&with(size), look).is_none());
        let what = match planned.filter(|_| facts.program.set(option, options).is_none()) {
            Some(size) => format!("This sets {option} {size}, which fits: misan-engine apply plan"),
            None => format!("Set a {option} in server.json that fits."),
        };
        Some(format!("{why} {begins} makes room for a conversation of {room} tokens. {what}"))
    }

    /// Measures these settings once, after a look whether the computer is free and has enough memory.
    async fn once(&self, lab: &mut dyn Lab, options: &Options) -> Result<Measured, String> {
        let look = lab.look().await;
        if let Some(why) = look.busy {
            return Err(format!("The computer is too busy to measure: {why}."));
        }
        if look.free_mb.is_none() {
            return Err("How much memory is free could not be found out, so nothing was started.".into());
        }
        if let Some(why) = self.talks_too_long(options, &look).or_else(|| self.too_large(options, &look)) {
            return Err(why);
        }
        lab.measure(options, LONGEST).await.map_err(|b| match b {
            Broke::NoMemory(why) => format!("The server ran out of memory. {why}"),
            Broke::Failed(why) => why,
            Broke::TooLong => "It took too long.".into(),
            Broke::Stopped => "Stopped.".into(),
        })
    }

    /// Measures the settings as they are, and keeps the result.
    pub async fn bench(&self, lab: &mut dyn Lab) -> Result<(Finding, PathBuf), String> {
        let _lock = self.home.lock()?;
        let options = &self.settings.own.options;
        let measured = self.once(lab, options).await?;
        let found = Finding::new(self.identity(options, measured.context).await?, measured);
        let path = self.home.keep("bench", &found)?;
        Ok((found, path))
    }

    /// Looks for faster settings, and keeps what it found. Changes no setting.
    pub async fn tune(&self, lab: &mut dyn Lab, effort: Effort, also: &[String]) -> Result<Tuned, String> {
        let all = self.tries(also)?;
        if all.all.is_empty() {
            return Err(self.nothing_to_try(also)?);
        }
        let _lock = self.home.lock()?;
        let options = &self.settings.own.options;
        if let Some(why) = self.talks_too_long(options, &lab.look().await) {
            return Err(why);
        }
        // Before the first start, since the files could be replaced while it runs.
        let mut identity = self.identity(options, None).await?;
        let report = tune(lab, effort, options, &all, self.need(options)).await;
        identity.context = report.before.as_ref().and_then(|b| b.context).or(identity.context);
        let tuned = Tuned { at: jiff::Timestamp::now(), identity, report };
        self.home.keep("tune", &tuned)?;
        Ok(tuned)
    }

    /// The settings that a plan would set.
    pub fn from_plan(&self) -> Result<Proposal, String> {
        let plan = self.plan();
        let is = |state| plan.lines.iter().filter(move |l| l.state == state);
        let missing: Vec<_> = is(State::Yours).filter(|l| !self.facts.program.has(&l.option)).map(|l| l.option.as_str()).collect();
        if !missing.is_empty() {
            return Err(format!("You set {}, which this build of the server does not have. Take it out of server.json first.", missing.join(", ")));
        }
        let chosen: Options = is(State::Chosen).filter_map(|l| Some((l.option.clone(), l.value.clone()?))).collect();
        let (tuned, planned) = chosen.into_iter().partition(|(n, v)| self.now.tuned.get(n) == Some(v));
        Ok(Proposal { options: plan.options, planned, tuned, measured: None })
    }

    /// The settings that the last tune recommends, if all is still as it was then. One that was stopped or failed says nothing, so the
    /// one before it still counts.
    pub async fn from_tune(&self) -> Result<Proposal, String> {
        let ended = |t: &Tuned| matches!(t.report.outcome, Outcome::Faster | Outcome::AlreadyFastest);
        let Some(t) = self.home.newest::<Tuned>("tune", ended)? else {
            return Err("There is no tune yet that came to an end. Start one with: misan-engine tune".into());
        };
        let (Outcome::Faster, Some(after)) = (&t.report.outcome, &t.report.after) else {
            return Err("The last tune found nothing faster, so there is nothing to apply.".into());
        };
        let now = self.identity(&t.identity.options, t.identity.context).await?;
        // Without the context, which is compared once the server ran.
        let known = |i: &Identity| Identity { context: Some(0), ..i.clone() };
        self.refuse(&known(&t.identity), &known(&now))?;
        let settings = changed(&t.identity.options, &self.settings.own.options);
        if !settings.is_empty() {
            return Err(format!("Your settings changed since the tune, so its result does not hold any more: {}. Tune again.", settings.join("; ")));
        }
        let set = |all: &Options| -> Options { all.iter().chain(&t.report.changes).map(|(n, v)| (n.clone(), v.clone())).collect() };
        let last = self.home.last(&self.settings)?;
        let still = |(n, v): &(String, String)| self.settings.own.options.get(n) == Some(v) && !t.report.changes.contains_key(n);
        let planned = last.map(|l| l.planned).unwrap_or_default().into_iter().filter(still).collect();
        Ok(Proposal { options: set(&self.settings.own.options), planned, tuned: set(&self.now.tuned), measured: Some((t.identity, after.clone())) })
    }

    fn refuse(&self, then: &Identity, now: &Identity) -> Result<(), String> {
        match news(then, now)[..] {
            [] => Ok(()),
            ref all => Err(format!("This changed since the measurement, so nothing was applied. Tune again.\n{}", all.join("\n"))),
        }
    }

    /// Starts the server with the new settings, and only saves them once it answered.
    pub async fn apply(&self, lab: &mut dyn Lab, p: Proposal) -> Result<Measured, String> {
        if p.options == self.settings.own.options {
            return Err("These settings are there already.".into());
        }
        let _lock = self.home.lock()?;
        let now = self.once(lab, &p.options).await.map_err(|e| format!("The server did not work with the new settings, so nothing was changed. {e}"))?;
        let identity = self.identity(&p.options, now.context).await?;
        if let Some((then, _)) = &p.measured {
            // A server that makes as much room as is free makes a little more or less each time.
            let context = if same_room(then.context, identity.context) { identity.context } else { then.context };
            self.refuse(&Identity { context, ..then.clone() }, &identity)?;
        }
        // For later, a tune knows better how fast it is than a single start does.
        let measured = p.measured.map_or(now.clone(), |(_, after)| after);
        self.home.apply(&self.settings, &p.options, Change { planned: p.planned, tuned: p.tuned, identity, measured })?;
        Ok(now)
    }

    /// The last settings that were applied, if they are still those that are set.
    fn measured(&self) -> Result<Step, String> {
        let last = self.home.last(&self.settings)?.ok_or("Nothing was applied yet, so there is no speed to compare with.")?;
        let settings = changed(&last.identity.options, &self.settings.own.options);
        if settings.is_empty() { Ok(last) } else { Err(format!("Your settings changed since they were measured: {}.", settings.join("; "))) }
    }

    /// What changed since settings were measured or checked last, such as the driver or the program. That is also told if the settings
    /// themselves were edited since then. `None` if there is nothing to compare.
    pub async fn updated(&self) -> Result<Option<Vec<String>>, String> {
        let Some(last) = self.home.last(&self.settings)? else { return Ok(None) };
        let then = last.rechecked.unwrap_or(last.identity);
        let now = self.identity(&self.settings.own.options, then.context).await?;
        // The user knows of those edits.
        let then = Identity { options: now.options.clone(), ..then };
        Ok(Some(news(&then, &now)))
    }

    /// Whether the settings are those that were measured, so that a recheck can compare them.
    pub fn is_measured(&self) -> bool {
        self.measured().is_ok()
    }

    /// Measures whether the applied settings are still as fast. Only suggests a tune, and never starts one.
    pub async fn recheck(&self, lab: &mut dyn Lab) -> Result<(Recheck, Option<Measured>), String> {
        let last = self.measured()?;
        let _lock = self.home.lock()?;
        let options = &self.settings.own.options;
        if let Some(why) = self.talks_too_long(options, &lab.look().await) {
            return Err(why);
        }
        let (verdict, measured) = recheck(lab, options, &last.measured, self.need(options)).await;
        if let (Recheck::Keep, Some(m)) = (&verdict, &measured) {
            self.home.rechecked(&self.settings, self.identity(options, m.context).await?)?;
        }
        Ok((verdict, measured))
    }
}

/// Settings that could be applied, with who chose them.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub options: Options,
    planned: Options,
    tuned: Options,
    /// What they were measured with, and how fast they were.
    measured: Option<(Identity, Measured)>,
}
