//! Between the window and the agent. The agent works in a task of its own, so that the window never waits for it. What it does
//! arrives as [`News`], in the order in which it happened.

use futures::future::BoxFuture;
use crate::{Beside, Program};
use misan_harness::agent::{Agent, Compacting, Ended, Event, Listener};
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk};
use misan_harness::model::{Model, ModelError};
use misan_harness::plugin::{Called, Ending, Hooks, Look, Plugin, Registry, Then, Told, Who};
use misan_harness::session::Config;
use misan_harness::steer::Steer;
use misan_harness::store::Store;
use serde_json::Value;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

pub enum News {
    Began,
    /// A piece of the main agent's reply.
    Heard(String),
    /// A message by the user reached the agent.
    Took(String),
    Started(Call),
    Over { call: Call, output: String, error: bool, ran: bool },
    /// The main agent's reply is complete.
    Replied,
    Event(Event),
    Ask(Box<Question>, oneshot::Sender<Answered>),
    Choose(Vec<Choice>, oneshot::Sender<Option<Vec<String>>>),
    /// A program asks for a password.
    Password(Box<SecretAsk>, oneshot::Sender<Option<Secret>>),
    Ended { how: Result<Ended, ModelError>, size: u64, limit: u64 },
    TookBack(Option<String>),
    Compacted { how: Compacting, size: u64, limit: u64 },
    /// Another model answers from here on. The text says so to the user.
    Model { name: String, said: String, size: u64, limit: u64 },
    /// The models that the service has.
    Models(Result<Vec<String>, String>),
    /// What came of a command of the program.
    Said(Result<String, String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub who: Who,
    pub tool: String,
    pub input: Value,
}

/// What the user said to a question.
pub struct Answered {
    pub answer: Answer,
    /// Set if the turn ends with it.
    pub stops: Option<Stops>,
}

/// Stops the turn when it is dropped. So it goes with an answer: the agent hears the answer first and can't go on before the stop.
/// If nobody takes the answer, the turn is stopped all the same.
pub struct Stops(pub Steer);

impl Drop for Stops {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// What the user wants of the agent, apart from messages. Those go through its `Steer`.
pub enum Wish {
    GoOn,
    TakeBack,
    /// Sum up the conversation, and keep this above all.
    Compact(String),
    /// Use this model, and then say this.
    Model(Arc<dyn Model>, String),
}

/// What the window has besides the agent.
#[derive(Clone)]
pub struct Side {
    pub to: UnboundedSender<News>,
    pub program: Option<Arc<dyn Program>>,
    pub beside: Option<Arc<dyn Beside>>,
    pub store: Option<Store>,
    pub project: PathBuf,
}

/// Puts the window into the configuration of a session.
pub fn connect(config: &mut Config, program: Option<Arc<dyn Program>>) -> (Side, UnboundedReceiver<News>) {
    let (to, news) = unbounded_channel();
    let beside = program.as_ref().map(|p| p.beside());
    let user: Arc<dyn Approver> = Arc::new(User(to.clone(), tokio::sync::Mutex::new(())));
    config.approver = if let Some(b) = &beside { b.user(user) } else { user };
    let (events, before) = (to.clone(), config.options.events.take());
    config.options.events = Some(Listener::new(move |e| {
        before.iter().for_each(|b| b.hear(e));
        let _ = events.send(News::Event(e.clone()));
    }));
    // First, so that it also sees a message that another plugin keeps back.
    config.plugins.insert(0, Arc::new(Watch(to.clone())));
    let (store, project) = (config.store.clone(), config.settings.project().into());
    (Side { to, program, beside, store, project }, news)
}

/// The window shows one question at a time. Another session of the program, such as one that works on a goal, can ask at the same time as this one.
struct User(UnboundedSender<News>, tokio::sync::Mutex<()>);

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            let _turn = self.1.lock().await;
            let (to, answer) = oneshot::channel();
            let _ = self.0.send(News::Ask(Box::new(q.clone()), to));
            let Ok(Answered { answer, stops }) = answer.await else { return Answer::Nobody };
            // Nothing is awaited from here until the guard has noted the answer, so the stop can't get ahead of it.
            drop(stops);
            answer
        })
    }
    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async {
            let _turn = self.1.lock().await;
            let (to, answers) = oneshot::channel();
            let _ = self.0.send(News::Choose(questions.to_vec(), to));
            answers.await.ok().flatten()
        })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        let (to, typed) = oneshot::channel();
        let _ = self.0.send(News::Password(Box::new(ask.clone()), to));
        Box::pin(async { typed.await.ok().flatten() })
    }
}

/// Only looks at the work of the agents.
struct Watch(UnboundedSender<News>);

impl Plugin for Watch {
    fn name(&self) -> &str {
        "window"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(Watch(self.0.clone()));
        Ok(())
    }
}

impl Hooks for Watch {
    fn user_message<'a>(&'a self, message: &'a Told<'a>) -> BoxFuture<'a, Then> {
        let _ = self.0.send(News::Took(message.text.into()));
        Box::pin(async { Then::GoOn })
    }
    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let call = Call { who: c.agent.clone(), tool: c.tool.into(), input: c.input.clone() };
        let _ = self.0.send(News::Started(call));
        Box::pin(async { Ok(()) })
    }
    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        let call = Call { who: c.agent.clone(), tool: c.tool.into(), input: c.input.clone() };
        let _ = self.0.send(News::Over { call, output: c.output.into(), error: c.error, ran: c.ran });
        Box::pin(async { Then::GoOn })
    }
    fn turn_ending<'a>(&'a self, turn: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        if turn.agent.name.is_none() {
            let _ = self.0.send(News::Replied);
        }
        Box::pin(async { None })
    }
}

/// What a session leaves behind.
#[derive(Debug, Default, PartialEq)]
pub enum Left {
    #[default]
    Nothing,
    /// The worktree that its agent was still in.
    In(PathBuf),
    /// Git still made or removed one, so nobody knows.
    Unsure,
}

/// Drives the agent until the window is gone. Messages of the user and news from background tasks wake it.
pub async fn work(mut agent: Agent, mut wishes: UnboundedReceiver<Wish>, side: Side) -> Left {
    let Side { to, beside, .. } = side;
    loop {
        let wish = tokio::select! {
            biased;
            wish = wishes.recv() => wish,
            () = agent.notice() => Some(Wish::GoOn),
        };
        let news = match wish {
            None => {
                // Git may be done soon, and then the user can hear where it is.
                for _ in 0..20 {
                    if !agent.is_between_worktrees() {
                        return agent.worktree().map_or(Left::Nothing, Left::In);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                return Left::Unsure;
            }
            Some(Wish::Compact(keep)) => {
                let _ = to.send(News::Began);
                let how = agent.compact(&keep).await;
                News::Compacted { how, size: agent.size(), limit: agent.limit() }
            }
            Some(Wish::Model(model, said)) => {
                agent.set_model(if let Some(b) = &beside { b.model(model) } else { model });
                News::Model { name: agent.model().name().into(), said, size: agent.size(), limit: agent.limit() }
            }
            Some(Wish::TakeBack) => News::TookBack(agent.take_back()),
            Some(Wish::GoOn) => {
                let _ = to.send(News::Began);
                let how = agent.go_on(&mut |t| drop(to.send(News::Heard(t.into())))).await;
                if let (Some(b), Ok(how)) = (&beside, &how) {
                    b.ended(how);
                }
                News::Ended { how, size: agent.size(), limit: agent.limit() }
            }
        };
        let _ = to.send(news);
    }
}
