//! What the assistant does by itself: it goes over conversations and goals that ended, tidies up what it keeps, and works on long tasks.

use crate::{Part, Parts, AGENT};
use futures::future::BoxFuture;
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use misan_plugin_goals::{Goals, Role, TaskId, TaskInfo};
use misan_plugin_growth::{due, learn, review, tidy_due, tidy_up, went_over, Done, Failed, Past, Reviews};
use misan_plugin_heartbeat::round::{cannot, round, How};
use misan_plugin_heartbeat::{Heartbeat, OWN};
use misan_plugin_upkeep::{Due, Failure, Job, Limits, LocalModel, Meter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) fn all(parts: &Arc<Parts>) -> Vec<Arc<dyn Job>> {
    let mut all: Vec<Arc<dyn Job>> = vec![];
    if parts.choices.has(Part::Reviews) {
        all.extend([Arc::new(Review(parts.clone())) as Arc<dyn Job>, Arc::new(TidyUp(parts.clone())), Arc::new(GoalReview(parts.clone(), OnceLock::new()))]);
    }
    if parts.heartbeat.is_some() {
        all.push(Arc::new(Beat(parts.clone())));
    }
    all
}

/// A round of work on a long task, or on something that it finds useful.
struct Beat(Arc<Parts>);

impl Beat {
    /// What a round of this gets. `left` are the tokens of today.
    fn made(&self, beat: &Heartbeat, key: &str, left: u64) -> Result<(Config, How), String> {
        let p = &self.0;
        let place = beat.place(key, &p.project)?;
        let place = place.canonicalize().map_err(|e| format!("{}: {e}", place.display()))?;
        if !p.may_see(&place) {
            return Err(format!("The service of the model is not cleared for {}.", place.display()));
        }
        // One that keeps no state of files could not take back what it did there.
        let mut plugins: Vec<Arc<dyn Plugin>> = vec![];
        if p.choices.has(Part::Undo) {
            let kept = p.kept()?;
            plugins.push(Arc::new(kept.undo));
            plugins.extend(kept.fence.ok().map(|f| Arc::new(f) as Arc<dyn Plugin>));
        }
        let has_web = key != OWN && beat.task(key)?.web;
        // It refuses what the service may not see, and notes what was read. A round with web pages has nothing that was learned.
        let session = p.clearance.as_ref().map(|c| if has_web { c.session(false).may_send() } else { c.session(true) });
        let config = p.later_in(&place, session.as_ref())?;
        plugins.extend(session.map(|s| Arc::new(s) as Arc<dyn Plugin>));
        let closed = if has_web { p.own_files(&place).map_err(|e| format!("{}: {e}", p.home.display()))? } else { vec![] };
        // Before the time limit of the job, so that the heartbeat knows of it.
        let time = Some(Duration::from_secs(25 * 60));
        Ok((config, How { steps: 40, tokens: left.min(self.limits().for_a_run), used: Arc::default(), plugins, closed, time }))
    }
}

impl Job for Beat {
    fn name(&self) -> &str {
        "heartbeat"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let Some(beat) = &self.0.heartbeat else { return Ok(vec![]) };
        Ok(beat.due(now, crate::now().utc_offset)?.into_iter().map(|(key, since)| Due { key, since }).collect())
    }

    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let Some(beat) = &self.0.heartbeat else { return Ok(()) };
            let (p, of, name, left) = (self.0.clone(), beat.clone(), key.to_string(), meter.left());
            let make = move || Beat(p).made(&of, &name, left).map_err(|why| Failure::Failed(cannot(&of, &name, why).why));
            let (config, how) = aside(&self.0, make).await?;
            let _spent = Spent(meter, how.used.clone());
            round(config, beat, key, how).await.map_err(|e| if e.is_passing { Failure::NotNow(e.why) } else { Failure::Failed(e.why) })
        })
    }

    fn limits(&self) -> Limits {
        let (all, local) = (Limits { runs: 8, tokens: 400_000, for_a_run: 100_000 }, self.0.choices.is_local());
        // A single run needs an end, but a small model on this computer may take its time.
        self.0.limits(if local { Limits { for_a_run: 1_000_000, ..all } } else { all })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}

/// Prepares a run on a thread where that may wait for the database, so that a message still stops the job at once. A database that
/// can't be asked is no failure of the job.
async fn aside<T: Send + 'static>(p: &Parts, make: impl FnOnce() -> Result<T, Failure> + Send + 'static) -> Result<T, Failure> {
    let db = p.shared.clone();
    let work = move || db.is_there().map_err(|e| Failure::NotNow(e.to_string())).and_then(|()| make());
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(Failure::Failed(e.to_string())))
}

/// Reports what a run spent, also if it is stopped halfway.
struct Spent<'a>(&'a Meter, Arc<AtomicU64>);

impl Drop for Spent<'_> {
    fn drop(&mut self) {
        self.0.spend(self.1.load(Ordering::SeqCst));
    }
}

/// Lets a run have no more tokens than are left for today.
fn within<'a>(meter: &'a Meter, how: &mut Reviews) -> Spent<'a> {
    how.tokens = how.tokens.min(meter.left());
    Spent(meter, how.used.clone())
}

fn ended(done: Result<Done, Failed>) -> Result<(), Failure> {
    match done {
        Ok(_) => Ok(()),
        Err(e) if e.is_passing => Err(Failure::NotNow(e.why)),
        Err(e) => Err(Failure::Failed(e.why)),
    }
}

struct Review(Arc<Parts>);

impl Job for Review {
    fn name(&self) -> &str {
        "review"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let p = &self.0;
        let all = due(&p.store, &p.home.join("agents"), AGENT, &p.reviews(), now)?;
        Ok(all.into_iter().map(|(session, since)| Due { key: session.id, since }).collect())
    }

    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let (p, id) = (self.0.clone(), key.to_string());
            let make = move || {
                let session = p.store.get(&id).map_err(|e| Failure::Failed(e.to_string()))?;
                Ok((p.reviews(), p.later(Path::new(&session.project)).map_err(Failure::Failed)?))
            };
            let ((mut how, config), p) = (aside(&self.0, make).await?, &self.0);
            let _spent = within(meter, &mut how);
            ended(review(config, &p.growth, key, &how).await)
        })
    }

    fn limits(&self) -> Limits {
        self.0.limits(Limits { runs: 20, tokens: 300_000, for_a_run: 150_000 })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}

/// Goes over the goals that ended, for what helps with later work. All that comes of it waits for the user as a draft.
struct GoalReview(Arc<Parts>, OnceLock<Goals>);

impl GoalReview {
    fn goals(&self) -> Result<Goals, String> {
        if let Some(goals) = self.1.get() {
            return Ok(goals.clone());
        }
        let goals = Goals::open(&self.0.shared).map_err(|e| e.to_string())?;
        Ok(self.1.get_or_init(|| goals).clone())
    }

    /// A security test is no work to learn from: what it found is about weaknesses, and belongs nowhere else.
    fn is_due(&self, goals: &Goals, how: &Reviews, t: &TaskInfo, now: SystemTime) -> Result<Option<SystemTime>, String> {
        let agents = self.0.home.join("agents");
        let Some(ended) = t.ended.filter(|_| t.state.has_ended() && t.used.rounds > 0) else { return Ok(None) };
        if now.duration_since(ended).is_ok_and(|d| d < how.rest) || !how.may_see(&t.project) || went_over(&agents, AGENT, t.id.0, since_1970(ended)) {
            return Ok(None);
        }
        let is_apart = goals.earlier(t.id).map_err(|e| e.to_string())?.map_or(Ok(true), |v| v.is_apart()).map_err(|e| e.to_string())?;
        Ok(Some(ended).filter(|_| !is_apart && !misan_plugin_security::is_test(&t.title)))
    }

    /// What the review gets to read. Nothing if the goal is gone or goes on again.
    fn past(&self, id: TaskId, model: Arc<dyn misan_harness::model::Model>, how: &Reviews) -> Result<Option<(Past, PathBuf)>, String> {
        let said = |e: misan_plugin_goals::Error| e.to_string();
        let goals = self.goals()?;
        let Some(info) = goals.earlier(id).map_err(said)?.map(|v| v.info()).transpose().map_err(said)? else { return Ok(None) };
        let Some(ended) = info.ended.filter(|_| info.state.has_ended()) else { return Ok(None) };
        let service = self.0.choices.service();
        let session = self.0.clearance.as_ref().map(|c| c.session(true));
        let how = how.clone();
        // What comes of it can reach all conversations, so these folders count as read by them.
        let shows = move |folders: &[PathBuf]| {
            if !folders.iter().all(|f| how.may_see(&f.to_string_lossy())) {
                return Err("the model may not see its folder".into());
            }
            session.as_ref().map_or(Ok(()), |s| s.hands(service.as_deref(), folders))
        };
        shows(&[PathBuf::from(&info.project)])?;
        let words = goals.tools(id, Role::Checks, model).map_err(said)?.shows(Arc::new(shows)).overview().map_err(said)?;
        let folders = words.folders.iter().map(|f| f.to_string_lossy().into_owned()).chain([info.project.clone()]).collect();
        Ok(Some((Past { id: id.0, ended: since_1970(ended), record: words.text, folders, others: words.from_others }, info.project.into())))
    }
}

fn since_1970(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Job for GoalReview {
    fn name(&self) -> &str {
        "goal-review"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let (goals, how) = (self.goals()?, self.0.reviews());
        let mut all = vec![];
        for t in goals.tasks().map_err(|e| e.to_string())? {
            all.extend(self.is_due(&goals, &how, &t, now)?.map(|since| Due { key: t.id.to_string(), since }));
        }
        Ok(all)
    }

    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let (me, id) = (GoalReview(self.0.clone(), self.1.clone()), key.parse().map(TaskId).map_err(|_| Failure::Failed(format!("{key} is no goal.")))?);
            let make = move || {
                let how = me.0.reviews();
                let Some((past, project)) = me.past(id, me.0.model.clone(), &how).map_err(Failure::Failed)? else { return Ok(None) };
                Ok(Some((past, me.0.later(&project).map_err(Failure::Failed)?, how)))
            };
            let Some((past, config, mut how)) = aside(&self.0, make).await? else { return Ok(()) };
            let _spent = within(meter, &mut how);
            ended(learn(config, &self.0.growth, AGENT, &past, &how).await)
        })
    }

    fn limits(&self) -> Limits {
        self.0.limits(Limits { runs: 5, tokens: 200_000, for_a_run: 100_000 })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}

struct TidyUp(Arc<Parts>);

impl Job for TidyUp {
    fn name(&self) -> &str {
        "tidy-up"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let p = &self.0;
        let since = tidy_due(&p.store, &p.home.join("agents"), AGENT, &p.growth, &p.reviews(), now);
        Ok(since.into_iter().map(|since| Due { key: AGENT.into(), since }).collect())
    }

    fn run<'a>(&'a self, _: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let p = self.0.clone();
            let make = move || Ok((p.reviews(), p.later(&p.home.join("workspace")).map_err(Failure::Failed)?));
            let ((mut how, config), p) = (aside(&self.0, make).await?, &self.0);
            let _spent = within(meter, &mut how);
            ended(tidy_up(config, &p.growth, &how).await)
        })
    }

    fn limits(&self) -> Limits {
        self.0.limits(Limits { runs: 3, tokens: 100_000, for_a_run: 60_000 })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Assistant, Choices};
    use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
    use misan_testkit::calls;
    use serde_json::json;
    use std::sync::Mutex;

    /// Reads this file in a round, and keeps all that it was sent.
    struct Reader(std::path::PathBuf, Mutex<Vec<String>>);

    impl Model for Reader {
        fn name(&self) -> &str {
            "reader"
        }
        fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            self.1.lock().unwrap().push(format!("{:?}", r.messages));
            let first = r.messages.len() < 3;
            Box::pin(async move { Ok(if first { calls(&[("Read", json!({"file_path": self.0}))]) } else { calls(&[("EndRound", json!({"did": "Looked.", "next": "Go on."}))]) }) })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_round_reads_only_what_its_service_may_see_and_with_the_web_no_memories() {
        let there = tempfile::tempdir().unwrap();
        let private = there.path().join("diary.txt");
        std::fs::write(&private, "likes sloops").unwrap();
        // The model, the file, whether the round has the web, and whether it can read that.
        for (is_local, own, web, reads) in [(false, false, false, false), (true, false, false, true), (true, true, false, true), (true, true, true, false), (false, true, true, false)] {
            let home = tempfile::tempdir().unwrap();
            let mut c = Choices { quiet: Some((0, 0)), ..{
                std::fs::create_dir_all(home.path().join("workspace")).unwrap();
                let own = home.path().join("workspace").canonicalize().unwrap();
                Choices { url: Some("https://models.example/v1".into()), model: Some("m".into()), cleared: vec![own], ..Choices::default() }
            } };
            if is_local {
                c.url = Some("http://127.0.0.1:1/v1".into());
            }
            // Not a memory, since a round without the web is given those.
        let kept = home.path().join("talks/diary.txt");
            std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
            std::fs::write(&kept, "likes sloops").unwrap();
            let base = crate::Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
            let model = Arc::new(Reader(if own { kept } else { private.clone() }, Mutex::default()));
            let a = Assistant::open(&base, c, None, model.clone(), None, Reviews::default()).unwrap();
            let task = json!({"name": "masts", "goal": "Know masts.", "done_when": "There is a list.", "next": "Look.", "every_hours": 1, "web": web});
            std::fs::write(home.path().join("heartbeat/tasks/masts.json"), task.to_string()).unwrap();
            let beat = Beat(a.parts.clone());
            let (config, how) = beat.made(a.heartbeat().unwrap(), "masts", u64::MAX).unwrap();
            assert_eq!(how.tokens, if is_local { 1_000_000 } else { 100_000 });
            round(config, a.heartbeat().unwrap(), "masts", how).await.unwrap();
            let sent = model.1.lock().unwrap().join("\n");
            assert!(sent.contains("Know masts.") && sent.contains("sloops") == reads, "{is_local} {own} {web}: {sent}");
        }
    }
}
