//! Finds text that is clearly a key or password, by its known form. It can't find private facts in general (A7).

const PREFIXES: &[&str] = &[
    "sk-", "sk_live_", "rk_live_", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "xoxa-",
    "hf_", "AIza", "npm_", "pypi-",
];

pub fn has_secret(text: &str) -> bool {
    holds_secret(text) || unescaped(text).is_some_and(|t| holds_secret(&t))
}

/// The text with escapes resolved, if there are any: `%3D`, `\x3d` and `\u003d` become `=`, `\/` becomes `/`, and `\n`
/// a space, as does PowerShell's `` `n ``. Without this an escape would seem to belong to the word after it.
pub fn unescaped(text: &str) -> Option<String> {
    if !text.contains(['%', '\\', '`']) {
        return None;
    }
    let number = |from: usize, len: usize| {
        let digits = text.get(from..from + len).filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))?;
        u32::from_str_radix(digits, 16).ok()
    };
    let (bytes, mut all, mut at) = (text.as_bytes(), Vec::with_capacity(text.len()), 0);
    while at < bytes.len() {
        let (code, len) = match (bytes[at], bytes.get(at + 1)) {
            (b'%', _) => (number(at + 1, 2), 3),
            (b'\\', Some(b'x')) => (number(at + 2, 2), 4),
            (b'\\', Some(b'u')) => (number(at + 2, 4), 6),
            (b'\\' | b'`', Some(b'n' | b'r' | b't' | b'b' | b'f')) => (Some(' '.into()), 2),
            (b'\\', Some(b'/')) => (Some('/'.into()), 2),
            _ => (None, 1),
        };
        match code {
            // Letters outside ASCII come as several of these.
            Some(byte @ ..=0xff) if len < 6 => all.push(byte as u8),
            Some(c) => all.extend(char::from_u32(c).unwrap_or(' ').to_string().bytes()),
            None => all.push(bytes[at]),
        }
        at += if code.is_some() { len } else { 1 };
    }
    Some(String::from_utf8_lossy(&all).into_owned())
}

fn holds_secret(text: &str) -> bool {
    if ["PRIVATE KEY-----", "PRIVATE KEY BLOCK-----"].iter().any(|end| text.contains(end)) {
        return true;
    }
    keys(text).next().is_some()
}

/// The words of a text that have the known form of a key.
pub(crate) fn keys(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).filter(|word| {
        let long = |p: &&str| word.strip_prefix(*p).is_some_and(|r| r.len() >= 20 && r.contains(|c: char| c.is_ascii_digit()));
        let aws = word.len() == 20 && (word.starts_with("AKIA") || word.starts_with("ASIA"));
        PREFIXES.iter().any(long) || (aws && word.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_keys_of_every_kind_are_recognised() {
        for kind in ["", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED "] {
            assert!(has_secret(&format!("-----BEGIN {kind}PRIVATE KEY-----")), "{kind}");
        }
        let pgp = "-----BEGIN PGP PRIVATE KEY BLOCK-----";
        assert!(has_secret(pgp) && has_secret(&format!("{{\"a\": \"{pgp}\\nlQOY\"}}")));
        for text in ["-----BEGIN PGP PUBLIC KEY BLOCK-----", "-----BEGIN PUBLIC KEY-----", "a private key block"] {
            assert!(!has_secret(text), "{text}");
        }
    }
}
