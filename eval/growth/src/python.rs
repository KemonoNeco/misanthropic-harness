//! Runs tests on what an agent wrote. This is the only place where code of a model runs, outside of the harness and its guard,
//! and only if whoever started the program allowed it.

use crate::{at, Res};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

const LONGEST: Duration = Duration::from_secs(30);
/// Imports only from the folder given and from Python itself.
const START: &str = "import sys, unittest; sys.path.insert(0, sys.argv[1]); unittest.main(module=sys.argv[2], argv=['tests'])";

/// Whether this Python runs tests at all. Without that, every task would count as failed. On Windows, `python` can be a program
/// that only opens a shop.
pub async fn works(python: &str) -> Res<()> {
    let folder = tempfile::tempdir().map_err(at("A temporary folder"))?;
    let test = "import unittest\nclass T(unittest.TestCase):\n    def test(self):\n        self.assertTrue(True)\n";
    std::fs::write(folder.path().join("test_works.py"), test).map_err(at("A temporary file"))?;
    match tests(python, folder.path(), "test_works").await? {
        (true, _) => Ok(()),
        (false, said) => Err(format!("{python} can't run a simple test. Name a Python 3 with --python. It said: {}", said.trim())),
    }
}

/// Whether unittest itself says that at least one test ran and all passed. The exit code alone does not tell, since a module can end
/// Python with code 0 before any test.
fn passed(said: &str) -> bool {
    let ran = |l: &str| l.strip_prefix("Ran ").and_then(|r| r.split(' ').next()?.parse::<u32>().ok()).is_some_and(|n| n > 0);
    said.lines().any(ran) && said.lines().any(|l| l == "OK" || l.starts_with("OK ("))
}

/// Whether the tests of this module pass, and what they said. The variables of this program, which can hold keys, are not
/// handed on. That is no sandbox: the code can still read and write files.
pub async fn tests(python: &str, folder: &Path, module: &str) -> Res<(bool, String)> {
    let mut c = tokio::process::Command::new(python);
    c.args(["-I", "-B", "-c", START]).arg(folder).arg(module).current_dir(folder);
    c.env_clear();
    // Windows programs don't start without these.
    c.envs(["PATH", "SystemRoot", "TEMP", "TMP"].iter().filter_map(|n| Some((n, std::env::var_os(n)?))));
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let child = c.spawn().map_err(at(format!("{python} does not start")))?;
    match tokio::time::timeout(LONGEST, child.wait_with_output()).await {
        Ok(Ok(o)) => {
            let said = String::from_utf8_lossy(&o.stderr).into_owned();
            Ok((o.status.success() && passed(&said), said))
        }
        Ok(Err(e)) => Err(format!("{python}: {e}")),
        Err(_) => Ok((false, format!("The tests took longer than {} seconds.", LONGEST.as_secs()))),
    }
}

#[cfg(test)]
mod tests {
    use super::passed;

    #[test]
    fn an_end_without_any_test_does_not_pass() {
        assert!(passed("..\n---\nRan 2 tests in 0.001s\n\nOK\n") && passed("Ran 1 test in 0.0s\r\n\r\nOK (skipped=1)\r\n"));
        assert!(!passed("") && !passed("Ran 0 tests in 0.0s\n\nOK\n") && !passed("Ran 2 tests in 0.0s\n\nFAILED (failures=1)\n"));
    }
}
