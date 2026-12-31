//! The base must not depend on what is built on it: crates in `crates/` never on plugins, the rule check on nothing of
//! this workspace nor the database, and the harness only on these two. This holds for optional, build and test dependencies too.

use serde_json::{json, Value};
use std::path::Path;

/// The dependencies that break this, from what `cargo metadata --no-deps` says.
fn wrong(metadata: &Value) -> Vec<String> {
    let text = |v: &Value| v.as_str().unwrap_or("").replace('\\', "/");
    let root = text(&metadata["workspace_root"]);
    // Such as `plugins/example`. Nothing for what is not from here.
    let place = |path: &Value| text(path).strip_prefix(&root).map(|p| p.trim_start_matches('/').to_string());
    let mut found = vec![];
    for package in metadata["packages"].as_array().unwrap() {
        let from = place(&package["manifest_path"]).unwrap();
        if !from.starts_with("crates/") {
            continue;
        }
        for d in package["dependencies"].as_array().unwrap() {
            let (name, to) = (text(&d["name"]), place(&d["path"]));
            let is_plugin = name.starts_with("misan-plugin-") || to.as_ref().is_some_and(|t| t.starts_with("plugins/"));
            let allowed = match (from.trim_end_matches("/Cargo.toml"), &to) {
                ("crates/apart" | "crates/gate", Some(_)) => false,
                // Its own tests use it with one more feature.
                ("crates/database", Some(t)) => t == "crates/database" || t == "crates/apart",
                ("crates/harness", Some(t)) => t == "crates/gate" || t == "crates/database",
                _ => true,
            };
            if is_plugin || !allowed {
                found.push(format!("{} -> {name}", text(&package["name"])));
            }
        }
    }
    found
}

#[test]
fn the_base_does_not_depend_on_plugins() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.args(["metadata", "--no-deps", "--offline", "--format-version", "1", "--manifest-path"]).arg(manifest);
    let out = cargo.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let metadata: Value = serde_json::from_slice(&out.stdout).unwrap();
    // Else a change of the folders would make this test say nothing.
    let names: Vec<_> = metadata["packages"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert!(["misan-gate", "misan-harness", "misan-plugin-example"].iter().all(|n| names.contains(n)), "{names:?}");
    assert_eq!(wrong(&metadata), Vec::<String>::new(), "the base depends on what is built on it");
}

/// What only plugins should know about.
const NOT_HERE: [&str; 5] = ["SELF.md", "observation", "upkeep", "misan-plugin-growth", "tidy-up"];
/// How a text speaks of the character of an agent. The word alone mostly means a letter.
const NOR_THIS: [&str; 6] =
    ["its character", "agent's character", "character of the agent", "character of an agent", "a character of", "persona "];

#[test]
fn the_base_names_nothing_that_belongs_to_a_plugin() {
    let mut left = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("..")];
    let mut looked = 0;
    while let Some(dir) = left.pop() {
        for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            if path.is_dir() && !path.ends_with("target") {
                left.push(path);
            } else if path.extension().is_some_and(|e| ["rs", "md", "toml", "txt"].iter().any(|x| e == *x)) && !path.ends_with("harness/tests/layers.rs") {
                let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
                let found = NOT_HERE.iter().chain(&NOR_THIS).find(|w| text.contains(&w.to_lowercase()));
                assert!(found.is_none(), "{} names {found:?}", path.display());
                looked += 1;
            }
        }
    }
    assert!(looked > 50, "only {looked} files were looked at");
}

#[test]
fn a_wrong_dependency_is_found() {
    let package = |dir: &str, name: &str, on: &[(&str, Option<&str>)]| {
        let on: Vec<_> = on.iter().map(|(n, p)| json!({"name": n, "path": p})).collect();
        json!({"name": name, "manifest_path": format!("C:\\w\\{dir}\\Cargo.toml"), "dependencies": on})
    };
    let (gate, harness) = (("misan-gate", Some("C:\\w\\crates\\gate")), ("misan-harness", Some("C:\\w\\crates\\harness")));
    let packages = [
        package("crates\\gate", "misan-gate", &[("vstd", None), harness]),
        package("crates\\harness", "misan-harness", &[gate, ("renamed", Some("C:\\w\\plugins\\x")), ("misan-plugin-y", None)]),
        package("crates\\testkit", "misan-testkit", &[harness]),
        package("plugins\\x", "misan-plugin-x", &[harness]),
    ];
    let found = wrong(&json!({"workspace_root": "C:\\w", "packages": packages}));
    assert_eq!(found, ["misan-gate -> misan-harness", "misan-harness -> renamed", "misan-harness -> misan-plugin-y"]);
}
