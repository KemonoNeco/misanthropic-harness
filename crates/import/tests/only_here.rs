//! SQLite stays only for what earlier versions saved.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Who still uses SQLite besides the import, until all programs are off it. Whoever takes it out of one of them takes the name
/// out here too, and nothing may be added.
const STILL: [&str; 2] = ["misan-assistant", "misan-harness"];

fn at(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path)
}

fn metadata(manifest: &str) -> Value {
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.args(["metadata", "--offline", "--format-version", "1", "--no-deps", "--manifest-path"]).arg(at(manifest));
    let out = cargo.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn is_sqlite(name: &str) -> bool {
    name.contains("sqlite")
}

/// The packages that name SQLite themselves, for whatever they need it.
fn direct(metadata: &Value) -> Vec<String> {
    let uses = |p: &&Value| p["dependencies"].as_array().unwrap().iter().any(|d| is_sqlite(d["name"].as_str().unwrap()));
    let all = metadata["packages"].as_array().unwrap().iter();
    all.filter(uses).map(|p| p["name"].as_str().unwrap().to_string()).filter(|n| !is_sqlite(n)).collect()
}

/// Whether this package gets to SQLite in some way, be it only in its tests, on another system or with a feature. This reads the
/// lock file, since `cargo metadata` wants the crates of all systems on this disk. What has two versions there counts as one.
fn reaches(lock: &str, from: &str) -> bool {
    let of = |part: &str| {
        let quoted = |line: &str| line.split('"').nth(1).unwrap_or("").split(' ').next().unwrap_or("").to_string();
        let name = part.lines().find(|l| l.starts_with("name = ")).map(quoted).unwrap_or_default();
        (name, part.lines().filter(|l| l.starts_with(" \"")).map(quoted).collect::<Vec<_>>())
    };
    let mut all = BTreeMap::<String, Vec<String>>::new();
    for (name, needs) in lock.split("[[package]]").skip(1).map(of) {
        all.entry(name).or_default().extend(needs);
    }
    assert!(all.contains_key(from), "{from}");
    let (mut left, mut seen) = (vec![from.to_string()], BTreeSet::new());
    while let Some(name) = left.pop() {
        if is_sqlite(&name) {
            return true;
        }
        if seen.insert(name.clone()) {
            left.extend(all[&name].iter().cloned());
        }
    }
    false
}

#[test]
fn only_the_import_uses_sqlite() {
    // One is a workspace of its own. It and the programs are missing where the base is tested alone.
    let all: Vec<_> = ["Cargo.toml", "eval/growth/Cargo.toml"].iter().filter(|m| at(m).is_file()).map(|m| metadata(m)).collect();
    let is_here = |name: &&str| all.iter().flat_map(|m| m["packages"].as_array().unwrap()).any(|p| p["name"] == **name);
    let mut users: Vec<_> = all.iter().flat_map(direct).collect();
    users.sort();
    let mut allowed: Vec<_> = STILL.into_iter().chain(["misan-import"]).filter(is_here).collect();
    allowed.sort();
    assert_eq!(users, allowed, "if one is less, take it off the list here");
    let lock = std::fs::read_to_string(at("Cargo.lock")).unwrap();
    assert!(reaches(&lock, "misan-import"), "else this test sees nothing");
    assert_eq!(reaches(&lock, "misan-harness"), STILL.contains(&"misan-harness"));
    assert!(!reaches(&lock, "misan-database") && !reaches(&lock, "misan-gate"));
}
