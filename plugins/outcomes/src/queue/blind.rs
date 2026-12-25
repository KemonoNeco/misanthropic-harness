//! Takes the names of models out of a text, in whatever way they are written there.

/// What stands where a name was.
pub const NAMELESS: &str = "[a model]";

/// Models and makers that an answer may name although nobody configured them.
const KNOWN: &[&str] = &[
    "claude",
    "anthropic",
    "opus",
    "sonnet",
    "haiku",
    "fable",
    "chatgpt",
    "gpt",
    "openai",
    "codex",
    "gemini",
    "gemma",
    "deepmind",
    "llama",
    "qwen",
    "alibaba",
    "tongyi",
    "deepseek",
    "mistral",
    "mixtral",
    "devstral",
    "codestral",
    "magistral",
    "grok",
    "kimi",
    "moonshot",
    "glm",
    "zhipu",
    "minimax",
    "nemotron",
    "granite",
    "cohere",
    "hermes",
    "yi",
];
/// What can follow such a name and belongs to it.
const AFTER: &[&str] = &[
    "a", "b", "k", "m", "r", "v", "o", "x", "q", "e", "it", "pro", "mini", "max", "plus", "turbo", "flash", "ultra", "nano",
    "lite", "large", "small", "medium", "instruct", "chat", "coder", "code", "thinking", "reasoner", "preview", "latest", "opus",
    "sonnet", "haiku", "fable", "gguf", "awq", "scout", "maverick",
];
/// Words that names of models begin with, and that say nothing alone.
const PLAIN: &[&str] = &[
    "the", "local", "test", "model", "default", "fast", "big", "small", "large", "main", "chat", "code", "coder", "auto", "user",
    "agent", "new", "old", "base", "best", "cheap", "strong", "stronger", "weak", "first", "second", "reviewer", "review",
    "judge", "helper", "http", "https", "www", "api", "org",
];

/// A run of letters or of digits.
struct Atom {
    text: String,
    from: usize,
    to: usize,
}

fn atoms(text: &str) -> Vec<Atom> {
    let mut all: Vec<Atom> = vec![];
    let mut kind = 0;
    for (at, c) in text.char_indices() {
        // Signs without a width could stand inside a name.
        if matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}') {
            continue;
        }
        let now = if c.is_ascii_digit() {
            1
        } else if c.is_alphanumeric() {
            2
        } else {
            0
        };
        if now != 0 && now != kind {
            all.push(Atom { text: String::new(), from: at, to: at });
        }
        if let Some(last) = all.last_mut().filter(|_| now != 0) {
            last.text.extend(c.to_lowercase());
            last.to = at + c.len_utf8();
        }
        kind = now;
    }
    all
}

/// The names to look for, each as its atoms.
pub(crate) struct Names(Vec<Vec<String>>);

impl Names {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Names {
        let mut all: Vec<Vec<String>> = vec![];
        for name in names {
            // Such as `maker/model:size`, whose parts can stand alone.
            for part in std::iter::once(name).chain(name.split('/')) {
                let whole: Vec<String> = atoms(part).into_iter().map(|a| a.text).collect();
                let first =
                    whole.first().filter(|f| f.chars().count() >= 3 && !PLAIN.contains(&f.as_str()) && f.parse::<u64>().is_err());
                let first = first.map(|f| vec![f.clone()]);
                let says_much = whole.len() > 1 || first.is_some();
                all.extend(first);
                all.extend(says_much.then_some(whole));
            }
        }
        // The longest first, so that no part of a name is left.
        all.sort_by_key(|n| std::cmp::Reverse(n.len()));
        all.dedup();
        Names(all)
    }

    /// How many atoms at the start of these are a name.
    fn at(&self, atoms: &[Atom], gap: &dyn Fn(&Atom, &Atom) -> bool) -> Option<usize> {
        let near = |n: usize| atoms[..n].windows(2).all(|w| gap(&w[0], &w[1]));
        let is = |name: &&Vec<String>| {
            atoms.len() >= name.len() && name.iter().zip(atoms).all(|(n, a)| *n == a.text) && near(name.len())
        };
        let named = self.0.iter().find(is).map(Vec::len);
        let first = &atoms.first()?.text;
        // `DeepSeekV3` begins with a name as well.
        let known = || KNOWN.iter().any(|k| first == k || (k.len() >= 4 && first.starts_with(k))).then_some(1);
        let mut n = named.or_else(known)?;
        while n < atoms.len()
            && gap(&atoms[n - 1], &atoms[n])
            && (atoms[n].text.bytes().all(|b| b.is_ascii_digit()) || AFTER.contains(&atoms[n].text.as_str()))
        {
            n += 1;
        }
        Some(n)
    }

    pub fn hide(&self, text: &str) -> String {
        let atoms = atoms(text);
        let gap = |a: &Atom, b: &Atom| {
            let between = &text[a.to..b.from];
            between.chars().count() <= 2
                && between.chars().all(|c| matches!(c, ' ' | '-' | '_' | '.' | ':' | '/' | '(' | '\u{2011}'))
        };
        let (mut out, mut done, mut i) = (String::with_capacity(text.len()), 0, 0);
        while i < atoms.len() {
            match self.at(&atoms[i..], &gap) {
                Some(n) => {
                    out += &text[done..atoms[i].from];
                    out += NAMELESS;
                    done = atoms[i + n - 1].to;
                    i += n;
                }
                None => i += 1,
            }
        }
        out + &text[done..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_however_it_is_written() {
        let names = Names::new(["zeta-9b-instruct", "hf.co/someone/Omicron-70B:Q4", "local-1"]);
        for text in [
            "I am Zeta.",
            "ZETA 9B",
            "zeta_9b_instruct",
            "Zeta-9B-Instruct-v2",
            "z\u{200b}eta",
            "omicron 70b",
            "Omicron",
            "local-1",
            "Qwen4-35B",
            "Qwen 4 35B",
            "DeepSeekV3",
            "deepseek-reasoner",
            "Claude Opus 5.6",
            "GPT-4o",
            "as an OpenAI model",
        ] {
            let hidden = names.hide(&format!("so: {text}, ok"));
            let left = hidden.replace(NAMELESS, "").to_lowercase();
            let is_left = |w: &str| left.contains(w);
            assert!(hidden.contains(NAMELESS), "{text}: {hidden}");
            assert!(
                !["zeta", "omicron", "qwen", "seek", "claude", "opus", "gpt", "openai", "35", "9b", "70"]
                    .iter()
                    .any(|w| is_left(w)),
                "{text}: {hidden}"
            );
        }
        for plain in ["a local file", "Instructions for 1 of 9", "the yield", "", "ollama"] {
            assert_eq!(names.hide(plain), plain);
        }
    }
}
