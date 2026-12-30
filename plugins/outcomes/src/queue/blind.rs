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
/// Those that are plain words too. In small letters and without a number they only count if a model of the case has the name.
const WORDS: &[&str] = &["opus", "sonnet", "haiku", "fable", "gemini", "granite", "hermes", "llama", "mistral", "codex", "yi"];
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
    /// It begins with a capital letter.
    is_large: bool,
    from: usize,
    to: usize,
}

/// Whether a letter is of a script that puts no space beside a name, such as Chinese or Japanese, or endings right behind it, as Korean.
fn runs_on(c: char) -> bool {
    matches!(c, '\u{e00}'..='\u{eff}' | '\u{1000}'..='\u{109f}' | '\u{1100}'..='\u{11ff}' | '\u{1780}'..='\u{17ff}' | '\u{2e80}'..='\u{fdff}' | '\u{ff66}'..='\u{ffdc}'
        | '\u{20000}'..='\u{3ffff}')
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
            if runs_on(c) { 3 } else { 2 }
        } else {
            0
        };
        if now != 0 && now != kind {
            all.push(Atom { text: String::new(), is_large: c.is_uppercase(), from: at, to: at });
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
pub(crate) struct Names {
    all: Vec<Vec<String>>,
    /// Plain words that are a part of one of them.
    words: Vec<&'static str>,
}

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
        let words = WORDS.iter().copied().filter(|w| all.iter().flatten().any(|a| a == w)).collect();
        Names { all, words }
    }

    /// How many atoms at the start of these are a name.
    /// `before` is the word before these, and `joined` says that a sign without a space ties two of them.
    fn at(&self, before: Option<&Atom>, atoms: &[Atom], gap: &dyn Fn(&Atom, &Atom) -> bool, joined: &dyn Fn(&Atom, &Atom) -> bool) -> Option<usize> {
        let near = |n: usize| atoms[..n].windows(2).all(|w| gap(&w[0], &w[1]));
        let is = |name: &&Vec<String>| {
            atoms.len() >= name.len() && name.iter().zip(atoms).all(|(n, a)| *n == a.text) && near(name.len())
        };
        let named = self.all.iter().find(is).map(Vec::len);
        let first = &atoms.first()?.text;
        // `DeepSeekV3` begins with a name as well.
        let goes_on = || {
            let is_part = |a: &Atom| a.text.bytes().all(|b| b.is_ascii_digit()) || (a.text.len() > 2 && AFTER.contains(&a.text.as_str()));
            atoms.get(1).is_some_and(|a| joined(&atoms[0], a) || gap(&atoms[0], a) && is_part(a))
        };
        // "I'm opus."
        let is_said = || before.is_some_and(|b| ["am", "m", "im", "model"].contains(&b.text.as_str()));
        let word = first.strip_suffix('s').filter(|w| WORDS.contains(w)).unwrap_or(first);
        let is_plain = || WORDS.contains(&word) && !self.words.contains(&word) && !atoms[0].is_large && !goes_on() && !is_said();
        let known = || KNOWN.iter().any(|k| first == k || (k.len() >= 4 && first.starts_with(k))).then_some(1).filter(|_| !is_plain());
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
        let joined = |a: &Atom, b: &Atom| matches!(&text[a.to..b.from], "-" | ":" | "/" | "_");
        let (mut out, mut done, mut i) = (String::with_capacity(text.len()), 0, 0);
        while i < atoms.len() {
            match self.at(i.checked_sub(1).map(|b| &atoms[b]), &atoms[i..], &gap, &joined) {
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
        for text in ["我是Claude模型", "私はQwen4です", "저는 Gemini입니다", "Sonnet", "haiku-4.5", "使用gpt-4o回答", "i am gemini-pro", "mistral-large", "mistral:latest",
            "mistral-nemo", "gemini flash", "i'm opus, made by them"] {
            let hidden = names.hide(text);
            assert!(hidden.contains(NAMELESS) && !hidden.to_lowercase().contains(|c: char| c.is_ascii_digit()), "{text}: {hidden}");
        }
        assert_eq!(names.hide("我是Claude模型"), format!("我是{NAMELESS}模型"));
        // Where one of the models has such a name, it is hidden however it is written.
        assert_eq!(Names::new(["claude-haiku-9"]).hide("a haiku"), format!("a {NAMELESS}"));
        for plain in ["write a haiku or a sonnet", "two sonnets and haikus", "a granite worktop, from the codex", "a fable about a llama", "a local file", "Instructions for 1 of 9", "the yield", "", "ollama"] {
            assert_eq!(names.hide(plain), plain);
        }
    }
}
