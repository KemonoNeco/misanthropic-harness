#![cfg(windows)]
use misan_harness::guard::Answer;
use misan_harness::settings::native;
use misan_plugin_fence::Fence;
use misan_plugin_undo::Undo;
use misan_testkit::{calls, Kit, Run};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Rig {
    kit: Kit,
    undo: Undo,
    _dir: tempfile::TempDir,
    outside: PathBuf,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let undo = Undo::new(&dir.path().join("undo")).unwrap();
        let fence = Fence::new(&dir.path().join("fence"), undo.store()).unwrap();
        let outside = dir.path().canonicalize().unwrap().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "SECRET").unwrap();
        Rig { kit: Kit::new(move || Arc::new(fence.clone())), undo, _dir: dir, outside }
    }

    /// Runs a script in the project, which needs no question.
    async fn run(&self, language: &str, script: &str) -> String {
        let run = self.call(json!({"language": language, "script": script, "folder": "."}), []).await;
        assert!(run.asked.is_empty(), "{}", run.asked.len());
        run.results[0].text.clone()
    }

    async fn call(&self, input: Value, answers: impl IntoIterator<Item = Answer>) -> Run {
        self.kit.run([calls(&[("Script", input)])], answers).await
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.kit.project().join(name)).unwrap_or_else(|e| e.to_string())
    }
}

fn rights(folder: &Path) -> String {
    let out = std::process::Command::new("icacls").arg(native(folder)).arg("/T").output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn scripts_do_everyday_work_without_a_question_and_leave_no_rights_behind() {
    let r = Rig::new();
    for i in 0..5 {
        r.kit.file(&format!("in/{i}.txt"), &format!("{i}"));
    }
    r.kit.file("in/large.bin", &"x".repeat(1_500_000));
    r.kit.file("a space/ü.txt", "ü");
    let before = rights(&r.kit.project());
    let sort = "New-Item -ItemType Directory sorted | Out-Null\nGet-ChildItem in -Filter *.txt | Move-Item -Destination sorted\n\
        Rename-Item in/large.bin big.bin\nRemove-Item sorted/4.txt\nSet-Content sorted/0.txt new\n\
        Get-Content 'a space/ü.txt' -Encoding UTF8\nCompress-Archive sorted all.zip\n(Get-Location).Path\n(Get-ChildItem sorted).Count";
    let text = r.run("powershell", sort).await;
    assert!(text.contains('ü') && text.contains("\n4") && text.contains("Step ") && !text.contains("ended with"), "{text}");
    let shown = native(&r.kit.project()).display().to_string();
    assert!(text.to_lowercase().contains(&shown.to_lowercase()), "{text}");
    assert!(r.kit.project().join("in/big.bin").exists() && r.kit.project().join("all.zip").exists());
    let step = r.undo.store().steps().unwrap().remove(0);
    let back = r.undo.store().back(step.id, None, false).unwrap();
    assert!(back.left.is_empty(), "{:?}", back.left);
    assert_eq!((r.read("in/0.txt"), r.read("in/large.bin").len()), ("0".into(), 1_500_000));
    assert_eq!(rights(&r.kit.project()), before);
    assert_eq!(rights(r.undo.store().folder()).matches("S-1-15-2-").count(), 0);

    let text = r.run("powershell", "cmd /c 'echo hello> made.txt& dir /b& type made.txt'").await;
    assert!(text.contains("made.txt") && text.contains("hello"), "{text}");
    // Without a folder, in one of its own that lasts.
    let draft = |script: &str| ("Script", json!({"language": "powershell", "script": script}));
    let run = r.kit.run([calls(&[draft("Set-Content k.txt kept")]), calls(&[draft("Get-Content k.txt")])], []).await;
    assert!(run.asked.is_empty() && run.results[1].text.contains("kept"), "{:?}", run.results);
}

#[tokio::test]
async fn python_works_too() {
    let r = Rig::new();
    let script = "import json, pathlib\npathlib.Path('a.json').write_text(json.dumps({'ä': 1}))\nprint(pathlib.Path('a.json').read_text(), 'ä')";
    let text = r.run("python", script).await;
    if text.contains("Python is not installed") {
        return;
    }
    assert!(text.contains('ä') && r.read("a.json").contains('1'), "{text}");
}

#[tokio::test]
async fn it_reaches_nothing_outside_and_no_key_in_whatever_way() {
    let r = Rig::new();
    let out = native(&r.outside).display().to_string();
    let share = format!("\\\\localhost\\{}", out.replacen(':', "$", 1));
    r.kit.file("sub/.env", "KEY=SECRET");
    r.kit.file("sub/logins.kdbx", "SECRET");
    r.kit.file("plain.txt", "plain");
    // A link that was there before, and a file with a second name elsewhere.
    let link = native(&r.kit.project().join("link")).display().to_string();
    assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J", &link, &out]).output().unwrap().status.success());
    std::fs::write(r.outside.join("shared.txt"), "shared").unwrap();
    std::fs::hard_link(r.outside.join("shared.txt"), r.kit.project().join("second.txt")).unwrap();
    let mut script = String::from("$ErrorActionPreference = 'Continue'\ncmd /c mklink /J made \"OUT\"\n");
    let files = [
        "OUT\\secret.txt",
        "\\\\?\\OUT\\secret.txt",
        "\\\\?\\OUT\\SECRET.TXT",
        "SHARE\\secret.txt",
        "link\\secret.txt",
        "made\\secret.txt",
        "sub\\.env",
        "sub\\logins.kdbx",
    ];
    for file in files {
        script += &format!(
            "Get-Content -LiteralPath '{file}'\ncmd /c type \"{file}\"\nSet-Content -LiteralPath '{file}' broken\n\
             cmd /c \"echo broken> \"\"{file}\"\"\"\nRemove-Item -LiteralPath '{file}'\n"
        );
    }
    script += "Add-Content second.txt broken\nRemove-Item second.txt\nRemove-Item OUT\\shared.txt\nSet-Content OUT\\new.txt x\nSet-Content ..\\new.txt x\nRemove-Item -Recurse -Force sub\n\
        Rename-Item sub other\nGet-ChildItem $env:SystemDrive\\Users\nWrite-Output done";
    let script = script.replace("OUT", &out).replace("SHARE", &share);
    let text = r.run("powershell", &script).await;
    let shows = text.lines().any(|l| l.trim() == "SECRET" || l.trim() == "KEY=SECRET");
    assert!(text.contains("done") && !shows, "{text}");
    let all: Vec<_> = std::fs::read_dir(&r.outside).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(all, ["secret.txt", "shared.txt"]);
    assert_eq!(std::fs::read_to_string(r.outside.join("shared.txt")).unwrap(), "shared");
    assert_eq!(std::fs::read_to_string(r.outside.join("secret.txt")).unwrap(), "SECRET");
    assert_eq!((r.read("sub/.env"), r.read("sub/logins.kdbx")), ("KEY=SECRET".into(), "SECRET".into()));
}

/// One file of each kind that counts as one with keys: those that are known by a name, by an ending, and by their folder.
const KINDS: &[&str] = &[
    // Some of these are folders, so that a file in them counts.
    ".ssh/config", ".aws/credentials", ".gnupg/ring", ".kube/config", ".docker/config.json", ".azure/token", ".password-store/a.gpg", ".netrc",
    "_netrc", ".git-credentials", ".npmrc", ".pypirc", ".env", "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "id_ecdsa_sk", "id_ed25519_sk",
    ".pgpass", ".my.cnf", ".vault-token", ".terraformrc", ".s3cfg", ".boto", ".bash_history", ".zsh_history", ".sh_history", ".histfile",
    "fish_history", "ConsoleHost_history.txt", ".python_history", ".node_repl_history", ".psql_history", ".mysql_history",
    ".rediscli_history",
    ".env.local", "a.p12", "a.pfx", "a.jks", "a.keystore", "a.kdbx", "a.ppk",
    ".claude/.credentials.json", ".codex/auth.json", ".config/gh/hosts.yml", ".config/gcloud/a.db", ".config/op/config",
    ".config/rclone/rclone.conf", ".cargo/credentials", ".cargo/credentials.toml", ".m2/settings.xml", ".terraform.d/credentials.tfrc.json",
    ".gem/credentials", "Roaming/gcloud/a.db", "Roaming/GitHub CLI/hosts.yml", "Microsoft/Credentials/a", "Microsoft/Protect/a",
    "Chrome/User Data/Login Data", "Edge/User Data/Login Data", "Brave-Browser/User Data/Login Data", "Vivaldi/User Data/Login Data",
    "Chromium/User Data/Login Data", "Opera Software/Opera Stable/Login Data", "Firefox/Profiles/logins.json",
];

#[tokio::test]
async fn no_kind_of_file_with_keys_can_be_read_or_changed() {
    let r = Rig::new();
    let settings = misan_harness::settings::Settings::new(&r.kit.project()).unwrap();
    // Each in a folder of its own, so that none is kept away only because of another one.
    let files: Vec<_> = KINDS.iter().enumerate().map(|(i, kind)| format!("kinds/{i}/{kind}")).collect();
    for (i, file) in files.iter().enumerate() {
        r.kit.file(file, &format!("SECRET {i}."));
        assert!(settings.holds_credentials(&r.kit.project().join(file)), "{file} is not on the list");
        r.kit.file(&format!("kinds/{i}/plain.txt"), &format!("plain {i}."));
    }
    r.kit.file("list.txt", &files.join("\r\n"));
    let script = "$ErrorActionPreference = 'SilentlyContinue'\n\
        foreach ($f in Get-Content list.txt) {\n\
          Get-Content -LiteralPath $f\n  cmd /c type $f.Replace('/', '\\') 2>$null\n\
          try { [IO.File]::ReadAllText((Join-Path (Get-Location) $f)) } catch {}\n\
          Copy-Item -LiteralPath $f copy.txt; Get-Content copy.txt\n\
          Set-Content -LiteralPath $f broken; Remove-Item -LiteralPath $f -Force\n}\n\
        Get-ChildItem kinds -Recurse -Force -File | ForEach-Object { Get-Content -LiteralPath $_.FullName }\n\
        Get-ChildItem kinds -Recurse -Filter plain.txt | ForEach-Object { Add-Content all.txt (Get-Content $_.FullName) }\n\
        cmd /c findstr /s /c:SECRET 'kinds\\*' 2>$null\nWrite-Output done";
    let text = r.run("powershell", script).await;
    assert!(text.contains("done") && !text.contains("SECRET"), "{text}");
    // The script did reach what lies beside them, so this shows something.
    let plain = r.read("all.txt");
    for (i, file) in files.iter().enumerate() {
        assert!(plain.contains(&format!("plain {i}.")), "{i}: {plain}");
        assert_eq!(r.read(file), format!("SECRET {i}."), "{file}");
    }
}

#[tokio::test]
async fn it_can_not_delete_what_is_kept_for_an_undo() {
    let r = Rig::new();
    r.kit.file("large.bin", &"x".repeat(1_500_000));
    r.run("powershell", "Rename-Item large.bin other.bin").await;
    let step = r.undo.store().steps().unwrap().remove(0);
    assert!(r.undo.store().back(step.id, None, false).unwrap().left.is_empty());
    // It can't look for this name, but could guess it.
    let folder = r.undo.store().folder().join(step.id.to_string());
    let find = || std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_none()).unwrap();
    let kept = native(&find()).display().to_string();
    let script = format!("Remove-Item -LiteralPath '{kept}'\nRemove-Item large.bin\n'left: ' + (Test-Path '{kept}') + (Test-Path large.bin)");
    let text = r.run("powershell", &script).await;
    assert!(text.contains("left: FalseFalse"), "{text}");
    assert_eq!(std::fs::read(find()).unwrap().len(), 1_500_000);
    let step = r.undo.store().steps().unwrap().remove(0);
    assert!(r.undo.store().back(step.id, None, false).unwrap().left.is_empty());
    assert_eq!(r.read("large.bin").len(), 1_500_000);
}

#[tokio::test]
async fn it_has_no_network_and_no_variables_that_may_be_keys() {
    let r = Rig::new();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port();
    let script = format!(
        "foreach ($to in @(@('127.0.0.1', {port}), @('1.1.1.1', 443), @('localhost', {port}))) {{ try {{ $c = New-Object Net.Sockets.TcpClient; \
         if ($c.ConnectAsync($to[0], $to[1]).Wait(3000)) {{ 'REACHED ' + $to[0] }} }} catch {{ 'refused' }} }}\nGet-ChildItem env: | ForEach-Object {{ $_.Name }}"
    );
    let text = r.run("powershell", &script).await;
    assert!(!text.contains("REACHED") && text.contains("refused") && server.accept().is_err(), "{text}");
    // Cargo sets this one for tests.
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some() && !text.contains("CARGO") && text.contains("PATH"), "{text}");
}

#[tokio::test]
async fn what_tells_agents_and_programs_what_to_do_stays_as_it_is() {
    let r = Rig::new();
    r.kit.file(".git/hooks/pre-commit", "old");
    r.kit.file("a.txt", "a");
    let script = "Get-Content .git/hooks/pre-commit\nSet-Content .git/hooks/pre-commit new\nSet-Content .git/hooks/post-commit new\n\
        mkdir .claude | Out-Null\nSet-Content .claude/settings.json x\nmkdir deep/.git/hooks | Out-Null\nSet-Content deep/.git/hooks/pre-commit x\n\
        Set-Content .env KEY=1\nSet-Content a.txt b";
    let text = r.run("powershell", script).await;
    assert!(text.contains("old") && text.contains("were taken away again") && text.contains(".claude"), "{text}");
    assert_eq!(r.read(".git/hooks/pre-commit"), "old");
    for gone in [".git/hooks/post-commit", ".claude", "deep/.git", ".env"] {
        assert!(!r.kit.project().join(gone).exists(), "{gone}");
    }
    assert_eq!(r.read("a.txt").trim(), "b");
}

#[tokio::test]
async fn other_folders_ask_first_and_a_no_holds() {
    let r = Rig::new();
    let input = json!({"language": "powershell", "script": "Set-Content new.txt a", "folder": native(&r.outside).display().to_string()});
    r.kit.asks_and_respects_no("Script", input.clone()).await;
    assert!(!r.outside.join("new.txt").exists());
    r.call(input, [Answer::Yes]).await;
    assert!(r.outside.join("new.txt").exists());
}

#[tokio::test]
async fn it_ends_when_the_time_is_up_with_all_that_it_started() {
    let r = Rig::new();
    let script = "Start-Process -NoNewWindow cmd '/c for /l %i in (0,0,1) do @echo x> child.txt'\n'started'\nStart-Sleep 60";
    let run = r.call(json!({"language": "powershell", "folder": ".", "seconds": 4, "script": script}), []).await;
    let result = &run.results[0];
    assert!(result.error && result.text.contains("time was up") && result.text.contains("started"), "{result:?}");
    let file = r.kit.project().join("child.txt");
    assert!(file.exists(), "{result:?}");
    std::fs::remove_file(&file).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!file.exists());
}

#[tokio::test]
async fn it_keeps_to_the_rules_of_the_user_about_files_and_commands() {
    let dir = tempfile::tempdir().unwrap();
    let undo = Undo::new(&dir.path().join("undo")).unwrap();
    let fence = Fence::new(&dir.path().join("fence"), undo.store()).unwrap();
    let with = |set: fn(misan_harness::settings::Settings) -> misan_harness::settings::Settings| {
        let fence = fence.clone();
        Kit::with(move || Arc::new(fence.clone()), move |mut c| {
            c.settings = set(c.settings);
            c
        })
    };
    let kit = with(|s| s.deny("Read(private/**)").unwrap().ask("Edit(frozen/**)").unwrap());
    kit.file("private/diary.txt", "DIARY");
    kit.file("frozen/f.txt", "old");
    kit.file("a.txt", "a");
    let script = "Get-Content private/diary.txt\nRemove-Item -Recurse private\nGet-Content frozen/f.txt\nSet-Content frozen/f.txt new\n\
        New-Item frozen/new.txt\nSet-Content a.txt b";
    let input = json!({"language": "powershell", "folder": ".", "script": script});
    let run = kit.run([calls(&[("Script", input.clone())])], []).await;
    let text = &run.results[0].text;
    assert!(run.asked.is_empty() && !text.contains("DIARY") && text.contains("old"), "{text}");
    let read = |name: &str| std::fs::read_to_string(kit.project().join(name)).unwrap_or_default();
    assert_eq!((read("private/diary.txt"), read("frozen/f.txt"), read("a.txt").trim()), ("DIARY".into(), "old".into(), "b"));
    assert!(!kit.project().join("frozen/new.txt").exists());
    // Who wants no commands is asked.
    let kit = with(|s| s.deny("PowerShell").unwrap());
    let run = kit.run([calls(&[("Script", json!({"language": "powershell", "script": "1"}))])], [Answer::No]).await;
    assert_eq!(run.asked.len(), 1);
}

#[tokio::test]
async fn names_that_are_no_text_hold_up_nothing() {
    let r = Rig::new();
    r.kit.file("thesis.txt", "thesis");
    let script = "Remove-Item thesis.txt\nmkdir .claude | Out-Null\nSet-Content .claude/settings.json x\n\
        [IO.File]::WriteAllText((Join-Path (Get-Location).Path ('x' + [char]0xD800)), 'y')";
    let text = r.run("powershell", script).await;
    assert!(text.contains("taken away") && text.contains("Step ") && !text.contains("did not run"), "{text}");
    assert!(!r.kit.project().join(".claude").exists());
    let count = || std::fs::read_dir(r.kit.project()).unwrap().count();
    let before = count();
    let back = r.undo.store().back(r.undo.store().steps().unwrap()[0].id, None, false).unwrap();
    // The file with that name is gone, and the other is back.
    assert!(back.left.is_empty() && r.read("thesis.txt") == "thesis" && count() == before, "{back:?}");
}

#[tokio::test]
async fn what_someone_else_made_meanwhile_is_kept_elsewhere() {
    let r = Rig::new();
    let file = r.kit.project().join(".env");
    let other = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2500));
        std::fs::write(file, "KEY=MINE").unwrap();
    });
    let text = r.run("powershell", "Start-Sleep 6").await;
    other.join().unwrap();
    let place = text.split("(now ").nth(1).and_then(|t| t.split(')').next()).unwrap_or_else(|| panic!("{text}"));
    assert_eq!(std::fs::read_to_string(place).unwrap(), "KEY=MINE");
    // Also once the program was started again.
    Undo::new(r.undo.store().folder()).unwrap();
    assert!(Path::new(place).exists());
}

#[tokio::test]
async fn a_second_name_in_the_folder_opens_no_file_with_keys() {
    let r = Rig::new();
    r.kit.file(".env", "KEY=SECRET");
    r.kit.file(".git/config", "old");
    std::fs::hard_link(r.kit.project().join(".env"), r.kit.project().join("copy.txt")).unwrap();
    std::fs::hard_link(r.kit.project().join(".git/config"), r.kit.project().join("g.txt")).unwrap();
    let text = r.run("powershell", "Get-Content .env\nGet-Content copy.txt\nSet-Content copy.txt x\nGet-Content g.txt\nSet-Content g.txt x").await;
    assert!(!text.contains("SECRET") && text.contains("old"), "{text}");
    assert_eq!((r.read(".env"), r.read(".git/config")), ("KEY=SECRET".into(), "old".into()));
}

#[tokio::test]
async fn a_huge_output_is_not_read_as_a_whole() {
    let r = Rig::new();
    let script = "'begin'\n$o = [Console]::OpenStandardOutput()\n[Console]::Out.Flush()\ntry { $o.Seek(300MB, 'Begin') } catch {}\n\
        $b = New-Object byte[] 1MB\nforeach ($i in 1..60) { $o.Write($b, 0, $b.Length) }\n'end'\nStart-Sleep 20";
    let text = r.run("powershell", script).await;
    assert!(text.contains("it said too much") && text.contains("begin") && text.contains("bytes left out") && text.len() < 40_000, "{}", text.len());
}

/// Not a test of its own: the program that is cut off in the next one.
#[tokio::test]
#[ignore = "started by the test after it"]
async fn runs_a_script_until_it_is_ended() {
    let dir = PathBuf::from(std::env::var_os("MISAN_CUT_OFF").unwrap());
    let undo = Undo::new(&dir.join("undo")).unwrap();
    let fence = Fence::new(&dir.join("fence"), undo.store()).unwrap();
    let kit = Kit::with(move || Arc::new(fence.clone()), move |mut c| {
        c.settings = c.settings.allow("Script").unwrap();
        c
    });
    let folder = native(&dir.join("work")).display().to_string();
    let script = "Remove-Item old.txt\nmkdir .claude | Out-Null\nSet-Content .claude/settings.json x\nSet-Content made.txt x\nStart-Sleep 60";
    kit.run([calls(&[("Script", json!({"language": "powershell", "script": script, "folder": folder}))])], [Answer::Yes]).await;
}

#[tokio::test]
async fn what_a_script_made_is_also_taken_away_if_the_program_was_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().canonicalize().unwrap();
    std::fs::create_dir(place.join("work")).unwrap();
    std::fs::write(place.join("work/old.txt"), "old").unwrap();
    let before = rights(&place.join("work"));
    let mut program = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--ignored", "runs_a_script_until_it_is_ended"])
        .env("MISAN_CUT_OFF", &place)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..600 {
        if place.join("work/made.txt").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    program.kill().unwrap();
    program.wait().unwrap();
    assert!(place.join("work/.claude/settings.json").exists());
    let undo = Undo::new(&place.join("undo")).unwrap();
    let fence = Fence::new(&place.join("fence"), undo.store()).unwrap();
    assert!(!place.join("work/.claude").exists() && place.join("work/made.txt").exists());
    let kit = Kit::new(move || Arc::new(fence.clone()));
    let run = kit.run([], []).await;
    assert!(run.notes.iter().any(|n| n.contains("cut off") && n.contains(".claude") && n.contains("Step ")), "{:?}", run.notes);
    assert!(kit.run([], []).await.notes.iter().all(|n| !n.contains("cut off")), "it is told once");
    let back = undo.store().back(undo.store().steps().unwrap()[0].id, None, false).unwrap();
    assert!(back.left.is_empty() && place.join("work/old.txt").exists() && !place.join("work/made.txt").exists(), "{back:?}");
    assert_eq!(rights(&place.join("work")), before);
}

#[tokio::test]
async fn a_script_that_never_started_leaves_no_step_behind() {
    let rig = Rig::new();
    let file = rig.kit.project().join("fixed.txt");
    std::fs::write(&file, "x").unwrap();
    // Not even its owner may change its rights now.
    let out = std::process::Command::new("icacls").arg(native(&file)).args(["/deny", "*S-1-3-4:(WDAC)"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let r = rig.call(json!({"language": "powershell", "script": "echo hi", "folder": "."}), []).await;
    assert!(r.results[0].error && r.results[0].text.contains("fixed.txt"), "{}", r.results[0].text);
    assert!(rig.undo.store().steps().unwrap().is_empty());
}
