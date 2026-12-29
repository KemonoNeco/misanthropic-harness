//! The folder with the settings of the server, what was applied, and the results.
//!
//! `server.json` belongs to the user, who may edit it at any time. `applied.json` says what was set in it by `apply`, so that
//! everything else in it is known to be theirs.

use crate::bench::{hex, Exact, Identity};
use crate::plan::Now;
use crate::servers::{Options, Program};
use crate::tune::Measured;
use misan_harness::settings::display;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const SETTINGS: &str = "server.json";
const APPLIED: &str = "applied.json";
const UNDO: &str = "undo";
pub const RESULTS: &str = "results";
const HASHES: &str = "hashes.json";

/// Where it is unless the user says otherwise.
pub fn usual() -> Option<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute()).map(|h| h.join(".misan").join("engine"))
}

/// What stands in `server.json`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Own {
    /// Which kind of server it is.
    pub server: String,
    pub program: PathBuf,
    pub model: PathBuf,
    pub port: u16,
    #[serde(default, deserialize_with = "options")]
    pub options: Options,
}

/// People write numbers and `true` too.
fn options<'de, D: Deserializer<'de>>(from: D) -> Result<Options, D::Error> {
    let all = BTreeMap::<String, Value>::deserialize(from)?;
    let mut options = Options::new();
    for (name, value) in all {
        let value = match value {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(true) => String::new(),
            _ => return Err(serde::de::Error::custom(format!("the option {name} needs a text, a number or true. To turn it off, take it out"))),
        };
        let name = name.trim_start_matches('-').to_string();
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '=') {
            return Err(serde::de::Error::custom(format!("{name:?} is not the name of an option")));
        }
        if options.insert(name.clone(), value).is_some() {
            return Err(serde::de::Error::custom(format!("the option {name} is there twice")));
        }
    }
    Ok(options)
}

/// One change that was applied.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Step {
    pub at: jiff::Timestamp,
    /// The hashes of `server.json` before and after it, and the copy of what it was before.
    before: String,
    after: String,
    copy: String,
    /// What `apply` had set after this step, by a plan and by tuning.
    pub planned: Options,
    pub tuned: Options,
    /// How fast it was then, to tell later whether that still holds.
    pub identity: Identity,
    pub measured: Measured,
    /// The same settings with a newer server, model or driver, if a recheck found them as fast.
    #[serde(default)]
    pub rechecked: Option<Identity>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Applied {
    steps: Vec<Step>,
}

/// What a change is to be.
pub struct Change {
    pub planned: Options,
    pub tuned: Options,
    pub identity: Identity,
    pub measured: Measured,
}

pub struct Home {
    pub folder: PathBuf,
}

/// `server.json` as it is now.
#[derive(Clone, Debug)]
pub struct Settings {
    pub own: Own,
    bytes: Vec<u8>,
}

fn sha(bytes: &[u8]) -> String {
    hex(Sha256::digest(bytes))
}

/// Writes a file whole or not at all.
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let part = path.with_extension("part");
    let done = (|| {
        let mut file = std::fs::File::create(&part)?;
        if let Ok(old) = path.metadata() {
            file.set_permissions(old.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, path)
    })();
    done.map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("{} can't be written: {e}.", display(path))
    })
}

fn json(value: &impl Serialize) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(value).map(|mut v| {
        v.push(b'\n');
        v
    }).map_err(|e| e.to_string())
}

fn parsed<'a, T: Deserialize<'a>>(path: &Path, bytes: &'a [u8]) -> Result<T, String> {
    // Some editors on Windows write this mark first.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    serde_json::from_slice(bytes).map_err(|e| format!("{} is not valid: {e}.", display(path)))
}

impl Home {
    pub fn new(folder: impl Into<PathBuf>) -> Home {
        Home { folder: folder.into() }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        let path = self.file(SETTINGS);
        std::fs::read(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("There is no {} yet. Make it with: misan-engine setup --program PATH --model FILE", display(&path)),
            _ => format!("{} can't be read: {e}.", display(&path)),
        })
    }

    pub fn settings(&self) -> Result<Settings, String> {
        let bytes = self.bytes()?;
        let own: Own = parsed(&self.file(SETTINGS), &bytes)?;
        for path in [&own.program, &own.model] {
            // One that is not whole would mean another file in each folder, such as one that a project brought along.
            if !path.is_absolute() {
                return Err(format!("{} in server.json has to be a whole path.", display(path)));
            }
        }
        Ok(Settings { own, bytes })
    }

    /// Makes a new `server.json`. Never replaces one.
    pub fn setup(&self, own: &Own) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.folder).map_err(|e| format!("{} can't be made: {e}.", display(&self.folder)))?;
        let path = self.file(SETTINGS);
        if path.exists() {
            return Err(format!("{} is there already. Edit it, or take it away first.", display(&path)));
        }
        write(&path, &json(own)?)?;
        Ok(path)
    }

    /// The steps that count, with `server.json` as it is.
    fn applied(&self, bytes: &[u8]) -> Result<Applied, String> {
        let path = self.file(APPLIED);
        let mut all: Applied = match std::fs::read(&path) {
            Ok(b) => parsed(&path, &b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Applied::default()),
            Err(e) => return Err(format!("{} can't be read: {e}.", display(&path))),
        };
        // It was written before the settings. If they are as before the step, that never came to its end.
        let now = sha(bytes);
        if all.steps.last().is_some_and(|s| s.before == now && s.after != now) {
            all.steps.pop();
        }
        Ok(all)
    }

    /// The last step that was applied, if any.
    pub fn last(&self, settings: &Settings) -> Result<Option<Step>, String> {
        Ok(self.applied(&settings.bytes)?.steps.pop())
    }

    /// Tells what the user set from what `apply` did. What has another value now than it was given is theirs.
    pub fn now(&self, settings: &Settings, program: &Program) -> Result<Now, String> {
        let Some(last) = self.last(settings)? else { return Ok(Now { yours: settings.own.options.clone(), ..Now::default() }) };
        let has = &settings.own.options;
        let still = |all: &Options| -> Options { all.iter().filter(|(n, v)| has.get(*n) == Some(v)).map(|(n, v)| (n.clone(), v.clone())).collect() };
        let (planned, tuned) = (still(&last.planned), still(&last.tuned));
        let yours: Options = has.iter().filter(|(n, _)| !planned.contains_key(*n) && !tuned.contains_key(*n)).map(|(n, v)| (n.clone(), v.clone())).collect();
        let gone = |n: &&String| program.set(n, has).is_none() && !has.contains_key(*n);
        let taken_out = last.planned.keys().chain(last.tuned.keys()).filter(gone).cloned().collect();
        Ok(Now { yours, tuned, taken_out })
    }

    /// Sets these options. `settings` is what the change was worked out from, so it is refused if the file is another one now.
    pub fn apply(&self, settings: &Settings, options: &Options, change: Change) -> Result<(), String> {
        if self.bytes()? != settings.bytes {
            return Err("You edited server.json meanwhile, so nothing was changed.".into());
        }
        let mut applied = self.applied(&settings.bytes)?;
        let path = self.file(SETTINGS);
        // All else stays as the user wrote it, also the order.
        let mut whole: serde_json::Map<String, Value> = parsed(&path, &settings.bytes)?;
        whole.insert("options".into(), serde_json::to_value(options).map_err(|e| e.to_string())?);
        let new = json(&whole)?;
        if new == settings.bytes {
            return Err("These settings are there already.".into());
        }
        let undo = self.file(UNDO);
        std::fs::create_dir_all(&undo).map_err(|e| format!("{} can't be made: {e}.", display(&undo)))?;
        let before = sha(&settings.bytes);
        let copy = format!("{:03}-{}.json", applied.steps.len() + 1, &before[..12]);
        write(&undo.join(&copy), &settings.bytes)?;
        applied.steps.push(Step {
            at: jiff::Timestamp::now(),
            before,
            after: sha(&new),
            copy,
            planned: change.planned,
            tuned: change.tuned,
            identity: change.identity,
            measured: change.measured,
            rechecked: None,
        });
        write(&self.file(APPLIED), &json(&applied)?)?;
        write(&path, &new)
    }

    /// Puts back the file from before the last step, to the byte.
    pub fn undo(&self) -> Result<String, String> {
        let bytes = self.bytes()?;
        let mut applied = self.applied(&bytes)?;
        let Some(last) = applied.steps.pop() else { return Err("Nothing was applied, so there is nothing to undo.".into()) };
        if sha(&bytes) != last.after {
            return Err("You edited server.json since then, so it was left as it is.".into());
        }
        let copy = self.file(UNDO).join(&last.copy);
        let old = std::fs::read(&copy).map_err(|e| format!("The copy {} can't be read: {e}. Nothing was changed.", display(&copy)))?;
        if sha(&old) != last.before {
            return Err(format!("The copy {} is not what it was. Nothing was changed.", display(&copy)));
        }
        // In this order, since a step whose settings are not there any more does not count, see `applied`.
        write(&self.file(SETTINGS), &old)?;
        write(&self.file(APPLIED), &json(&applied)?)?;
        let _ = std::fs::remove_file(copy);
        Ok(format!("server.json is as it was before {}.", last.at.strftime("%Y-%m-%d %H:%M UTC")))
    }

    /// Notes that the last settings are still as fast with this server, model and driver.
    pub fn rechecked(&self, settings: &Settings, identity: Identity) -> Result<(), String> {
        let mut applied = self.applied(&settings.bytes)?;
        if let Some(last) = applied.steps.last_mut() {
            last.rechecked = Some(identity);
        }
        write(&self.file(APPLIED), &json(&applied)?)
    }

    /// Keeps a result, and gives the path to it.
    pub fn keep(&self, kind: &str, result: &impl Serialize) -> Result<PathBuf, String> {
        let folder = self.file(RESULTS);
        std::fs::create_dir_all(&folder).map_err(|e| format!("{} can't be made: {e}.", display(&folder)))?;
        let path = folder.join(format!("{kind}-{}.json", jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S-%3f")));
        write(&path, &json(result)?)?;
        Ok(path)
    }

    /// The newest result of this kind.
    pub fn newest<T: for<'a> Deserialize<'a>>(&self, kind: &str) -> Result<Option<T>, String> {
        let files = std::fs::read_dir(self.file(RESULTS)).into_iter().flatten().flatten().map(|e| e.path());
        let of_kind = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("{kind}-")) && n.ends_with(".json"));
        files.filter(of_kind).max().map(|p| read(&p)).transpose()
    }

    /// The hash of a model, whose parts are counted as one. A file that has the same size and time as before is not read again.
    pub fn model(&self, parts: &[PathBuf]) -> Result<Exact, String> {
        let mut known: BTreeMap<String, String> = std::fs::read(self.file(HASHES)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let (mut bytes, mut hashes, mut keys) = (0, vec![], vec![]);
        for part in parts {
            let bad = |e: std::io::Error| format!("{} can't be read: {e}.", display(part));
            let about = part.metadata().map_err(bad)?;
            let changed = about.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            bytes += about.len();
            let key = format!("{}|{}|{changed}", display(part), about.len());
            let hash = match known.get(&key) {
                Some(h) => h.clone(),
                None => hashed(part).map_err(bad)?,
            };
            hashes.push(hash.clone());
            keys.push((key, hash));
        }
        if keys.iter().any(|(k, _)| !known.contains_key(k)) {
            known.extend(keys);
            // It only saves time, so a failure does no harm.
            let _ = json(&known).and_then(|b| write(&self.file(HASHES), &b));
        }
        let sha256 = if hashes.len() == 1 { hashes.remove(0) } else { sha(hashes.concat().as_bytes()) };
        let name = parts.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(Exact { name, sha256, bytes })
    }
}

/// A result from a file.
pub fn read<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{} can't be read: {e}.", display(path)))?;
    parsed(path, &bytes)
}

fn hashed(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let (mut h, mut part) = (Sha256::new(), vec![0; 1024 * 1024]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(hex(h.finalize())),
            n => h.update(&part[..n]),
        }
    }
}

/// The hash of a program with the libraries beside it, which can hold most of a server.
pub fn program(path: &Path) -> Result<Exact, String> {
    let bad = |e: std::io::Error| format!("{} can't be read: {e}.", display(path));
    // Libraries lie beside the real file, not beside a link to it.
    let real = path.canonicalize().map_err(bad)?;
    let library = |p: &PathBuf| {
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        p.is_file() && (name.ends_with(".dll") || name.ends_with(".so") || name.contains(".so.") || name.ends_with(".dylib"))
    };
    let mut beside: Vec<_> = real.parent().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten().map(|e| e.path()).filter(library).collect();
    beside.sort();
    let mut all = String::new();
    let mut bytes = 0;
    for file in std::iter::once(&real).chain(&beside) {
        bytes += file.metadata().map_err(bad)?.len();
        all += &format!("{} {}\n", file.file_name().unwrap_or_default().to_string_lossy(), hashed(file).map_err(bad)?);
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Exact { name, sha256: sha(all.as_bytes()), bytes })
}
