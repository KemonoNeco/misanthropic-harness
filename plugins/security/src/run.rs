//! Commands of a test: in a container without a network, whose only way out is the gate.

use crate::gate::{Gate, Got, No, Sending};
use crate::relay;
use crate::targets::address;
use futures::future::BoxFuture;
use misan_harness::model::Asker;
use misan_harness::plugin::Registry;
use misan_harness::settings::Settings;
use misan_harness::tools::Output;
use misan_plugin_containers::{Beside, Room, Runner};
use misan_plugin_traffic::proxy::{Answers, Asked, Front, Reply};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;

/// The largest body that a command can send.
const SENDS: usize = 1 << 20;
/// Where the certificate is inside.
const INSIDE: &str = "/etc/misan-authority.pem";
/// How the programs inside are told of it.
const TRUSTS: [&str; 6] = ["SSL_CERT_FILE", "CURL_CA_BUNDLE", "REQUESTS_CA_BUNDLE", "NODE_EXTRA_CA_CERTS", "GIT_SSL_CAINFO", "PIP_CERT"];
/// A certificate that a program left which was cut off opens nothing, since its key is gone with the program.
const OLD: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(crate) struct Way {
    runner: Runner,
    front: Arc<Front>,
    certificate: PathBuf,
}

impl Way {
    pub const SECONDS: (u64, u64) = Runner::SECONDS;

    /// `folder` is closed to all agents.
    pub fn new(room: &Room, folder: &Path, test: &str, to: &mut Registry) -> io::Result<Way> {
        let front = Arc::new(Front::new(SENDS)?);
        let place = folder.join("authorities");
        std::fs::create_dir_all(&place)?;
        for e in std::fs::read_dir(&place)?.flatten() {
            if e.metadata().and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|t| t > OLD)) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        // Several sessions can work for the same test, and each removes its own.
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let certificate = place.canonicalize()?.join(format!("{test}-{}.pem", NUMBER.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&certificate, front.authority())?;
        let proxy = format!("http://127.0.0.1:{}", relay::PORT);
        let mut env: Vec<_> = TRUSTS.iter().map(|n| (n.to_string(), INSIDE.to_string())).collect();
        for name in ["HTTP_PROXY", "HTTPS_PROXY"] {
            env.extend([(name.to_string(), proxy.clone()), (name.to_lowercase(), proxy.clone())]);
        }
        let runner = room.runner(to, vec![(certificate.clone(), INSIDE.into())], env)?;
        Ok(Way { runner, front, certificate })
    }

    /// Runs a command. Nothing that it sends gets out but by this gate, with what the call said about changes.
    pub async fn command(&self, gate: &Arc<Gate>, settings: &Arc<Settings>, command: &str, seconds: u64, changes: bool, raw: bool) -> Output {
        let answers: Arc<dyn Answers> = Arc::new(Commands { gate: gate.clone(), changes, raw, asker: Asker::now().unwrap_or_default() });
        let front = self.front.clone();
        let serve: Arc<relay::Serve> = Arc::new(move |line| Box::pin(front.clone().serve(line, answers.clone())));
        // Another program can have taken it for one that was left, if this session is old.
        if !self.certificate.exists() {
            if let Err(e) = std::fs::write(&self.certificate, self.front.authority()) {
                return Output::error(format!("Nothing was run, since the certificate for the container can't be written: {e}."));
            }
        }
        let port = relay::PORT.to_string();
        // Isolated, so that nothing in the project folder is taken for a part of Python.
        let program = ["python3", "-I", "-c", relay::PROGRAM, &port];
        let beside = Beside { program: &program, talk: Box::new(move |from, to| Box::pin(relay::start(from, to, serve))) };
        self.runner.command(settings, command, seconds, beside).await
    }
}

impl Drop for Way {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.certificate);
    }
}

/// The requests of one command.
struct Commands {
    gate: Arc<Gate>,
    changes: bool,
    /// The user agreed that this command connects to the listed ports in any way.
    raw: bool,
    /// Its requests come from tasks of their own, which don't know any more for which session they are.
    asker: Asker,
}

impl Answers for Commands {
    fn begins(&self, to: &str) -> Result<(), String> {
        self.gate.check(&Sending::get(address(to)?), self.changes).map(|_| ())
    }

    fn opens<'a>(&'a self, host: &'a str, port: u16) -> Option<BoxFuture<'a, Result<TcpStream, (u16, String)>>> {
        let opens = async move {
            self.gate.connect(host, port).await.map_err(|no| match no {
                No::Refused(why) => (403_u16, why),
                No::Failed(why) => (502, why),
            })
        };
        self.raw.then(|| Box::pin(opens) as BoxFuture<'a, _>)
    }

    fn answer(&self, asked: Asked) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            let url = match address(&asked.address) {
                Ok(url) => url,
                Err(why) => return Reply::text(403, &why),
            };
            let text = |v: &HeaderValue| v.to_str().map(String::from).map_err(|_| "Nothing was sent: a header holds more than plain text.");
            let headers: Result<Vec<_>, _> = asked.headers.iter().map(|(n, v)| Ok::<_, &str>((n.to_string(), text(v)?))).collect();
            let headers = match headers {
                Ok(h) => h,
                Err(why) => return Reply::text(400, why),
            };
            let sending = Sending { method: asked.method, url, headers, body: asked.body };
            match self.asker.clone().asks(self.gate.send(&sending, self.changes)).await {
                Ok(got) if got.cut => Reply::text(502, "The answer of the target is longer than what a test loads."),
                Ok(got) => reply(got),
                Err(No::Refused(why)) => Reply::text(403, &why),
                Err(No::Failed(why)) => Reply::text(502, &why),
            }
        })
    }
}

fn reply(got: Got) -> Reply {
    let mut headers = HeaderMap::new();
    for (n, v) in &got.headers {
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(n), HeaderValue::try_from(v)) {
            headers.append(n, v);
        }
    }
    Reply { status: got.status, headers, body: got.body }
}
