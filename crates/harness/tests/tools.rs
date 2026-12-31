mod common;
use common::*;
use misan_harness::guard::Answer;
use serde_json::json;

#[tokio::test]
async fn read_numbers_the_lines_and_can_start_partway() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "one\ntwo\nthree\n");
    assert_eq!(r.read("a.txt").await.text, "1\tone\n2\ttwo\n3\tthree\n");
    let out = r.call("Read", json!({"file_path": p, "offset": 2, "limit": 1})).await.unwrap();
    assert!(out.text.starts_with("2\ttwo\n"));
    assert!(out.text.contains("offset 3"), "says where to go on: {}", out.text);
}

#[tokio::test]
async fn read_says_plainly_what_went_wrong() {
    let mut r = Rig::new();
    let out = r.read("none.txt").await;
    assert!(out.error && out.text.contains("does not exist"), "{}", out.text);
    std::fs::write(r.root.join("b.bin"), [0u8, 159, 146, 150]).unwrap();
    let out = r.read("b.bin").await;
    assert!(out.error && out.text.contains("not text"), "{}", out.text);
    r.put("empty.txt", "");
    let out = r.read("empty.txt").await;
    assert!(!out.error && out.text.contains("empty"));
}

/// An old file can have a letter in another encoding. It is read to its end, and nothing changes it without a word.
#[tokio::test]
async fn a_text_with_a_damaged_letter_is_read_but_not_edited() {
    let mut r = Rig::new();
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend("one\r\n".encode_utf16().chain([0xd800]).chain("two\r\n".encode_utf16()).flat_map(u16::to_le_bytes));
    for (name, bytes) in [("old.cs", &b"// Entw\xfcrfe\nclass A {}\n"[..]), ("wide.cs", &utf16)] {
        std::fs::write(r.root.join(name), bytes).unwrap();
        let out = r.read(name).await;
        assert!(!out.error && out.text.starts_with("[1 letter of this file is damaged") && out.text.contains("\n1\t"), "{}", out.text);
        assert!(out.text.lines().nth(2).unwrap().starts_with("2\t") && out.text.contains('\u{fffd}'), "{}", out.text);
        let edit = json!({"file_path": r.root.join(name), "old_string": "class", "new_string": "struct"});
        let out = r.call("Edit", edit).await.unwrap();
        assert!(out.error && out.text.contains("would be lost"), "{}", out.text);
        assert_eq!(std::fs::read(r.root.join(name)).unwrap(), bytes);
    }
    // One in which nearly nothing can be read is no text.
    std::fs::write(r.root.join("all.txt"), [0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2, b'\n']).unwrap();
    assert!(r.read("all.txt").await.text.contains("not text"));
}

#[tokio::test]
async fn a_long_file_is_cut_with_a_way_to_go_on() {
    let mut r = Rig::new();
    r.put("long.txt", &"some words on a line\n".repeat(5000));
    let out = r.read("long.txt").await;
    assert!(out.text.lines().count() <= 2001);
    assert!(out.text.contains("offset 2001"));
}

#[tokio::test]
async fn edit_replaces_one_match_and_keeps_line_endings() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "x = 1\r\ny = 2\r\n");
    r.read("a.txt").await;
    let out = r
        .call("Edit", json!({"file_path": p, "old_string": "x = 1\ny", "new_string": "x = 5\nz"}))
        .await
        .unwrap();
    assert!(!out.error, "{}", out.text);
    assert_eq!(r.text("a.txt"), "x = 5\r\nz = 2\r\n");
}

#[tokio::test]
async fn edit_leaves_the_file_alone_when_the_match_is_missing_or_not_unique() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "a a\n");
    r.read("a.txt").await;
    let out = r.call("Edit", json!({"file_path": p, "old_string": "q", "new_string": "b"})).await.unwrap();
    assert!(out.error && out.text.contains("not found"));
    let out = r.call("Edit", json!({"file_path": p, "old_string": "a", "new_string": "b"})).await.unwrap();
    assert!(out.error && out.text.contains("2 matches"));
    assert_eq!(r.text("a.txt"), "a a\n");
    let all = json!({"file_path": p, "old_string": "a", "new_string": "b", "replace_all": true});
    assert!(!r.call("Edit", all).await.unwrap().error);
    assert_eq!(r.text("a.txt"), "b b\n");
}

#[tokio::test]
async fn write_makes_the_file_and_its_folders() {
    let mut r = Rig::new();
    let p = r.path("new/deep/a.txt");
    let out = r.call("Write", json!({"file_path": p, "content": "hi"})).await.unwrap();
    assert!(!out.error, "{}", out.text);
    assert_eq!(r.text("new/deep/a.txt"), "hi");
    assert_eq!(std::fs::read_dir(r.root.join("new/deep")).unwrap().count(), 1, "no leftovers");
}

#[tokio::test]
async fn glob_lists_newest_last_and_respects_gitignore() {
    let mut r = Rig::new();
    std::fs::create_dir(r.root.join(".git")).unwrap();
    r.put(".gitignore", "skip/\n");
    r.put("skip/a.rs", "");
    r.put("src/a.rs", "");
    r.put("src/b.txt", "");
    r.put("z.rs", "");
    changed(&r, "z.rs", 1000);
    changed(&r, "src/a.rs", 2000);
    let out = r.call("Glob", json!({"pattern": "**/*.rs"})).await.unwrap();
    assert_eq!(out.text, "z.rs\nsrc/a.rs\n", "the newest comes last");
    let out = r.call("Glob", json!({"pattern": "*.zip"})).await.unwrap();
    assert!(out.text.contains("No files"));
}

/// Sets when a file was changed, in seconds after 1970.
fn changed(r: &Rig, name: &str, secs: u64) {
    let file = std::fs::File::options().write(true).open(r.root.join(name)).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
}

#[tokio::test]
async fn glob_keeps_the_newest_hundred() {
    let mut r = Rig::new();
    for i in 0..103 {
        r.put(&format!("f{i:03}"), "");
        changed(&r, &format!("f{i:03}"), 5000 - i);
    }
    let out = r.call("Glob", json!({"pattern": "f*"})).await.unwrap().text;
    let lines: Vec<_> = out.lines().collect();
    assert_eq!((lines.len(), lines[0], lines[99]), (101, "f099", "f000"), "{out}");
    assert!(lines[100].contains("3 older files left out"), "{out}");
}

async fn search(r: &mut Rig, tool: &str, input: serde_json::Value) -> misan_harness::tools::Output {
    r.call(tool, input).await.unwrap()
}

#[tokio::test]
async fn searches_name_files_as_read_takes_them() {
    let mut r = Rig::new();
    r.put("a.rs", "root\n");
    r.put("src/a.rs", "inner\n");
    assert_eq!(search(&mut r, "Glob", json!({"pattern": "*.rs", "path": "src"})).await.text, "src/a.rs\n");
    assert_eq!(search(&mut r, "Grep", json!({"pattern": "inner", "path": "src"})).await.text, "src/a.rs\n");
    // Outside the project the whole path is needed.
    let far = outside(&r.root, "far");
    std::fs::create_dir(&far).unwrap();
    std::fs::write(std::path::Path::new(&far).join("b.rs"), "inner\n").unwrap();
    for tool in [("Glob", "*.rs"), ("Grep", "inner")] {
        let out = search(&mut r, tool.0, json!({"pattern": tool.1, "path": far})).await.text;
        assert!(out.trim().ends_with("far/b.rs") && std::path::Path::new(out.trim()).is_absolute(), "{out}");
    }
}

#[tokio::test]
async fn searches_say_when_the_path_is_not_there() {
    let mut r = Rig::new();
    for tool in ["Glob", "Grep"] {
        let out = search(&mut r, tool, json!({"pattern": "x", "path": "nope"})).await;
        assert!(out.error && out.text.contains("does not exist"), "{tool}: {}", out.text);
    }
}

#[tokio::test]
async fn patterns_may_start_with_a_dot_or_be_full_paths() {
    let mut r = Rig::new();
    r.put("src/a.rs", "x\n");
    r.put("src/deep/b.rs", "x\n");
    let full = format!("{}/src/*.rs", r.root.to_str().unwrap());
    for pattern in ["./src/*.rs", &full] {
        assert_eq!(search(&mut r, "Glob", json!({"pattern": pattern})).await.text, "src/a.rs\n", "{pattern}");
        let g = json!({"pattern": "x", "glob": pattern});
        assert_eq!(search(&mut r, "Grep", g).await.text, "src/a.rs\n", "{pattern}");
    }
    assert_eq!(search(&mut r, "Glob", json!({"pattern": full, "path": "src"})).await.text, "src/a.rs\n");
    let away = format!("{}/*.rs", outside(&r.root, "elsewhere").replace('\\', "/"));
    let out = search(&mut r, "Glob", json!({"pattern": away})).await;
    assert!(out.error && out.text.contains("path"), "{}", out.text);
}

#[tokio::test]
async fn searches_tell_that_ignored_files_are_left_out() {
    let mut r = Rig::new();
    std::fs::create_dir(r.root.join(".git")).unwrap();
    r.put(".gitignore", "out/\n*.log\n");
    r.put("out/a.js", "x");
    r.put("b.log", "x");
    for tool in misan_harness::tools::base() {
        if matches!(tool.spec().name.as_str(), "Glob" | "Grep") {
            assert!(tool.spec().description.contains("git ignores"), "{}", tool.spec().description);
        }
    }
    assert_eq!(search(&mut r, "Glob", json!({"pattern": "*.js"})).await.text, "No files found.");
    assert_eq!(search(&mut r, "Glob", json!({"pattern": "*.js", "path": "out"})).await.text, "out/a.js\n");
    assert_eq!(search(&mut r, "Grep", json!({"pattern": "x", "path": "b.log"})).await.text, "b.log\n");
}

#[tokio::test]
async fn grep_knows_windows_line_ends() {
    let mut r = Rig::new();
    r.put("a.rs", "fn one();\r\nfn two();\r\n");
    let c = json!({"pattern": "^fn two\\(\\);$", "output_mode": "content"});
    assert_eq!(search(&mut r, "Grep", c).await.text, "a.rs:2:fn two();\n");
    for pattern in ["one\\(\\);\\r?\\nfn", "one\nfn"] {
        let out = search(&mut r, "Grep", json!({ "pattern": pattern })).await;
        assert!(out.error && out.text.contains("multiline"), "{}", out.text);
    }
    let over = json!({"pattern": "one\\(\\);\\r?\\nfn", "multiline": true});
    assert_eq!(search(&mut r, "Grep", over).await.text, "a.rs\n");
}

#[tokio::test]
async fn grep_shows_the_match_in_a_cut_line() {
    let mut r = Rig::new();
    r.put("a.txt", &format!("{}needle{}\nneedle{}\n", "x".repeat(900), "y".repeat(900), "z".repeat(900)));
    let out = search(&mut r, "Grep", json!({"pattern": "needle", "output_mode": "content"})).await.text;
    let lines: Vec<_> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(lines.iter().all(|l| l.contains("needle") && l.ends_with(" [line cut]") && l.len() < 600), "{out}");
}

#[tokio::test]
async fn one_large_match_stays_within_the_limit() {
    let mut r = Rig::new();
    r.put("big.txt", &format!("start\n{}here\n", "some words here\n".repeat(20_000)));
    let c = json!({"pattern": "start.*here", "multiline": true, "output_mode": "content", "head_limit": 1});
    let out = search(&mut r, "Grep", c).await.text;
    assert!(out.len() < 31_000 && out.contains("limit"), "{} bytes", out.len());
}

#[tokio::test]
async fn grep_says_how_many_files_it_could_not_search() {
    let mut r = Rig::new();
    r.put("a.txt", "needle\n");
    // One line that is larger than what a search may hold in memory.
    r.put("b.txt", &"x".repeat(70 * 1024 * 1024));
    for multiline in [false, true] {
        let c = json!({"pattern": "needle\\s*", "multiline": multiline});
        let out = search(&mut r, "Grep", c).await.text;
        assert!(out.starts_with("a.txt\n") && out.contains("1 file could not be searched"), "{out}");
    }
}

#[tokio::test]
async fn grep_takes_what_claude_codes_models_send() {
    let mut r = Rig::new();
    r.put("a.rs", "1\n2\nhit\n4\n5\n");
    r.put("b.py", "hit\n");
    let c = json!({"pattern": "hit", "type": "rust", "output_mode": "content", "-n": true, "-B": 1, "-A": 2});
    assert_eq!(search(&mut r, "Grep", c).await.text, "a.rs-2-2\na.rs:3:hit\na.rs-4-4\na.rs-5-5\n");
    let c = json!({"pattern": "hit", "glob": "*.rs", "output_mode": "content", "-C": 1});
    assert_eq!(search(&mut r, "Grep", c).await.text, "a.rs-2-2\na.rs:3:hit\na.rs-4-4\n");
    r.put("many.txt", "m1\nm2\nm3\nm4\n");
    let c = json!({"pattern": "m", "path": "many.txt", "output_mode": "content", "offset": 1, "head_limit": 2});
    let out = search(&mut r, "Grep", c).await.text;
    assert!(out.starts_with("many.txt:2:m2\nmany.txt:3:m3\n[") && !out.contains("m4"), "{out}");
    let out = search(&mut r, "Grep", json!({"pattern": "hit", "offset": 5})).await.text;
    assert!(out.contains("offset 5"), "{out}");
    let e = r.call("Grep", json!({"pattern": "hit", "type": "nope"})).await.unwrap_err();
    assert!(e.message.contains("nope"), "{}", e.message);
}

#[tokio::test]
async fn utf16_files_are_read_and_stay_utf16() {
    let wide = |s: &str, big: bool| -> Vec<u8> {
        std::iter::once(0xfeff_u16)
            .chain(s.encode_utf16())
            .flat_map(|u| if big { u.to_be_bytes() } else { u.to_le_bytes() })
            .collect()
    };
    for big in [false, true] {
        let mut r = Rig::new();
        let p = r.path("a.txt");
        std::fs::write(&p, wide("one é日\r\ntwo\r\n", big)).unwrap();
        assert_eq!(r.read("a.txt").await.text, "1\tone é日\n2\ttwo\n");
        let out = r.call("Edit", json!({"file_path": p, "old_string": "two", "new_string": "2"})).await.unwrap();
        assert!(!out.error, "{}", out.text);
        assert_eq!(std::fs::read(&p).unwrap(), wide("one é日\r\n2\r\n", big));
        let out = r.call("Write", json!({"file_path": p, "content": "new"})).await.unwrap();
        assert!(!out.error, "{}", out.text);
        assert_eq!(std::fs::read(&p).unwrap(), wide("new", big));
    }
}

#[tokio::test]
async fn a_file_that_cannot_be_shown_says_how_to_replace_it() {
    let mut r = Rig::new();
    std::fs::write(r.root.join("b.bin"), [0u8, 159, 146, 150]).unwrap();
    std::fs::write(r.root.join("c.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::File::create(r.root.join("d.txt")).unwrap().set_len(65 * 1024 * 1024).unwrap();
    for name in ["b.bin", "c.png", "d.txt"] {
        let out = r.read(name).await;
        assert!(out.error && out.text.contains("remove it"), "{name}: {}", out.text);
    }
}

#[tokio::test]
async fn overlapping_matches_and_changes_of_line_ends_only_are_refused() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "}\r\n}\r\n}\r\n");
    r.read("a.txt").await;
    let out = r.call("Edit", json!({"file_path": p, "old_string": "}\n}", "new_string": "x"})).await.unwrap();
    assert!(out.error && out.text.contains("more than one"), "{}", out.text);
    let c = json!({"file_path": p, "old_string": "}\r\n}\r\n}", "new_string": "}\n}\n}"});
    let out = r.call("Edit", c).await.unwrap();
    assert!(out.error && out.text.contains("line ends"), "{}", out.text);
    assert_eq!(r.text("a.txt"), "}\r\n}\r\n}\r\n");
}

#[cfg(windows)]
#[tokio::test]
async fn saving_keeps_the_access_rights_of_a_file() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "a longer old text\n");
    let icacls = |more: &[&str]| {
        let out = std::process::Command::new("icacls").arg(&p).args(more).output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Guests may not read it.
    icacls(&["/deny", "*S-1-5-32-546:(R)"]);
    let before = icacls(&[]);
    assert!(before.contains("(DENY)"), "{before}");
    r.read("a.txt").await;
    for content in ["new", "a new text that is much longer than the old one was\n"] {
        let out = r.call("Write", json!({"file_path": p, "content": content})).await.unwrap();
        assert!(!out.error, "{}", out.text);
        assert_eq!(r.text("a.txt"), content);
        assert_eq!(icacls(&[]), before);
    }
    assert_eq!(std::fs::read_dir(&r.root).unwrap().count(), 1, "no leftovers");
}

#[cfg(unix)]
#[tokio::test]
async fn saving_keeps_the_mode_of_a_file() {
    use std::os::unix::fs::PermissionsExt;
    let mut r = Rig::new();
    let p = r.put("a.txt", "old");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    r.read("a.txt").await;
    assert!(!r.call("Write", json!({"file_path": p, "content": "new"})).await.unwrap().error);
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn grep_finds_files_lines_and_counts() {
    let mut r = Rig::new();
    r.put("a.rs", "fn one() {}\nfn two() {}\n");
    r.put("b.txt", "fn three\n");
    let out = r.call("Grep", json!({"pattern": "fn \\w+"})).await.unwrap();
    let mut files: Vec<_> = out.text.lines().collect();
    files.sort();
    assert_eq!(files, ["a.rs", "b.txt"]);
    let lines = json!({"pattern": "TWO", "-i": true, "output_mode": "content", "glob": "*.rs"});
    assert_eq!(r.call("Grep", lines).await.unwrap().text, "a.rs:2:fn two() {}\n");
    let count = json!({"pattern": "fn", "output_mode": "count", "glob": "*.rs"});
    assert_eq!(r.call("Grep", count).await.unwrap().text, "a.rs:2\n");
    let out = r.call("Grep", json!({"pattern": "("})).await.unwrap();
    assert!(out.error && out.text.contains("pattern"));
}

#[tokio::test]
async fn grep_shows_context_and_stops_at_the_limit() {
    let mut r = Rig::new();
    r.put("a.txt", "a\nhit\nb\n");
    let c = json!({"pattern": "hit", "output_mode": "content", "context": 1});
    assert_eq!(r.call("Grep", c).await.unwrap().text, "a.txt-1-a\na.txt:2:hit\na.txt-3-b\n");
    r.put("many.txt", &"hit\n".repeat(50));
    let c = json!({"pattern": "hit", "output_mode": "content", "glob": "many.txt", "head_limit": 3});
    let out = r.call("Grep", c).await.unwrap();
    assert_eq!(out.text.matches("many.txt:").count(), 3);
    assert!(out.text.contains("limit"), "{}", out.text);
}

async fn shell(r: &mut Rig, tool: &str, command: &str) -> misan_harness::tools::Output {
    r.user.will(Answer::Yes);
    r.call(tool, json!({ "command": command })).await.unwrap()
}

#[tokio::test]
async fn shells_run_in_the_project_and_report_the_exit_code() {
    let mut r = Rig::new();
    r.put("here.txt", "x");
    let all = [("Bash", "ls", "echo no >&2; exit 3"), ("PowerShell", "ls -Name", "exit 3")];
    for (tool, list, fail) in all.into_iter().filter(|(tool, ..)| cfg!(windows) || *tool == "Bash") {
        let out = shell(&mut r, tool, list).await;
        assert!(!out.error && out.text.contains("here.txt"), "{tool}: {}", out.text);
        let out = shell(&mut r, tool, fail).await;
        assert!(out.error && out.text.contains("Exit code 3"), "{tool}: {}", out.text);
    }
}

#[tokio::test]
async fn shells_keep_quotes_and_other_alphabets() {
    let mut r = Rig::new();
    assert_eq!(shell(&mut r, "Bash", "printf '%s' \"a 'b' \\\"c\\\" é日\"").await.text, "a 'b' \"c\" é日");
    if cfg!(windows) {
        assert_eq!(shell(&mut r, "PowerShell", "Write-Output \"a 'b' é日\"").await.text.trim(), "a 'b' é日");
    }
}

#[tokio::test]
async fn a_command_that_runs_too_long_is_stopped_with_everything_it_started() {
    let mut r = Rig::new();
    r.user.will(Answer::Yes);
    let t = std::time::Instant::now();
    // The limit leaves a slow computer time to start Bash.
    let c = json!({"command": "echo first; (sleep 8; echo late > late.txt) & sleep 30", "timeout": 5000});
    let out = r.call("Bash", c).await.unwrap();
    assert!(t.elapsed().as_secs() < 20);
    assert!(out.error && out.text.contains("first") && out.text.contains("5000 ms"), "{}", out.text);
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert!(!r.root.join("late.txt").exists(), "a child process went on running");
}

#[tokio::test]
async fn long_output_keeps_its_start_and_end() {
    let mut r = Rig::new();
    let out = shell(&mut r, "Bash", "echo START; seq 1 200000; echo END").await;
    assert!(out.text.len() < 40_000);
    assert!(out.text.starts_with("START") && out.text.trim_end().ends_with("END"));
    assert!(out.text.contains("left out"));
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_takes_stderr_of_a_program_that_ended_well_as_success() {
    let mut r = Rig::new();
    let fine = "cmd /c 'echo fine 1>&2 & exit 0' 2>&1";
    let out = shell(&mut r, "PowerShell", fine).await;
    assert!(!out.error && out.text.contains("fine"), "{}", out.text);
    for (command, code) in [
        ("cmd /c 'echo no 1>&2 & exit 3' 2>&1".to_string(), "Exit code 3"),
        (format!("{fine}; Get-Item nothing-there"), "Exit code 1"),
        ("cmd /c exit 0; Write-Error boom".to_string(), "Exit code 1"),
    ] {
        let out = shell(&mut r, "PowerShell", &command).await;
        assert!(out.error && out.text.contains(code), "{command}: {}", out.text);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_refuses_a_command_too_long_to_start_before_asking() {
    let mut r = Rig::new();
    let long = format!("$a = '{}'; $a.Length", "x".repeat(33_000));
    let e = r.call("PowerShell", json!({ "command": long })).await.unwrap_err();
    assert!(e.kind == "arguments" && e.message.contains("too long"), "{}", e.message);
    assert_eq!(r.user.count(), 0);
    let out = shell(&mut r, "PowerShell", &format!("$a = '{}'; $a.Length", "\"".repeat(15_000))).await;
    assert_eq!(out.text.trim(), "15000");
    // Just under the limit the command still starts.
    let out = shell(&mut r, "PowerShell", &format!("$a = '{}'; $a.Length", "x".repeat(31_970))).await;
    assert_eq!(out.text.trim(), "31970", "{}", out.text);
}

#[tokio::test]
async fn nothing_of_the_harness_stays_in_the_variables_of_a_command() {
    let mut r = Rig::new();
    let out = shell(&mut r, "Bash", "echo \"[${c:-unset}][${MISAN_COMMAND:-unset}]$#\"").await;
    assert_eq!(out.text, "[unset][unset]0\n");
}

#[tokio::test]
async fn long_output_is_not_cut_inside_a_character() {
    let mut r = Rig::new();
    let out = shell(&mut r, "Bash", "printf x; yes 日本 | head -n 10000").await;
    assert!(out.text.contains("left out") && !out.text.contains('\u{fffd}'), "{}", out.text.len());
}

#[tokio::test]
async fn a_command_can_not_go_back_to_where_the_user_was_before() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    let before = tempfile::tempdir().unwrap();
    std::fs::write(before.path().join("k.txt"), "private word").unwrap();
    // As the shell of the user leaves it, here for the whole test program.
    std::env::set_var("OLDPWD", before.path());
    r.put("sub/k.txt", "mine");
    for c in ["cat ~-/k.txt", "cat $OLDPWD/k.txt", "cd - && cat k.txt"] {
        let out = shell(&mut r, "Bash", c).await;
        assert!(out.error && !out.text.contains("private word"), "{c}: {}", out.text);
    }
    assert!(shell(&mut r, "Bash", "cd sub; cd ..; cat ~-/k.txt").await.text.contains("mine"));
}

#[tokio::test]
async fn bash_gets_exactly_the_text_that_was_approved() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    r.put("s.sh", "echo one");
    r.put("t.sh", "echo two");
    #[cfg(unix)]
    for name in ["s.sh", "t.sh"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(r.root.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut run = async |c: &str| r.call("Bash", json!({ "command": c })).await.unwrap().text;
    assert_eq!(run(". ./s.sh\n. ./t.sh").await, "one\ntwo\n");
    assert_eq!(run("./s.sh\n./t.sh").await, "one\ntwo\n");
    assert_eq!(run(r"printf '%s' '\\srv\d'").await, r"\\srv\d");
    assert_eq!(run("{echo,hi}").await, "hi\n");
    assert_eq!(run("\"echo\" 'ü \"x\"'").await, "ü \"x\"\n");
    assert_eq!(run("exit 0").await, "[No output]");
}

#[tokio::test]
async fn edits_keep_the_line_ends_of_the_file() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "a\r\nb\r\n");
    r.read("a.txt").await;
    r.call("Edit", json!({"file_path": p, "old_string": "b", "new_string": "b\nc"})).await.unwrap();
    assert_eq!(r.text("a.txt"), "a\r\nb\r\nc\r\n");
}

#[tokio::test]
async fn grep_says_when_it_left_something_out() {
    let mut r = Rig::new();
    r.put("a.txt", &format!("{}\n", "word ".repeat(80)).repeat(200));
    let g = r.call("Grep", json!({"pattern": "word", "output_mode": "content"})).await.unwrap();
    assert!(g.text.contains("Stopped at the limit"), "{} lines", g.text.lines().count());
}

#[tokio::test]
async fn huge_files_are_not_loaded() {
    let mut r = Rig::new();
    let p = r.root.join("big.txt");
    std::fs::File::create(&p).unwrap().set_len(300 * 1024 * 1024).unwrap();
    let o = r.read("big.txt").await;
    assert!(o.error && o.text.contains("too large"), "{}", &o.text[..o.text.len().min(200)]);
}

#[tokio::test]
async fn transparent_parts_of_a_picture_do_not_turn_black() {
    use base64::prelude::{Engine, BASE64_STANDARD};
    let mut r = Rig::new();
    // Black on a clear ground, and noise, so that even as a new PNG it is too large.
    let mut seed = 1u32;
    let pixels = image::RgbaImage::from_fn(1400, 1400, |x, _| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let [a, b, c, _] = seed.to_le_bytes();
        match x {
            0..200 => image::Rgba([0, 0, 0, 0]),
            200..400 => image::Rgba([0, 0, 0, 255]),
            _ => image::Rgba([a, b, c, 255]),
        }
    });
    pixels.save(r.root.join("a.png")).unwrap();
    let out = r.read("a.png").await;
    assert!(out.text.contains("image/jpeg") && out.text.contains("grey"), "{}", out.text);
    let new = BASE64_STANDARD.decode(out.images[0].data.as_bytes()).unwrap();
    let new = image::load_from_memory(&new).unwrap().to_rgb8();
    let (clear, black) = (new.get_pixel(100, 700).0[0], new.get_pixel(300, 700).0[0]);
    assert!(clear.abs_diff(128) < 10 && black < 10, "clear {clear}, black {black}");
}

#[tokio::test]
async fn grep_searches_a_named_file_with_zero_bytes_and_counts_the_others() {
    let mut r = Rig::new();
    r.put("log.txt", "needle one\nmore\n\0\nneedle two\n");
    r.put("a.txt", "needle\n");
    let c = json!({"pattern": "needle", "path": "log.txt", "output_mode": "content"});
    assert_eq!(search(&mut r, "Grep", c).await.text, "log.txt:1:needle one\nlog.txt:4:needle two\n");
    for mode in ["files_with_matches", "content", "count"] {
        let out = search(&mut r, "Grep", json!({"pattern": "two|needle$", "output_mode": mode})).await.text;
        assert!(out.starts_with("a.txt") && out.contains("1 file with zero bytes"), "{mode}: {out}");
    }
}

#[tokio::test]
async fn grep_offset_and_head_limit_count_the_same_thing() {
    let mut r = Rig::new();
    let text: String = (1..=10).map(|i| format!("before\nhit{i}\nafter\ngap\n")).collect();
    r.put("a.txt", &text);
    for offset in [2, 6] {
        let c = json!({"pattern": "hit", "output_mode": "content", "context": 1, "head_limit": 2, "offset": offset});
        let out = search(&mut r, "Grep", c).await.text;
        let hits: Vec<_> = out.lines().filter_map(|l| l.split_once(":hit")).map(|(_, n)| n).collect();
        assert_eq!(hits, [(offset + 1).to_string(), (offset + 2).to_string()], "{out}");
        let first = format!("a.txt-{}-before\n", offset * 4 + 1);
        assert!(out.contains(&first), "the first match keeps its context: {out}");
    }
    let c = json!({"pattern": "hit", "output_mode": "content", "context": 1, "offset": 10});
    assert_eq!(search(&mut r, "Grep", c).await.text, "[No results after offset 10.]\n");
}

#[tokio::test]
async fn grep_takes_a_head_limit_of_zero_as_none() {
    let mut r = Rig::new();
    r.put("a.txt", &"hit\n".repeat(300));
    r.put("b.txt", "hit\n");
    let c = json!({"pattern": "hit", "head_limit": 0});
    let out = search(&mut r, "Grep", c).await.text;
    assert!(out.lines().count() == 2 && !out.contains('['), "{out}");
    let c = json!({"pattern": "hit", "head_limit": 0, "output_mode": "content"});
    assert_eq!(search(&mut r, "Grep", c).await.text.lines().count(), 301);
}

#[tokio::test]
async fn patterns_with_needless_parts_work_and_dot_dot_is_explained() {
    let mut r = Rig::new();
    r.put("src/a.rs", "x\n");
    for pattern in ["src/./*.rs", "src//*.rs", "./src/.//*.rs"] {
        assert_eq!(search(&mut r, "Glob", json!({ "pattern": pattern })).await.text, "src/a.rs\n", "{pattern}");
    }
    for pattern in ["../src/*.rs", "src/../src/*.rs", "{../lib,src}/*.rs", "{src,..}/*.rs"] {
        let grep = json!({"pattern": "x", "glob": pattern});
        for (tool, input) in [("Glob", json!({ "pattern": pattern })), ("Grep", grep)] {
            let out = search(&mut r, tool, input).await;
            assert!(out.error && out.text.contains("as path"), "{tool} {pattern}: {}", out.text);
        }
    }
}

#[tokio::test]
async fn the_mark_of_a_utf8_file_is_hidden_and_kept() {
    let mut r = Rig::new();
    let p = r.put("a.ps1", "\u{feff}'é'\r\n");
    assert_eq!(r.read("a.ps1").await.text, "1\t'é'\n");
    let out = r.call("Edit", json!({"file_path": p, "old_string": "'é'", "new_string": "'ä'"})).await.unwrap();
    assert!(!out.error, "{}", out.text);
    assert_eq!(r.text("a.ps1"), "\u{feff}'ä'\r\n");
    for content in ["'ü'", "\u{feff}'ü'"] {
        assert!(!r.call("Write", json!({"file_path": p, "content": content})).await.unwrap().error);
        assert_eq!(r.text("a.ps1"), "\u{feff}'ü'");
    }
}

#[tokio::test]
async fn a_file_with_unix_line_ends_keeps_them() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "a\nb\n");
    r.read("a.txt").await;
    let c = json!({"file_path": p, "old_string": "a\nb", "new_string": "a\r\nb"});
    let out = r.call("Edit", c).await.unwrap();
    assert!(out.error && out.text.contains("line ends"), "{}", out.text);
    let c = json!({"file_path": p, "old_string": "a\r\nb", "new_string": "c\r\nd"});
    assert!(!r.call("Edit", c).await.unwrap().error);
    assert_eq!(r.text("a.txt"), "c\nd\n");
}

/// `use a` to `use d` on lines 1 to 4, a function on line 5 and `use e` on line 6.
const USES: &str = "use a;\nuse b;\nuse c;\nuse d;\nfn x() {}\nuse e;\n";

#[tokio::test]
async fn grep_counts_every_match_of_a_block_in_multiline_mode() {
    let mut r = Rig::new();
    r.put("a.rs", USES);
    r.put("b.rs", "use f; use g;\n");
    for (path, count) in [("a.rs", "a.rs:5\n"), ("b.rs", "b.rs:2\n")] {
        let c = json!({"pattern": "use\\s+\\w+;", "multiline": true, "output_mode": "count", "path": path});
        assert_eq!(search(&mut r, "Grep", c).await.text, count);
    }
}

#[tokio::test]
async fn grep_pages_multiline_matches_and_keeps_a_block_whole() {
    let mut r = Rig::new();
    r.put("a.rs", USES);
    let page = |offset: usize, limit: usize| {
        json!({"pattern": "use\\s+\\w+;", "multiline": true, "output_mode": "content", "path": "a.rs",
               "offset": offset, "head_limit": limit})
    };
    let block = "a.rs:1:use a;\na.rs:2:use b;\na.rs:3:use c;\na.rs:4:use d;\n";
    let stopped = "[Stopped at the limit. There may be more matches.]\n";
    // The block is not split, and what follows it is left for later.
    assert_eq!(search(&mut r, "Grep", page(0, 2)).await.text, format!("{block}{stopped}"));
    assert_eq!(search(&mut r, "Grep", page(1, 2)).await.text, format!("{block}{stopped}"));
    assert_eq!(search(&mut r, "Grep", page(4, 2)).await.text, "a.rs:6:use e;\n");
    assert_eq!(search(&mut r, "Grep", page(5, 2)).await.text, "[No results after offset 5.]\n");
}

#[tokio::test]
async fn grep_takes_several_globs_and_globs_that_leave_out() {
    let mut r = Rig::new();
    for name in ["src/a.rs", "lib/b.rs", "y.js", "z.min.js"] {
        r.put(name, "use\n");
    }
    for (glob, found) in [
        ("!*.min.js", vec!["lib/b.rs", "src/a.rs", "y.js"]),
        ("*.js,*.rs", vec!["lib/b.rs", "src/a.rs", "y.js", "z.min.js"]),
        ("*.js *.rs", vec!["lib/b.rs", "src/a.rs", "y.js", "z.min.js"]),
        ("*.js, !*.min.js", vec!["y.js"]),
        ("*.{js,rs} !lib", vec!["src/a.rs", "y.js", "z.min.js"]),
        ("!src/** !lib/", vec!["y.js", "z.min.js"]),
    ] {
        let out = search(&mut r, "Grep", json!({"pattern": "use", "glob": glob})).await.text;
        let mut files: Vec<_> = out.lines().collect();
        files.sort();
        assert_eq!(files, found, "{glob}");
    }
    let out = search(&mut r, "Glob", json!({"pattern": "!*.js"})).await.text;
    assert!(out.contains("a.rs") && out.contains("b.rs") && !out.contains(".js"), "{out}");
}

#[tokio::test]
async fn searches_say_how_much_they_left_out() {
    let mut r = Rig::with(|s| s.deny("Grep(secret/**)").unwrap());
    r.put("open.txt", "x\n");
    let glob = json!({"pattern": "*.none"});
    let grep = json!({"pattern": "PORT_NUMBER"});
    assert_eq!(search(&mut r, "Grep", grep.clone()).await.text, "No matches found.\n");
    r.put(".env", "PORT_NUMBER=1\n");
    let one = "[1 file or folder left out: it holds credentials, or the user's rules close it. \
               Reading it by its path may ask the user.]\n";
    assert_eq!(search(&mut r, "Glob", glob.clone()).await.text, format!("No files found.\n{one}"));
    assert_eq!(search(&mut r, "Grep", grep.clone()).await.text, format!("No matches found.\n{one}"));
    // A folder that is left out counts once, and its name is not given.
    r.put(".ssh/a", "x\n");
    r.put(".ssh/b", "x\n");
    for (tool, input) in [("Glob", glob), ("Grep", grep)] {
        let out = search(&mut r, tool, input).await.text;
        assert!(out.contains("[2 files or folders left out") && !out.contains("env") && !out.contains("ssh"), "{out}");
    }
}

#[tokio::test]
async fn a_page_shows_no_context_of_matches_it_does_not_show() {
    let mut r = Rig::new();
    let text: String = (1..=4).map(|i| format!("b{i}\nhit{i}\na{i}\n")).collect();
    r.put("c.txt", &text);
    let page = |context: usize, offset: usize| {
        json!({"pattern": "hit", "path": "c.txt", "output_mode": "content", "context": context,
               "offset": offset, "head_limit": 1})
    };
    let stopped = "[Stopped at the limit. There may be more matches.]\n";
    let second = "c.txt-4-b2\nc.txt:5:hit2\nc.txt-6-a2\n";
    assert_eq!(search(&mut r, "Grep", page(1, 1)).await.text, format!("{second}{stopped}"));
    // With more context, lines that a match left out shares with the shown one stay.
    let wide = "c.txt-3-a1\nc.txt-4-b2\nc.txt:5:hit2\nc.txt-6-a2\nc.txt-7-b3\n";
    assert_eq!(search(&mut r, "Grep", page(2, 1)).await.text, format!("{wide}{stopped}"));
}

#[tokio::test]
async fn null_stands_for_an_argument_that_is_not_given() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "use\n");
    let c = json!({"pattern": "use", "path": null, "glob": null, "output_mode": null, "-i": null, "context": null,
                   "multiline": null, "head_limit": null, "offset": null});
    assert_eq!(search(&mut r, "Grep", c).await.text, "a.txt\n");
    r.read("a.txt").await;
    let c = json!({"file_path": p, "old_string": "use", "new_string": "used", "replace_all": null});
    assert!(!r.call("Edit", c).await.unwrap().error);
    // A needed argument that is null is missing.
    let e = r.call("Grep", json!({"pattern": null})).await.unwrap_err();
    assert!(e.message.contains("missing field `pattern`"), "{}", e.message);
}

#[tokio::test]
async fn write_keeps_the_line_ends_of_a_file() {
    let mut r = Rig::new();
    for (old, new, then, says) in [
        ("a\r\nb\r\n", "c\nd\n", "c\r\nd\r\n", true),
        ("a\nb\n", "c\nd\n", "c\nd\n", false),
        // Which one a mixed file wants is not known, and one that says it itself is right.
        ("a\r\nb\n", "c\nd\n", "c\nd\n", false),
        ("a\r\nb\r\n", "c\r\nd\n", "c\r\nd\n", false),
        ("a", "c\nd\n", "c\nd\n", false),
    ] {
        let p = r.put("a.txt", old);
        r.call("Read", json!({"file_path": p})).await.unwrap();
        let out = r.call("Write", json!({"file_path": p, "content": new})).await.unwrap();
        assert_eq!((r.text("a.txt").as_str(), out.text.contains("CRLF")), (then, says), "{old:?} {new:?}: {}", out.text);
    }
}

#[tokio::test]
async fn a_notebook_with_many_keys_is_read_soon() {
    let mut r = Rig::new();
    let keys: String = (0..200_000).map(|i| format!("\"k{i}\": 1, ")).collect();
    let cell = r##"{"cell_type": "markdown", "metadata": {}, "source": ["old"], "id": "a", "source": ["# New"]}"##;
    r.put("a.ipynb", &format!("{{{keys}\"cells\": [{cell}], \"metadata\": {{}}, \"nbformat\": 4, \"nbformat_minor\": 5}}"));
    let since = std::time::Instant::now();
    let out = r.call("Read", json!({"file_path": "a.ipynb"})).await.unwrap().text;
    assert!(out.contains("# New") && !out.contains("old"), "{out}");
    assert!(since.elapsed().as_secs() < 20, "{:?}", since.elapsed());
}

#[tokio::test]
async fn grep_can_show_only_the_matches() {
    let mut r = Rig::new();
    r.put("a.rs", "x id=1 id=22\nnone\nid=3\n");
    let c = json!({"pattern": "id=\\d+", "output_mode": "content", "-o": true, "-C": 1});
    assert_eq!(search(&mut r, "Grep", c).await.text, "a.rs:1:id=1\na.rs:1:id=22\na.rs:3:id=3\n");
    r.put("b.txt", "one\ntwo\nthree\n");
    let c = json!({"pattern": "o\\nthr", "path": "b.txt", "output_mode": "content", "-o": true, "multiline": true});
    assert_eq!(search(&mut r, "Grep", c).await.text, "b.txt:2:o\nb.txt:3:thr\n");
}

/// A PDF with a line of text on each page.
fn pdf(pages: usize) -> Vec<u8> {
    let kids: String = (0..pages).map(|i| format!("{} 0 R ", 4 + 2 * i)).collect();
    let mut parts = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        format!("<</Type/Pages/Kids[{kids}]/Count {pages}/MediaBox[0 0 300 300]>>"),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".into(),
    ];
    for i in 1..=pages {
        let text = format!("BT /F1 12 Tf 20 200 Td (Words of page {i}.) Tj ET");
        parts.push(format!("<</Type/Page/Parent 2 0 R/Contents {} 0 R/Resources<</Font<</F1 3 0 R>>>>>>", 3 + 2 * i));
        parts.push(format!("<</Length {}>>stream\n{text}\nendstream", text.len()));
    }
    let (mut all, mut places) = (String::from("%PDF-1.4\n"), vec![]);
    for (i, p) in parts.iter().enumerate() {
        places.push(all.len());
        all += &format!("{} 0 obj\n{p}\nendobj\n", i + 1);
    }
    let start = all.len();
    all += &format!("xref\n0 {}\n0000000000 65535 f \n", parts.len() + 1);
    places.iter().for_each(|p| all += &format!("{p:010} 00000 n \n"));
    all += &format!("trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n", parts.len() + 1);
    all.into_bytes()
}

#[tokio::test]
async fn read_shows_the_text_of_a_pdf_by_pages() {
    let mut r = Rig::new();
    std::fs::write(r.root.join("a.pdf"), pdf(2)).unwrap();
    std::fs::write(r.root.join("long.pdf"), pdf(12)).unwrap();
    std::fs::write(r.root.join("bad.pdf"), "%PDF-1.4\nnothing").unwrap();
    r.put("a.txt", "x");
    let mut read = async |file: &str, pages: Option<&str>| {
        match r.call("Read", json!({"file_path": file, "pages": pages})).await {
            Ok(o) => (o.error, o.text),
            Err(e) => (true, e.message),
        }
    };
    let (error, text) = read("a.pdf", None).await;
    assert!(!error && text.contains("[Page 1 of 2]") && text.contains("Words of page 2."), "{text}");
    let (error, text) = read("long.pdf", Some("3-4")).await;
    assert!(!error && text.contains("page 3.") && text.contains("page 4.") && !text.contains("page 5."), "{text}");
    for (file, pages, says) in [
        ("long.pdf", None, "12 pages"), ("long.pdf", Some("13"), "only 12"), ("long.pdf", Some("1-21"), "at most 20"),
        ("long.pdf", Some("4-3"), "range"), ("a.txt", Some("1"), "only for PDF"), ("bad.pdf", None, "can't be read"),
    ] {
        let (error, text) = read(file, pages).await;
        assert!(error && text.contains(says), "{file} {pages:?}: {text}");
    }
}

#[tokio::test]
async fn read_gives_more_at_once_when_asked_to() {
    let mut r = Rig::new();
    r.put("a.txt", &"line\n".repeat(3000));
    let all = r.call("Read", json!({"file_path": "a.txt", "allow_large": true})).await.unwrap().text;
    assert!(all.contains("3000\tline") && !all.contains("More lines"));
    r.put("a.txt", &"a longer line\n".repeat(100_000));
    let all = r.call("Read", json!({"file_path": "a.txt", "allow_large": true})).await.unwrap().text;
    assert!(all.len() < 510_000 && all.contains("More lines follow"), "{}", all.len());
}

#[tokio::test]
async fn a_pdf_that_draws_itself_does_not_end_the_program() {
    let mut r = Rig::new();
    let text = String::from_utf8(pdf(1)).unwrap();
    // The page draws a part that draws itself, and has a parent that is its own. The library finds the objects again
    // without the table of places.
    let form = "<</Type/XObject/Subtype/Form/BBox[0 0 9 9]/Length 5>>stream\n/F Do\nendstream";
    let own = text.replace("/Resources<<", "/Resources<</XObject<</F 9 0 R>>").replace("BT /F1", "/F Do BT /F1");
    let old = own.find("<</Length ").unwrap();
    let len = own[own.find("stream\n").unwrap() + 7..own.find("\nendstream").unwrap()].len();
    let end = old + own[old..].find(">>").unwrap();
    let own = format!("{}<</Length {len}{}", &own[..old], &own[end..]);
    let own = own.replacen("xref\n0 6\n", &format!("9 0 obj\n{form}\nendobj\nxref\n0 6\n"), 1);
    std::fs::write(r.root.join("a.pdf"), rebuilt(&own)).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap().text;
    assert!(out.contains("could not be read"), "{out}");
    let long = text.replace("/Count 1/MediaBox[0 0 300 300]", "/Count 1/Parent 2 0 R");
    std::fs::write(r.root.join("b.pdf"), rebuilt(&long)).unwrap();
    let out = r.call("Read", json!({"file_path": "b.pdf"})).await.unwrap().text;
    assert!(out.contains("could not be read"), "{out}");
}

#[tokio::test]
async fn a_large_picture_does_not_hide_the_text_of_its_page() {
    let mut r = Rig::new();
    let text = String::from_utf8(pdf(1)).unwrap();
    let data = " ".repeat(31_000_000);
    let image = format!("<</Type/XObject/Subtype/Image/Width 1/Height 1/Length {}>>stream\n{data}\nendstream", data.len());
    let own = text.replace("/Resources<<", "/Resources<</XObject<</I 9 0 R>>").replace("BT /F1", "/I Do BT /F1");
    let old = own.find("<</Length ").unwrap();
    let len = own[own.find("stream\n").unwrap() + 7..own.find("\nendstream").unwrap()].len();
    let end = old + own[old..].find(">>").unwrap();
    let own = format!("{}<</Length {len}{}", &own[..old], &own[end..]);
    let own = own.replacen("xref\n0 6\n", &format!("9 0 obj\n{image}\nendobj\nxref\n0 6\n"), 1);
    std::fs::write(r.root.join("a.pdf"), rebuilt(&own)).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap().text;
    assert!(out.contains("Words of page 1.") && !out.contains("could not be read"), "{out}");
}

/// The same PDF with a right table of where its objects are.
fn rebuilt(text: &str) -> String {
    let body = &text[..text.rfind("xref\n0 ").unwrap()];
    let place = |n: usize| body.find(&format!("\n{n} 0 obj")).map(|at| at + 1);
    let row = |n| place(n).map_or("0000000000 65535 f \n".into(), |at| format!("{at:010} 00000 n \n"));
    let rows: String = (0..10).map(row).collect();
    format!("{body}xref\n0 10\n{rows}trailer<</Size 10/Root 1 0 R>>\nstartxref\n{}\n%%EOF\n", body.len())
}

fn packed(data: &[u8]) -> Vec<u8> {
    let mut to = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::best());
    std::io::Write::write_all(&mut to, data).unwrap();
    to.finish().unwrap()
}

/// A PDF whose only page shows these streams, each with what its dictionary says about it.
fn pdf_of(contents: &str, streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let font = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>";
    pdf_with(font, contents, streams)
}

/// The same with a font of its own, which is object 3 and the page's `F1`. The streams are objects 5 and on.
fn pdf_with(font: &str, contents: &str, streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut all = b"%PDF-1.4\n".to_vec();
    let mut places = vec![];
    let page = format!("<</Type/Page/Parent 2 0 R/Contents {contents}/Resources<</Font<</F1 3 0 R>>>>>>");
    for text in [
        "<</Type/Catalog/Pages 2 0 R>>", "<</Type/Pages/Kids[4 0 R]/Count 1/MediaBox[0 0 300 300]>>",
        font, &page,
    ] {
        places.push(all.len());
        all.extend(format!("{} 0 obj\n{text}\nendobj\n", places.len()).bytes());
    }
    for (says, data) in streams {
        places.push(all.len());
        all.extend(format!("{} 0 obj\n<<{says}/Length {}>>stream\n", places.len(), data.len()).bytes());
        all.extend(data);
        all.extend(b"\nendstream\nendobj\n");
    }
    let start = all.len();
    let rows: String = places.iter().map(|p| format!("{p:010} 00000 n \n")).collect();
    let size = places.len() + 1;
    all.extend(format!("xref\n0 {size}\n0000000000 65535 f \n{rows}trailer<</Size {size}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n").bytes());
    all
}

#[tokio::test]
async fn a_small_pdf_that_unpacks_to_a_huge_one_is_not_read() {
    let mut r = Rig::new();
    let words = b"BT /F1 12 Tf 20 200 Td (Packed words.) Tj ET";
    let bomb = packed(&vec![b' '; 120_000_000]);
    let megabyte = packed(&vec![b' '; 1_000_000]);
    let hex = |d: &[u8]| {
        // ASCII85 of whole groups, which is enough here.
        let mut d = d.to_vec();
        d.resize(d.len().next_multiple_of(4), 0);
        let group = |g: &[u8]| {
            let n = u32::from_be_bytes(g.try_into().unwrap());
            (0..5).rev().map(|i| b'!' + (n / 85u32.pow(i) % 85) as u8).collect::<Vec<_>>()
        };
        let mut all: Vec<u8> = d.chunks(4).flat_map(group).collect();
        all.extend(b"~>");
        all
    };
    let mut read = async |file: Vec<u8>| {
        std::fs::write(r.root.join("a.pdf"), file).unwrap();
        r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap()
    };
    for (says, data) in [
        ("/Filter/FlateDecode", packed(words)), ("/Filter[/FlateDecode/FlateDecode]", packed(&packed(words))),
        ("/Filter[/ASCII85Decode /FlateDecode]", hex(&packed(words))),
    ] {
        let out = read(pdf_of("5 0 R", &[(says, data)])).await;
        assert!(!out.error && out.text.contains("Packed words."), "{says}: {}", out.text);
    }
    for (says, data) in [
        ("/Filter/FlateDecode", bomb.clone()), ("/F#69lter/Fl#61teDecode", bomb.clone()),
        ("/Filter[/FlateDecode %]\n/FlateDecode]", packed(&bomb)), ("/Filter[/ASCII85Decode/FlateDecode]", hex(&bomb)),
        ("/Type/ObjStm/N 1/First 4/Filter/FlateDecode", bomb.clone()), ("/Type/XRef/W[0 0 0]/Size 9", vec![]),
        ("/Type/XRef/W[1 99999999999 1]/Size 9", vec![]),
        ("/Filter[/FlateDecode/FlateDecode/FlateDecode/FlateDecode/FlateDecode]", packed(words)),
    ] {
        let out = read(pdf_of("5 0 R", &[(says, data)])).await;
        assert!(out.error && out.text.contains("too much"), "{says}: {}", out.text);
    }
    // One that is small enough by itself, shown many times.
    let often = format!("[{}]", "5 0 R ".repeat(1000));
    let out = read(pdf_of(&often, &[("/Filter/FlateDecode", megabyte)])).await;
    assert!(out.text.contains("could not be read"), "{}", out.text);
    let out = read(pdf_of("5 0 R", &[("/Type/ObjStm/Encrypt 9 0 R", vec![])])).await;
    assert!(out.error && out.text.contains("encrypted"), "{}", out.text);
}

/// The fonts whose streams the library reads with its own parsers, each with that stream as object 6.
const MAPPED: &str = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding/ToUnicode 6 0 R>>";
const PROGRAM: &str = "<</Type/Font/Subtype/Type1/BaseFont/Own/FontDescriptor<</FontFile 6 0 R>>>>";
const COMPOSED: &str = "<</Type/Font/Subtype/Type0/BaseFont/Own/Encoding 6 0 R\
    /DescendantFonts[<</Subtype/CIDFontType2/BaseFont/Own/FontDescriptor<<>>>>]>>";
const IDENTITY: &str = "<</Type/Font/Subtype/Type0/BaseFont/Own/Encoding/Identity-H/ToUnicode 6 0 R\
    /DescendantFonts[<</Subtype/CIDFontType2/BaseFont/Own/FontDescriptor<</FontFile2 7 0 R>>>>]>>";

/// Reads a PDF that shows `words` with this font, whose streams are objects 6 and on.
async fn read_font(r: &mut Rig, font: &str, words: &str, streams: &[&[u8]]) -> misan_harness::tools::Output {
    let page = format!("BT /F1 12 Tf 20 200 Td {words} Tj ET");
    let mut all = vec![("", page.into_bytes())];
    all.extend(streams.iter().map(|s| ("", s.to_vec())));
    std::fs::write(r.root.join("a.pdf"), pdf_with(font, "5 0 R", &all)).unwrap();
    r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap()
}

#[tokio::test]
async fn fonts_with_maps_and_programs_of_their_own_are_still_read() {
    let mut r = Rig::new();
    let map = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
        /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
        1 begincodespacerange <00> <FF> endcodespacerange\n\
        2 beginbfchar <61> <0058> <62><00590059> endbfchar\n\
        2 beginbfrange <63> <65> <0041> <66> <67> [<0050> (\\000Q)] endbfrange\n\
        endcmap CMapName currentdict /CMap defineresource pop end end";
    let out = read_font(&mut r, MAPPED, "(abcdefg!)", &[map]).await.text;
    assert!(out.contains("XYYABCPQ!"), "{out}");
    let two = b"1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0001> <0003> <0061> endbfrange";
    let out = read_font(&mut r, IDENTITY, "<000100020003>", &[two, b"\0\x01\0\0"]).await.text;
    assert!(out.contains("abc"), "{out}");
    // A map from bytes to the numbers of the letters, which the library has no text for.
    let cids = b"1 begincodespacerange <0000> <FFFF> endcodespacerange 1 begincidrange <0000> <00FF> 0 endcidrange";
    let out = read_font(&mut r, COMPOSED, "<0041>", &[cids]).await;
    assert!(!out.error && !out.text.contains("could not be read"), "{}", out.text);
    // What follows eexec is binary, whatever it looks like.
    let mut program = b"%!PS-AdobeFont-1.0\n12 dict begin /FontInfo 2 dict dup begin /Notice (a (b) c) readonly def end def\n\
        /Encoding 256 array 0 1 255 {1 index exch /.notdef put} for\n\
        dup 65 /Z put\ndup 66 /eight put\nreadonly def\n/FontBBox {0 0 9 9} readonly def\ncurrentfile eexec\n"
        .to_vec();
    program.extend("[{(<<".repeat(3000).bytes());
    program.extend([0xd9, 0xd6, 0x6f, 0x63, 0, 0x80, 0xff]);
    let out = read_font(&mut r, PROGRAM, "(AB)", &[&program]).await.text;
    assert!(out.contains("Z8") && !out.contains("could not be read"), "{out}");
}

#[tokio::test]
async fn a_font_that_nests_without_end_does_not_end_the_program() {
    let mut r = Rig::new();
    let deep = |open: &str, times| open.repeat(times).into_bytes();
    let nests = [deep("[", 1000), deep("<</a ", 1000), deep("(", 100_000), deep("{", 50_000)];
    for font in [MAPPED, COMPOSED, IDENTITY, PROGRAM] {
        for nest in &nests {
            let mut data = b"/Encoding 256 array eexec ".to_vec();
            data.extend(nest);
            for data in [nest, &data] {
                let out = read_font(&mut r, font, "(Hi)", &[data, b""]).await;
                assert!(!out.error && out.text.contains("[Page 1 of 1]"), "{}", out.text);
            }
        }
    }
}

#[tokio::test]
async fn a_font_that_would_fill_the_memory_is_not_read() {
    let mut r = Rig::new();
    let ranges = |one: &str, times: usize| format!("{times} beginbfrange {}endbfrange", one.repeat(times));
    for map in [
        ranges("<00000000> <fffffffe> <00000000> ", 1),
        ranges("(\\000\\000) (\\377\\377\\377) <00000000> ", 1),
        ranges("<000000> <00ffff> <00000000> ", 20),
    ] {
        for font in [MAPPED, IDENTITY] {
            let out = read_font(&mut r, font, "(Hi)", &[map.as_bytes(), b""]).await;
            assert!(out.error && out.text.contains("too many codes"), "{map}: {}", out.text);
        }
    }
    // Widths that name one long list many times, and many names for a large map.
    let widths = format!(
        "<</Type/Font/Subtype/Type0/BaseFont/Own/Encoding/Identity-H/DescendantFonts[<</FontDescriptor<<>>/W[{}]>>]>>",
        (0..1000).map(|i| format!("{} 6 0 R ", i * 10_000)).collect::<String>()
    );
    let file = pdf_with(&widths, "5 0 R", &[("", b"BT /F1 12 Tf (Hi) Tj ET".to_vec()), ("", vec![])]);
    let list = format!("[{}]", "1 ".repeat(10_000));
    let file = String::from_utf8(file).unwrap().replace("<</Length 0>>stream\n\nendstream", &list);
    std::fs::write(r.root.join("a.pdf"), rebuilt(&file)).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap().text;
    assert!(out.contains("could not be read"), "{out}");
    let names: String = (0..100).map(|i| format!("/G{i} 3 0 R ")).collect();
    let used: String = (0..100).map(|i| format!("/G{i} 12 Tf ")).collect();
    let page = format!("BT {used}(Hi) Tj ET");
    let map = ranges("<000000> <00ffff> <00000000> ", 2);
    let file = pdf_with(MAPPED, "5 0 R", &[("", page.into_bytes()), ("", map.into_bytes())]);
    let file = String::from_utf8(file).unwrap().replace("/F1 3 0 R", &names);
    std::fs::write(r.root.join("a.pdf"), rebuilt(&file)).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap().text;
    assert!(out.contains("could not be read"), "{out}");
    // Rows so long that the library can't hold one.
    let wide = "/Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 3000000000>>";
    std::fs::write(r.root.join("a.pdf"), pdf_of("5 0 R", &[(wide, packed(b""))])).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap();
    assert!(out.error && out.text.contains("too much"), "{}", out.text);
}

#[tokio::test]
async fn a_page_that_keeps_copies_of_a_large_colour_space_ends() {
    let mut r = Rig::new();
    let resources = "/Resources<</ColorSpace<</C[/ICCBased 6 0 R]>>";
    let page = format!("/C cs {}BT /F1 12 Tf 20 200 Td (Hi) Tj ET", "q ".repeat(2000));
    let file = pdf_of("5 0 R", &[("", page.into_bytes()), ("", vec![b' '; 1_000_000])]);
    let file = String::from_utf8(file).unwrap().replace("/Resources<<", resources);
    std::fs::write(r.root.join("a.pdf"), rebuilt(&file)).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap().text;
    assert!(out.contains("could not be read"), "{out}");
}

/// A PDF of these objects, with their numbers, whose table of places is a stream with these rows: a kind and a place.
fn pdf_by_stream(objects: &[(usize, String)], rows: impl Fn(&dyn Fn(usize) -> usize) -> Vec<(u8, usize)>) -> Vec<u8> {
    pdf_by_rows(objects, "", rows)
}

/// The same with more in the dictionary of the table.
fn pdf_by_rows(objects: &[(usize, String)], more: &str, rows: impl Fn(&dyn Fn(usize) -> usize) -> Vec<(u8, usize)>) -> Vec<u8> {
    let mut all = String::from("%PDF-1.5\n");
    let mut places = std::collections::HashMap::new();
    for (n, text) in objects {
        places.insert(*n, all.len());
        all += &format!("{n} 0 obj\n{text}\nendobj\n");
    }
    let rows: Vec<u8> = rows(&|n| places[&n]).iter().flat_map(|(kind, at)| [&[*kind][..], &(*at as u32).to_be_bytes(), &[0]].concat()).collect();
    let (start, size, rows) = (all.len(), rows.len() / 6, packed(&rows));
    let mut all = all.into_bytes();
    let says = format!("<</Type/XRef/Size {size}/W[1 4 1]/Root 1 0 R{more}/Filter/FlateDecode/Length {}>>", rows.len());
    all.extend(format!("{} 0 obj\n{says}stream\n", size + 1).bytes());
    all.extend(rows);
    all.extend(format!("\nendstream\nendobj\nstartxref\n{start}\n%%EOF\n").bytes());
    all
}

const PAGE: [&str; 4] = [
    "<</Type/Catalog/Pages 2 0 R>>", "<</Type/Pages/Kids[4 0 R]/Count 1/MediaBox[0 0 300 300]>>",
    "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>",
    "<</Type/Page/Parent 2 0 R/Contents 5 0 R/Resources<</Font<</F1 3 0 R>>>>>>",
];
const WORDS: &str = "BT /F1 12 Tf 20 200 Td (Its words.) Tj ET";

fn page() -> Vec<(usize, String)> {
    PAGE.iter().enumerate().map(|(i, t)| (i + 1, t.to_string())).collect()
}

async fn read_pdf(file: Vec<u8>) -> (bool, String) {
    let mut r = Rig::new();
    std::fs::write(r.root.join("a.pdf"), file).unwrap();
    let out = r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap();
    (out.error, out.text)
}

/// A PDF of these objects, whose table has these rows too, for objects that are there already.
fn table(objects: &[(usize, String)], more: &str) -> Vec<u8> {
    let mut all = String::from("%PDF-1.4\n");
    let mut rows = String::from("0000000000 65535 f \n");
    for (n, text) in objects {
        rows += &format!("{:010} 00000 n \n", all.len());
        all += &format!("{n} 0 obj\n{text}\nendobj\n");
    }
    let (start, size) = (all.len(), objects.len() + 1);
    format!("{all}xref\n0 {size}\n{rows}{more}trailer<</Size {size}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n").into_bytes()
}

/// Each length stands in the next stream, which is so many calls deep in the library that the program would end.
#[tokio::test]
async fn a_pdf_whose_lengths_lead_from_stream_to_stream_does_not_end_the_program() {
    let table = |objects: &[(usize, String)]| table(objects, "");
    let stream = |length: usize| format!("<</Length {length} 0 R>>stream\n{WORDS}\nendstream");
    let mut objects = page();
    objects.push((5, stream(6)));
    // A length that stands by itself is fine.
    let mut plain = objects.clone();
    plain.push((6, WORDS.len().to_string()));
    let (error, text) = read_pdf(table(&plain)).await;
    assert!(!error && text.contains("Its words."), "{text}");
    objects.extend((6..20_000).map(|n| (n, stream(n + 1))));
    objects.push((20_000, "5".into()));
    let (error, text) = read_pdf(table(&objects)).await;
    assert!(error && text.contains("from one stream to another"), "{text}");
    // The library leaves out places with such a number behind them, so these hide nothing.
    let harmless = format!("5 19996\n{}", "0000000009 70000 n \n".repeat(19_996));
    let (error, text) = read_pdf(self::table(&objects, &harmless)).await;
    assert!(error && text.contains("from one stream to another"), "{text}");
}

/// Names that only the look at the file searches for.
#[tokio::test]
async fn a_pdf_full_of_one_name_is_read_soon() {
    let mut objects = page();
    objects.push((5, format!("<</Length {}>>stream\n{WORDS}\nendstream", WORDS.len())));
    let names = "/ObjStm".repeat(150_000);
    objects.push((6, format!("<</Length {}>>stream\n{names}\nendstream", names.len())));
    let since = std::time::Instant::now();
    let (error, text) = read_pdf(table(&objects, "")).await;
    assert!(!error && text.contains("Its words.") && since.elapsed().as_secs() < 20, "{:?} {text}", since.elapsed());
}

/// Each empty list has room for four objects at once, and numbers need nothing between them.
#[tokio::test]
async fn a_small_pdf_that_takes_much_memory_is_not_read() {
    let content = format!("<</Length {}>>stream\n{WORDS}\nendstream", WORDS.len());
    let index: String = (10..610).map(|n| format!("{n} 0 ")).collect();
    for part in ["[]", "+1"] {
        let mut objects = page();
        let inside = format!("{index}[{}]", part.repeat(40_000));
        objects.push((5, content.clone()));
        objects.push((6, format!("<</Type/ObjStm/N 600/First {}/Length {}>>stream\n{inside}\nendstream", index.len(), inside.len())));
        let (error, text) = read_pdf(pdf_by_stream(&objects, |at| [vec![(0, 0)], (1..7).map(|n| (1, at(n))).collect()].concat())).await;
        assert!(error && text.contains("too much"), "{part}: {text}");
    }
    // By itself, and as the drawing of a page.
    let mut objects = page();
    objects.push((5, content));
    objects.push((6, format!("[{}]", "[]".repeat(4_000_000))));
    let (error, text) = read_pdf(table(&objects, "")).await;
    assert!(error && text.contains("too much"), "{text}");
    let steps = format!("{}{WORDS}", "1 w ".repeat(4_000_000));
    objects.truncate(4);
    objects.push((5, format!("<</Length {}>>stream\n{steps}\nendstream", steps.len())));
    let (_, text) = read_pdf(table(&objects, "")).await;
    assert!(text.contains("could not be read"), "{text}");
}

#[tokio::test]
async fn a_pdf_whose_lengths_go_round_through_packed_objects_does_not_end_the_program() {
    let build = |length: &str| {
        let mut objects = page();
        objects.push((5, format!("<</Length 6 0 R>>stream\n{WORDS}\nendstream")));
        let inside = format!("6 0 {}", WORDS.len());
        objects.push((7, format!("<</Type/ObjStm/N 1/First 4/Length {length}>>stream\n{inside}\nendstream")));
        // Object 6 is packed in 7.
        pdf_by_stream(&objects, |at| vec![(0, 0), (1, at(1)), (1, at(2)), (1, at(3)), (1, at(4)), (1, at(5)), (2, 7), (1, at(7))])
    };
    let (error, text) = read_pdf(build("6")).await;
    assert!(!error && text.contains("Its words."), "{text}");
    let (error, text) = read_pdf(build("6 0 R")).await;
    assert!(error && text.contains("from one stream to another"), "{text}");
}

#[tokio::test]
async fn a_pdf_with_many_entries_for_one_place_is_not_read() {
    let content = format!("<</Length {}>>stream\n{WORDS}\nendstream", WORDS.len());
    let build = |more: usize, object: &str| {
        let mut objects = page();
        objects.push((5, object.into()));
        pdf_by_stream(&objects, |at| [vec![(0, 0)], (1..6).map(|n| (1, at(n))).collect(), vec![(1, at(5)); more]].concat())
    };
    let (error, text) = read_pdf(build(1, &content)).await;
    assert!(!error && text.contains("Its words."), "{text}");
    for (more, object) in [(5_000_000, content.clone()), (4_000, format!("({})", "a".repeat(1_000_000)))] {
        let since = std::time::Instant::now();
        let (error, text) = read_pdf(build(more, &object)).await;
        assert!(error && text.contains("is not read, since it would") && since.elapsed().as_secs() < 60, "{more} {:?}: {text}", since.elapsed());
    }
    // The same within a stream of objects.
    let index: String = (10..5_000).map(|n| format!("{n} 0 ")).collect();
    let inside = format!("{index}[{}]", "0 ".repeat(500_000));
    let mut objects = page();
    objects.push((5, content));
    objects.push((6, format!("<</Type/ObjStm/N 4990/First {}/Length {}>>stream\n{inside}\nendstream", index.len(), inside.len())));
    let (error, text) = read_pdf(pdf_by_stream(&objects, |at| [vec![(0, 0)], (1..7).map(|n| (1, at(n))).collect()].concat())).await;
    assert!(error && text.contains("too much"), "{text}");
}

/// Where the look at a file could differ from what the library does.
#[tokio::test]
async fn the_look_at_a_pdf_sees_what_the_library_would_read() {
    let refused = async |file: Vec<u8>, says: &str| {
        let (error, text) = read_pdf(file).await;
        assert!(error && text.contains(says), "{says}: {}", cut(&text));
    };
    let content = format!("<</Length {}>>stream\n{WORDS}\nendstream", WORDS.len());
    let all = |to: usize| move |at: &dyn Fn(usize) -> usize| [vec![(0, 0)], (1..to).map(|n| (1, at(n))).collect()].concat();
    // Of two entries for a number in one table, the last one counts.
    let stream = |length: usize| format!("<</Length {length} 0 R>>stream\n{WORDS}\nendstream");
    let n = 20_000;
    let mut objects = page();
    objects.extend((5..n).map(|n| (n, stream(n + 1))));
    objects.push((n, "5".into()));
    let twice = pdf_by_rows(&objects, &format!("/Index[0 {} 0 {}]", n + 1, n + 1), |at| {
        (0..=n).map(|i| (1, at(if i < 5 { i.max(1) } else { 3 }))).chain((0..=n).map(|i| (1, at(i.max(1))))).collect()
    });
    refused(twice, "from one stream to another").await;
    // Streams whose length stands elsewhere, in the table or only at the object itself, have a size too.
    let body = format!("{WORDS}{}", " ".repeat(1_000_000));
    for number in [6, 50_001] {
        let mut objects = page();
        objects.push((5, format!("<</Length {number} 0 R>>stream\n{body}\nendstream")));
        objects.push((number, body.len().to_string()));
        let file = pdf_by_stream(&objects, |at| [(0..7).map(|n| (1, at(if n == 6 { number } else { n.max(1) }))).collect(), vec![(1, at(5)); 4_000]].concat());
        refused(file, "too much").await;
    }
    // Numbers take far more room than their bytes, and text in hex goes on behind a space.
    let mut objects = page();
    objects.push((5, content.clone()));
    let pack = |inside: String, first: usize, count: usize| format!("<</Type/ObjStm/N {count}/First {first}/Length {}>>stream\n{inside}\nendstream", inside.len());
    objects.push((6, pack(format!("10 0 [{}]", "0 ".repeat(16_000_000)), 5, 1)));
    refused(pdf_by_stream(&objects, all(7)), "too much").await;
    let index: String = (10..2_010).map(|n| format!("{n} 0 ")).collect();
    objects[5] = (6, pack(format!("{index}<{}>", "4 1 ".repeat(500_000)), index.len(), 2_000));
    refused(pdf_by_stream(&objects, all(7)), "too much").await;
    // A length that is only another reference, and the pieces that an encrypted file is cut into first.
    let mut round = page();
    round.extend([(5, stream(6)), (6, "6 0 R".into())]);
    refused(pdf_by_stream(&round, all(7)), "from one stream to another").await;
    objects[5] = (6, format!("7 x{}", " ".repeat(1_000_000)));
    refused(pdf_by_rows(&objects, "/Encrypt 9 0 R", |at| [all(6)(at), vec![(1, at(6)); 4_000]].concat()), "too much").await;
    // Each entry that names a place has it read again, also if nothing comes of it.
    objects[5] = (6, format!("[{}}}", "0 ".repeat(1_000_000)));
    let since = std::time::Instant::now();
    refused(pdf_by_stream(&objects, |at| [all(6)(at), vec![(1, at(6)); 2_000_000]].concat()), "take too long").await;
    assert!(since.elapsed().as_secs() < 60, "{:?}", since.elapsed());
}

/// A table can name a second one beside it, which only programs that know such streams read.
#[tokio::test]
async fn the_look_at_a_pdf_sees_the_second_table_beside_the_first() {
    let n = 20_000;
    let mut objects = page();
    objects.extend((5..n).map(|n| (n, format!("<</Length {} 0 R>>stream\n{WORDS}\nendstream", n + 1))));
    objects.push((n, "5".into()));
    // All that this one names is only there.
    let mut file = pdf_by_stream(&objects, |at| (0..=n).map(|i| (1, at(i.max(1)))).collect());
    let text = String::from_utf8_lossy(&file[file.len() - 40..]).into_owned();
    let beside = text.split("startxref\n").nth(1).unwrap().lines().next().unwrap().to_string();
    let old = file.len();
    file.extend(b"xref\n0 1\n0000000000 65535 f \ntrailer<</Size 1>>\n");
    let start = file.len();
    let trailer = format!("trailer<</Size {}/Root 1 0 R/Prev {old}/XRefStm {beside}>>", n + 1);
    file.extend(format!("xref\n0 1\n0000000000 65535 f \n{trailer}\nstartxref\n{start}\n%%EOF\n").bytes());
    let (error, text) = read_pdf(file).await;
    assert!(error && text.contains("from one stream to another"), "{text}");
}

/// Where a length stands can lead the look away from what the library reads.
#[tokio::test]
async fn a_small_pdf_is_not_read_however_the_length_of_its_packed_objects_is_given() {
    let content = format!("<</Length {}>>stream\n{WORDS}\nendstream", WORDS.len());
    let index: String = (20..620).map(|n| format!("{n} 0 ")).collect();
    let much = format!("{index}[{}]", "[]".repeat(40_000));
    // Objects 6 and 7 hold others. Those in 6 would take too much.
    let of = |length: &str, inside: &str, more: &str| {
        let mut objects = page();
        objects.push((5, content.clone()));
        objects.push((6, format!("<</Type/ObjStm/N 600/First {}/Length {length}>>stream\n{much}\nendstream", index.len())));
        objects.push((7, format!("<</Type/ObjStm/N 1/First 5/Length {}>>stream\n{inside}\nendstream", inside.len())));
        objects.push((8, more.into()));
        objects
    };
    let rows = |last: (u8, usize)| move |at: &dyn Fn(usize) -> usize| [vec![(0, 0)], (1..9).map(|n| (1, at(n))).collect(), vec![last]].concat();
    let n = much.len();
    // In a stream that comes later, also as the library reads it, with space and a sign before it.
    for length in [n.to_string(), format!("\n+{n}"), format!("\n +{n}")] {
        let (error, text) = read_pdf(pdf_by_stream(&of("9 0 R", &format!("9 0  {length}"), "7"), rows((2, 7)))).await;
        assert!(error && text.contains("too much"), "{length:?}: {text}");
    }
    // The number stands there twice, once with one that leads behind the end of the file.
    let twice = |wrong: usize| of("8 0 R", "9 0  7", &format!("{n}\nendobj\n8 0 obj\n{wrong}"));
    let second = format!("8 0 obj\n{n}\nendobj\n").len();
    for wrong in [n + 200, 90_000_000] {
        let file = pdf_by_stream(&twice(wrong), |at| rows((1, at(8) + second))(at));
        let (error, text) = read_pdf(file).await;
        assert!(error && text.contains("too much"), "{wrong}: {text}");
    }
    // Harmless ones are read in all these ways.
    let words = |length: &str, inside: &str| {
        let mut objects = of("9 0 R", inside, "7");
        objects[4] = (5, content.replace(&format!("/Length {}", WORDS.len()), &format!("/Length {length}")));
        objects.remove(5);
        objects
    };
    for inside in [format!("9 0  {}", WORDS.len()), format!("9 0  \n+{}", WORDS.len())] {
        let file = pdf_by_stream(&words("9 0 R", &inside), |at| (0..10).map(|n| match n { 0 | 6 => (0, 0), 9 => (2, 7), _ => (1, at(n)) }).collect());
        let (error, text) = read_pdf(file).await;
        assert!(!error && text.contains("Its words."), "{inside:?}: {text}");
    }
}

/// The library passes over what it does not find, and reads the rest.
#[tokio::test]
async fn a_pdf_with_a_wrong_place_in_its_table_is_still_read() {
    let content = |length: &str| format!("<</Length {length}>>stream\n{WORDS}\nendstream");
    let mut objects = page();
    objects.extend([(5, content(&WORDS.len().to_string())), (6, content("7 0 R")), (7, WORDS.len().to_string())]);
    // The place of 7 is that of another stream, or it is packed in one that is not there, or in one with another number.
    for last in [(1, 6), (2, 60), (2, 3)] {
        let file = pdf_by_stream(&objects, |at| [vec![(0, 0)], (1..7).map(|n| (1, at(n))).collect(), vec![if last.0 == 1 { (1, at(last.1)) } else { last }]].concat());
        let (error, text) = read_pdf(file).await;
        assert!(!error && text.contains("Its words."), "{last:?}: {text}");
    }
}

fn cut(text: &str) -> String {
    text.chars().take(200).collect()
}

#[tokio::test]
async fn a_page_that_names_a_colour_again_and_again_is_done_soon() {
    let mut r = Rig::new();
    let bytes = packed(&vec![b' '; 20_000_000]);
    let mut read = async |space: &str, uses: usize, says: &str| {
        let is_mask = space.starts_with("<<");
        let page = |uses: usize| format!("{}BT /F1 12 Tf 20 200 Td (Hi) Tj ET", if is_mask { "/C gs " } else { "/C cs " }.repeat(uses)).into_bytes();
        let named = if is_mask { format!("/ExtGState<</C<</SMask {space}>>>>") } else { format!("/ColorSpace<</C[{space}]>>") };
        let file = pdf_of("5 0 R", &[("", page(uses)), (says, bytes.clone())]);
        let part = b"/Resources<<";
        let at = file.windows(part.len()).position(|w| w == part).unwrap() + part.len();
        let file = [&file[..at], named.as_bytes(), &file[at..]].concat();
        // The places moved, and so did the table.
        let moved = file.len() - pdf_of("5 0 R", &[("", page(uses)), (says, bytes.clone())]).len();
        let table = file.windows(7).rposition(|w| w == b"xref\n0 ").unwrap();
        let text = String::from_utf8(file[table..].to_vec()).unwrap();
        let fixed: String = text.lines().enumerate().map(|(i, l)| match l.split_once(" 00000 n") {
            // Those after object 4, which holds this.
            Some((place, _)) if i >= 7 => format!("{:010} 00000 n \n", place.parse::<usize>().unwrap() + moved),
            _ if l.parse::<usize>().is_ok() => format!("{table}\n"),
            _ => format!("{l}\n"),
        }).collect();
        std::fs::write(r.root.join("a.pdf"), [&file[..table], fixed.as_bytes()].concat()).unwrap();
        r.call("Read", json!({"file_path": "a.pdf"})).await.unwrap().text
    };
    let since = std::time::Instant::now();
    let out = read("/ICCBased 6 0 R", 20_000, "/N 3/Filter/FlateDecode").await;
    assert!(out.contains("Hi") && !out.contains("could not be read"), "{out}");
    // The library also unpacks the function of a colour each time.
    let function = "/FunctionType 0/Domain[0 1]/Range[0 1]/Size[2]/BitsPerSample 8/Filter/FlateDecode";
    let out = read("/Separation/Spot/DeviceGray 6 0 R", 20_000, function).await;
    assert!(out.contains("could not be read"), "{out}");
    let out = read("/Separation/Spot/DeviceGray 6 0 R", 2, function).await;
    assert!(out.contains("Hi") && !out.contains("could not be read"), "{out}");
    // One that names it in many places is only unpacked once to weigh it.
    let many = format!("/Separation/Spot[{}]", format!("[{}]", "6 0 R ".repeat(8)).repeat(8));
    let before = std::time::Instant::now();
    let out = read(&many, 1, function).await;
    assert!(out.contains("could not be read") && before.elapsed().as_secs() < 10, "{:?} {out}", before.elapsed());
    // A mask is copied with each state, and all that is in it.
    let mask = format!("<</S/Alpha/K[{}]>>", "0 ".repeat(20_000));
    let out = read(&mask, 20_000, "/Filter/FlateDecode").await;
    assert!(out.contains("could not be read"), "{out}");
    let out = read(&mask, 2, "/Filter/FlateDecode").await;
    assert!(out.contains("Hi") && !out.contains("could not be read"), "{out}");
    assert!(since.elapsed().as_secs() < 60, "{:?}", since.elapsed());
}

#[tokio::test]
async fn a_folder_that_ignores_itself_is_searched_when_it_is_named() {
    let mut r = Rig::new();
    std::fs::create_dir(r.root.join(".git")).unwrap();
    r.put(".gitignore", "*.log\n");
    r.put(".venv/.gitignore", "*\n");
    r.put(".venv/lib/a.py", "def here");
    r.put("src/b.py", "def here");
    r.put("src/b.log", "def here");
    let grep = |path: Option<&str>| json!({"pattern": "def here", "path": path});
    assert_eq!(search(&mut r, "Grep", grep(None)).await.text, "src/b.py\n");
    assert_eq!(search(&mut r, "Grep", grep(Some("src"))).await.text, "src/b.py\n");
    for path in [".venv", ".venv/lib"] {
        assert_eq!(search(&mut r, "Grep", grep(Some(path))).await.text, ".venv/lib/a.py\n");
        assert_eq!(search(&mut r, "Glob", json!({"pattern": "*.py", "path": path})).await.text, ".venv/lib/a.py\n");
    }
}

/// Whether a command line ends in these words.
#[cfg(unix)]
fn runs(end: &str) -> bool {
    let all = std::process::Command::new("ps").args(["-axww", "-o", "args="]).output().unwrap();
    assert!(all.status.success());
    String::from_utf8_lossy(&all.stdout).lines().any(|l| l.trim_end().ends_with(end))
}

#[cfg(unix)]
async fn gone(end: &str) {
    let start = std::time::Instant::now();
    while runs(end) {
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "{end} goes on running");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// GNU timeout makes a process group of its own.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_time_limit_stops_also_what_made_a_group_of_its_own() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    let sleep = format!("sleep 31.{}", std::process::id());
    let command = format!("cd . && timeout 31.5 {sleep} 2>&1 | tail -5");
    let out = r.call("Bash", json!({"command": command, "timeout": 800})).await.unwrap();
    assert!(out.error && out.text.contains("Stopped after 800 ms"), "{}", out.text);
    gone(&sleep).await;
}

#[cfg(unix)]
#[tokio::test]
async fn what_a_command_leaves_running_is_stopped() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    let sleep = format!("sleep 32.{}", std::process::id());
    let command = format!("{sleep} >/dev/null 2>&1 & echo up");
    let out = r.call("Bash", json!({"command": command, "timeout": 2000})).await.unwrap();
    assert!(!out.error && out.text == "up\n", "{}", out.text);
    gone(&sleep).await;
}

/// Opening a named pipe waits until somebody writes to it.
#[cfg(unix)]
#[tokio::test]
async fn a_pipe_or_a_device_is_refused_instead_of_waited_for() {
    let mut r = Rig::new();
    let pipe = r.path("pipe.ipynb");
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let calls = [
        ("Read", json!({"file_path": pipe})),
        ("Grep", json!({"pattern": "x", "path": pipe})),
        ("Read", json!({"file_path": "/dev/null"})),
    ];
    for (tool, input) in calls {
        let call = r.call(tool, input.clone());
        let Ok(out) = tokio::time::timeout(std::time::Duration::from_secs(2), call).await else {
            // Lets the waiting thread go, or the test would never end.
            let _ = std::fs::write(&pipe, "");
            panic!("{tool} waits for the pipe");
        };
        let out = out.unwrap();
        assert!(out.error && out.text.contains("not a file"), "{tool} {input}: {}", out.text);
    }
}

/// With multiline, matches on neighbouring lines come as one block, however long.
#[tokio::test]
async fn showing_the_matches_of_a_long_block_is_quick() {
    let mut r = Rig::new();
    r.put("a.txt", &"ab cd\n".repeat(60_000));
    let input = json!({"pattern": "\\w+\\n?", "multiline": true, "-o": true, "output_mode": "content"});
    let start = std::time::Instant::now();
    let out = search(&mut r, "Grep", input).await.text;
    assert!(out.starts_with("a.txt:1:ab\na.txt:1:cd\na.txt:2:ab\n"), "{}", &out[..200]);
    assert!(out.contains("Stopped at the limit"));
    assert!(start.elapsed() < std::time::Duration::from_secs(3), "{:?}", start.elapsed());
}

#[tokio::test]
async fn grep_counts_every_match_in_a_line() {
    let mut r = Rig::new();
    r.put("a.txt", "aaa\r\nb\nxa\n");
    for multiline in [false, true] {
        let count = json!({"pattern": "a", "output_mode": "count", "multiline": multiline});
        assert_eq!(r.call("Grep", count).await.unwrap().text, "a.txt:4\n", "{multiline}");
    }
    // Pages of content are of lines, so they don't repeat any.
    let second = json!({"pattern": "a", "output_mode": "content", "head_limit": 1, "offset": 1});
    let out = r.call("Grep", second).await.unwrap().text;
    assert!(out.contains("a.txt:3:xa") && !out.contains("aaa"), "{out}");
    // With only the matches shown, they are what is counted.
    let one = json!({"pattern": "a", "output_mode": "content", "-o": true, "head_limit": 2, "offset": 3});
    let out = r.call("Grep", one).await.unwrap().text;
    assert!(out.contains("a.txt:3:a") && !out.contains("a.txt:1:"), "{out}");
    // A page can begin and end within a line.
    for (offset, lines) in [(0, 2), (2, 1)] {
        let page = json!({"pattern": "a", "output_mode": "content", "-o": true, "head_limit": 2, "offset": offset});
        let out = r.call("Grep", page).await.unwrap().text;
        assert_eq!(out.matches("a.txt:1:a").count(), lines, "{offset}: {out}");
    }
}

#[tokio::test]
async fn edit_does_not_make_a_file_larger_than_can_be_read() {
    let mut r = Rig::new();
    let p = r.put("a.txt", &"a".repeat(10_000));
    r.read("a.txt").await;
    let edit = json!({"file_path": p, "old_string": "a", "new_string": "b".repeat(10_000), "replace_all": true});
    let out = r.call("Edit", edit).await.unwrap();
    assert!(out.error && out.text.contains("larger than"), "{}", out.text);
    assert_eq!(r.text("a.txt").len(), 10_000);
}

/// Another agent may write between the moment a call is allowed and the moment it runs.
#[tokio::test]
async fn write_keeps_what_was_written_after_the_call_was_allowed() {
    let mut r = Rig::new();
    let p = r.put("a.txt", "old");
    r.read("a.txt").await;
    let tool = misan_harness::tools::base().into_iter().find(|t| t.spec().name == "Write").unwrap();
    let input = json!({"file_path": p, "content": "mine"});
    let call = misan_harness::model::ToolCall { id: "w".into(), name: "Write".into(), input };
    let cleared = r.guard.clear(tool, &call, 9).await.unwrap();
    r.put("a.txt", "theirs");
    let out = cleared.run().await;
    let out = r.guard.finished(out);
    assert!(out.error, "{}", out.text);
    assert_eq!(r.text("a.txt"), "theirs");
}

#[tokio::test]
async fn a_folder_inside_an_ignored_one_is_searched_in_full_when_it_is_named() {
    let mut r = Rig::new();
    std::fs::create_dir(r.root.join(".git")).unwrap();
    r.put(".git/info/exclude", "private/\n");
    r.put(".gitignore", "node_modules/\ndist/\n*.log\nbuild/*\n!build/kept/\n");
    r.put("node_modules/left/dist/index.js", "def here");
    r.put("private/sub/a.log", "def here");
    r.put("build/made/sub/a.log", "def here");
    r.put("build/kept/sub/a.log", "def here");
    r.put("build/kept/sub/a.py", "def here");
    r.put("src/b.py", "def here");
    r.put("src/b.log", "def here");
    let grep = |path: &str| json!({"pattern": "def here", "path": path});
    for (path, finds) in [
        ("node_modules", "node_modules/left/dist/index.js\n"), ("node_modules/left", "node_modules/left/dist/index.js\n"),
        ("private/sub", "private/sub/a.log\n"), ("build/made/sub", "build/made/sub/a.log\n"),
        // What a rule with ! takes back is not ignored, so the other rules still hold in it.
        ("build/kept/sub", "build/kept/sub/a.py\n"), ("src", "src/b.py\n"),
    ] {
        assert_eq!(search(&mut r, "Grep", grep(path)).await.text, finds, "{path}");
        assert_eq!(search(&mut r, "Glob", json!({"pattern": "**/*", "path": path})).await.text, finds, "{path}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(r.root.join("node_modules/left"), r.root.join("link")).unwrap();
        assert_eq!(search(&mut r, "Grep", grep("link")).await.text, "node_modules/left/dist/index.js\n");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn searches_say_when_a_folder_could_not_be_opened() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut r = Rig::new();
    r.put("shut/a.txt", "needle");
    let shut = r.root.join("shut");
    let may = |mode| std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(mode)).unwrap();
    may(0o000);
    // Root opens it all the same.
    if std::fs::read_dir(&shut).is_err() {
        let grep = search(&mut r, "Grep", json!({"pattern": "needle"})).await.text;
        assert!(grep.starts_with("No matches found.\n[1 folder or file could not be opened"), "{grep}");
        let glob = search(&mut r, "Glob", json!({"pattern": "**/*.txt"})).await.text;
        assert!(glob.contains("[1 folder or file could not be opened"), "{glob}");
    }
    may(0o755);
}

#[tokio::test]
async fn bash_shows_the_last_characters_though_something_keeps_its_output_open() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    // Half of a character waits for the other half, which never comes while the pipe is open.
    let out = r.call("Bash", json!({"command": "printf 'price: 5 \\xe2\\x82'; sleep 30 &"})).await.unwrap();
    assert!(out.text.starts_with("price: 5 \u{fffd}"), "{}", out.text);
}

#[tokio::test]
async fn notebook_edit_keeps_what_was_written_after_the_call_was_allowed() {
    let mut r = Rig::new();
    let book = |text: &str| {
        let cell = json!({"cell_type": "markdown", "id": "x", "metadata": {}, "source": [text]});
        json!({"cells": [cell], "metadata": {}, "nbformat": 4, "nbformat_minor": 5}).to_string()
    };
    let p = r.put("a.ipynb", &book("old"));
    r.read("a.ipynb").await;
    let tool = misan_harness::tools::base().into_iter().find(|t| t.spec().name == "NotebookEdit").unwrap();
    let input = json!({"notebook_path": p, "cell_id": "x", "new_source": "mine"});
    let call = misan_harness::model::ToolCall { id: "n".into(), name: "NotebookEdit".into(), input };
    let cleared = r.guard.clear(tool, &call, 9).await.unwrap();
    r.put("a.ipynb", &book("theirs"));
    let out = cleared.run().await;
    let out = r.guard.finished(out);
    assert!(out.error && out.text.contains("changed just now"), "{}", out.text);
    assert_eq!(r.text("a.ipynb"), book("theirs"));
}

#[cfg(unix)]
#[tokio::test]
async fn saving_keeps_the_other_names_of_a_file_and_leaves_one_that_may_not_be_written() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut r = Rig::new();
    let edit = |p: &str| json!({"file_path": p, "old_string": "old", "new_string": "new"});
    let p = r.put("a.txt", "old\n");
    std::fs::hard_link(&p, r.root.join("b.txt")).unwrap();
    r.read("a.txt").await;
    let out = r.call("Edit", edit(&p)).await.unwrap();
    assert!(!out.error, "{}", out.text);
    assert_eq!((r.text("a.txt"), r.text("b.txt")), ("new\n".into(), "new\n".into()));
    let p = r.put("c.txt", "old\n");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
    r.read("c.txt").await;
    // Root may write it all the same.
    if std::fs::OpenOptions::new().write(true).open(&p).is_err() {
        let out = r.call("Edit", edit(&p)).await.unwrap();
        assert!(out.error && out.text.contains("Can't write"), "{}", out.text);
        assert_eq!(r.text("c.txt"), "old\n");
    }
}

#[tokio::test]
async fn null_counts_as_not_used_inside_the_arguments_too() {
    let mut r = Rig::new();
    let tool = std::sync::Arc::new(misan_harness::tools::talk::AskUserQuestion::new(r.user.clone()));
    let options = json!([{"label": "a", "description": null}, {"label": "b"}]);
    let input = json!({"questions": [{"question": "Which?", "options": options, "multi_select": null}]});
    let call = misan_harness::model::ToolCall { id: "q".into(), name: "AskUserQuestion".into(), input };
    r.user.chosen.lock().unwrap().push_back(vec!["a".into()]);
    let cleared = r.guard.clear(tool, &call, 1).await.unwrap_or_else(|e| panic!("{}", e.message));
    let out = cleared.run().await;
    let out = r.guard.finished(out);
    assert!(!out.error && out.text.contains("Answer: a"), "{}", out.text);
}

/// Issue 191: such a program wrote over the window, was stopped by the system, and the call never came to an end.
#[cfg(unix)]
#[tokio::test]
async fn a_command_has_no_terminal_to_ask_on() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    let out = r.call("Bash", json!({"command": "(read x < /dev/tty) 2>/dev/null && echo asked; echo \"$GIT_TERMINAL_PROMPT\"; ps -o pid=,sid= -p $$"})).await.unwrap();
    let words: Vec<_> = out.text.split_whitespace().collect();
    assert!(!out.text.contains("asked") && words[0] == "0" && words[1] == words[2], "{}", out.text);
}

/// Of issue 206: that a program crashed read like any unknown end.
#[cfg(unix)]
#[tokio::test]
async fn a_signal_that_ended_a_command_is_named() {
    let mut r = Rig::with(|s| s.allow("Bash").unwrap());
    r.user.will(Answer::Yes);
    let out = r.call("Bash", json!({"command": "kill -SEGV $$"})).await.unwrap();
    assert!(out.error && out.text.contains("signal 11 (segmentation fault)"), "{}", out.text);
}
