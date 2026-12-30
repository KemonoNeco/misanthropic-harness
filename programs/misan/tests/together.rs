//! The parts belong together: whatever is built as a plugin has to be of use in a program, and what stands between an agent and the user
//! has to pass on all that can be asked. It lies here since the base must not know its plugins.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Plugins that no program uses, each with the reason. Not for one that is only not built in yet.
const ALONE: &[(&str, &str)] = &[
    ("misan-plugin-example", "shows how a plugin is made"),
    ("misan-plugin-keyed-requests", "is for the programs of others, whose server wants a key in the body of each request"),
    ("misan-plugin-phrase-check", "is for the programs of others, and shows how a plugin holds back text"),
];

/// The crates in `plugins/` that no program is built with, directly or by way of others. What only tests need doesn't count.
fn unused(metadata: &Value) -> BTreeSet<String> {
    let text = |v: &Value| v.as_str().unwrap_or("").replace('\\', "/");
    let root = text(&metadata["workspace_root"]);
    let packages = metadata["packages"].as_array().unwrap();
    let lies_in = |folder: &str| {
        let around = format!("{root}/{folder}/");
        packages.iter().filter(move |p| text(&p["manifest_path"]).starts_with(&around)).map(move |p| text(&p["name"]))
    };
    let mut left: Vec<String> = lies_in("programs").collect();
    let mut used = BTreeSet::new();
    while let Some(name) = left.pop() {
        if used.insert(name.clone()) {
            let of = packages.iter().filter(|p| text(&p["name"]) == name).flat_map(|p| p["dependencies"].as_array().unwrap());
            // One that is renamed has its real name here all the same.
            left.extend(of.filter(|d| d["kind"] != "dev").map(|d| text(&d["name"])));
        }
    }
    lies_in("plugins").filter(|p| !used.contains(p)).collect()
}

#[test]
fn each_plugin_is_of_use_in_a_program() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.args(["metadata", "--no-deps", "--offline", "--format-version", "1", "--manifest-path"]).arg(manifest);
    let out = cargo.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let unused = unused(&serde_json::from_slice(&out.stdout).unwrap());
    let alone: BTreeSet<String> = ALONE.iter().map(|(name, _)| name.to_string()).collect();
    let forgotten: Vec<_> = unused.difference(&alone).collect();
    assert!(forgotten.is_empty(), "no program uses {forgotten:?}. Build them in where the user can use them");
    // Else one that is used, or gone, would stay in the list and hide that it is dropped later.
    let old: Vec<_> = alone.difference(&unused).collect();
    assert!(old.is_empty(), "{old:?} are used by now or gone, so take them out of the list");
}

#[test]
fn a_plugin_that_only_tests_use_is_found() {
    let package = |place: &str, name: &str, on: &[(&str, Value)]| {
        let on: Vec<_> = on.iter().map(|(name, kind)| json!({"name": name, "kind": kind})).collect();
        json!({"name": name, "manifest_path": format!("C:\\w\\{place}\\{name}\\Cargo.toml"), "dependencies": on})
    };
    let (built, dev) = (Value::Null, json!("dev"));
    let packages = [
        package("programs", "p", &[("a", built.clone()), ("c", dev.clone())]),
        package("plugins", "a", &[("b", built.clone())]),
        package("plugins", "b", &[]),
        package("plugins", "c", &[("d", built)]),
        package("plugins", "d", &[]),
        package("crates", "e", &[]),
    ];
    assert_eq!(unused(&json!({"workspace_root": "C:\\w", "packages": packages})), ["c", "d"].map(String::from).into());
}

/// The ways of [`Approver`](misan_harness::guard::Approver) that a program can leave out. Then a question gets no answer.
fn may_be_left_out(source: &str) -> Vec<String> {
    let body = source.find("pub trait Approver").and_then(|at| body(source, at)).expect("the trait");
    let ways = body.split("\n    fn ").skip(1).filter(|way| way.split_once('\n').is_some_and(|(head, _)| head.ends_with('{')));
    ways.map(|way| way.split(['<', '(']).next().unwrap().to_string()).collect()
}

/// What stands from here to the end of the item that begins in this line.
fn body(source: &str, at: usize) -> Option<&str> {
    let line = source[..at].rfind('\n').map_or(0, |n| n + 1);
    let indent: String = source[line..].chars().take_while(|c| *c == ' ').collect();
    let end = source[at..].find(&format!("\n{indent}}}"))?;
    Some(&source[at..at + end])
}

/// Each `Approver` in this source that passes a question on, but not all of these.
fn drops(source: &str, ways: &[String]) -> Vec<String> {
    let mut found = vec![];
    for (at, _) in source.match_indices("Approver for ") {
        let Some(body) = body(source, at) else { continue };
        let name = body["Approver for ".len()..].split([' ', '<']).next().unwrap_or_default();
        for way in ways.iter().filter(|way| body.contains(".ask(") && !body.contains(&format!("fn {way}"))) {
            found.push(format!("{name} drops `{way}`"));
        }
    }
    found
}

#[test]
fn whoever_stands_before_the_user_passes_on_all_that_is_asked() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let ways = may_be_left_out(&std::fs::read_to_string(root.join("crates/harness/src/guard.rs")).unwrap());
    assert!(["choose", "secret"].iter().all(|w| ways.iter().any(|way| way == w)), "{ways:?}");
    let mut left: Vec<PathBuf> = ["crates", "plugins", "programs"].map(|f| root.join(f)).into();
    let (mut looked, mut found) = (0, vec![]);
    while let Some(folder) = left.pop() {
        for path in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
            if path.is_dir() {
                // Those of tests leave out what the test isn't about.
                left.extend(Some(path).filter(|p| !p.ends_with("tests") && !p.ends_with("target")));
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tests.rs") {
                let source = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                let source = source.split("\n#[cfg(test)]").next().unwrap_or_default();
                looked += source.matches("Approver for ").count();
                found.extend(drops(source, &ways).into_iter().map(|d| format!("{}: {d}", path.display())));
            }
        }
    }
    assert!(looked > 10, "only {looked} were looked at");
    assert!(found.is_empty(), "{found:#?}");
}

/// N55 with N64. Containers of one user share one place, which only `Containers::find` knows. With a second one, workers and a security test
/// would not know of each other and could work in one folder at once.
#[test]
fn no_program_builds_a_second_place_for_containers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut left: Vec<PathBuf> = ["plugins", "programs"].map(|f| root.join(f)).into();
    let (mut looked, mut found) = (0, vec![]);
    while let Some(folder) = left.pop() {
        for path in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
            if path.is_dir() {
                left.extend(Some(path).filter(|p| !["tests", "target", "containers"].iter().any(|n| p.ends_with(n))));
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tests.rs") {
                looked += 1;
                let source = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                let source = source.split("\n#[cfg(test)]").next().unwrap_or_default();
                found.extend(["Containers::find_in", "Containers::find_by"].into_iter().filter(|w| source.contains(w)).map(|w| format!("{}: {w}", path.display())));
            }
        }
    }
    assert!(looked > 50 && root.join("plugins/containers/src/lib.rs").exists(), "only {looked} were looked at");
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn an_approver_that_drops_a_question_is_found() {
    let ways = ["choose".to_string(), "secret".into()];
    let source = "impl Approver for Mid {\n    fn ask() {\n        self.to.ask(q)\n    }\n    fn choose() {}\n}\nimpl Approver for End {\n    fn ask() {}\n}\n";
    assert_eq!(drops(source, &ways), ["Mid drops `secret`"]);
}
