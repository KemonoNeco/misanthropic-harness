//! Reads what a model file in the GGUF format says about itself, without the weights.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};

/// What the plan needs to know about a model. `None` if the file does not say.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Model {
    pub name: String,
    pub bytes: u64,
    /// How much of that is a table with a few numbers for each token or group of tokens. Only single rows of it are needed at a time, so
    /// a server can leave it on the disk.
    pub table_bytes: u64,
    /// Such as `qwen3moe`.
    pub kind: Option<String>,
    pub layers: Option<u64>,
    /// How many tokens it was made for.
    pub context: Option<u64>,
    /// The bytes that each token of a conversation takes in memory, over all layers.
    pub token_bytes: Option<u64>,
    /// So many tokens back is as far as some layers look. A server need not keep more for those. 0 if there are none, or it is not known.
    pub window: u64,
    /// How much of `token_bytes` is for those layers.
    pub window_bytes: u64,
    /// A mixture of experts, whose large parts can be kept out of the memory of the graphics card at a smaller loss.
    pub experts: bool,
    /// Whether those large parts lie in these files. Some servers can keep them in another one.
    pub experts_inside: bool,
    /// It has layers of its own that guess the next words.
    pub guesses: bool,
}

/// No text or list in a header is longer. This keeps a broken file from filling the memory.
const MOST: u64 = 64 * 1024 * 1024;

/// What the table of [`Model::table_bytes`] is called.
const TABLE: &str = "per_layer_token_embd.weight";
/// What the names of all weights of experts have in them.
const EXPERTS: &str = "_exps.";

/// How the layers of a kind of model take turns, for what its header leaves out.
struct Turns {
    /// One layer in so many looks back all the way, and the others only over a window.
    whole: u64,
    /// Whether that is the first of each group, and not the last.
    first: bool,
    /// The window, if the header does not name it.
    window: u64,
}

/// The kinds that are known to have such layers. For any other, a header has to list them, or else all count as looking back all the way.
fn turns(kind: &str) -> Option<Turns> {
    let (whole, first, window) = match kind {
        "gemma2" => (2, false, 4096),
        "gpt-oss" => (2, false, 0),
        "exaone-moe" => (4, false, 128),
        "smallthinker" => (4, true, 4096),
        "cohere2moe" | "laguna" => (4, true, 0),
        "afmoe" | "cohere2" | "ergo" | "exaone4" | "limite" | "mellum" | "muse-glimmer" | "olmo2" | "quark" => (4, false, 0),
        "gemma3n" | "ricursive" => (5, false, 0),
        "gemma3" => (6, false, 0),
        "plamo3" => (8, false, 0),
        _ => return None,
    };
    Some(Turns { whole, first, window })
}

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

/// What the header of a file says, the bytes of the table if it lies in this file, and whether experts do.
fn header(path: &Path) -> io::Result<(BTreeMap<String, Value>, u64, bool)> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut from = BufReader::new(file);
    if &number::<4>(&mut from)? != b"GGUF" {
        return Err(bad("it is not a GGUF file"));
    }
    if !(2..=3).contains(&u32_in(&mut from)?) {
        return Err(bad("this version of GGUF is not known"));
    }
    let (weights, count) = (u64_in(&mut from)?, u64_in(&mut from)?);
    let mut all = BTreeMap::new();
    for _ in 0..count.min(1_000_000) {
        let key = text(&mut from)?;
        let kind = u32_in(&mut from)?;
        all.insert(key, value(&mut from, kind, 0)?);
    }
    let (mut table, mut starts, mut experts) = (None, vec![], false);
    for _ in 0..weights.min(1_000_000) {
        let name = text(&mut from)?;
        for _ in 0..u32_in(&mut from)? {
            u64_in(&mut from)?;
        }
        u32_in(&mut from)?;
        let start = u64_in(&mut from)?;
        starts.push(start);
        experts |= name.contains(EXPERTS);
        table = table.or((name == TABLE).then_some(start));
    }
    // It ends where the next one starts, or with the file. The starts are counted from the end of the header.
    let end = size.saturating_sub(from.stream_position()?);
    let table = table.map_or(0, |start| starts.into_iter().filter(|s| *s > start).fold(end, u64::min).saturating_sub(start));
    Ok((all, table, experts))
}

pub fn read(path: &Path) -> io::Result<Model> {
    let (all, mut table_bytes, mut experts_inside) = header(path)?;
    let mut bytes = 0;
    for part in parts(path) {
        bytes += part.metadata()?.len();
        if part != path {
            // Only the first part has to say what the model is. One that can't be read has nothing in it that is known.
            let (table, experts) = header(&part).map_or((0, false), |(_, table, experts)| (table, experts));
            table_bytes += table;
            experts_inside |= experts;
        }
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let kind = match all.get("general.architecture") {
        Some(Value::Text(t)) => t.clone(),
        _ => return Ok(Model { name, bytes, table_bytes, experts_inside, ..Model::default() }),
    };
    let one = |key: &str| match all.get(&format!("{kind}.{key}")) {
        Some(Value::Number(n)) => Some(*n),
        _ => None,
    };
    let layers = one("block_count");
    let entry = |key: &str| all.get(&format!("{kind}.{key}"));
    // Some layers keep a state of a fixed size and nothing for each token. The file lists them, or says how far those lie apart that
    // keep something for each. For these kinds it can leave out both.
    let usual = match kind.as_str() {
        "minimax-01" => Some(8),
        "qwen3next" | "qwen35" | "qwen35moe" | "qwen4exp" => Some(4),
        _ => None,
    };
    let (fixed, apart) = (entry("attention.recurrent_layers"), one("full_attention_interval").filter(|n| *n > 0).or(usual));
    // The last layers can use what others keep.
    let own = if kind == "gemma3n" { 20 } else { layers.unwrap_or(u64::MAX).saturating_sub(one("attention.shared_kv_layers").unwrap_or(0)) };
    let keeps = |layer: usize| {
        let listed = match fixed {
            Some(Value::List(l)) => l.get(layer).is_none_or(|n| *n == 0),
            _ => apart.is_none_or(|n| (layer as u64 + 1).is_multiple_of(n)),
        };
        listed && (layer as u64) < own
    };
    let turns = turns(&kind);
    let window = one("attention.sliding_window").or(turns.as_ref().map(|t| t.window)).unwrap_or(0);
    let slides = |layer: usize| match (entry("attention.sliding_window_pattern"), &turns) {
        // This kind names a window, but no server uses it.
        _ if window == 0 || kind == "phi3" => false,
        (Some(Value::List(l)), _) => l.get(layer).is_some_and(|n| *n > 0),
        (said, Some(t)) => {
            let whole = if let Some(Value::Number(n)) = said { *n } else { t.whole };
            !(layer as u64 + u64::from(!t.first)).is_multiple_of(whole)
        }
        _ => false,
    };
    // One number for all layers, or one for each.
    let of_layers = |key: &str| match entry(key) {
        Some(Value::Number(n)) => Some(vec![*n; layers?.min(100_000) as usize]),
        Some(Value::List(l)) if !l.is_empty() => Some(l.clone()),
        _ => None,
    };
    let heads = match entry("attention.head_count") {
        Some(Value::Number(n)) => Some(*n),
        Some(Value::List(l)) => l.iter().copied().max(),
        _ => None,
    };
    let per_head = || one("embedding_length")?.checked_div(heads?);
    let length = |key: &str| one(key).or_else(per_head);
    // Two bytes for each number, as the server keeps them unless told otherwise. First for all layers, then for those with a window.
    let token_bytes = || {
        let (key, value) = (length("attention.key_length")?, length("attention.value_length")?);
        let full = key.checked_add(value)?.checked_mul(2)?;
        let (key, value) = (one("attention.key_length_swa").unwrap_or(key), one("attention.value_length_swa").unwrap_or(value));
        let slid = key.checked_add(value)?.checked_mul(2)?;
        let heads = of_layers("attention.head_count_kv").or_else(|| of_layers("attention.head_count"))?;
        heads.iter().enumerate().filter(|(i, _)| keeps(*i)).try_fold((0u64, 0u64), |(all, within), (i, n)| {
            let bytes = n.checked_mul(if slides(i) { slid } else { full })?;
            Some((all.checked_add(bytes)?, within + if slides(i) { bytes } else { 0 }))
        })
    };
    let token_bytes = token_bytes();
    let window_bytes = token_bytes.map_or(0, |(_, within)| within);
    Ok(Model {
        name,
        bytes,
        table_bytes,
        layers,
        context: one("context_length"),
        token_bytes: token_bytes.map(|(all, _)| all),
        window: if window_bytes > 0 { window } else { 0 },
        window_bytes,
        experts: one("expert_count").is_some_and(|n| n > 0),
        experts_inside,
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
        with_weights(entries, &[])
    }

    /// Each of the weights has a name and a number of bytes.
    fn with_weights(entries: &[(&str, u32, Vec<u8>)], weights: &[(&str, u64)]) -> Vec<u8> {
        let mut all = b"GGUF".to_vec();
        all.extend(3u32.to_le_bytes());
        all.extend((weights.len() as u64).to_le_bytes());
        all.extend((entries.len() as u64).to_le_bytes());
        for (key, kind, value) in entries {
            put(&mut all, key, *kind, value);
        }
        let mut start = 0u64;
        for (name, bytes) in weights {
            put(&mut all, name, 2, &[4u64, 8].map(u64::to_le_bytes).concat());
            all.extend(0u32.to_le_bytes());
            all.extend(start.to_le_bytes());
            start += bytes;
        }
        all.extend(vec![0; start as usize]);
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

    /// Q11: the table can be a part of its own, or lie among other weights in any of them.
    #[test]
    fn a_table_that_can_stay_on_the_disk_is_told_from_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let at = |i: u32| dir.path().join(format!("m-0000{i}-of-00002.gguf"));
        let kind = [("general.architecture", 8, word("gemma3"))];
        let table = |first: &[(&str, u64)], second: &[(&str, u64)]| {
            std::fs::write(at(1), with_weights(&kind, first)).unwrap();
            std::fs::write(at(2), with_weights(&[], second)).unwrap();
            let m = read(&at(1)).unwrap();
            assert_eq!(m.bytes, at(1).metadata().unwrap().len() + at(2).metadata().unwrap().len());
            m.table_bytes
        };
        assert_eq!(table(&[("token_embd.weight", 100)], &[(TABLE, 5000)]), 5000);
        assert_eq!(table(&[("a", 100), (TABLE, 5000), ("b", 300)], &[("c", 40)]), 5000);
        assert_eq!(table(&[("a", 100)], &[("b", 40), (TABLE, 5000)]), 5000);
        assert_eq!(table(&[("a", 100)], &[("b", 40)]), 0);
        let experts = |first: &str, second: &str| {
            table(&[(first, 100)], &[(second, 40)]);
            read(&at(1)).unwrap().experts_inside
        };
        assert!(experts("blk.0.ffn_up_exps.weight", "b") && experts("a", "blk.9.ffn_down_exps.weight") && !experts("a", "blk.0.ffn_up.weight"));
    }

    /// Q11 and Q14: a layer that keeps a state of a fixed size takes nothing for each token.
    #[test]
    fn only_layers_that_keep_a_conversation_count_for_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.gguf");
        let n = |n: u32| n.to_le_bytes().to_vec();
        let token = |more: &[(&str, u32, Vec<u8>)]| {
            let all = [("general.architecture", 8, word("x")), ("x.block_count", 4, n(8)), ("x.embedding_length", 4, n(64)), ("x.attention.head_count", 4, n(1))];
            std::fs::write(&path, file(&[&all, more].concat())).unwrap();
            read(&path).unwrap().token_bytes.unwrap()
        };
        let whole = token(&[]);
        let fixed = |all: [u8; 8]| ("x.attention.recurrent_layers", 9, list(7, &all.map(|n| vec![n])));
        assert_eq!((whole, token(&[("x.full_attention_interval", 4, n(4))])), (8 * 256, 2 * 256));
        // The list says it better.
        assert_eq!(token(&[("x.full_attention_interval", 4, n(4)), fixed([1, 1, 0, 1, 1, 0, 1, 0])]), 3 * 256);
        assert_eq!(token(&[("x.attention.head_count_kv", 9, list(5, &[1u32, 2, 3, 4, 1, 2, 3, 4].map(n))), fixed([1, 1, 0, 1, 1, 1, 1, 1])]), 3 * 256);
    }
    /// The kind, its layers and more of the header, for a model with one head of 64 numbers and thus 256 bytes for a token in each layer.
    fn turning(kind: &str, layers: u32, more: &[(&str, u32, Vec<u8>)]) -> (Option<u64>, u64, u64) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.gguf");
        let named = |key: &str| format!("{kind}.{key}");
        let more = more.iter().map(|(key, of, value)| (named(key), *of, value.clone()));
        let n = |n: u32| n.to_le_bytes().to_vec();
        let size = [("block_count", layers), ("embedding_length", 64), ("attention.head_count", 1)].map(|(key, value)| (named(key), 4, n(value)));
        let all: Vec<_> = [("general.architecture".to_string(), 8, word(kind))].into_iter().chain(size).chain(more).collect();
        std::fs::write(&path, file(&all.iter().map(|(key, of, value)| (key.as_str(), *of, value.clone())).collect::<Vec<_>>())).unwrap();
        let m = read(&path).unwrap();
        (m.token_bytes, m.window, m.window_bytes)
    }

    /// Q11: the server knows which layers of some kinds of model look back only over a window. For others, the header has to list them.
    #[test]
    fn layers_that_look_back_only_over_a_window_are_told_from_the_rest() {
        let n = |n: u32| n.to_le_bytes().to_vec();
        let window = ("attention.sliding_window", 4, n(1024));
        let pattern = |all: &[u8]| ("attention.sliding_window_pattern", 9, list(7, &all.iter().map(|n| vec![*n]).collect::<Vec<_>>()));
        // Each sixth looks back all the way, so 10 of 62.
        assert_eq!(turning("gemma3", 62, std::slice::from_ref(&window)), (Some(62 * 256), 1024, 52 * 256));
        assert_eq!(turning("gpt-oss", 24, std::slice::from_ref(&window)), (Some(24 * 256), 1024, 12 * 256));
        // The first of each four does, which makes a difference if the last group is not whole.
        assert_eq!(turning("smallthinker", 5, &[]), (Some(5 * 256), 4096, 3 * 256));
        assert_eq!(turning("cohere2", 5, std::slice::from_ref(&window)), (Some(5 * 256), 1024, 4 * 256));
        // The header knows better, with a list or another number.
        assert_eq!(turning("gemma3", 4, &[window.clone(), pattern(&[1, 0, 0, 1])]), (Some(4 * 256), 1024, 2 * 256));
        assert_eq!(turning("gemma3", 4, &[window.clone(), ("attention.sliding_window_pattern", 4, n(2))]), (Some(4 * 256), 1024, 2 * 256));
        assert_eq!(turning("new", 4, &[window.clone(), pattern(&[1, 1, 1, 0])]), (Some(4 * 256), 1024, 3 * 256));
        // Without a window, of a kind that is not known, or of one where the server does not use it, all of them count in full.
        let whole = (Some(4 * 256), 0, 0);
        assert_eq!((turning("gemma3", 4, &[]), turning("new", 4, std::slice::from_ref(&window))), (whole, whole));
        assert_eq!(turning("phi3", 4, &[window.clone(), pattern(&[1, 1, 1, 1])]), whole);
        // Such layers can keep shorter numbers.
        let short = [("attention.key_length_swa", 4, n(32)), ("attention.value_length_swa", 4, n(32))];
        assert_eq!(turning("gemma4", 2, &[&[window, pattern(&[1, 0])], &short[..]].concat()), (Some(256 + 128), 1024, 128));
    }

    /// Q11: the last layers of some models use what others keep.
    #[test]
    fn layers_that_share_what_they_keep_count_once() {
        let n = |n: u32| n.to_le_bytes().to_vec();
        assert_eq!(turning("gemma4", 42, &[("attention.shared_kv_layers", 4, n(18))]).0, Some(24 * 256));
        assert_eq!(turning("gemma3n", 35, &[("attention.sliding_window", 4, n(512))]), (Some(20 * 256), 512, 16 * 256));
    }

    /// Q11: a file can leave out how far those layers lie apart that keep a conversation, and the server knows it.
    #[test]
    fn a_kind_with_layers_of_a_fixed_size_is_known_without_a_word_of_the_header() {
        let every = |kind: &str, more: &[(&str, u32, Vec<u8>)]| turning(kind, 80, more).0.unwrap() / 256;
        assert_eq!(["minimax-01", "qwen3next", "qwen35", "qwen35moe", "qwen4exp", "qwen3"].map(|kind| every(kind, &[])), [10, 20, 20, 20, 20, 80]);
        assert_eq!(every("qwen3next", &[("full_attention_interval", 4, 2u32.to_le_bytes().to_vec())]), 40);
    }
}
