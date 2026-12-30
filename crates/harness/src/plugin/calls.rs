//! Lets a tool call other tools, for example from a script, and a hook when a turn would end. Each call goes through the guard of
//! the agent that uses the tool, as a call of its own: the same rules, questions, refusals and records.

use crate::tools::Image;
use serde_json::Value;
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot};

/// Makes calls while a tool or a hook runs. A tool gets one from [`Job::caller`](crate::guard::Job::caller), a hook from
/// [`Ending::caller`](super::Ending::caller).
#[derive(Clone)]
pub struct Caller(pub(crate) mpsc::UnboundedSender<Ask>);

/// What an inner call gave.
#[derive(Clone, Debug)]
pub struct Answered {
    pub text: String,
    pub error: bool,
    pub images: Vec<Image>,
    /// False if the call was refused. The text says why.
    pub ran: bool,
    /// The agent is in plan mode, in which nothing runs that could change something. It can leave that by itself.
    pub in_plan_mode: bool,
}

/// The yes that the user gave in person to one command, before it runs: with this tool, in exactly these words, in this folder. Only a
/// program makes one, from what its user said, and never from a text that was saved, or that an agent or a page says. It counts for a call
/// that is made with it ([`Caller::call_agreed`]) as an allow rule would, and for the same call by an agent of a session whose plugin looks it
/// up ([`Registry::agreed`](super::Registry::agreed)). A deny or ask rule, a closed file, what always asks, and a later no all count more.
#[derive(Clone, Debug, PartialEq)]
pub struct Agreed {
    pub tool: String,
    pub command: String,
    pub folder: PathBuf,
}

pub(crate) struct Ask {
    pub tool: String,
    pub input: Value,
    pub agreed: Option<Agreed>,
    pub to: oneshot::Sender<Answered>,
}

impl Caller {
    /// Calls a tool that the agent has. Calls can be made at the same time, but only those run side by side whose tools
    /// allow it. Dropping the future stops the call. A tool called this way can't call others itself.
    ///
    /// Files that are read this way don't count as read by the model, since it did not see them.
    pub async fn call(&self, tool: &str, input: Value) -> Answered {
        self.ask(tool, input, None).await
    }

    /// The same for a command that the user agreed to beforehand. If the call is not just that one, it is like any other.
    pub async fn call_agreed(&self, tool: &str, input: Value, agreed: Agreed) -> Answered {
        self.ask(tool, input, Some(agreed)).await
    }

    async fn ask(&self, tool: &str, input: Value, agreed: Option<Agreed>) -> Answered {
        let (to, answer) = oneshot::channel();
        let gone = || Answered {
            text: "The call did not run, or was stopped: what made it is no longer at work.".into(),
            error: true,
            images: vec![],
            ran: false,
            in_plan_mode: false,
        };
        if self.0.send(Ask { tool: tool.into(), input, agreed, to }).is_err() {
            return gone();
        }
        answer.await.unwrap_or_else(|_| gone())
    }
}
