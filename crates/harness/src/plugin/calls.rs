//! Lets a tool call other tools, for example from a script, and a hook when a turn would end. Each call goes through the guard of
//! the agent that uses the tool, as a call of its own: the same rules, questions, refusals and records.

use crate::tools::Image;
use serde_json::Value;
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
}

pub(crate) struct Ask {
    pub tool: String,
    pub input: Value,
    pub to: oneshot::Sender<Answered>,
}

impl Caller {
    /// Calls a tool that the agent has. Calls can be made at the same time, but only those run side by side whose tools
    /// allow it. Dropping the future stops the call. A tool called this way can't call others itself.
    ///
    /// Files that are read this way don't count as read by the model, since it did not see them.
    pub async fn call(&self, tool: &str, input: Value) -> Answered {
        let (to, answer) = oneshot::channel();
        let gone = || Answered {
            text: "The call did not run, or was stopped: what made it is no longer at work.".into(),
            error: true,
            images: vec![],
            ran: false,
        };
        if self.0.send(Ask { tool: tool.into(), input, to }).is_err() {
            return gone();
        }
        answer.await.unwrap_or_else(|_| gone())
    }
}
