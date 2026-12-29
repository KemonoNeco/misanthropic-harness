//! Reads what a model file in the GGUF format says about itself, without the weights.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

/// What the plan needs to know about a model. `None` if the file does not say.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Model {
    pub name: String,
    pub bytes: u64,
    /// Such as `qwen3moe`.
    pub kind: Option<String>,
    pub layers: Option<u64>,
    /// How many tokens it was made for.
    pub context: Option<u64>,
    /// The bytes that each token of a conversation takes in memory, over all layers.
    pub token_bytes: Option<u64>,
    /// A mixture of experts, whose large parts can be kept out of the memory of the graphics card at a smaller loss.
    pub experts: bool,
    /// It has layers of its own that guess the next words.
    pub guesses: bool,
}

/// No text or list in a header is longer. This keeps a broken file from filling the memory.
const MOST: u64 = 64 * 1024 * 1024;

enum Value {
    Number(u64),
    Text(String),
    /// The numbers of a list. Lists of texts, such as the words of the model, are read past.
    List(Vec<u64>),
    Other,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn number<const N: usize>(from: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    from.read_exact(&mut b)?;
    Ok(b)
}

fn u64_in(from: &mut impl Read) -> io::Result<u64> {
    Ok(u64::from_le_bytes(number(from)?))
}

fn u32_in(from: &mut impl Read) -> io::Result<u32> {
    Ok(u32::from_le_bytes(number(from)?))
}

fn text(from: &mut impl Read) -> io::Result<String> {
    let length = u64_in(from)?;
    if length > MOST {
        return Err(bad("a text in its header is too long"));
    }
    let mut b = vec![];
    from.take(length).read_to_end(&mut b)?;
    if b.len() as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}

fn value(from: &mut impl Read, kind: u32, deep: u8) -> io::Result<Value> {
    // A negative number has no meaning in what is used here.
    let signed = |n: i64| u64::try_from(n).map_or(Value::Other, Value::Number);
    Ok(match kind {
        0 | 7 => Value::Number(number::<1>(from)?[0].into()),
        1 => signed(i8::from_le_bytes(number(from)?).into()),
        2 => Value::Number(u16::from_le_bytes(number(from)?).into()),
        3 => signed(i16::from_le_bytes(number(from)?).into()),
        4 => Value::Number(u32_in(from)?.into()),
        5 => signed(i32::from_le_bytes(number(from)?).into()),
        6 => {
            number::<4>(from)?;
            Value::Other
        }
        8 => Value::Text(text(from)?),
        9 => {
            let (of, length) = (u32_in(from)?, u64_in(from)?);
            if length > MOST || deep > 3 {
                return Err(bad("a list in its header is too long"));
            }
            let mut all = vec![];
            for _ in 0..length {
                if let Value::Number(n) = value(from, of, deep + 1)? {
                    all.push(n);
                }
            }
            Value::List(all)
        }
        10 => Value::Number(u64_in(from)?),
        11 => signed(i64::from_le_bytes(number(from)?)),
        12 => {
            number::<8>(from)?;
            Value::Other
        }
        _ => return Err(bad("its header has a kind of value that is not known")),
    })
}

/// All files of a model. One that is split names its parts `…-00001-of-00003.gguf`.
pub fn parts(first: &Path) -> Vec<PathBuf> {
    let split = || {
        let name = first.file_name()?.to_str()?;
        let rest = name.strip_suffix(".gguf")?;
        let (head, count) = rest.rsplit_once("-of-")?;
        let start = head.strip_suffix("00001")?;
        let number: u32 = count.parse().ok().filter(|n| count.len() == 5 && (2..1000).contains(n))?;
        Some((1..=number).map(|i| first.with_file_name(format!("{start}{i:05}-of-{count}.gguf"))).collect())
    };
    split().unwrap_or_else(|| vec![first.into()])
}

pub fn read(path: &Path) -> io::Result<Model> {
    let mut bytes = 0;
    for part in parts(path) {
        bytes += part.metadata()?.len();
    }
    let mut from = BufReader::new(File::open(path)?);
    if &number::<4>(&mut from)? != b"GGUF" {
        return Err(bad("it is not a GGUF file"));
    }
    if !(2..=3).contains(&u32_in(&mut from)?) {
        return Err(bad("this version of GGUF is not known"));
    }
    u64_in(&mut from)?;
    let count = u64_in(&mut from)?;
    let mut all = BTreeMap::new();
    for _ in 0..count.min(1_000_000) {
        let key = text(&mut from)?;
        let kind = u32_in(&mut from)?;
        all.insert(key, value(&mut from, kind, 0)?);
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let kind = match all.get("general.architecture") {
        Some(Value::Text(t)) => t.clone(),
        _ => return Ok(Model { name, bytes, ..Model::default() }),
    };
    let one = |key: &str| match all.get(&format!("{kind}.{key}")) {
        Some(Value::Number(n)) => Some(*n),
        _ => None,
    };
    let layers = one("block_count");
    // One number for all layers, or one for each.
    let over_layers = |key: &str| match all.get(&format!("{kind}.{key}")) {
        Some(Value::Number(n)) => n.checked_mul(layers?),
        Some(Value::List(l)) if !l.is_empty() => l.iter().try_fold(0u64, |a, n| a.checked_add(*n)),
        _ => None,
    };
    let heads = match all.get(&format!("{kind}.attention.head_count")) {
        Some(Value::Number(n)) => Some(*n),
        Some(Value::List(l)) => l.iter().copied().max(),
        _ => None,
    };
    let per_head = || one("embedding_length")?.checked_div(heads?);
    let length = |key| one(key).or_else(per_head);
    // Two bytes for each number, as the server keeps them unless told otherwise. It is the most, since some kinds of model look
    // back only a part of the way, or keep a state of a fixed size.
    let token_bytes = || {
        let heads = over_layers("attention.head_count_kv").or_else(|| over_layers("attention.head_count"))?;
        heads.checked_mul(length("attention.key_length")?.checked_add(length("attention.value_length")?)?)?.checked_mul(2)
    };
    Ok(Model {
        name,
        bytes,
        layers,
        context: one("context_length"),
        token_bytes: token_bytes(),
        experts: one("expert_count").is_some_and(|n| n > 0),
        guesses: one("nextn_predict_layers").is_some_and(|n| n > 0),
        kind: Some(kind),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(to: &mut Vec<u8>, key: &str, kind: u32, value: &[u8]) {
        to.extend((key.len() as u64).to_le_bytes());
        to.extend(key.as_bytes());
        to.extend(kind.to_le_bytes());
        to.extend(value);
    }

    fn file(entries: &[(&str, u32, Vec<u8>)]) -> Vec<u8> {
        let mut all = b"GGUF".to_vec();
        all.extend(3u32.to_le_bytes());
        all.extend(0u64.to_le_bytes());
        all.extend((entries.len() as u64).to_le_bytes());
        for (key, kind, value) in entries {
            put(&mut all, key, *kind, value);
        }
        all
    }

    fn word(t: &str) -> Vec<u8> {
        [&(t.len() as u64).to_le_bytes()[..], t.as_bytes()].concat()
    }

    fn list(kind: u32, all: &[Vec<u8>]) -> Vec<u8> {
        [&kind.to_le_bytes()[..], &(all.len() as u64).to_le_bytes(), &all.concat()].concat()
    }

    #[test]
    fn a_header_says_how_large_the_model_and_its_conversations_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.gguf");
        let n = |n: u32| n.to_le_bytes().to_vec();
        let mut entries = vec![
            ("general.architecture", 8, word("qwen3moe")),
            ("tokenizer.ggml.tokens", 9, list(8, &[word("a"), word("bc")])),
            ("qwen3moe.block_count", 4, n(48)),
            ("qwen3moe.context_length", 4, n(262_144)),
            ("qwen3moe.embedding_length", 4, n(2_048)),
            ("qwen3moe.attention.head_count", 4, n(32)),
            ("qwen3moe.attention.head_count_kv", 4, n(4)),
            ("qwen3moe.attention.key_length", 4, n(128)),
            ("qwen3moe.attention.value_length", 4, n(128)),
            ("qwen3moe.expert_count", 4, n(128)),
        ];
        std::fs::write(&path, file(&entries)).unwrap();
        let m = read(&path).unwrap();
        assert_eq!((m.kind.as_deref(), m.layers, m.context, m.experts), (Some("qwen3moe"), Some(48), Some(262_144), true));
        assert_eq!((m.token_bytes, m.bytes), (Some(48 * 4 * 256 * 2), path.metadata().unwrap().len()));
        // One number for each layer, and the length worked out from the others.
        entries[6] = ("qwen3moe.attention.head_count_kv", 9, list(5, &[n(4), n(0), n(2)]));
        entries.drain(7..9);
        std::fs::write(&path, file(&entries)).unwrap();
        assert_eq!(read(&path).unwrap().token_bytes, Some(6 * 128 * 2));
        // What is missing is not known, and no error.
        std::fs::write(&path, file(&entries[..2])).unwrap();
        let m = read(&path).unwrap();
        assert_eq!((m.layers, m.context, m.token_bytes, m.experts), (None, None, None, false));
    }

    #[test]
    fn a_broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.gguf");
        let good = file(&[("general.architecture", 8, word("gemma3"))]);
        let mut long = good.clone();
        long[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
        for broken in [&b"nothing"[..], &good[..good.len() - 2], &long] {
            std::fs::write(&path, broken).unwrap();
            assert!(read(&path).is_err());
        }
    }

    #[test]
    fn a_model_in_parts_is_counted_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let at = |i: u32| dir.path().join(format!("m-0000{i}-of-00002.gguf"));
        std::fs::write(at(1), file(&[("general.architecture", 8, word("gemma3"))])).unwrap();
        assert!(read(&at(1)).is_err(), "a part is missing");
        std::fs::write(at(2), [0; 1000]).unwrap();
        assert_eq!(parts(&at(1)), [at(1), at(2)]);
        assert_eq!(read(&at(1)).unwrap().bytes, at(1).metadata().unwrap().len() + 1000);
        assert_eq!(parts(Path::new("a-of-b.gguf")), [Path::new("a-of-b.gguf")]);
    }
}
