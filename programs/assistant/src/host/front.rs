//! What the assistant needs of a place where people talk with it, such as a chat service.

use futures::future::BoxFuture;
use misan_harness::guard::Approver;
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use std::future::Future;
use std::sync::Arc;

/// The id of the user whose message is being answered, or 0 if nobody wrote.
pub type Speaker = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The id of the user who caused what an agent does, or 0 if that is not known. It gets the name of the sub-agent, or nothing for the main one.
/// The one whose message is being answered can be someone else, since the owner can write in the middle of it.
pub type Cause = Arc<dyn Fn(Option<&str>) -> u64 + Send + Sync>;

/// How much people get to see of the work before the answer is there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Show {
    #[default]
    All,
    /// Only work with tools. An answer in a channel just comes, like that of a person.
    Steps,
    Nothing,
}

/// A way for people to talk with the assistant. It brings messages to the [`Host`](super::Host) and posts what comes back. When to work, what
/// to learn and whom to trust is no matter of it.
///
/// A thread is wherever one conversation goes on: a channel, a thread in it, or direct messages. Threads and people have an id that is not 0
/// and stays the same.
pub trait Front: Send + Sync + 'static {
    type Stage: Stage;

    /// The name of the service, such as `discord`. With it begin the labels of what is learned there, so it must stay the same.
    fn service(&self) -> &'static str;

    fn post<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>>;

    /// Posts a reminder that calls this person.
    fn remind<'a>(&'a self, thread: u64, who: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>>;

    /// The thread that only the owner reads. What the assistant did alone is told there and nowhere else.
    fn direct(&self) -> BoxFuture<'_, Result<u64, String>>;

    /// The way to the owner for questions. Nobody else may answer them. `work` says that this is a thread with all tools. Others are heard
    /// there too, so only `cause` says whether it is the owner's own work that asks.
    fn owner(&self, thread: u64, work: bool, cause: Cause) -> Arc<dyn Approver>;

    /// A thread turns to a new message or task.
    fn turn(&self, _thread: u64) {}

    /// Its side of a conversation that is opened now.
    fn stage(&self, thread: u64, work: bool, speaker: Speaker) -> Result<Self::Stage, String>;

    /// Adds what is its own to the settings of a conversation: the instructions in [`Options::system`](misan_harness::agent::Options), and
    /// the names of its tools in `tools` if that is a list.
    fn shape(&self, thread: u64, work: bool, config: Config) -> Result<Config, String>;

    /// Its instructions, but for what differs between threads. When they change, conversations begin anew.
    fn instructions(&self) -> String;

    /// The tools that post something in the thread. Nobody is asked about these, as nobody is asked about answers.
    fn posting(&self) -> &'static [&'static str] {
        &[]
    }

    /// Tools that are always up to the owner, also in auto mode.
    fn up_to_owner(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether what this tool returns are messages by other people, for [`Reviews::reads_people`](misan_plugin_growth::Reviews).
    fn reads_people(&self) -> fn(&str) -> bool {
        super::reads_messages
    }

    /// What stands before the id of a person, such as "the person with the user id". Reviews find messages by others by it, so it must stay the same.
    fn person(&self) -> &'static str;

    /// How the owner writes a command here, such as `/tasks stop NAME` for `tasks stop NAME`.
    fn command(&self, text: &str) -> String;

    /// How a text names another thread.
    fn link(&self, thread: u64) -> String;

    /// What people can do if a conversation can't go on.
    fn begins_anew(&self) -> &'static str;
}

/// The side of the front in one open conversation.
pub trait Stage: Send + Sync + 'static {
    /// What came with a message besides its text.
    type Came: Send;

    /// Adds its tools.
    fn plugin(self: &Arc<Self>) -> Arc<dyn Plugin>;

    /// Turns to a message, and describes to the agent what came with it.
    fn arrives(&self, came: Self::Came) -> String;

    /// Turns to work that comes without a message, such as a task or news.
    fn task(&self);

    /// The agent begins to work.
    fn begins(&self, show: Show);

    /// A piece of the reply that is being written.
    fn heard(&self, text: &str);

    /// The reply so far does not count, since it is asked for again.
    fn void(&self);

    /// A plugin has news for the user, such as what the agent learned.
    fn tell(&self, text: &str);

    /// Runs the work, and shows meanwhile how it goes.
    fn during<T: Send>(&self, work: impl Future<Output = T> + Send) -> impl Future<Output = T> + Send;

    /// Whether something was posted already that is answer enough: text, or a reaction and the like.
    fn posted(&self) -> bool;
    fn acted(&self) -> bool;

    /// The answer as it is to be posted, with what [plugins told](Stage::tell). It stays empty if there is nothing to add.
    fn ends(&self, answer: String) -> String;
}
