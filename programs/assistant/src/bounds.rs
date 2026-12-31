//! What keeps the work in bounds and is set up for this program alone: who else judges calls, and the folders that the user can take
//! back in the window.
//!
//! Without `reviewers.json` in the home, no model judges anything, and the user is asked about each call that no rule covers:
//!
//! ```json
//! {
//!   "first": { "model": "qwen", "url": "http://127.0.0.1:8080/v1", "window": 65536 },
//!   "cloud": { "model": "claude-sonnet-5-6", "allowed": true },
//!   "second": { "model": "qwen-4b", "url": "http://127.0.0.1:8081/v1", "window": 32768 },
//!   "spot": { "model": "claude-opus-5-6", "allowed": true },
//!   "spot_share": 0.02
//! }
//! ```
//!
//! `first` decides about calls that no rule covers. What always asks still does. If it is unsure or gives no clear answer, `cloud` gets the call, which can
//! also be a larger model on this computer. If that one is against it, unsure or away, the user is asked. In [auto mode](crate::host), such as in Discord,
//! the two decide by its rules, and only while it is on. Without `first`, auto mode asks the user, since the model that talks never judges itself.
//!
//! `second` judges the same calls without any effect, so
//! that `misan-assistant report` can say how the two differ. `spot` does so for the given share of what the first one allowed. The last
//! two need the part `outcomes`. All but `first` can be left out. An entry is as in `models.json`, with `key_env` for the variable of its key, and
//! `"api": "ollama"` for Ollama's own interface. One at the same Ollama as the model of the assistant is asked by that anyway, so that all
//! requests to it wait in one line. If it is the same model, it also gets the same `window` unless it has its own, since Ollama would
//! load it anew for another one.
//!
//! One that is on another computer needs `"allowed": true`, so that nobody gets there by a typing mistake. `cloud`, `second` and `spot` then
//! get calls only from projects that were cleared for their service, with `misan-assistant clear SERVICE DIR`. What they all cost
//! does not count for the limit of a month. The report shows their tokens, apart from those of the last two that are only told after the end
//! of a conversation.

use crate::connect::Kind;
use crate::{Assistant, Choices, Part};
use misan_harness::decisions::{Outcome, Outside};
use misan_harness::guard::Reviewer;
use misan_harness::model::ollama::place;
use misan_harness::model::Model;
use misan_harness::review::{InTurn, ModelReviewer};
use misan_harness::settings::display;
use misan_plugin_clearance::{Clearance, Session};
use misan_plugin_outcomes::log::Cleared;
use misan_plugin_outcomes::{At, Options, Outcomes};
use serde::Deserialize;
use serde_json::json;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

const FILE: &str = "reviewers.json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    first: Entry,
    cloud: Option<Entry>,
    second: Option<Entry>,
    spot: Option<Entry>,
    spot_share: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    model: String,
    /// As in [`Choices`]: nothing for Claude through its own API.
    url: Option<String>,
    key_env: Option<String>,
    api: Option<Kind>,
    window: Option<u64>,
    /// The user wants calls to go to another computer.
    #[serde(default)]
    allowed: bool,
}

/// A model that judges.
#[derive(Clone)]
struct Judge {
    model: Arc<dyn Model>,
    service: Option<String>,
}

/// The models that the user set to judge calls.
pub struct Reviewers {
    first: Judge,
    /// Gets what the first one is unsure about.
    cloud: Option<Judge>,
    second: Option<Judge>,
    spot: Option<Judge>,
    spot_share: Option<f64>,
    pub(crate) keys: Vec<(String, String)>,
}

impl Entry {
    /// `main` is what the user chose for the model of the assistant.
    fn judge(mut self, main: &Choices, keys: &mut Vec<(String, String)>, key: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Judge, String> {
        let at = |url: &Option<String>| url.as_deref().map(place);
        let mut sizes = Default::default();
        if main.api == Some(Kind::Ollama) && self.api.is_none_or(|a| a == Kind::Ollama) && at(&self.url) == at(&main.url) {
            (self.api, sizes) = (main.api, main.sizes.clone());
            self.window = self.window.or(main.window.filter(|_| main.model.as_ref() == Some(&self.model)));
        }
        let choices = Choices { model: Some(self.model), url: self.url, api: self.api, window: self.window, sizes, ..Choices::default() };
        let service = choices.service();
        if let Some(s) = service.as_ref().filter(|_| !self.allowed) {
            let model = choices.model.unwrap_or_default();
            return Err(format!("{model} in {FILE} would send calls to {s}. If you want that, say so there with \"allowed\": true."));
        }
        let given = self.key_env.map(|name| {
            crate::can_be_variable(&name, FILE)?;
            let k = key(&name)?;
            keys.push((name, k.clone()));
            Ok::<_, String>(k)
        });
        let model = choices.model(None, given.transpose()?.as_deref()).map_err(|e| format!("A model in {FILE}: {e}"))?;
        Ok(Judge { model, service })
    }
}

impl Judge {
    fn at(&self) -> At {
        if self.service.is_some() { At::Away } else { At::Here }
    }

    /// Behind the clearance, since the conversation can know more than its project.
    fn model(&self, session: Option<&Session>) -> Arc<dyn Model> {
        session.map_or_else(|| self.model.clone(), |s| s.reviewer(self.model.clone(), self.service.as_deref()))
    }

    /// With the usual task of a reviewer, or this one.
    fn reviewer(&self, session: Option<&Session>, task: Option<&'static str>) -> Arc<dyn Reviewer> {
        asks(self.model(session), task)
    }
}

fn asks(model: Arc<dyn Model>, task: Option<&'static str>) -> Arc<dyn Reviewer> {
    let all = ModelReviewer::new(model);
    Arc::new(match task {
        Some(t) => all.with(t),
        None => all,
    })
}

impl Reviewers {
    /// These models on this computer. For tests.
    #[doc(hidden)]
    pub fn of(first: Arc<dyn Model>, cloud: Option<Arc<dyn Model>>) -> Reviewers {
        let judge = |model| Judge { model, service: None };
        Reviewers { first: judge(first), cloud: cloud.map(judge), second: None, spot: None, spot_share: None, keys: vec![] }
    }

    /// Reads what the user set, or nothing if they set none. `key` gives the value of a variable.
    pub fn read(home: &Path, key: impl FnMut(&str) -> Result<String, String>) -> Result<Option<Reviewers>, String> {
        Reviewers::beside(home, &Choices::default(), key)
    }

    /// The same beside the model of these choices, which can be at the same server.
    pub fn beside(home: &Path, main: &Choices, mut key: impl FnMut(&str) -> Result<String, String>) -> Result<Option<Reviewers>, String> {
        let file: File = match std::fs::read(home.join(FILE)) {
            Ok(t) => serde_json::from_slice(&t).map_err(|e| format!("{FILE} can't be read: {e}"))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{FILE} can't be read: {e}")),
        };
        if file.spot_share.is_some_and(|s| !(0.0..=1.0).contains(&s)) {
            return Err(format!("spot_share in {FILE} has to be from 0 to 1."));
        }
        let mut keys = vec![];
        let mut judge = |e: Entry| e.judge(main, &mut keys, &mut key);
        let (first, cloud) = (judge(file.first)?, file.cloud.map(&mut judge).transpose()?);
        let (second, spot) = (file.second.map(&mut judge).transpose()?, file.spot.map(&mut judge).transpose()?);
        Ok(Some(Reviewers { first, cloud, second, spot, spot_share: file.spot_share, keys }))
    }

    /// The variables with keys that it uses.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(|(n, _)| n.as_str())
    }

    /// Puts other models in the place of these, by their names. For tests.
    #[doc(hidden)]
    pub fn with(mut self, of: impl Fn(&str) -> Arc<dyn Model>) -> Reviewers {
        self.all().for_each(|j| j.model = of(j.model.name()));
        self
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Judge> {
        std::iter::once(&mut self.first).chain(&mut self.cloud).chain(&mut self.second).chain(&mut self.spot)
    }

    /// For the log: the spot checks, and what may leave this computer for a judgement that has no effect.
    pub(crate) fn options(&self, mut options: Options, clearance: Option<&Clearance>, session: Option<&Session>) -> io::Result<Options> {
        for (name, key) in &self.keys {
            options = options.hide_key(name, key);
        }
        // Only what all of them may see, since the log knows one list.
        let mut services = self.second.iter().chain(&self.spot).filter_map(|j| j.service.as_ref());
        // Without the clearance, nobody says what may be seen, so that is nothing.
        if let (Some(c), Some(first)) = (clearance, services.next()) {
            let all = c.cleared()?;
            let of = |s: &String| all.get(s).into_iter().flatten().cloned().collect::<Vec<PathBuf>>();
            let mut folders = of(first);
            services.map(of).for_each(|other| folders.retain(|f| other.contains(f)));
            // One that is gone keeps nobody from talking.
            folders.retain(|f| f.is_dir());
            options = options.cleared(Cleared::new(folders)?);
        }
        if let Some(s) = &self.spot {
            options = options.spot_checks(s.reviewer(session, None), s.at());
        }
        Ok(self.spot_share.into_iter().fold(options, Options::spot_share))
    }

    /// Who decides in a conversation, with the others in the shadow if there is a log for what they say.
    pub(crate) fn reviewer(&self, log: Option<&Outcomes>, session: Option<&Session>, task: Option<&'static str>) -> Arc<dyn Reviewer> {
        let first = self.counts(log, session, task);
        let Some(log) = log else { return first };
        log.shadow(first, self.second.as_ref().map(|s| (s.reviewer(session, task), s.at())))
    }

    /// Those that count, without the others.
    fn counts(&self, log: Option<&Outcomes>, session: Option<&Session>, task: Option<&'static str>) -> Arc<dyn Reviewer> {
        let of = |j: &Judge| {
            let model = j.model(session);
            asks(log.map_or_else(|| model.clone(), |l| l.counts_helper(model.clone())), task)
        };
        match &self.cloud {
            Some(cloud) => Arc::new(InTurn::new(of(&self.first), of(cloud))),
            None => of(&self.first),
        }
    }

    /// In words for the user.
    fn names_of_judges(&self) -> String {
        let more = self.cloud.as_ref().map(|c| format!(", and {} where that one is unsure", c.model.name())).unwrap_or_default();
        format!("{}{more}", self.first.model.name())
    }
}

/// The file that says who judges, which an agent must not change in silence.
pub(crate) fn file(home: &Path) -> PathBuf {
    home.join(FILE)
}

impl Assistant {
    /// Lets models judge calls, as the user set it in the home.
    pub fn with_reviewers(mut self, reviewers: Reviewers) -> Assistant {
        self.reviewers = Some(Arc::new(reviewers));
        self
    }

    /// Has them judge only where auto mode asks them.
    pub(crate) fn judged_in_auto_mode_only(self) -> Assistant {
        Assistant { only_auto: true, ..self }
    }

    /// Who judges by these two tasks for auto mode, in the conversation that was made last: what is usual there, and what is plainly dangerous. Nothing
    /// if the user set nobody.
    pub(crate) fn judges(&self, usual: &'static str, dangerous: &'static str) -> Option<(Arc<dyn Reviewer>, Arc<dyn Reviewer>)> {
        let all = self.reviewers.as_ref()?;
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let session = self.session.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // Those in the shadow judge the usual ones, as in the window.
        Some((all.reviewer(log.as_deref(), session.as_ref(), Some(usual)), all.counts(log.as_deref(), session.as_ref(), Some(dangerous))))
    }

    /// The names of those that judge for auto mode, or how to set one.
    pub(crate) fn who_judges(&self) -> Result<String, String> {
        self.reviewers.as_ref().map(|r| r.names_of_judges()).ok_or_else(|| format!("Name one as \"first\" in {}, and start me again.", display(&file(&self.parts.home))))
    }

    /// The folders where it changes files without asking now, besides the project. Nothing if there are no grants at all.
    pub fn granted(&self) -> Option<Vec<PathBuf>> {
        if !self.parts.choices.has(Part::Folders) {
            return None;
        }
        // Each script has a place for its drafts, which the user never granted.
        let drafts = display(&whole(&self.parts.home.join("fence")));
        let mut all = self.folders().all();
        all.retain(|f| !Path::new(&display(f)).starts_with(&drafts));
        Some(all)
    }

    /// Takes one of them back at once, and for good if the user had given it with `--folder`.
    pub fn take_back(&self, folder: &Path) -> Result<String, String> {
        let (wanted, home) = (whole(folder), &self.parts.home);
        let is_it = |f: &Path| display(&whole(f)) == display(&wanted) || display(f) == display(folder);
        let had = self.granted().into_iter().flatten().find(|f| is_it(f));
        if let Some(f) = &had {
            self.folders().take_back(f);
        }
        // Only the file, since that says it. What is cleared stays as it is.
        let _alone = Choices::alone(home).map_err(|e| e.to_string())?;
        let mut choices = Choices::read(home).map_err(|e| e.to_string())?;
        let before = choices.working.len();
        choices.working.retain(|f| !is_it(f));
        let was_kept = choices.working.len() < before;
        if was_kept {
            choices.save(home).map_err(|e| format!("It is taken back for now, but the next start will have it again: {e}"))?;
        }
        if had.is_some() || was_kept {
            let input = json!({ "folder": display(&wanted) });
            let (store, (tell, hear)) = (self.store().clone(), std::sync::mpsc::channel());
            // The window waits for this, and the database can take its time. If it says no later, the history has a gap there and says so.
            std::thread::spawn(move || tell.send(store.note_decision(&Outside::user("/folders", &input, Outcome::Refused))));
            let noted = hear.recv_timeout(Duration::from_secs(1)).unwrap_or(Ok(()));
            noted.map_err(|e| format!("{} is taken back, but the history of decisions could not note it: {e}", display(&wanted)))?;
        }
        match (had, was_kept) {
            (None, false) => Err(format!("{} is not among them. /folders shows them.", display(folder))),
            (_, true) => Ok(format!("{} is taken back, also for later.", display(&wanted))),
            (Some(_), false) => Ok(format!("{} is taken back. What already runs there is not stopped.", display(&wanted))),
        }
    }
}

fn whole(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.into())
}
