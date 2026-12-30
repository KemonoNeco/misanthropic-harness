//! What the user may test without naming each server: a domain with all that is below it, or a range of addresses. And what is taken out of it.

use crate::targets::is_name;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Area {
    /// `*.example.com`: this name and each one that ends with a dot and it.
    Below(String),
    /// `mail.example.com`: only this name. Just for what is taken out, since a [`Target`](crate::Target) says it better.
    Name(String),
    /// `192.0.2.0/24`: the first address, and how many of its bits all have in common.
    Range(IpAddr, u8),
}

/// The largest ranges. Nobody owns more that also reads the list before a yes.
const V4: u8 = 16;
const V6: u8 = 32;

fn bits(a: IpAddr) -> (u128, u8) {
    match a {
        // At the upper end, so that both are cut in the same way.
        IpAddr::V4(a) => (u128::from(a.to_bits()) << 96, 32),
        IpAddr::V6(a) => (a.to_bits(), 128),
    }
}

fn start(a: IpAddr, prefix: u8) -> u128 {
    bits(a).0 & u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0)
}

impl Area {
    pub fn has_name(&self, name: &str) -> bool {
        match self {
            Area::Below(d) => name == d || name.strip_suffix(d.as_str()).is_some_and(|n| n.ends_with('.')),
            Area::Name(n) => name == n,
            Area::Range(..) => false,
        }
    }

    pub fn has_address(&self, a: IpAddr) -> bool {
        let Area::Range(first, prefix) = self else { return false };
        let a = a.to_canonical();
        a.is_ipv4() == first.is_ipv4() && start(a, *prefix) == start(*first, *prefix)
    }

    /// Whether it can be tested, or only be taken out of what is.
    pub(crate) fn is_for_tests(&self) -> Result<(), String> {
        match self {
            Area::Name(n) => Err(format!("{n} is one name. To test it, write it as https://{n}, or as *.{n} with all that is below it.")),
            Area::Below(d) if !d.contains('.') => Err(format!("*.{d} is far more than anybody owns. Name the domain, such as *.example.{d}.")),
            Area::Range(a, p) if *p < if a.is_ipv4() { V4 } else { V6 } => {
                Err(format!("{self} is too large. The largest ranges are those with /{V4}, and with /{V6} for IPv6."))
            }
            _ => Ok(()),
        }
    }
}

impl fmt::Display for Area {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Area::Below(d) => write!(f, "*.{d}"),
            Area::Name(n) => f.write_str(n),
            Area::Range(a, p) => write!(f, "{a}/{p}"),
        }
    }
}

impl FromStr for Area {
    type Err = String;

    /// Such as `*.example.com`, `192.0.2.0/24` or, for what is taken out, also `mail.example.com` and `192.0.2.7`.
    fn from_str(text: &str) -> Result<Area, String> {
        let text = text.trim().to_ascii_lowercase();
        let wrong = |why: &str| format!("{text:?} is no area: {why}. Write it as *.example.com or 192.0.2.0/24.");
        let (address, prefix) = text.split_once('/').map_or((&*text, None), |(a, p)| (a, Some(p)));
        if let Ok(a) = address.parse::<IpAddr>() {
            if a.to_canonical() != a {
                return Err(wrong("this is an IPv4 address in the form of an IPv6 one"));
            }
            let most = bits(a).1;
            let prefix = match prefix {
                None => most,
                Some(p) if p.is_empty() || (p.len() > 1 && p.starts_with('0')) || !p.bytes().all(|b| b.is_ascii_digit()) => return Err(wrong("the number after the / is not plain")),
                Some(p) => p.parse().ok().filter(|p| *p <= most).ok_or_else(|| wrong("the number after the / is too large"))?,
            };
            // Else nobody could tell which of the two was meant.
            if start(a, prefix) != bits(a).0 {
                return Err(wrong("the address is not the first one of the range"));
            }
            return Ok(Area::Range(a, prefix));
        }
        let (is_below, name) = text.strip_prefix("*.").map_or((false, &*text), |n| (true, n));
        if !is_name(name) {
            return Err(wrong("this is neither a domain nor a range of addresses, and a * is only possible at the start"));
        }
        Ok(if is_below { Area::Below(name.into()) } else { Area::Name(name.into()) })
    }
}

impl Serialize for Area {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Area {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Area, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Whether an address is one that everybody on the internet can reach, so that a name of the user can well lead there. All others are of this
/// computer or of some network around it, and are only for tests if the user named them.
pub(crate) fn is_public(a: IpAddr) -> bool {
    match a.to_canonical() {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(x == 0 || x == 10 || x == 127 || x >= 224 || (x == 100 && (64..128).contains(&y)) || (x == 169 && y == 254)
                || (x == 172 && (16..32).contains(&y)) || (x == 192 && y == 168) || (x == 192 && y == 0 && (z == 0 || z == 2))
                || (x == 198 && (y == 18 || y == 19)) || (x == 198 && y == 51 && z == 100) || (x == 203 && y == 0 && z == 113))
        }
        // Only these are given out at all. Those that hold an IPv4 address could lead to any of the others.
        IpAddr::V6(a) => {
            let s = a.segments();
            s[0] & 0xe000 == 0x2000 && s[0] != 0x2002 && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(text: &str) -> Area {
        text.parse().unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_domain_counts_by_whole_labels() {
        let a = area("*.Example.com");
        for name in ["example.com", "a.example.com", "b.a.example.com"] {
            assert!(a.has_name(name), "{name}");
        }
        for name in ["badexample.com", "example.com.evil.org", "com", "example.org", ".example.com.", ""] {
            assert!(!a.has_name(name), "{name}");
        }
        assert!(area("mail.example.com").has_name("mail.example.com") && !area("mail.example.com").has_name("a.mail.example.com"));
    }

    #[test]
    fn a_range_counts_by_its_bits() {
        for (range, inside, outside) in [
            ("192.0.2.0/24", vec!["192.0.2.0", "192.0.2.255", "::ffff:192.0.2.9"], vec!["192.0.3.0", "192.0.1.255", "2001:db8::1"]),
            ("192.0.2.7", vec!["192.0.2.7"], vec!["192.0.2.6"]),
            ("192.0.2.128/25", vec!["192.0.2.128"], vec!["192.0.2.127"]),
            ("2001:db8::/32", vec!["2001:db8:ffff::1"], vec!["2001:db9::1", "32.1.13.184"]),
        ] {
            let range = area(range);
            assert!(inside.iter().all(|a| range.has_address(a.parse().unwrap())) && !outside.iter().any(|a| range.has_address(a.parse().unwrap())), "{range}");
        }
    }

    #[test]
    fn only_plain_areas_of_a_size_that_one_can_own_are_taken() {
        for text in ["*.example.com", "192.0.0.0/16", "2001:db8::/32", "192.0.2.7/32"] {
            assert_eq!(area(text).to_string(), text);
            area(text).is_for_tests().unwrap();
        }
        for text in ["*.com", "*.localhost", "10.0.0.0/8", "0.0.0.0/0", "::/0", "mail.example.com"] {
            assert!(area(text).is_for_tests().is_err(), "{text}");
        }
        for text in ["*", "*.", "a.*.com", "*example.com", "192.0.2.1/24", "192.0.2.0/33", "192.0.2.0/", "192.0.2.0/024", "192.0.2.0/+24", "*.192.0.2.0", "::ffff:192.0.2.0/120",
            "https://example.com", "*.example.com.", "*.exa mple.com", "192.0.2.0/24/8", "127.1/16"] {
            assert!(text.parse::<Area>().is_err(), "{text}");
        }
    }

    #[test]
    fn what_is_near_this_computer_is_not_public() {
        for a in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2606:4700::1"] {
            assert!(is_public(a.parse().unwrap()), "{a}");
        }
        for a in ["127.0.0.1", "10.1.1.1", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "224.0.0.1", "255.255.255.255", "192.0.2.1", "::1", "::",
            "fe80::1", "fd00::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::7f00:1", "2002:7f00:1::", "2001:0:1::", "2001:db8::1"] {
            assert!(!is_public(a.parse().unwrap()), "{a}");
        }
    }
}
