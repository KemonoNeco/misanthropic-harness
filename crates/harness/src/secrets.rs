//! Finds text that is clearly a key or password, by its known form. It can't find private facts in general (A7).

const PREFIXES: &[&str] = &[
    "sk-", "sk_live_", "rk_live_", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "xoxa-",
    "hf_", "AIza", "npm_", "pypi-",
];

pub fn has_secret(text: &str) -> bool {
    if text.contains("PRIVATE KEY-----") {
        return true;
    }
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).any(|word| {
        let long = |p: &&str| word.strip_prefix(*p).is_some_and(|r| r.len() >= 20 && r.contains(|c: char| c.is_ascii_digit()));
        let aws = word.len() == 20 && (word.starts_with("AKIA") || word.starts_with("ASIA"));
        PREFIXES.iter().any(long) || (aws && word.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    })
}
