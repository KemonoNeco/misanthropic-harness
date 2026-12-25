//! Tells whether a command ran tests or a build, and whether they passed. What can't be told gives no signal.

/// What a command checked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check {
    Tests,
    Build,
}

/// The parts of a command that run one after another or feed each other, with the sign after each.
fn parts(command: &str) -> Vec<(String, &'static str)> {
    let (mut all, mut part, mut quote) = (vec![], String::new(), None);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        let sign = match (quote, c) {
            (Some(q), _) => {
                quote = Some(q).filter(|q| *q != c);
                ""
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                ""
            }
            (None, '|') if chars.next_if_eq(&'|').is_some() => "||",
            (None, '&') if chars.next_if_eq(&'&').is_some() => "&&",
            // `2>&1` and `&>` send output elsewhere.
            (None, '&') if part.ends_with('>') || chars.peek() == Some(&'>') => "",
            (None, '|') => "|",
            (None, '&') => "&",
            (None, ';' | '\n') => ";",
            _ => "",
        };
        if sign.is_empty() {
            part.push(c);
        } else {
            all.push((std::mem::take(&mut part), sign));
        }
    }
    all.push((part, ""));
    all.retain(|(p, _)| !p.trim().is_empty());
    all
}

/// What one part of a command checks.
fn checks(part: &str) -> Option<Check> {
    let mut words = part.split_whitespace().map(|w| w.trim_matches(['"', '\'']));
    let is_env =
        |w: &&str| w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_'));
    let first = words.by_ref().find(|w| !is_env(w) && !matches!(*w, "env" | "time" | "npx" | "uv" | "poetry" | "bunx"))?;
    let program = first.rsplit(['/', '\\']).next()?.to_lowercase();
    let program = [".exe", ".cmd", ".bat"].iter().find_map(|e| program.strip_suffix(e)).unwrap_or(&program).to_string();
    let rest: Vec<&str> = words.collect();
    if rest.iter().any(|w| matches!(*w, "--help" | "-h" | "--version" | "--list" | "--collect-only" | "--dry-run")) {
        return None;
    }
    let plain: Vec<&str> = rest.iter().filter(|w| !w.starts_with(['-', '+'])).copied().collect();
    let word = |i: usize| plain.get(i).copied().unwrap_or("");
    let task = |w: &str| {
        let is = |name: &str| w == name || w.starts_with(&format!("{name}:"));
        if is("test") || is("check") {
            Some(Check::Tests)
        } else if is("build") || is("compile") {
            Some(Check::Build)
        } else {
            None
        }
    };
    match program.as_str() {
        "cargo" => match word(0) {
            "test" | "t" | "nextest" if rest.contains(&"--no-run") => Some(Check::Build),
            "test" | "t" | "nextest" => Some(Check::Tests),
            "build" | "b" | "check" | "c" | "clippy" => Some(Check::Build),
            _ => None,
        },
        "npm" | "pnpm" | "yarn" | "bun" if matches!(word(0), "run" | "run-script") => task(word(1)),
        "npm" | "pnpm" | "yarn" | "bun" | "deno" | "mix" | "swift" | "make" | "gmake" | "just" => task(word(0)),
        // Alone, they take a configuration first, which is a build of its own.
        "gradle" | "gradlew" => plain.iter().rev().find_map(|w| if *w == "assemble" { Some(Check::Build) } else { task(w) }),
        "mvn" | "mvnw" => plain.iter().rev().find_map(|w| match *w {
            "test" | "verify" => Some(Check::Tests),
            "compile" | "package" | "install" => Some(Check::Build),
            _ => None,
        }),
        "go" | "dotnet" if word(0) == "test" => Some(Check::Tests),
        "go" | "dotnet" if matches!(word(0), "build" | "vet") => Some(Check::Build),
        "python" | "python3" | "py" if rest.first() == Some(&"-m") && matches!(word(0), "pytest" | "unittest") => {
            Some(Check::Tests)
        }
        "run" if matches!(word(0), "pytest" | "jest" | "vitest") => Some(Check::Tests),
        "pytest" | "jest" | "vitest" | "mocha" | "ctest" | "rspec" | "phpunit" | "tox" => Some(Check::Tests),
        "playwright" if word(0) == "test" => Some(Check::Tests),
        "tsc" => Some(Check::Build),
        "cmake" if rest.contains(&"--build") => Some(Check::Build),
        _ => None,
    }
}

/// What the whole command checks. Tests count before a build.
pub fn check(command: &str) -> Option<Check> {
    let all: Vec<_> = parts(command).iter().filter_map(|(p, _)| checks(p)).collect();
    all.iter().find(|c| **c == Check::Tests).or(all.first()).copied()
}

/// Whether the exit code of the command is that of the check: only a change of folder comes before it, and nothing after.
fn alone(command: &str) -> bool {
    let all = parts(command);
    let Some(((last, _), before)) = all.split_last() else { return false };
    let harmless = |(p, sign): &(String, &str)| {
        *sign != "|" && matches!(p.split_whitespace().next(), Some("cd" | "export" | "set" | "Set-Location"))
    };
    checks(last).is_some() && before.iter().all(harmless)
}

/// Whether a number other than 0 stands before this word, as in `3 failed`.
fn counted(output: &str, word: &str) -> bool {
    output.match_indices(word).any(|(at, _)| {
        let before = output[..at].trim_end();
        let from =
            before.rfind(|c: char| !c.is_ascii_digit()).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
        before[from..].parse::<u64>().is_ok_and(|n| n > 0)
    })
}

/// Whether a command that gets the output of the check would let a failure through.
fn lets_failures_through(filter: &str) -> bool {
    let all = filter.to_lowercase();
    let mut words = all.split_whitespace();
    let program = words.next().and_then(|p| p.rsplit(['/', '\\']).next()).unwrap_or("");
    let has = |is: &dyn Fn(&str) -> bool| words.clone().any(is);
    match program.strip_suffix(".exe").unwrap_or(program) {
        "tail" | "tee" | "cat" | "tee-object" | "out-string" | "out-host" => true,
        "select-object" | "select" => has(&|w| w == "-last") && !has(&|w| w == "-first"),
        "grep" | "egrep" | "rg" | "findstr" | "select-string" | "sls" => {
            // `-v` leaves out what fits, and `-m` stops early.
            let short = |w: &str| w.starts_with('-') && !w.starts_with("--") && w.contains(['v', 'm']);
            let turned = has(&|w| matches!(w, "/v" | "--invert-match" | "-notmatch") || w.starts_with("--max-count") || short(w));
            !turned && (all.contains("fail") || (all.contains("result") && !all.contains("result: ok")))
        }
        _ => false,
    }
}

/// Whether a failure would show in the output, since nothing after the check could have left it out.
fn is_whole(command: &str) -> bool {
    let (all, is) = (parts(command), check(command));
    let Some(at) = all.iter().position(|(p, _)| checks(p) == is) else { return false };
    let fed = all[at..].iter().zip(&all[at + 1..]).take_while(|((_, sign), _)| *sign == "|");
    fed.into_iter().all(|(_, (filter, _))| lets_failures_through(filter))
}

/// What the output itself says.
fn says(output: &str, check: Option<Check>) -> Option<bool> {
    const FAILED: &[&str] = &[
        "test result: FAILED",
        "error: could not compile",
        "error[E",
        "npm ERR!",
        "npm error",
        "FAILED (",
        "--- FAIL",
        "FAIL\t",
        "BUILD FAILED",
        "Build FAILED",
        "BUILD FAILURE",
        "error TS",
        "error: build failed",
        "error: test failed",
        " target failed:",
        " targets failed:",
    ];
    const PASSED: &[&str] = &["test result: ok", "BUILD SUCCESS", "\nOK\n", "\nok  \t"];
    // Before tests run, they are built.
    const BUILT: &[&str] = &["Finished `", "Build succeeded"];
    let has = |all: &[&str]| all.iter().any(|t| output.contains(t));
    if has(FAILED) || counted(output, "failed") {
        Some(false)
    } else if has(PASSED) || (check == Some(Check::Build) && has(BUILT)) || counted(output, "passed") {
        Some(true)
    } else {
        None
    }
}

/// Whether the check passed, or nothing if that can't be told: the program is missing, it was stopped, it still runs, or
/// another part of the command decided on the exit code.
pub fn passed(command: &str, output: &str, error: bool) -> Option<bool> {
    const NOT_RUN: &[&str] =
        &["Exit code 126\n", "Exit code 127\n", "Stopped after ", "Lost track of the command", "The command still runs after "];
    if NOT_RUN.iter().any(|n| output.starts_with(n)) || output.contains("is not recognized as") {
        return None;
    }
    if alone(command) {
        Some(!error)
    } else {
        says(output, check(command)).filter(|passed| !passed || is_whole(command))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_check_are_known() {
        use Check::*;
        for (command, is) in [
            ("cargo test", Some(Tests)),
            ("cd x && cargo +nightly test -p y", Some(Tests)),
            ("RUST_LOG=1 cargo nextest run", Some(Tests)),
            ("cargo test --no-run", Some(Build)),
            ("cargo build --release 2>&1 | tail", Some(Build)),
            ("npm test", Some(Tests)),
            ("npm run test:unit", Some(Tests)),
            ("npm run build", Some(Build)),
            ("npx jest a", Some(Tests)),
            ("python -m pytest -q", Some(Tests)),
            ("./gradlew clean test", Some(Tests)),
            ("go test ./...", Some(Tests)),
            ("dotnet build", Some(Build)),
            ("make check", Some(Tests)),
            ("uv run pytest", Some(Tests)),
            ("cargo fmt", None),
            ("echo 'cargo test'", None),
            ("grep test a", None),
            ("cargo test --help", None),
            ("git commit -m \"x; cargo test\"", None),
            ("npm install", None),
        ] {
            assert_eq!(check(command), is, "{command}");
        }
    }

    #[test]
    fn a_result_counts_only_if_it_is_that_of_the_check() {
        assert_eq!(passed("cargo test", "whatever", false), Some(true));
        assert_eq!(passed("cd a && cargo test", "Exit code 101\n", true), Some(false));
        // The exit code is that of `tail`.
        assert_eq!(passed("cargo test | tail -3", "test result: FAILED. 1 passed; 1 failed", false), Some(false));
        assert_eq!(passed("cargo test | tail -3", "test result: ok. 2 passed; 0 failed", false), Some(true));
        assert_eq!(passed("cargo test | grep x", "nothing", false), None);
        assert_eq!(passed("cargo fmt --check && cargo test", "Exit code 1\nDiff in a.rs", true), None);
        assert_eq!(passed("pytest", "Exit code 127\nbash: pytest: command not found", true), None);
        assert_eq!(passed("cargo test", "Stopped after 1000 ms.\n", true), None);
        assert_eq!(passed("pytest; echo", "== 10 passed, 2 failed ==", false), Some(false));
    }

    #[test]
    fn a_part_of_the_output_is_only_a_pass_if_a_failure_would_be_in_it() {
        let built = "   Compiling x\n    Finished `test` profile in 2s\n     Running unittests src/lib.rs";
        let one = "test result: ok. 3 passed; 0 failed\n     Running b";
        for (command, output, is) in [
            // Cargo has only built the tests then.
            ("cargo test 2>&1 | head -3", built, None),
            ("cargo test 2>&1 | grep -E 'Finished|error'", built, None),
            ("cargo test 2>&1 | tail -3", built, None),
            ("cargo build 2>&1 | tail -3", "    Finished `dev` profile in 2s", Some(true)),
            // What fails can come later, or was left out.
            ("cargo test 2>&1 | head -12", one, None),
            ("cargo test | Select-Object -First 12", one, None),
            ("cargo test | grep ok", one, None),
            ("cargo test | grep -v failed", one, None),
            ("cargo test | grep 'test result'", one, Some(true)),
            ("cargo test | grep -E \"FAILED|passed\" | tail -5", one, Some(true)),
            ("cargo test | tee log | Select-Object -Last 5", one, Some(true)),
            ("cargo test; git status", one, Some(true)),
            ("cargo test 2>&1 | grep error", "error: test failed, to rerun pass `--lib`", Some(false)),
            ("cargo test --no-fail-fast | tail -2", "error: 1 target failed:\n    `--lib`", Some(false)),
            ("cargo test | head -3", "test result: FAILED. 0 passed; 1 failed", Some(false)),
        ] {
            assert_eq!(passed(command, output, false), is, "{command}: {output}");
        }
    }
}
