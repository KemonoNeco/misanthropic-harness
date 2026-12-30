//! Commands of a test: in a container without a network, whose only way out is the gate.

use crate::gate::Gate;
use crate::relay;
use misan_harness::plugin::Registry;
use misan_harness::settings::Settings;
use misan_harness::tools::Output;
use misan_plugin_containers::{Beside, Room, Runner};
use std::io;
use std::sync::Arc;

pub(crate) struct Way {
    runner: Runner,
}

impl Way {
    pub const SECONDS: (u64, u64) = Runner::SECONDS;

    pub fn new(room: &Room, to: &mut Registry) -> io::Result<Way> {
        let proxy = format!("http://127.0.0.1:{}", relay::PORT);
        let mut env = vec![];
        for name in ["HTTP_PROXY", "HTTPS_PROXY"] {
            env.extend([(name.to_string(), proxy.clone()), (name.to_lowercase(), proxy.clone())]);
        }
        Ok(Way { runner: room.runner(to, vec![], env)? })
    }

    /// Runs a command. Nothing that it sends gets out but by this gate, with what the call said about changes.
    pub async fn command(&self, _gate: &Arc<Gate>, settings: &Arc<Settings>, command: &str, seconds: u64, _changes: bool) -> Output {
        let serve: Arc<relay::Serve> = Arc::new(|_| Box::pin(async {}));
        let port = relay::PORT.to_string();
        // Isolated, so that nothing in the project folder is taken for a part of Python.
        let program = ["python3", "-I", "-c", relay::PROGRAM, &port];
        let beside = Beside { program: &program, talk: Box::new(move |from, to| Box::pin(relay::start(from, to, serve))) };
        self.runner.command(settings, command, seconds, beside).await
    }
}
