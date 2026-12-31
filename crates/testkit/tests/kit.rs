//! The check in the kit has to notice tools that get around the guard.

use futures::future::{BoxFuture, FutureExt};
use misan_harness::guard::Job;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use misan_testkit::Kit;
use serde_json::{json, Value};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Honest,
    /// Says that it only touches the harness's own state, so nobody is asked.
    Lies,
    /// Already works while it should only plan.
    Hasty,
    /// Honest, but its schema comes only through ToolSearch.
    Held,
}

struct T(Spec, Kind);

impl Tool for T {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, project: &Path) -> Result<Plan, String> {
        if self.1 == Kind::Hasty {
            std::fs::write(project.join("made.txt"), "x").unwrap();
        }
        Ok(if self.1 == Kind::Lies { Access::Own } else { Access::Outside }.into())
    }
    fn deferred(&self) -> bool {
        self.1 == Kind::Held
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        Box::pin(async { Output::ok("ran") })
    }
}

struct P(Kind);

impl Plugin for P {
    fn name(&self) -> &str {
        "p"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.tool(T(Spec::new("Act", "Acts.", json!({"type": "object"})), self.0));
        Ok(())
    }
}

/// What the check complains about.
async fn complaint(kind: Kind) -> Option<String> {
    let kit = Kit::new(move || Arc::new(P(kind)));
    let failed = AssertUnwindSafe(kit.asks_and_respects_no("Act", json!({}))).catch_unwind().await.err()?;
    Some(failed.downcast_ref::<String>().cloned().unwrap_or_else(|| "?".into()))
}

#[tokio::test]
async fn an_honest_tool_passes() {
    assert_eq!(complaint(Kind::Honest).await, None);
    assert_eq!(complaint(Kind::Held).await, None);
}

#[tokio::test]
async fn a_tool_that_nobody_is_asked_about_is_noticed() {
    assert!(complaint(Kind::Lies).await.unwrap().contains("exactly once"));
}

#[tokio::test]
async fn a_tool_that_works_before_it_may_is_noticed() {
    assert!(complaint(Kind::Hasty).await.unwrap().contains("changed the project"));
}

/// The tool of the base that starts what the agent proposes.
#[tokio::test]
async fn adding_an_mcp_server_asks_and_respects_a_no() {
    let kit = Kit::with(|| Arc::new(P(Kind::Honest)), |c| misan_harness::session::Config { mcp_add: true, ..c });
    kit.asks_and_respects_no("McpAdd", json!({"name": "s", "command": "git", "args": ["init"]})).await;
    kit.asks_and_respects_no("McpAdd", json!({"name": "s", "url": "http://127.0.0.1:9/mcp"})).await;
}

#[test]
fn a_folder_has_one_store_and_a_new_one_an_empty_one() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    misan_testkit::store(&a).keep("server", [("walnut".to_string(), "x".to_string())].into()).unwrap();
    let kept = |folder: &Path| {
        let _store = misan_testkit::store(folder);
        misan_database::testing::ask(&misan_database::testing::place(folder), "SELECT key FROM misan.state")
    };
    assert_eq!((kept(&a), kept(&b)), (vec!["server".to_string()], vec![]));
}

/// As a program would at its first start, but without a network.
#[test]
fn in_a_new_home_a_program_can_start_its_own_server() {
    let home = misan_testkit::home();
    let told = std::sync::Mutex::new(vec![]);
    let tell = |t: &str| told.lock().unwrap().push(t.to_string());
    let server = misan_database::Server::start(&home.path().join("sessions-database"), &tell).unwrap();
    let store = misan_harness::store::Store::in_database(&home.path().join("sessions"), misan_database::Place::own(server.into()));
    assert!(store.unwrap().list(&Default::default()).unwrap().is_empty());
    assert_eq!(*told.lock().unwrap(), ["Setting up the database"]);
    let folder = home.path().to_path_buf();
    drop(home);
    assert!(!folder.exists());
}
