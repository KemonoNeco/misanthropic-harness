//! Work that goes on in the background, and the notices that tell the agent about it.

use super::*;
use crate::record::{Entry, Recorder};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Weak;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::AbortHandle;

/// Sends the agent a message between its steps. The agent sees that it comes from the harness, not from the user.
#[derive(Clone)]
pub struct Notices(UnboundedSender<String>);

impl Notices {
    pub fn new() -> (Notices, UnboundedReceiver<String>) {
        let (to, from) = unbounded_channel();
        (Notices(to), from)
    }

    /// Lost without harm when the agent is gone.
    pub fn send(&self, text: impl Into<String>) {
        let _ = self.0.send(text.into());
    }

    /// The same with text by others at the end, such as the answer of another program. It is marked as theirs: it approves
    /// nothing, and an agent that copies from it has to ask as with a web page. `head` is what the harness itself knows.
    pub fn send_by_others(&self, head: &str, text: &str) {
        self.send(format!("{head}\n{}\n{text}", crate::origin::mark(misan_gate::XOrigin::Observed)));
    }
}

/// What each task is called, and what stops it once it has started.
type Running = Arc<Mutex<BTreeMap<u64, (String, Option<AbortHandle>)>>>;

/// The background tasks of a session. They stop when its main agent goes away.
pub struct Jobs {
    running: Running,
    next: AtomicU64,
    /// Where it is counted if one fails.
    record: Weak<Recorder>,
}

/// Takes a task off the list when it ends, in whatever way.
struct OffList(u64, Running);

impl Drop for OffList {
    fn drop(&mut self) {
        lock(&self.1).remove(&self.0);
    }
}

fn lock(r: &Running) -> std::sync::MutexGuard<'_, BTreeMap<u64, (String, Option<AbortHandle>)>> {
    r.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for Jobs {
    fn default() -> Jobs {
        Jobs { running: Running::default(), next: AtomicU64::new(1), record: Weak::new() }
    }
}

impl Jobs {
    pub(crate) fn counted_in(record: &Arc<Recorder>) -> Jobs {
        Jobs { record: Arc::downgrade(record), ..Jobs::default() }
    }

    /// The work that a call of this tool started has failed. The record of the call itself only says that it was started.
    pub(crate) fn failed(&self, tool: &str, how: &str) {
        if let Some(r) = self.record.upgrade() {
            r.write(|| Entry::FailedLater { name: tool.into(), error: how.into() });
        }
    }

    /// A number for a task that is about to start.
    pub fn number(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// The number that the next task gets.
    pub(crate) fn next(&self) -> u64 {
        self.next.load(Ordering::Relaxed)
    }

    /// Goes on counting from here, so that no number of an earlier run is used again.
    pub(crate) fn count_from(&self, next: u64) {
        self.next.fetch_max(next, Ordering::Relaxed);
    }

    /// Starts work under a number from [`Jobs::number`]. Stopping it drops `work`, so that must clean up on drop.
    pub fn start(&self, id: u64, what: String, work: impl Future<Output = ()> + Send + 'static) {
        // On the list first, since a task may end before `spawn` returns: a quick one, or any when the program ends.
        lock(&self.running).insert(id, (what, None));
        let off = OffList(id, self.running.clone());
        let task = tokio::spawn(async move {
            let _off = off;
            work.await;
        });
        let listed = lock(&self.running).get_mut(&id).map(|t| t.1 = Some(task.abort_handle())).is_some();
        // It ended, or it was stopped just now.
        if !listed {
            task.abort();
        }
    }

    /// Says what was stopped. `None` when no such task is running.
    pub fn stop(&self, id: u64) -> Option<String> {
        let (what, task) = lock(&self.running).remove(&id)?;
        task.iter().for_each(AbortHandle::abort);
        Some(what)
    }

    pub fn is_running(&self, id: u64) -> bool {
        lock(&self.running).contains_key(&id)
    }

    pub fn running(&self) -> Vec<(u64, String)> {
        lock(&self.running).iter().map(|(id, (what, _))| (*id, what.clone())).collect()
    }
}

impl Jobs {
    pub fn stop_all(&self) {
        let all = std::mem::take(&mut *lock(&self.running));
        all.values().flat_map(|(_, task)| task).for_each(AbortHandle::abort);
    }
}

pub struct TaskStop(Spec, Arc<Jobs>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    /// The number of a task or, as in Claude Code, the name of an agent that works in the background.
    #[serde(alias = "shell_id")]
    task_id: String,
}

impl TaskStop {
    pub fn new(jobs: Arc<Jobs>) -> TaskStop {
        let schema = json!({
            "type": "object",
            "properties": {"task_id": {"type": "string"}},
            "required": ["task_id"],
            "additionalProperties": false
        });
        TaskStop(Spec::new("TaskStop", "Stops a background task that you started.", schema), jobs)
    }

    fn id(&self, input: &Value) -> Result<u64, String> {
        let a: StopArgs = args("TaskStop", input)?;
        let running = self.1.running();
        let agent = format!("agent {}", a.task_id.trim());
        let by_number = running.iter().find(|(id, _)| id.to_string() == a.task_id.trim());
        let id = by_number.or_else(|| running.iter().find(|(_, what)| *what == agent)).map(|(id, _)| *id);
        id.ok_or_else(|| {
            let all: Vec<_> = running.iter().map(|(id, what)| format!("{id} ({what})")).collect();
            let all = if all.is_empty() { "none".into() } else { all.join(", ") };
            format!("No task {} is running. Running: {all}.", a.task_id)
        })
    }
}

impl Tool for TaskStop {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Plan { stops: Some(self.id(input)?), ..Access::Own.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let stopped = self.id(job.input()).map(|id| match self.1.stop(id) {
            Some(what) => format!("Stopped task {id} ({what})."),
            None => format!("Task {id} had just ended."),
        });
        Box::pin(async move { stopped.into() })
    }
}
