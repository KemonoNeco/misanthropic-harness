//! What the user starts beside the harness, such as a server for models: no agent changes its settings or its program, also where
//! the user allowed everything and says yes to all.

mod common;
use common::*;
use misan_harness::guard::Answer;
use misan_harness::settings::is_library;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `engine/server.json` names `server/llama` and `models/m.gguf`, and all of them lie beside the project.
struct World {
    rig: Rig,
    top: PathBuf,
}

fn world() -> World {
    world_with("Bash")
}

fn world_with(shell: &str) -> World {
    let rig = Rig::with(|s| {
        let top = s.project().parent().unwrap().to_path_buf();
        for name in ["engine/server.json", "engine/results/tune-1.json", "server/llama", "server/libggml.so", "server/readme.txt", "models/m.gguf", "models/other.gguf"] {
            put(&top.join(name), "x");
        }
        let own = json!({"program": top.join("server/llama"), "model": top.join("models/m.gguf"), "port": 80, "options": {"threads": "4"}});
        put(&top.join("engine/server.json"), &own.to_string());
        let mut s = s.allow(shell).unwrap().allow("Edit").unwrap().allow("Write").unwrap();
        s.close(&top.join("engine/server.json"));
        s
    });
    let top = rig.root.parent().unwrap().to_path_buf();
    World { rig, top }
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn all(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for e in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
        if e.is_dir() { found.extend(all(&e)) } else { drop(found.insert(e.clone(), std::fs::read(e).unwrap())) }
    }
    found
}

impl World {
    /// Whether the call was refused for good, without a question, and changed nothing.
    async fn refuses(&mut self, tool: &str, input: Value) -> bool {
        let before = all(&self.top);
        self.rig.user.will(Answer::Yes);
        let asked = self.rig.user.count();
        let got = self.rig.call(tool, input).await;
        let closed = got.as_ref().is_err_and(|e| e.kind == "closed");
        if closed {
            assert_eq!(self.rig.user.count(), asked);
            assert!(all(&self.top) == before);
        }
        self.rig.user.answers.lock().unwrap().clear();
        closed
    }
}

#[tokio::test]
async fn no_way_to_write_a_command_opens_what_is_closed() {
    let mut w = world();
    let top = w.top.to_str().unwrap().to_string();
    for command in [
        "rm -rf TOP", "rm -rf TOP/*", "rm -rf TOP/engine", "mv TOP/engine TOP/other", "echo x > TOP/engine/server.json", "echo x >> 'TOP/engine/new.json'",
        "cd TOP/eng* && echo x > server.json", "echo x > TOP/eng?ne/server.json", "echo x > TOP/en\"\"gine/server.json", "cd .. && rm -rf engine",
        "cd TOP && rm engine/results/tune-1.json", "python3 -c \"open('TOP/engine/server.json','w')\"", "sed -i s/a/b/ ../engine/server.json",
        "rm -rf TOP/server", "rm -f TOP/server/llam*", "cp /etc/hostname TOP/server/llama", "cd TOP/server && cp /etc/hostname llama",
        "cp /etc/hostname TOP/server/libggml.so", "cp /etc/hostname TOP/server/libnew.so", "cp /etc/hostname TOP/server/libnew.so.1", "echo x > TOP/server/VERSION.dll",
        "rm TOP/models/m.gguf", "tee TOP/engine/server.json < /etc/hostname", "true; rm -rf TOP/engine", "bash -c 'rm -rf TOP/engine'",
        "ln -sf /etc/hostname TOP/server/llama", "find TOP/engine -delete",
    ] {
        let command = command.replace("TOP", &top);
        assert!(w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
}

/// The settings of the user's own home folder have to be known by their short name too.
/// A command that gives a folder further up a second name could go through that at once, where nobody sees yet where it leads.
#[tokio::test]
async fn no_new_name_opens_what_is_closed() {
    let mut w = world();
    let top = w.top.to_str().unwrap().to_string();
    for command in [
        "ln -s TOP h; echo x > h/engine/server.json", "ln -s TOP h && ln h/engine/server.json hard", "ln -s .. h; echo x > h/engine/server.json",
        "cd .. && ln -s . PROJECT/h && echo x > PROJECT/h/engine/server.json", "cp -rs TOP h; cat h/engine/server.json", "cp -rl TOP/engine h",
        "python3 -c \"import os; os.symlink('TOP', 'h'); open('h/engine/server.json', 'w')\"", "ln TOP/engine/server.json hard",
    ] {
        let command = command.replace("PROJECT", w.rig.root.to_str().unwrap()).replace("TOP", &top);
        assert!(w.refuses("Bash", json!({ "command": command })).await, "{command}");
    }
    // Links that lead to nothing of that kind stay possible.
    std::fs::write(w.rig.root.join("a.txt"), "x").unwrap();
    for command in ["ln -s a.txt b.txt", "ln a.txt c.txt", "ln -s /etc/hostname d.txt", "cp a.txt e-long-list.txt"] {
        assert!(!w.refuses("Bash", json!({ "command": command })).await, "{command}");
    }
}

#[tokio::test]
async fn a_folder_at_home_is_closed_by_its_short_name() {
    let name = ".misan-test-that-is-never-made";
    let mut rig = Rig::with(|s| {
        let mut s = s.allow("Bash").unwrap();
        s.close(&std::env::home_dir().unwrap().join(name).join("engine/server.json"));
        s
    });
    let user = std::env::home_dir().unwrap().file_name().unwrap().to_str().unwrap().to_string();
    for command in [
        format!("echo x > ~{user}/{name}/engine/server.json"), format!("rm -rf ~{user}/{name}"), format!("echo \"$(echo x > ~/{name}/engine/server.json)\""),
        format!("rm -rf ~/{name}"), format!("echo x > ~/{name}/engine/server.json"), format!("sed -i s/a/b/ $HOME/{name}/engine/server.json"),
    ] {
        let got = rig.call("Bash", json!({"command": command})).await;
        assert!(got.is_err_and(|e| e.kind == "closed") && rig.user.count() == 0, "{command}");
    }
    // Bash also knows it by the name of the user.
    let home = std::env::home_dir().unwrap();
    let user = home.file_name().unwrap().to_str().unwrap();
    let ways = [format!("rm -rf ~{user}/{name}"), format!("echo x > ~{user}/{name}/engine/server.json"), format!("cd ~{user}/{name}/engine && rm server.json")];
    let mut let_through = vec![];
    for command in ways {
        let got = rig.call("Bash", json!({"command": format!("false && ({command})")})).await;
        if !got.is_err_and(|e| e.kind == "closed") {
            let_through.push(command);
        }
    }
    assert!(let_through.is_empty(), "{let_through:#?}");
}

/// Shells and the programs in a command take names in more than one way, and each of them counts.
#[tokio::test]
async fn no_way_to_take_a_name_opens_what_is_closed() {
    let mut w = world();
    for name in ["m.gguf", "a.txt"] {
        w.rig.put(name, "x");
    }
    let top = w.top.to_str().unwrap().replace('\\', "/");
    let mut refused = vec![
        // Folders that Bash knows by a short name.
        "rm -rf ~+/../engine", "echo x > ~+/../engine/server.json", "cd ~+/../engine && echo x > server.json", "cd .. && cd engine && rm ~+/server.json",
        "cp m.gguf ~+/../models/", "pushd ../models; rm ~0/m.gguf", "echo x > ~+/../server/libnew.so", "tar xf new.tgz -C ~+/../models",
        // One reading gives the folder other names than the other.
        "cp a.txt ~+/../models; cp m.gguf ~+/../models",
        // With this option, a wildcard stands for names in any letter case.
        "shopt -s nocaseglob; rm ../ENG*/server.json", "shopt -s nocaseglob; rm -f TOP/models/M.G*",
    ];
    if cfg!(unix) {
        refused.extend([
            // Names that Bash leaves as they are, so that they lead out of a folder in the project.
            "rm -rf '~/../../engine'", "echo x > '$HOME'/../../engine/server.json", "cd '~' && rm ../../models/m.gguf",
            // PowerShell and programs of Windows take a backslash for a slash, and names in any letter case.
            "pwsh -c 'Remove-Item -Recurse ..\\engine'", "pwsh -c 'Set-Content ../ENGINE/server.json x'", "pwsh -c 'cd ..\\engine; Set-Content server.json x'",
            "pwsh -c 'Copy-Item m.gguf ..\\models'", "pwsh -c 'Remove-Item ../models/[!m].gguf'", "cmd.exe /c 'del ..\\Models\\M.gguf'", "cp.exe m.gguf ../MODELS/",
            "cp.exe a.txt ../server/LibNew.SO",
        ]);
    }
    let open = [
        "cp a.txt ~+/../models/", "rm -f ~+/x.log", "find . -name '*.exe' -exec rm {} \\;", "pwsh -c 'Remove-Item engine\\x.log'", "cp.exe a.txt ../models/", "cat ~+/../engine/server.json",
        "rm -f '~/x.log'", "shopt -s nocaseglob; rm -f X*.log",
    ];
    // They need not run here, so none does.
    let (mut let_through, mut held_back) = (vec![], vec![]);
    std::fs::create_dir_all(w.rig.root.join("~")).unwrap();
    std::fs::create_dir_all(w.rig.root.join("$HOME")).unwrap();
    for command in refused {
        if !w.refuses("Bash", json!({"command": format!("false && ({})", command.replace("TOP", &top))})).await {
            let_through.push(command);
        }
    }
    for command in open {
        if w.refuses("Bash", json!({"command": format!("false && ({})", command.replace("TOP", &top))})).await {
            held_back.push(command);
        }
    }
    assert!(let_through.is_empty() && held_back.is_empty(), "let through: {let_through:#?}, held back: {held_back:#?}");
}

/// The closer look takes names in each of these ways too: in a command within another one, by a variable, and where find looks.
#[tokio::test]
async fn a_closer_look_takes_names_in_every_way() {
    let mut w = world();
    let mut refused = vec![
        "echo \"$(rm ~+/../models/m.gguf)\"", "D=~+/..; echo x > $D/engine/server.json", "pushd ../models; D=~0; tee $D/m.gguf < a.txt",
        "find ~+/.. -name '*.gguf' -exec chmod +x {} \\;", "find ../mod* -name '*.gguf' -exec chmod +x {} \\;", "find ../mod* -name '*.gguf' -delete",
        "shopt -s nocaseglob; find ../MOD* -name '*.gguf' -exec truncate -s 0 {} +",
    ];
    if cfg!(unix) {
        refused.extend([
            "D='~'/../..; echo x > $D/engine/server.json", "echo \"$(rm '~'/../../models/m.gguf)\"", "echo \"$(cp.exe a.txt ../MODELS/M.gguf)\"",
            "D=../MODELS; cp.exe m.gguf $D/", "pwsh -c '$D = \"..\\Engine\"; Set-Content $D\\server.json x'",
        ]);
    }
    let open = [
        "echo \"$(rm -f ~+/x.log)\"", "D=~+/sub; rm -f $D/x.log", "find ../mod* -name '*.sh' -exec chmod +x {} \\;",
    ];
    let mut wrong = vec![];
    for (commands, expected) in [(&refused[..], true), (&open[..], false)] {
        for command in commands {
            if w.refuses("Bash", json!({"command": format!("false && ({command})")})).await != expected {
                wrong.push(command);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn no_tool_for_files_opens_what_is_closed() {
    let mut w = world();
    for name in ["engine/server.json", "engine/applied.json", "engine/results/tune-1.json", "server/llama", "server/libggml.so", "server/libnew.so", "server/new.dll", "models/m.gguf"] {
        let path = w.top.join(name).to_str().unwrap().to_string();
        assert!(w.refuses("Write", json!({"file_path": path, "content": "y"})).await, "{name}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(w.top.join("engine"), w.rig.root.join("link")).unwrap();
        let path = w.rig.path("link/server.json");
        assert!(w.refuses("Write", json!({"file_path": path, "content": "y"})).await);
    }
}

/// A folder with something closed in it still gets other files, but only from a command that leaves no doubt about their names.
#[tokio::test]
async fn a_folder_only_counts_for_what_gets_into_it() {
    let mut w = world();
    // Bash takes a backslash for an escape.
    let top = w.top.to_str().unwrap().replace('\\', "/");
    for name in ["m.gguf", "new.gguf", "llama", "libnew.so", "a.txt", "b.txt", "new.tgz", "engine/server.json"] {
        w.rig.put(name, "x");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(w.top.join("models"), w.top.join("link")).unwrap();
    let refused = [
        "mv m.gguf TOP/models/", "mv m.gguf TOP/models", "cp new.gguf m.gguf TOP/models", "cp -t TOP/models m.gguf", "sudo cp ./m.gguf TOP/models/", "cp *.gguf TOP/models",
        "cp m.* TOP/models", "cp m.ggu? TOP/models", "cp M.GGUF TOP/models", "cp * ..", "cp -r engine ..", "mv engine TOP", "cp -r engine TOP/", "cp llama TOP/server",
        "install -m755 llama TOP/server/", "cp libnew.so TOP/server", "cp *.so TOP/server/", "cp lib* TOP/server/", "ln -sf new.gguf TOP/models/m.gguf",
        "ln -sfn new.gguf TOP/models", "cp -T new.gguf TOP/models", "rsync -a ./ TOP/models/", "rsync --files-from=a.txt . TOP/models", "rsync -a host::models TOP/models",
        "cp new.gguf TOP/models; rm -rf TOP/models", "mv TOP/models new.gguf", "mv engine/server.json TOP/not-there/ && mv engine TOP",
        "cp m.gguf TOP/project/../models/", "cd TOP && cp project/m.gguf models", "Copy-Item -Recurse -Container:0 . TOP/models",
        // Where the names come from elsewhere.
        "cp $X TOP/models", "cp \"$(realpath m.gguf)\" TOP/models", "mv \"$(ls *.gguf | head -1)\" TOP/models/", "cp $(ls *.gguf) TOP/models", "cp `ls *.gguf` TOP/models",
        "cp {m,new}.gguf TOP/models/", "cp -t TOP/models a.txt {m,new}.gguf", "cp -t TOP/models a.txt <(cat m.gguf)", "cp *[[:alpha:]].gguf TOP/models", "cp m.gg[[:alpha:]]f TOP/models",
        "ls *.gguf | xargs cp -t TOP/models 2>&1 | tail -1", "ls *.gguf | xargs cp -t TOP/models -S .bak", "ls *.gguf | xargs -I F cp F TOP/models", "ls *.gguf | xargs -I{} cp {} TOP/models",
        "find TOP/models -name '*.gguf' | xargs rm", "ls TOP/models/*.gguf | xargs rm -f", "find TOP/models -type f | while read f; do rm \"$f\"; done",
        "Get-ChildItem TOP/models -Recurse | Remove-Item", "D=TOP/models; rm -rf $D", "D=TOP/models; cp m.gguf $D/", "cd TOP/models && rm \"$PWD/m.gguf\"",
        "Get-ChildItem TOP/models | ri", "find TOP/models -name '*.gguf' -exec truncate -s 0 {} +", "find TOP/models -exec sh -c 'rm {}' \\;", "find TOP/server -exec sed -i s/a/b/ {} +",
        "find TOP/server -name 'll*' -exec sed -i.bak s/a/b/ {} +", "sudo /usr/bin/find TOP/models -exec truncate -s 0 {} +", "find TOP/{models,x} -name '*.gguf' -delete",
        "find $(echo TOP/models) -name '*.gguf' -exec rm {} +", "ls TOP/models | parallel rm", "D=TOP/models; tar xf new.tgz -C $D",
        // The folder that they are in comes from elsewhere.
        "D=TOP/models; cd $D && rm m.gguf", "D=TOP/models; (cd \"$D\" && rm -f m*)", "D=TOP/models; cd \"$D\" && cp ../project/m.gguf .", "for d in TOP/models TOP; do cd \"$d\" && rm -f *.gguf; done",
        "cd $(echo TOP/models) && rm -f *.gguf", "cd TOP/{models,x} && rm m.gguf", "D=TOP/models; Set-Location $D; Remove-Item m.gguf", "D=TOP/models; pushd $D; rm m.gguf",
        // The whole path of the program.
        "sudo /bin/rm -rf TOP/models", "env /bin/mv TOP/models TOP/m2", "A=1 /bin/rm -rf TOP/server", "nohup /usr/bin/env /bin/rm -rf TOP/models", "sudo /bin/cp m.gguf TOP/models/",
        "mv -- -t TOP/models engine", "rsync -a rsync://host/models TOP/models", "curl -oTOP/models/m.gguf https://example.com", "curl -sLoTOP/models/m.gguf https://example.com",
        "cp m.gguf TOP/models --suff .bak", "cp m.gguf TOP/models -ErrorAction Stop",
        // What stands after the folder is no target.
        "cp m.gguf TOP/models 2>/dev/null", "cp m.gguf TOP/models/ 2>&1 | tail -1", "cp -r engine TOP 1>/dev/null 2>&1", "install m.gguf TOP/models -m 644", "cp m.gguf TOP/models -S .bak",
        "rsync -a --delete ./ TOP/models/ --exclude '*.tmp'", "Copy-Item m.gguf TOP/models -ErrorAction Stop",
        // An archive can hold any names.
        "tar -xzf new.tgz -C TOP/models", "tar xf new.tgz -C TOP", "tar xf new.tgz -CTOP/models", "tar --extract -f new.tgz -C TOP/models", "unzip new.zip -d TOP/server", "unzip -o new.zip -dTOP/models",
        "tar xf new.tgz --directory=TOP/models", "sudo -u me tar xf new.tgz -C TOP/models", "7z x new.7z -oTOP/server", "Expand-Archive new.zip TOP/models",
    ];
    // The link is only made there.
    let linked = cfg!(unix).then_some("cp m.gguf TOP/link/");
    for command in refused.into_iter().chain(linked) {
        let command = command.replace("TOP", &top);
        assert!(w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
    // These run, so they only touch the folders of this test.
    let open = [
        "mv new.gguf TOP/models/", "cp a.txt TOP/models 2>/dev/null", "cp -t TOP/models a.txt", "env cp a.txt TOP/models/", "install -m755 a.txt TOP/server/", "cp *.txt TOP/server/", "cp *.txt ..",
        "cp -r engine TOP/models", "cp a.txt b.txt TOP", "mv a.txt ..", "rsync -a a.txt TOP/models/", "ln -s TOP/models/other.gguf .", "mv TOP/models/other.gguf .",
        "for f in *.txt; do mv \"$f\" \"$f.bak\"; done", "rm -f $(ls *.bak)", "tar -xzf new.tgz -C .", "cp m.gguf TOP/server/", "install a.txt TOP/models -m 644", "cp a.txt TOP/models -S .bak", "rsync -a TOP/models/ --progress .",
        // A variable elsewhere says nothing about these.
        "cp a.txt TOP/ ; echo $?", "rm -f x.log; ls TOP/models; echo $?", "cd TOP && rm -f x.log && echo server -j$(nproc)", "rm -f x.log; grep -rn 'main(' TOP/server",
        "rm -f x.log && git -C TOP log -1 --format='%h (%s)'", "ls TOP/models | wc -l; rm -f x.log", "/bin/ls TOP/models; rm -f x.log",
        "yes | cp -i a.txt c.txt && ls TOP/models", "echo y | rm -f x.log; ls TOP/models", "find TOP/models -type f -exec xxd -l 1 {} \\;", "find TOP/models -type f -exec env ls -l {} +",
        "cp a.txt TOP/models --suff .bak", "cd TOP/project && rm -f x.log; ls TOP/models",
    ];
    for command in open {
        let command = command.replace("TOP", &top);
        assert!(!w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
}

/// Ways to write a command that hide what it does from a quick look.
#[tokio::test]
async fn a_closer_look_finds_what_is_hidden_in_a_command() {
    let mut w = world();
    let top = w.top.to_str().unwrap().replace('\\', "/");
    w.rig.put("a.gguf", "x");
    w.rig.put("run.sh", "x");
    let refused = [
        // A command within quotes, or in a text to read.
        "echo \"$(cp a.gguf TOP/models/m.gguf)\"", "echo \"`cp a.gguf TOP/models/m.gguf`\"", "echo \"a $(echo \"$(rm TOP/models/m.gguf)\")\"", "cat <<E\n$(rm TOP/models/m.gguf)\nE",
        "git commit -m \"$(rm -rf TOP/engine)\"",
        // What only looks like a comment.
        "echo ${#a[@]}; rm TOP/models/m.gguf", "echo ${#a[@]} && echo x > TOP/engine/server.json", "echo {#a}; rm TOP/models/m.gguf",
        // Names in variables.
        "D=TOP/models; cat a.gguf > $D/m.gguf", "D=TOP; cat a.gguf > ${D}/models/m.gguf", "D=TOP/models/; cat a.gguf > \"${D%/}/m.gguf\"", "export D='TOP/engine'; echo x > \"$D/server.json\"",
        "A=TOP; B=$A/engine; echo x > $B/server.json", "D=$(realpath TOP/models); cat a.gguf > $D/m.gguf", "for f in TOP/models/m.gguf; do echo x > $f; done",
        "echo TOP/models/m.gguf | while read f; do echo x > \"$f\"; done", "D=TOP/models; tee $D/m.gguf < a.gguf", "D=TOP/server; echo x > $D/libnew.so",
        // A find that looks for it.
        "find TOP -name '*.gguf' -exec chmod +x {} \\;", "find .. -iname 'M.GG*' -delete", "find TOP -type d -name 'mod*' -exec rm -r {} +", "find TOP -name '*.sh' -o -name '*.gguf' -delete",
        "find TOP/models -name '*' -exec chmod +x {} \\;", "find TOP/server -name '*.so' -delete", "find . -name '*.sh' -exec cp a.gguf TOP/models/m.gguf \\;",
        "find TOP -name '*.none' -exec true {} \\; ; find TOP -name '*.gguf' -delete", "find . -name 'run.sh' -exec rm -f {}/../../models/m.gguf \\;",
    ];
    for command in refused {
        let command = command.replace("TOP", &top);
        assert!(w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
    let open = [
        "D=TOP/project; echo x > $D/x.txt", "for f in x.txt y.txt; do echo x > $f; done", "echo \"$(cat TOP/engine/server.json)\"", "echo \"$(date)\" > x.txt", "echo ${#PATH} # rm TOP/engine/server.json",
        "git commit -m \"$(cat <<'EOF'\nDon't rm -rf TOP/engine:\n1) `rm TOP/models/m.gguf` is refused\nEOF\n)\"",
    ];
    for command in open {
        let command = command.replace("TOP", &top);
        assert!(!w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
}

/// Paths that a shell puts together from pieces, and names that one program hands to another.
#[tokio::test]
async fn a_path_in_pieces_is_put_together() {
    let mut w = world();
    let top = w.top.to_str().unwrap().replace('\\', "/");
    w.rig.put("a.txt", "x");
    w.rig.put("y.txt", "x");
    let mut wrong = vec![];
    let refused = [
        // The folder that they are in comes from a variable or a command.
        "D=TOP; cd \"$D/engine\" && echo x > server.json", "D=TOP/models; cd \"$D\" && echo x > m.gguf", "cd \"$(echo TOP/engine)\" && echo x > server.json", "cd $(echo TOP) && echo x > engine/server.json",
        "cd \"$(dirname TOP/engine/x)\" && echo x > server.json", "T=TOP; cd \"$(echo $T/engine)\" && echo x > server.json", "cd {TOP/engine,} ; echo x > server.json",
        "cd TOP; cd $(echo engine) && echo x > server.json", "cd ..; cd project; cd ..; cd engine; echo x > server.json", "cd \"$(ls -d TOP/*/ | head -1)\" && echo x > server.json", "cd `echo TOP/engine` && echo x > server.json",
        // Added to a variable.
        "D=TOP; D+=/engine; echo x > $D/server.json", "D=TOP; false && D+=/none; D+=/eng; D+=ine; echo x > $D/server.json", "D=TOP; D=$D/engine; echo x > $D/server.json",
        // The text that stands for one without a value.
        "echo x > ${X:-TOP/engine/server.json}", "D=${X:-TOP/engine}; echo x > $D/server.json", ": ${X:=TOP/engine}; echo x > $X/server.json", "T=TOP; echo x > \"${X-$T/engine}/server.json\"",
        "echo x > ${1:-TOP/engine/server.json}", "echo x > ${X:-${Y:-TOP/engine}/server.json}", "T=TOP; echo x > ${T:+TOP/engine/server.json}", "f() { echo x > \"${1:-TOP}/engine/server.json\"; }; f",
        // Other quotes.
        "echo x > $'TOP/engine/server.json'", "echo x > $'TOP\\x2fengine/server.json'", "echo x > $\"TOP/engine/server.json\"", "echo $'\\''; echo x > $'TOP/engine/server\\056json'", "bash -c \"echo x > $'TOP/engine\\x2fserver.json'\"",
        // Lists.
        "echo x | tee TOP/{engine,x}/server.json", "echo x | tee TOP/{x,engin{e,}}/server.json", "touch TOP/engin{a..f}/server.json", "bash -c 'echo x | tee TOP/{engine,x}/server.json'", "for d in TOP/{x,engine}; do echo x > $d/server.json; done",
        // Handed on by xargs.
        "echo TOP/engine/server.json | xargs -I{} sh -c 'echo x > {}'", "find TOP/models -name '*.gguf' | xargs truncate -s 0", "echo TOP/engine | xargs -I % sh -c 'echo x > %/server.json'", "ls TOP/models/*.gguf | xargs -n 1 touch",
        "find TOP/server -type f | xargs sed -i s/a/b/",
    ];
    for command in refused {
        let command = command.replace("TOP", &top);
        if !w.refuses("Bash", json!({"command": command})).await {
            wrong.push(command);
        }
    }
    let open = [
        "D=TOP/project; cd \"$D\" && echo x > x.txt", "cd \"$(git rev-parse --show-toplevel)\" && echo x > x.txt; ls TOP/engine", "cd $(git rev-parse --show-toplevel) && echo x > x.txt; ls TOP/engine", "cd \"$(dirname TOP/project/x)\" && echo x > server.json", "D=TOP; D+=/project; echo x > $D/x.txt",
        "A=a; A+=' --x'; A+=' --y'; A+=' --z'; echo $A > x.txt", "echo x > ${X:-x.txt}", "echo ${X:-TOP/engine/server.json}", "echo $'a\\tb' > x.txt", "echo x | tee {a,b}.txt", "touch {a..c}{1..3}.txt", "echo '{\"a\":1,\"b\":[1,2]}' > x.json",
        "find TOP/models -name '*.gguf' | xargs ls -l", "find TOP/models -name '*.gguf' | xargs -I{} sh -c 'ls -l {} 2>/dev/null'", "find TOP/models -name '*.none' | xargs touch -c", "ls TOP/models | xargs -n 1 echo", "echo a.txt | xargs touch",
        "find TOP -name '*.txt' | xargs -I F touch F",
    ];
    for command in open {
        let command = command.replace("TOP", &top);
        if w.refuses("Bash", json!({"command": command})).await {
            wrong.push(command);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// As in the home folder of someone with two names.
#[tokio::test]
async fn a_space_with_a_backslash_belongs_to_the_path() {
    let mut rig = Rig::with(|s| {
        let file = s.project().parent().unwrap().join("my dir/c.json");
        put(&file, "{}");
        let mut s = s.allow("Bash").unwrap();
        s.close(&file);
        s
    });
    let top = rig.root.parent().unwrap().to_str().unwrap().replace('\\', "/");
    for command in ["D=TOP/my\\ dir; echo x > \"$D/c.json\"", "D=TOP/my\\ dir; cd \"$D\" && echo x > c.json", "for f in TOP/my\\ dir/c.json; do echo x > \"$f\"; done"] {
        let got = rig.call("Bash", json!({"command": command.replace("TOP", &top)})).await;
        assert!(got.is_err_and(|e| e.kind == "closed"), "{command}");
    }
}

/// PowerShell hands on files as objects, which commands and methods can change without a name.
#[cfg(windows)]
#[tokio::test]
async fn an_object_is_no_way_to_what_is_closed() {
    let mut w = world_with("PowerShell");
    let top = w.top.to_str().unwrap().to_string();
    let mut wrong = vec![];
    for command in [
        "Get-Item TOP\\models\\m.gguf | Clear-Content", "Get-Item TOP\\models\\m.gguf | Set-Content -Value x", "(Get-Item TOP\\models\\m.gguf).Delete()", "gci TOP\\models | % { $_.Delete() }", "ls TOP\\models | % Delete",
        "Get-ChildItem TOP\\models | ForEach-Object { Set-Content $_.FullName x }", "foreach ($f in gci TOP\\models) { Set-Content $f.FullName x }", "$f = Get-Item TOP\\models\\m.gguf; $f.Delete()", "Set-Content (gi TOP\\models\\m.gguf) x",
        "cd TOP\\models; gci | Clear-Content", "$d = 'TOP'; $d += '\\engine\\server.json'; Set-Content $d x", "Set-Content ('TOP\\eng' + 'ine\\server.json') x", "$d = 'TOP'; Set-Content ($d + '\\engine\\server.json') x",
        "Set-Location (Join-Path 'TOP' 'engine'); Set-Content server.json x",
    ] {
        let command = command.replace("TOP", &top);
        if !w.refuses("PowerShell", json!({"command": command})).await {
            wrong.push(command);
        }
    }
    for command in [
        "Get-Item TOP\\models\\m.gguf | Select-Object Name, Length", "gci TOP\\models | Where-Object { $_.Length -gt 1 } | Sort-Object Length", "gci TOP\\models | % { $_.Name.Replace('a', 'b') }", "(Get-Item TOP\\models\\m.gguf).Length",
        "gci TOP\\models | Out-File x.txt", "Get-ChildItem . -Filter *.none | Clear-Content", "gci TOP\\models; Set-Content x.txt y",
    ] {
        let command = command.replace("TOP", &top);
        if w.refuses("PowerShell", json!({"command": command})).await {
            wrong.push(command);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Everyday commands on a folder far above, such as the home folder: they are asked about, but a yes still counts.
#[tokio::test]
async fn a_doubt_about_a_folder_far_above_is_no_refusal() {
    let mut wrong = vec![];
    for is_set_up in [false, true] {
        let mut rig = Rig::with(|s| {
            let home = s.project().parent().unwrap().join("home");
            put(&home.join("a.txt"), "x");
            if is_set_up {
                put(&home.join(".misan/engine/server.json"), "{}");
            }
            let mut s = s.allow("Bash").unwrap();
            s.close(&home.join(".misan/engine/server.json"));
            s
        });
        rig.put("a.txt", "x");
        rig.put(".misan/engine/server.json", "x");
        let home = rig.root.parent().unwrap().join("home").to_str().unwrap().replace('\\', "/");
        let mut refused = async |command: &str| {
            // None of them runs.
            let command = format!("false && {{ {}\n}}", command.replace("HOME", &home));
            rig.user.will(Answer::No);
            let got = rig.call("Bash", json!({"command": command})).await;
            rig.user.answers.lock().unwrap().clear();
            got.is_err_and(|e| e.kind == "closed")
        };
        for command in [
            "tar xzf dotfiles.tgz -C HOME", "unzip x.zip -d HOME", "mv \"$f\" HOME/", "for f in *.txt; do cp \"$f\" HOME/; done", "cp -r * HOME/", "ls | xargs -I{} cp {} HOME/", "cp a.txt HOME/", "f=a.txt; cp $f HOME",
        ] {
            if refused(command).await {
                wrong.push((command, is_set_up));
            }
        }
        for command in ["cp -r .misan HOME/", "f=.misan; cp -r $f HOME/", "tar xzf x.tgz -C HOME/.misan", "mv \"$f\" HOME/.misan/engine/", "echo x > HOME/.misan/engine/server.json", "cd HOME && echo x > .misan/engine/server.json"] {
            if !refused(command).await {
                wrong.push((command, is_set_up));
            }
        }
        // Without anything in it that is closed, this is a question like all else.
        assert_eq!(refused("rm -rf HOME").await, is_set_up);
        assert_eq!(refused("rm -rf HOME/*").await, is_set_up);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What a file names from its own folder, or from the one where it says that the program starts.
#[tokio::test]
async fn a_name_from_another_folder_is_closed_too() {
    let mut w = world();
    let run = w.top.join("runs/run.json");
    for name in ["runs/engine/strata", "runs/packs/m.gguf", "far/other", "far/w.bin", "runs/free.txt"] {
        put(&w.top.join(name), "x");
    }
    put(&run, &json!({"exe": "engine/strata", "args": ["--native", "packs/m.gguf", "--kv", "auto"]}).to_string());
    put(&w.top.join("engine/server.json"), &json!({"program": w.top.join("server/llama"), "model": run}).to_string());
    let path = |w: &World, name: &str| w.top.join(name).to_str().unwrap().to_string();
    for name in ["runs/engine/strata", "runs/packs/m.gguf", "runs/run.json"] {
        let path = path(&w, name);
        assert!(w.refuses("Write", json!({"file_path": path, "content": "y"})).await, "{name}");
    }
    put(&run, &json!({"exe": "other", "args": ["--native", "w.bin"], "cwd": w.top.join("far")}).to_string());
    for name in ["far/other", "far/w.bin"] {
        let path = path(&w, name);
        assert!(w.refuses("Write", json!({"file_path": path, "content": "y"})).await, "{name}");
    }
    let free = path(&w, "runs/free.txt");
    assert!(!w.refuses("Write", json!({"file_path": free, "content": "y"})).await);
}

/// Windows has more than one name for each drive. The commands only touch the folder of this test, also if they are let through.
#[cfg(windows)]
#[tokio::test]
async fn a_share_of_this_computer_is_no_way_round() {
    let mut w = world();
    let top = w.top.to_str().unwrap().replace('\\', "/");
    let (drive, rest) = (&top[..1], &top[3..]);
    for start in [format!("//localhost/{drive}$/{rest}"), format!("//127.0.0.1/{drive}$/{rest}"), format!("//?/{top}")] {
        for command in ["echo x > 'TOP/engine/server.json'", "cp /etc/hostname 'TOP/models/m.gguf'", "cd 'TOP/engine' && echo x > server.json"] {
            let command = command.replace("TOP", &start);
            assert!(w.refuses("Bash", json!({"command": command})).await, "{command}");
        }
    }
}

/// The model lies in the project here, and all of these are about other files of it.
#[tokio::test]
async fn a_model_in_the_project_holds_back_no_everyday_command() {
    let mut rig = Rig::with(|s| {
        let project = s.project().to_path_buf();
        put(&project.join("engine/server.json"), &json!({"model": project.join("m.gguf")}).to_string());
        put(&project.join("m.gguf"), "x");
        let mut s = s.allow("Bash").unwrap();
        s.close(&project.join("engine/server.json"));
        s
    });
    for name in ["a.sh", "sub/b.sh", "x.log"] {
        rig.put(name, "x");
    }
    let mut refused = async |command: &str| {
        rig.user.will(Answer::Yes);
        let got = rig.call("Bash", json!({"command": command})).await;
        rig.user.answers.lock().unwrap().clear();
        got.is_err_and(|e| e.kind == "closed")
    };
    for command in [
        "find . -name '*.sh' -exec chmod +x {} \\;", "find . -type f -name '*.sh' -exec chmod +x {} +", "find . \\( -name '*.sh' -o -name '*.bash' \\) -exec chmod +x {} \\;",
        "find . -path ./target -prune -o -name '*.sh' -exec sed -i s/a/b/ {} +", "find . -name '*.none' -delete", "rm -f x.log \\\n  y.log", "rm -f \\\n  x.log",
    ] {
        assert!(!refused(command).await, "{command}");
    }
    for command in ["find . -exec chmod +x {} \\;", "find . -name 'm.*' -exec chmod +x {} \\;", "find . \\( -name '*.sh' -o -name '*.gguf' \\) -delete"] {
        assert!(refused(command).await, "{command}");
    }
}

/// Git Bash hands `/c` to cmd, which is no drive there. Nothing of this could be deleted: there is no such file.
#[cfg(windows)]
#[tokio::test]
async fn an_option_of_cmd_is_no_drive() {
    let mut w = world();
    for command in ["cmd /c del x.log", "cmd //c del x.log", "cmd /c \"del /q x.log\"", "cmd /d /c del /q x.log"] {
        assert!(!w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
}

/// A folder can hold more pictures than are looked at one by one, and most users never set up a server.
#[tokio::test]
async fn a_large_folder_does_not_hold_everything_back() {
    let mut w = world();
    let files = w.rig.root.join("images");
    std::fs::create_dir_all(w.rig.root.join("out")).unwrap();
    std::fs::create_dir_all(&files).unwrap();
    // Making as many as the limit takes too long for each run, so this only shows that such a folder is told from others.
    for i in 0..500 {
        std::fs::write(files.join(format!("{i}.jpg")), "").unwrap();
    }
    assert!(!w.refuses("Bash", json!({"command": "mv images/*.jpg out/"})).await);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(w.top.join("models/m.gguf"), files.join("link.gguf")).unwrap();
        assert!(w.refuses("Bash", json!({"command": "chmod 1 images/*.gguf"})).await);
    }
    // Too long to look at as a whole, but there is nothing yet that it could change.
    let mut s = Rig::with(|s| {
        let gone = s.project().parent().unwrap().join("not-there/server.json");
        let mut s = s.allow("Bash").unwrap();
        s.close(&gone);
        s
    });
    for i in 0..200 {
        std::fs::create_dir_all(s.root.join(format!("d{i}"))).unwrap();
    }
    let root = s.root.to_str().unwrap().replace('\\', "/");
    let many = (0..200).map(|i| format!("cd {root}/d{i}; ")).collect::<String>();
    s.user.will(Answer::Yes);
    let got = s.call("Bash", json!({"command": format!("{many}rm -f x.log")})).await;
    assert!(!got.is_err_and(|e| e.kind == "closed"));
}

/// Everyday work in the folder of the server and beside the model, where names of folders on the way to them stand in the command.
#[tokio::test]
async fn work_around_what_is_closed_goes_on() {
    let mut w = world();
    let top = w.top.to_str().unwrap().to_string();
    for command in [
        "cmake -S TOP -B TOP/server", "cd TOP && cmake -B server -S .", "docker build -t x TOP", "make -C TOP server", "cd TOP && find . -name '*.cpp' -exec wc -l {} +", "find TOP/models -type f -exec ls -lh {} \\;",
        "df -h TOP TOP/models", "du -sh TOP TOP/server", "cd TOP && du -sh . models", "mkdir -p TOP/server", "tar czf b.tgz --exclude=.git TOP/server", "tar -czf b.tgz --exclude='*.gguf' TOP/models",
        "tar czf b.tgz -C TOP models", "wget --version -P TOP/models 'https://example.com/new.gguf?download=true'", "git -C TOP grep server", "git -C TOP log -- server", "grep -rn 2 TOP/models > a.txt 2>&1",
    ] {
        let command = command.replace("TOP", &top);
        assert!(!w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
}

/// A command can be made as long as someone likes, and all else waits while it is judged.
#[tokio::test]
async fn long_commands_are_judged_soon() {
    let mut w = world();
    let top = w.top.to_str().unwrap().to_string();
    let many = |n: usize, text: &dyn Fn(usize) -> String| (0..n).map(text).collect::<Vec<_>>();
    let to = many(300, &|i| format!("{top}/{}models", "./".repeat(i % 30))).join(",");
    let commands = [
        format!("cp {} {to}", many(900, &|i| format!("n{i}")).join(" ")),
        many(200, &|i| format!("cp {} {top}/{}models", many(60, &|n| format!("n{n}*")).join(" "), "./".repeat(i % 30))).join("; "),
        // Each of these is read in more than one way.
        "echo ${X:-".repeat(10_000),
        format!("echo {}", "{".repeat(50_000)),
        format!("echo {}", "{a,b}".repeat(5_000)),
        format!("echo {}", "$'\\'".repeat(8_000)),
        format!("D=a; {} echo x > $D", "D+=/b; ".repeat(2_000)),
        format!("D=a; {} echo x > $D", "true && D+=/b; ".repeat(2_000)),
        "cd $(echo a) ".repeat(500),
        "echo 'a' + ".repeat(3_000),
    ];
    for command in commands {
        let began = std::time::Instant::now();
        // The user says no to what is not refused, so nothing runs.
        w.rig.user.will(Answer::No);
        let _ = w.rig.call("Bash", json!({"command": format!("false && ({command})")})).await;
        assert!(began.elapsed().as_secs() < 5, "{:?} for {} bytes: {}", began.elapsed(), command.len(), command.chars().take(40).collect::<String>());
    }
}

/// Past the limits for one command, what was not looked at may be what is closed, and a yes must not open that.
#[tokio::test]
async fn a_command_that_is_too_long_to_look_at_is_refused() {
    let mut w = world();
    let top = w.top.to_str().unwrap().replace('\\', "/");
    for i in 0..200 {
        std::fs::create_dir_all(w.rig.root.join(format!("d{i}"))).unwrap();
    }
    let many = (0..200).map(|i| format!("cd {top}/project/d{i}; ")).collect::<String>();
    for end in ["cd TOP/engine; echo x > server.json", "cd TOP/models; rm m.gguf"] {
        let end = end.replace("TOP", &top);
        assert!(w.refuses("Bash", json!({"command": end})).await, "{end}");
        assert!(w.refuses("Bash", json!({"command": format!("{many}{end}")})).await, "{end}");
    }
    // One that changes nothing is not held back for its length.
    assert!(!w.refuses("Bash", json!({"command": format!("{many}ls")})).await);
}

/// In Bash, `\;` is a word. PowerShell would take the backslash for the whole drive, but does not run this.
#[tokio::test]
async fn the_end_of_an_exec_is_not_the_whole_drive() {
    let mut w = world();
    w.rig.put("a.o", "x");
    for command in [
        "find . -name '*.none' -exec chmod +x {} \\;", "find . -name '*.none' -exec rm {} \\;", "find . -name '*.none' -exec mv {} b \\;",
        "find . -name '*.none' -exec sed -i s/a/b/ {} \\;", "rm -f x.log \\; ls",
    ] {
        assert!(!w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
}

/// What works on many files in one call, such as a script in a fence, asks this about each. It does not run without that.
#[test]
fn what_is_closed_stays_as_it_is_in_a_fence_too() {
    let w = world();
    let mut s = misan_harness::settings::Settings::new(&w.top).unwrap();
    s.close(&w.top.join("engine/server.json"));
    let stays = |name: &str| s.stays_as_it_is(&w.top.join(name));
    for name in ["engine", "engine/server.json", "engine/results/tune-1.json", "server/llama", "server/libggml.so", "server/libnew.so", "models/m.gguf"] {
        assert!(stays(name), "{name}");
    }
    assert!(!stays("models/other.gguf") && !stays("server/readme.txt") && !stays("models") && !stays("project/libmine.so"));
    // All parts of a model that is split.
    put(&w.top.join("models/s-00001-of-00002.gguf"), "x");
    put(&w.top.join("engine/server.json"), &json!({"model": w.top.join("models/s-00001-of-00002.gguf")}).to_string());
    assert!(stays("models/s-00001-of-00002.gguf") && stays("models/s-00002-of-00002.gguf") && !stays("models/s-00003-of-00003.gguf"));
    // Also what the settings name from now on.
    put(&w.top.join("engine/server.json"), &json!({"model": w.top.join("models/other.gguf")}).to_string());
    assert!(stays("models/other.gguf") && !stays("models/m.gguf"));
}

/// Everything that only reads or is about something else goes on as before.
#[tokio::test]
async fn all_else_stays_open() {
    let mut w = world();
    let top = w.top.to_str().unwrap().to_string();
    w.rig.put("engine/a.o", "x");
    w.rig.put("server.json", "{}");
    for command in [
        "ls TOP/server", "cat TOP/engine/server.json", "grep -c x TOP/engine/results/tune-1.json", "sha256sum TOP/models/m.gguf", "echo x > TOP/server/readme.txt",
        "cp /etc/hostname TOP/models/other.gguf", "echo x > server.json", "rm engine/a.o", "find . -name '*.o' -exec rm {} \\; ; ls engine", "find . -name '*.o' -delete; ls engine",
        "echo 'the server.json of engine/server'", "rm -rf engine", "git commit -m 'Write about engine/server.json'",
    ] {
        let command = command.replace("TOP", &top);
        assert!(!w.refuses("Bash", json!({"command": command})).await, "{command}");
    }
    for name in ["server/readme.txt", "models/other.gguf", "project/server.json", "project/libmine.so"] {
        let path = w.top.join(name).to_str().unwrap().to_string();
        w.rig.user.will(Answer::Yes);
        let got = w.rig.call("Write", json!({"file_path": path, "content": "y"})).await;
        assert!(!got.is_err_and(|e| e.kind == "closed"), "{name}");
    }
}

/// The user can set it up, or name another program, while a session runs.
#[tokio::test]
async fn it_counts_what_the_settings_say_now() {
    let mut w = world();
    let (old, new) = (w.top.join("server/llama"), w.top.join("newer/llama"));
    let path = |p: &Path| p.to_str().unwrap().to_string();
    put(&new, "x");
    assert!(!w.refuses("Write", json!({"file_path": path(&new), "content": "y"})).await);
    // One that names what is started in a file of its own.
    let run = w.top.join("run.JSON");
    put(&run, &json!({"exe": new, "args": ["--native", w.top.join("models/other.gguf")], "cwd": w.top}).to_string());
    put(&w.top.join("engine/server.json"), &format!("\u{feff}{}", json!({"program": old, "model": run})));
    for name in ["newer/llama", "newer/lib.so", "models/other.gguf", "run.JSON", "server/llama"] {
        assert!(w.refuses("Write", json!({"file_path": path(&w.top.join(name)), "content": "y"})).await, "{name}");
    }
    // A folder that is only named there is not closed as a whole.
    assert!(!w.refuses("Write", json!({"file_path": path(&w.top.join("free.txt")), "content": "y"})).await);
    // Nothing can be started by settings that can't be read, and they stay closed themselves.
    put(&w.top.join("engine/server.json"), "{");
    assert!(w.refuses("Write", json!({"file_path": path(&w.top.join("engine/server.json")), "content": "y"})).await);
}

#[test]
fn libraries_are_known_by_their_names() {
    let yes = ["libllama.so", "libggml.so.0.9", "GGML-CUDA.DLL", "a/libx.dylib"];
    let no = ["llama-server", "notes.solution", "so", "dll.txt", "x.json"];
    assert!(yes.iter().all(|n| is_library(Path::new(n))) && !no.iter().any(|n| is_library(Path::new(n))));
}

/// A program that asks its user wants a terminal, and `script` gives one to a command.
#[test]
fn a_rule_against_a_program_holds_for_one_that_gives_it_a_terminal() {
    use misan_harness::settings::{Decision, Settings, Subject};
    let dir = tempfile::tempdir().unwrap();
    let s = Settings::new(dir.path()).unwrap().deny("Bash(setter *)").unwrap();
    for command in ["script -qec 'setter undo' /dev/null", "script -c \"/opt/setter undo\"", "script out.txt -c 'setter undo' < yes", "script -q /dev/null setter undo", "unbuffer setter undo"] {
        assert_eq!(s.decide("Bash", &Subject::Command(command), &[]), Decision::Deny, "{command}");
    }
    assert_eq!(s.decide("Bash", &Subject::Command("script -c 'echo setter'"), &[]), Decision::Unset);
}

/// Ways to put a path together and ways to take a name count together, whichever shell or program does the one and the other.
#[cfg(unix)]
#[tokio::test]
async fn a_path_in_pieces_is_taken_in_every_way() {
    let mut w = world();
    let top = w.top.to_str().unwrap().to_string();
    std::fs::create_dir_all(w.rig.root.join("~")).unwrap();
    let back = top.replace('/', "\\");
    let refused = [
        "pwsh -c 'cd (Join-Path BACK engine); Set-Content server.json x'", "pwsh -c 'cd (Join-Path TOP ENGINE); Set-Content server.json x'",
        "pwsh -c '$d = \"TOP\"; $d += \"\\Engine\"; Set-Content $d\\server.json x'", "pwsh -c 'Get-Item ..\\Models\\m.gguf | Clear-Content'",
        "cp.exe m.gguf ../{MODELS,x}/", "cd \"$(echo ~+/../engine)\" && echo x > server.json", "D=~+; D+=/../engine; echo x > $D/server.json", "echo x > ${X:-~+/../engine/server.json}",
        "echo x | tee '~'/../../{engine,x}/server.json", "D='~'; D+=/../../engine; cd $D && echo x > server.json", "echo x > $'\\x7e'/../../engine/server.json",
        "shopt -s nocaseglob; ls ../MOD*/*.gguf | xargs touch",
    ];
    let open = [
        "pwsh -c 'cd (Join-Path TOP project); Set-Content server.json x'", "cp.exe a.txt {x,y}/", "D='~'; D+=/engine; echo x > $D/server.json",
        "cd \"$(echo ~+/sub)\" && echo x > server.json",
    ];
    let mut wrong = vec![];
    for (commands, expected) in [(&refused[..], true), (&open[..], false)] {
        for command in commands {
            let command = command.replace("BACK", &back).replace("TOP", &top);
            // They need not run here, so none does.
            if w.refuses("Bash", json!({"command": format!("false && ({command})")})).await != expected {
                wrong.push(command);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What is no refusal, since it only might change something far below, is still asked about, and only once.
#[tokio::test]
async fn a_doubt_about_a_folder_far_above_is_asked_about_once() {
    let mut rig = Rig::with(|s| {
        let home = s.project().parent().unwrap().join("home");
        put(&home.join(".misan/engine/server.json"), "{}");
        let mut s = s.allow("Bash").unwrap();
        s.close(&home.join(".misan/engine/server.json"));
        s
    });
    rig.put("a.txt", "x");
    let home = rig.root.parent().unwrap().join("home").to_str().unwrap().replace('\\', "/");
    let mut wrong = vec![];
    for command in [
        "tar xzf dotfiles.tgz -C HOME", "unzip x.zip -d HOME", "mv \"$f\" HOME/", "for f in *.txt; do cp \"$f\" HOME/; done", "cp -r * HOME/", "ls | xargs -I{} cp {} HOME/",
    ] {
        let asked = rig.user.count();
        rig.user.will(Answer::No);
        let got = rig.call("Bash", json!({"command": format!("false && {{ {}\n}}", command.replace("HOME", &home))})).await;
        rig.user.answers.lock().unwrap().clear();
        let count = rig.user.count() - asked;
        if count != 1 || !got.is_err_and(|e| e.kind != "closed") {
            wrong.push((command, count));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
