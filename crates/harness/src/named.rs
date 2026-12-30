//! Finds the folders that a text names, such as a command, by what is really on the disk.
//!
//! A text doesn't say where a name ends: it can go on after a space, a bracket or a comma, and `/a/shop (old)` is not `/a/shop`. So each
//! reading counts for which something is there. That can be too much, which costs a question at most. Too little would let out what is in a
//! folder that nobody noted.
//!
//! This is no shell. Where one would put a name together (`shop{,-old}`, `sh*`), the folder that it lies in counts, since it may be any in there.
//! What isn't on the disk isn't found, nor what a program reads without its name standing in the text.

use globset::Glob;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// How many names are looked up for one text. Beyond that, a name is only taken to go on as far as its word does.
const LOOKS: usize = 5_000_000;
/// The most entries of a folder that are looked at, and how deep a name goes.
const ENTRIES: usize = 1_000_000;
const DEEP: usize = 64;
/// The longest name on all usual disks, in bytes.
const NAME: usize = 255;
/// The most folders that a command goes to first, from which its names can count too.
const FROM: usize = 10;
/// Where a system keeps its programs. Nothing private is there.
const SYSTEM: &[&str] = &["/bin", "/sbin", "/usr/bin", "/usr/sbin", "/usr/local/bin", "/opt/homebrew/bin"];
/// Behind one of these, a shell or a pattern puts a name together.
const JOINS: &[char] = &['{', '*', '?', '[', '$', '`'];

/// The real folders that this text names. For a file, that is the folder that it lies in. Names count from the project and from where the
/// text goes with `cd`, and links by where they lead. Folders in the project are among them.
pub fn folders(text: &str, project: &Path) -> BTreeSet<PathBuf> {
    let mut disk = Disk { lists: HashMap::new(), left: LOOKS, found: BTreeSet::new(), from: vec![project.into()] };
    disk.reads(text);
    // A shell takes quotes out, also in the middle of a name. A backslash can stand before a space, or between two folders.
    let quotes: &[char] = &['"', '\''];
    let plain = text.replace("\\\n", " ").replace('\\', "");
    if text.contains(quotes) {
        disk.reads(&plain.replace(quotes, ""));
    }
    if text.contains('\\') {
        disk.reads(&plain);
        disk.reads(&text.replace('\\', "/"));
    }
    let is_system = |f: &PathBuf| cfg!(unix) && SYSTEM.iter().any(|s| f == Path::new(s));
    disk.found.retain(|f| !is_system(f));
    disk.found
}

fn root(of: &Path) -> PathBuf {
    of.ancestors().last().unwrap_or(of).into()
}

/// Some systems don't tell large and small letters apart.
fn fold(name: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) { name.to_lowercase() } else { name.into() }
}

fn goes_on(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Whether a name can end before this text. After a dot, the end of a sentence is one too.
fn ends(rest: &str) -> bool {
    let after = rest.trim_start_matches('.');
    !rest.starts_with(goes_on) || rest.starts_with('.') && !after.starts_with(|c: char| goes_on(c) || c == '/')
}

struct Disk {
    /// What is in a folder, by the names as [`fold`] gives them. Nothing if that can't be seen.
    lists: HashMap<PathBuf, Option<HashMap<String, String>>>,
    left: usize,
    found: BTreeSet<PathBuf>,
    /// From where a name can count.
    from: Vec<PathBuf>,
}

impl Disk {
    fn reads(&mut self, text: &str) {
        // The word that is read just now, whether it had a slash, and the one before it.
        let (mut before, mut word, mut has_slash, mut last) = (' ', 0, false, "");
        // Only outside of quotes, a star alone stands for all that is there. Texts for a program come after `<<`.
        let (mut quote, mut is_text) = (None, false);
        for (i, c) in text.char_indices() {
            if before.is_whitespace() && !c.is_whitespace() {
                (word, has_slash) = (i, false);
            }
            let starts = before.is_whitespace() || "\"'`;|&<>(){}[,=@".contains(before);
            let in_option = text[word..].starts_with('-');
            // An option can have a path right behind it, such as `-I/a`.
            let is_behind = in_option && (c == '/' && !has_slash && before != ' ' || i > word && (text[i..].starts_with("../") || text[i..].starts_with("~/")));
            if !c.is_whitespace() && !"\"'`".contains(c) && (starts || is_behind) {
                let goes = matches!(last, "cd" | "pushd" | "-C");
                let is_star = c == '*' && (quote.is_some() || is_text) && !text[i + 1..].starts_with(|c: char| !c.is_whitespace());
                if !is_star {
                    self.begins(&text[i..], before, goes);
                }
            }
            has_slash |= c == '/';
            match quote {
                Some(q) if q == c => quote = None,
                None if c == '"' || c == '\'' && !goes_on(before) => quote = Some(c),
                _ => {}
            }
            is_text |= c == '<' && before == '<';
            if c.is_whitespace() && !before.is_whitespace() {
                last = &text[word..i];
            }
            before = c;
        }
    }

    /// A name can begin here. With `goes`, the text goes to it, so others can count from there.
    fn begins(&mut self, text: &str, before: char, goes: bool) {
        // They are in many commands, and nothing comes from there.
        if ["/dev/null", "/dev/std", "/dev/tty", "/dev/fd/", "/dev/zero", "/dev/urandom", "/dev/random"].iter().any(|d| text.starts_with(d)) {
            return;
        }
        // Between other signs, this means a range or the rest of something.
        let is_alone = text.strip_prefix("..").is_some_and(|r| !r.starts_with('/'));
        if is_alone && (!(before.is_whitespace() || "\"'`=".contains(before)) || text[2..].starts_with(|c: char| !c.is_whitespace() && !"\"'`;|&)".contains(c))) {
            return;
        }
        // Such as `A { b, .. }`.
        if is_alone && text[2..].trim_start().starts_with(['}', ']']) {
            return;
        }
        let is_drive = cfg!(windows) && text.as_bytes()[0].is_ascii_alphabetic() && text.get(1..3) == Some(":/");
        let home = std::env::home_dir().filter(|_| text.starts_with("~/"));
        let (from, rest) = match home {
            Some(home) => (vec![home], &text[2..]),
            None if text.starts_with('/') => (vec![root(&self.from[0])], &text[1..]),
            None if is_drive => (vec![PathBuf::from(&text[..3])], &text[3..]),
            None => (self.from.clone(), text),
        };
        let all = std::mem::take(&mut self.found);
        for f in &from {
            self.follow(f, rest, 0);
        }
        if goes {
            let new: Vec<_> = self.found.iter().filter(|f| !self.from.contains(f)).cloned().collect();
            self.from.extend(new.into_iter().take(FROM.saturating_sub(self.from.len())));
        }
        self.found.extend(all);
    }

    /// Goes down by all names that are there and with which the text begins. False if nothing is found.
    fn follow(&mut self, folder: &Path, text: &str, deep: usize) -> bool {
        let text = text.trim_start_matches('/');
        if deep > DEEP {
            return self.found(folder);
        }
        let above = folder.parent().unwrap_or(folder);
        if let Some(rest) = text.strip_prefix("./") {
            return self.follow(folder, rest, deep + 1);
        }
        if let Some(rest) = text.strip_prefix("../") {
            // Else the folder that it leads to is meant.
            return self.follow(above, rest, deep + 1) || self.found(above);
        }
        if text.strip_prefix("..").is_some_and(|r| !r.starts_with(goes_on)) {
            return self.found(above);
        }
        // No longer than a name can be, with the sign behind it.
        let part = &text[..text.ceil_char_boundary(NAME + 1)];
        let part = part.split(['/', '\n']).next().unwrap_or_default();
        let mut is_found = self.patterns(folder, part);
        for (name, len) in self.names(folder, part) {
            let (path, rest) = (folder.join(name), &text[len..]);
            if rest.starts_with(JOINS) && !rest[1..].is_empty() && !is_end(rest) {
                self.found(folder);
            }
            // Only the last one that is there is meant, and not all that lead to it.
            let goes_on = rest.starts_with('/') && path.is_dir() && self.follow(&path, rest, deep + 1);
            is_found |= goes_on || is_program(&path) || self.found(&path);
        }
        is_found
    }

    /// The names in a folder with which this part of a path begins, each with its length there.
    fn names(&mut self, folder: &Path, part: &str) -> Vec<(String, usize)> {
        let is_short = self.left == 0;
        let list = self.lists.entry(folder.into()).or_insert_with(|| list(folder));
        let Some(names) = list else {
            // It is there but can't be looked into, so whatever is named in it counts by the folder.
            if !part.is_empty() {
                self.found.insert(folder.into());
            }
            return vec![];
        };
        let mut found = vec![];
        let whole = part.char_indices().map(|(i, _)| i).chain([part.len()]).take_while(|i| *i <= NAME);
        for end in whole.filter(|i| *i > 0 && ends(&part[*i..])) {
            self.left = self.left.saturating_sub(1);
            if let Some(name) = names.get(&fold(&part[..end])) {
                found.push((name.clone(), end));
            }
            if is_short && part[end..].starts_with(char::is_whitespace) {
                break;
            }
        }
        found
    }

    /// A pattern can stand for a link that leads elsewhere.
    fn patterns(&mut self, folder: &Path, part: &str) -> bool {
        let part = part.split(|c: char| c.is_whitespace() || "\"'`;|&<>()".contains(c)).next().unwrap_or_default();
        if !part.contains(['*', '?', '[', '{']) {
            return false;
        }
        let Ok(glob) = Glob::new(&fold(part)) else { return self.found(folder) };
        let glob = glob.compile_matcher();
        let list = self.lists.entry(folder.into()).or_insert_with(|| list(folder));
        // As in a shell, one with a dot in front has to be named with it.
        let fits = |(name, _): &(&String, &String)| (!name.starts_with('.') || part.starts_with('.')) && glob.is_match(name);
        let all: Vec<PathBuf> = list.iter().flatten().filter(fits).map(|(_, n)| folder.join(n)).collect();
        for path in all.iter().filter(|p| p.is_symlink() && !is_program(p)) {
            self.found(path);
        }
        !all.is_empty() && self.found(folder)
    }

    fn found(&mut self, path: &Path) -> bool {
        let Ok(real) = path.canonicalize() else { return false };
        let folder = if real.is_dir() { real } else { real.parent().unwrap_or(&real).into() };
        self.found.insert(folder);
        true
    }
}

/// Whether the sign here only ends something, such as code in a text.
fn is_end(rest: &str) -> bool {
    rest.starts_with('`') && !rest[1..].starts_with(goes_on)
}

/// Whether this is a link to a program, such as that of Python in the folder of a project. Only one that the system could run by itself
/// counts, and that lies in a folder for programs. A script or any other text behind a link is none, so nothing readable hides that way.
fn is_program(path: &Path) -> bool {
    use std::io::Read;
    if !path.is_symlink() {
        return false;
    }
    let Ok(real) = path.canonicalize() else { return false };
    if !real.is_file() || real.parent().and_then(Path::file_name).is_none_or(|n| n != "bin") {
        return false;
    }
    let mut first = [0; 4];
    let is_read = std::fs::File::open(&real).and_then(|mut f| f.read_exact(&mut first)).is_ok();
    // As programs begin on Linux, Windows and macOS.
    let macos = [[0xcf, 0xfa, 0xed, 0xfe], [0xca, 0xfe, 0xba, 0xbe], [0xfe, 0xed, 0xfa, 0xcf]];
    is_read && (first == *b"\x7fELF" || first.starts_with(b"MZ") || macos.contains(&first))
}

fn list(folder: &Path) -> Option<HashMap<String, String>> {
    let all = std::fs::read_dir(folder).ok()?.take(ENTRIES + 1).flatten();
    let names: HashMap<_, _> = all.filter_map(|e| e.file_name().into_string().ok()).map(|n| (fold(&n), n)).collect();
    (names.len() <= ENTRIES).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(all: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        for file in all {
            std::fs::create_dir_all(real.join(file).parent().unwrap()).unwrap();
            std::fs::write(real.join(file), "").unwrap();
        }
        (dir, real)
    }

    #[test]
    fn a_name_goes_on_as_far_as_something_is_there() {
        let (_dir, at) = place(&["shop/a", "shop (old)/a", "shop, 2/deep down/a", "shop's/a", "p/src/b"]);
        let p = at.join("p");
        let of = |text: &str| folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        for (name, more) in [("shop (old)", ""), ("shop, 2/deep down", ""), ("shop's", ""), ("shop", "")] {
            let path = format!("{}/{name}/a{more}", at.display());
            let escaped = path.replace(' ', "\\ ").replace('(', "\\(").replace(')', "\\)").replace('\'', "\\'");
            for text in [format!("cat \"{path}\""), format!("cat {escaped}"), format!("x -I{path} y"), format!("--at={path};ls"), format!("cat '../{name}/a'")] {
                assert!(of(&text).contains(&at.join(name)), "{text}: {:?}", of(&text));
            }
        }
        // One that isn't there counts by the folder that it would be in.
        assert_eq!(of(&format!("cat {}/gone/x", at.display())), vec![at.clone()]);
        assert_eq!(of("ls .."), vec![at.clone()]);
        for text in ["cat src/b", "ls ./src > /dev/null", "s/a/b/", "a/b and/or c", "", "/", "//", "./", "cat shop/a"] {
            assert!(of(text).is_empty(), "{text}: {:?}", of(text));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_counts_by_where_it_leads() {
        let (_dir, at) = place(&["private/a", "p/src/b"]);
        let p = at.join("p");
        std::os::unix::fs::symlink(at.join("private"), p.join("link")).unwrap();
        for text in ["cat link/a", "cat ./link/a", "cat src/../link/a", "cd link"] {
            assert!(folders(text, &p).contains(&at.join("private")), "{text}");
        }
    }

    #[test]
    fn a_long_text_takes_no_long_time() {
        let (_dir, at) = place(&["p/src/b", "p/a"]);
        let start = std::time::Instant::now();
        let all = folders(&"some words, src/b and (more) a ".repeat(10_000), &at.join("p"));
        assert!(all.iter().all(|f| f.starts_with(at.join("p"))) && start.elapsed().as_secs() < 5, "{:?} {all:?}", start.elapsed());
        // Much lies there. What is really named is found all the same, and no more.
        let many = at.join("many");
        std::fs::create_dir(&many).unwrap();
        (0..20_000).for_each(|i| std::fs::write(many.join(format!("f{i}")), "").unwrap());
        let all = folders(&format!("cat <<E\n{}\nE\ncat ../p/a", "Some words, f7 and more. ".repeat(4_000)), &many);
        assert_eq!(all, BTreeSet::from([many.clone(), at.join("p")]));
        folders(&"../".repeat(100_000), &at.join("p"));
        folders(&"/".repeat(100_000), &at.join("p"));
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }

    #[test]
    fn a_name_that_a_shell_puts_together_counts_by_the_folder_that_it_is_in() {
        let (_dir, at) = place(&["shop-old/a", "shop (old)/a", "p/src/b", "shop/a"]);
        let (p, x) = (at.join("p"), at.display());
        let of = |text: &str| folders(text, &p);
        for text in ["cat ../shop{,-old}/a", &format!("cat {x}/shop{{,-old}}/a"), "cat ../sh*/a", "cat ../shop*/a", "cat ../shop?old/a", "cat ../shop$X/a", "cat ../[s]hop/a"] {
            assert!(of(text).contains(&at), "{text}: {:?}", of(text));
        }
        for text in ["cat ../shop\"-old\"/a", "cat ../sh'op-old'/a", &format!("cat {x}/shop\"-old\"/a"), "cat ../shop\\-old/a", "tar -xzf../shop-old/a"] {
            assert!(of(text).contains(&at.join("shop-old")), "{text}: {:?}", of(text));
        }
        for text in ["cat ../shop' (old)'/a", &format!("tar -xzf{x}/shop (old)/a"), "tar -xzf../shop (old)/a"] {
            assert!(of(text).contains(&at.join("shop (old)")), "{text}: {:?}", of(text));
        }
        // An exact name counts, and one that only begins alike doesn't.
        assert_eq!(of("cat ../shop-old/a"), BTreeSet::from([at.join("shop-old")]));
        let two: BTreeSet<_> = ["shop", "shop-old"].map(|n| at.join(n)).into();
        assert_eq!(of("cat ../shop ../shop-old/a"), two);
        assert_eq!(of("Look at ../shop, and then at ../shop-old."), two);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_found_in_whatever_way_it_is_named() {
        let (_dir, at) = place(&["private/a", "p/src/b", "p/src/deep/c", "private/bin/secret"]);
        let (p, private) = (at.join("p"), at.join("private"));
        std::os::unix::fs::symlink(&private, p.join("src/link")).unwrap();
        for text in ["cd src && cat link/a", "pushd src; cat link/a", "git -C src show link", "cd src && cd deep && cat ../link/a", "cat src/li*/a", "cat src/l?nk/a",
                     "cat src/{link,b}/a", "cat src/l\"ink\"/a", "cat src/'link'/a", "cd src && cat *", "bash -c 'cd src && cat li*/a'", "ls src/*"] {
            assert!(folders(text, &p).contains(&private), "{text}: {:?}", folders(text, &p));
        }
        // A program behind a link is only run. A text there can be read, whatever it is called and may do.
        std::fs::create_dir_all(p.join(".venv/bin")).unwrap();
        std::os::unix::fs::symlink(private.join("bin/secret"), p.join(".venv/bin/python")).unwrap();
        let run = |first: &[u8]| {
            std::fs::write(private.join("bin/secret"), first).unwrap();
            std::fs::set_permissions(private.join("bin/secret"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            folders(".venv/bin/python -m pytest", &p).contains(&private.join("bin"))
        };
        assert!(run(b"#!/bin/sh\necho secret") && run(b"") && run(b"text") && !run(b"\x7fELF and more"));
        // Nor does it hide what is named beside it.
        assert!(folders(&format!(".venv/bin/python {}/a", private.display()), &p).contains(&private));
    }

    /// What is only text, and what stays in the project, is no reason to ask.
    #[test]
    fn daily_commands_name_nothing_else() {
        let (_dir, at) = place(&["p/src/main.rs", "p/tests/a.py", "p/package.json", "p/node_modules/x/i.js", "p/target/debug/x", "other/a", "home/a"]);
        let p = at.join("p");
        #[cfg(unix)]
        if Path::new("/usr/bin/env").exists() {
            std::fs::create_dir_all(p.join(".venv/bin")).unwrap();
            std::os::unix::fs::symlink("/usr/bin/env", p.join(".venv/bin/python")).unwrap();
        }
        for text in [
            "git status", "git diff HEAD^..", "git log main..other", "git log --oneline HEAD~3..HEAD -- src", "git commit -m 'Fix a/b and/or c. See (..) too'",
            "git commit -F - <<'E'\nFix the shop\n\n* one (1/2)\n* two: src/main.rs, 50%\nE", "git push -u origin a/b", "git show HEAD:src/main.rs",
            "cargo test --workspace --features a,b -- --nocapture 2>&1 | tail -5", "RUSTFLAGS='-C debuginfo=0' cargo build --target-dir=target",
            "rg 'Some(..)' src", "rg 'Foo { a, .. }' src | head", "rg '[a-z]+/(\\d+)' src", "npm install && npm run build -- --out=dist", "npx tsc -p . > /dev/null 2>&1",
            ".venv/bin/python -m pytest tests/a.py::test_x", "python3 -c 'print(1/2, [1:2], {\"a\": 3})'", "PATH=/usr/bin:$PATH make -j4", "node -e \"require('x')\"",
            "sed -i 's/a/b/g; s#/x/y#z#' src/main.rs", "sed -n '1,20p' src/main.rs", "find . -name '*.rs' -not -path './target/*' -exec wc -l {} +", "ls -la *", "ls src/*.rs",
            "awk '{ s += $1 / 2 } END { print s }' src/main.rs", "cat > src/new.rs <<EOF\n//! A text.\nuse a::{b, c};\nfn a() { b[..2] } // 1/2\nEOF",
            "#!/usr/bin/env bash\nset -e\nfor f in src/*; do echo \"$f\"; done", "curl -s https://example.com/home/a?b=c | jq '.[0] // {}'", "x=$(cat src/main.rs); echo ${x%/*}",
            "test -f src/main.rs && echo yes || echo no", "tar czf out.tgz src", "gcc -Isrc -Lsrc -o a src/a.c", "docker run --rm -v data:/data x sh -c 'ls /'",
        ] {
            let all: Vec<_> = folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect();
            assert!(all.is_empty(), "{text}: {all:?}");
        }
    }
}
