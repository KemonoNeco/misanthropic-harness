//! What the plan promises has to be there for the user, and not only in a plugin: a way to it in a program, a test that shows it, and a word in
//! the README. These look at the source, since no run tells what nobody calls. It lies here since the base must not know its plugins.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// All source below these folders, with its tests if `tests` says so.
fn source(folders: &[&str], tests: bool) -> String {
    let (mut left, mut all): (Vec<_>, _) = (folders.iter().map(|f| root().join(f)).collect(), String::new());
    while let Some(path) = left.pop() {
        if path.is_dir() {
            if !path.ends_with("target") && (tests || !path.ends_with("tests")) {
                left.extend(std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()));
            }
        } else if path.extension().is_some_and(|e| e == "rs") && (tests || !path.ends_with("tests.rs")) {
            let text = read(&path);
            all += if tests { &text } else { text.split("\n#[cfg(test)]").next().unwrap_or_default() };
        }
    }
    all
}

/// What a plugin offers the user, by what a program has to write to offer it, any of these. The commands of `/goal` belong to both programs.
const OFFERED: &[(&str, &[&str])] = &[
    ("pause one worker of a goal", &[".pause_worker("]),
    ("stop one worker of a goal", &[".stop_worker("]),
    ("let a held worker go on", &[".resume_worker("]),
    ("see the workers of a goal", &[".workers()"]),
    ("work on a goal with one agent alone", &[".mode("]),
    ("let a goal rest on what other plugins recorded", &[".brings("]),
    ("let a model suggest what a goal needs", &["Order::Suggest(wanted) =>"]),
    ("say what may be tested for weaknesses", &["Targets::of_user()"]),
    ("have git-ai note which model wrote a file", &["GitAi"]),
];

/// What the user can choose for who works on a goal, by the field that has to be filled where a crew is put together.
const CREW: &[(&str, &str)] = &[
    ("choose a manager who looks at each result", "manager"),
    ("choose who judges a goal", "judge"),
    ("choose how many work at once", "at_once"),
    ("choose who takes over when a model can't be asked", "then"),
    ("let workers run in containers", "inside"),
];

/// Whether this source fills the field, written out, by a value with the same name, or later on.
fn fills(code: &str, field: &str) -> bool {
    let is_whole = |i: usize| !code[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_');
    let is_filled = |rest: &str| rest.starts_with([',', ':']) && !rest.starts_with("::") || rest.starts_with(" }") || rest.starts_with(" = ");
    code.match_indices(field).any(|(i, _)| is_whole(i) && is_filled(&code[i + field.len()..]))
}

#[test]
fn all_that_is_meant_for_the_user_can_be_reached_from_a_program() {
    let code = source(&["programs", "plugins/goals/src/desk.rs"], false);
    assert!(code.len() > 100_000, "the source was not found");
    // Words in a remark offer nothing.
    let said = |code: &str| code.lines().filter(|l| !l.trim_start().starts_with("//")).flat_map(|l| [l, "\n"]).collect::<String>();
    let code = said(&code);
    let mut missing: Vec<_> = OFFERED.iter().filter(|(_, ways)| !ways.iter().any(|w| code.contains(w))).map(|(what, _)| what).collect();
    // Both programs leave that to one plugin, which reads it from a file of the user.
    for program in ["programs/misan/src/goals.rs", "programs/assistant/src/goals.rs"] {
        assert!(said(&source(&[program], false)).contains("Rooms::new("), "{program} asks nobody who works on a goal");
    }
    let crews = said(&source(&["plugins/crew/src"], false));
    missing.extend(CREW.iter().filter(|(_, field)| !fills(&crews, field)).map(|(what, _)| what));
    assert!(missing.is_empty(), "the user can't: {missing:#?}");
}

/// The entries of the plan that is being built.
fn entries() -> impl Iterator<Item = u32> {
    [10, 14, 17].into_iter().chain(43..=65)
}

/// The numbers of the entries that a line is about, such as `| N57, N58: workers |` and `| N65a: the database |`.
fn about(line: &str) -> BTreeSet<u32> {
    let head = line.trim_start_matches(['|', ' ']).split('|').next().unwrap_or_default();
    let head = head.split(':').next().unwrap_or_default();
    let number = |w: &str| w.strip_prefix('N').map(|n| n.trim_end_matches(|c: char| !c.is_ascii_digit())).and_then(|n| n.parse().ok());
    head.split([',', ' ']).filter_map(number).collect()
}

/// The names in the last column, which are tests.
fn tests_of(line: &str) -> Vec<&str> {
    let last = line.trim_end().trim_end_matches('|').rsplit('|').next().unwrap_or_default();
    let is_name = |w: &&str| w.contains('_') && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    last.split('`').skip(1).step_by(2).filter(is_name).collect()
}

#[test]
fn a_field_counts_only_where_it_is_filled() {
    for code in ["Crew { manager: true }", "Crew { manager, ..c }", "Crew { a, manager }", "crew.manager = said;"] {
        assert!(fills(code, "manager"), "{code}");
    }
    for code in ["let is_manager = 1;", "manager::new()", "the manager looks", "if crew.manager == x"] {
        assert!(!fills(code, "manager"), "{code}");
    }
}

#[test]
fn a_line_says_what_it_is_about_and_which_tests_show_it() {
    let line = "| N57, N58: workers of a goal | A yes covers `them` | `a_yes_holds`, `no_other`, `crates/gate` |";
    assert_eq!((about(line), tests_of(line)), ([57, 58].into(), vec!["a_yes_holds", "no_other"]));
    assert_eq!(about("| N65a: the database | N12 | x |"), [65].into());
    assert!(about("| Rule 3 | N12 | x |").is_empty());
}

#[test]
fn each_entry_of_the_plan_has_a_line_with_a_test_that_is_there() {
    let coverage = read(&root().join("spec/COVERAGE.md"));
    let code = source(&["crates", "plugins", "programs"], true);
    let there: BTreeSet<&str> = code.split("fn ").skip(1).filter_map(|t| t.split(['(', '<']).next()).collect();
    let (mut shown, mut gone) = (BTreeSet::new(), vec![]);
    for line in coverage.lines().filter(|l| l.starts_with("| N")) {
        let tests = tests_of(line);
        gone.extend(tests.iter().filter(|t| !there.contains(**t)).map(|t| t.to_string()));
        if tests.iter().any(|t| there.contains(t)) {
            shown.extend(about(line));
        }
    }
    let missing: Vec<_> = entries().filter(|n| !shown.contains(n)).map(|n| format!("N{n}")).collect();
    assert!(missing.is_empty() && gone.is_empty(), "spec/COVERAGE.md has no line with a test for {missing:?}, and names tests that are not there: {gone:?}");
}

#[test]
fn the_readme_names_each_command_of_the_window() {
    let code = source(&["crates/tui/src", "programs/misan/src", "programs/assistant/src"], false);
    let given = code.split("Command::new(").skip(1).chain(code.split("\n    command(").skip(1)).filter_map(|t| t.split([',', ')']).next());
    // By its name, or by that of a value which holds it.
    let value = |name: &str| code.split_once(&format!("const {name}: &str = \"")).and_then(|(_, t)| t.split('"').next());
    let names: BTreeSet<&str> = given.filter_map(|n| n.trim().strip_prefix('"').and_then(|n| n.strip_suffix('"')).or_else(|| value(n.trim()))).collect();
    assert!(["quit", "goal", "tools"].iter().all(|n| names.contains(n)), "{names:?}");
    let readme = read(&root().join("README.md"));
    let is_named = |n: &str| readme.match_indices(&format!("/{n}")).any(|(i, m)| !readme[i + m.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '/'));
    let missing: Vec<_> = names.into_iter().filter(|n| !is_named(n)).collect();
    assert!(missing.is_empty(), "the README says nothing of {missing:?}");
}
