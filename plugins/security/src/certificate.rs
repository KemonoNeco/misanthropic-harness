//! Reads from a certificate what the user wants to know of it. Whether it is valid was checked by the connection itself.

use std::net::IpAddr;

/// What is in a certificate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    pub issuer: String,
    /// The first and the last day.
    pub from: String,
    pub until: String,
    pub names: Vec<String>,
}

/// The first element of this: its tag, what is in it, and what comes after it.
fn element(all: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, len) = (*all.first()?, *all.get(1)? as usize);
    let (from, len) = match len {
        0..=127 => (2, len),
        0x81..=0x83 => {
            let n = len & 127;
            (2 + n, all.get(2..2 + n)?.iter().fold(0, |sum, b| sum << 8 | *b as usize))
        }
        _ => return None,
    };
    Some((tag, all.get(from..from + len)?, all.get(from + len..)?))
}

fn elements(mut all: &[u8]) -> Vec<(u8, &[u8])> {
    let mut found = vec![];
    while let Some((tag, data, rest)) = element(all) {
        found.push((tag, data));
        all = rest;
    }
    found
}

fn day(time: (u8, &[u8])) -> String {
    let text = String::from_utf8_lossy(time.1);
    // One form has two digits for the year, the other one four.
    let text = if time.0 == 0x17 { format!("{}{text}", if text.starts_with(['5', '6', '7', '8', '9']) { "19" } else { "20" }) } else { text.into() };
    match (text.get(..4), text.get(4..6), text.get(6..8)) {
        (Some(y), Some(m), Some(d)) => format!("{y}-{m}-{d}"),
        _ => "unknown".into(),
    }
}

/// The common name, or else the organisation.
fn who(name: &[u8]) -> String {
    let mut found = [None, None];
    for (_, set) in elements(name) {
        for (_, pair) in elements(set) {
            if let [(6, id), (_, value), ..] = elements(pair)[..] {
                let at = match id {
                    [0x55, 4, 3] => 0,
                    [0x55, 4, 10] => 1,
                    _ => continue,
                };
                found[at] = Some(String::from_utf8_lossy(value).into_owned());
            }
        }
    }
    let [common, organisation] = found;
    common.or(organisation).unwrap_or_else(|| "unknown".into())
}

pub fn about(der: &[u8]) -> Option<About> {
    let (_, whole, _) = element(der)?;
    let (_, inner, _) = element(whole)?;
    let mut parts = elements(inner);
    // The version is left out in very old ones.
    if parts.first()?.0 == 0xa0 {
        parts.remove(0);
    }
    let (issuer, time) = (parts.get(2)?.1, elements(parts.get(3)?.1));
    let mut names = vec![];
    for (_, all) in parts.iter().filter(|(tag, _)| *tag == 0xa3) {
        for (_, one) in elements(element(all)?.1) {
            let one = elements(one);
            if one.first() == Some(&(6, &[0x55, 0x1d, 0x11])) {
                for (tag, name) in elements(element(one.last()?.1)?.1) {
                    names.extend(match tag {
                        0x82 => Some(String::from_utf8_lossy(name).into_owned()),
                        0x87 => <[u8; 4]>::try_from(name).map(IpAddr::from).or(<[u8; 16]>::try_from(name).map(IpAddr::from)).ok().map(|a| a.to_string()),
                        _ => None,
                    });
                }
            }
        }
    }
    Some(About { issuer: who(issuer), from: day(*time.first()?), until: day(*time.get(1)?), names })
}
