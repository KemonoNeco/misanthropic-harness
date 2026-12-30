//! What holds in a conversation without a folder for work, whoever speaks there: it looks, and changes nothing.

use misan_harness::plugin::{Look, Registry};
use misan_harness::tools::Access;
use std::net::IpAddr;
use std::path::Path;

/// Refuses all else. `posting` are the tools with which it posts where it talks.
pub(super) fn only_look(to: &mut Registry, posting: &'static [&'static str]) {
    let settings = to.settings().clone();
    to.rule(move |look: &Look| match look.access {
        // The address of a remote can hold a token.
        Access::Read(p) if p.real().iter().any(|p| is_of_git(p, settings.project())) => Some("The files of Git can't be read here.".into()),
        // Whoever is there could else have any file of this computer read out.
        Access::Read(p) if p.real().iter().all(|p| settings.in_project(p)) => None,
        Access::Read(_) => Some("Only files in the project folder can be read here.".into()),
        Access::Web(url) if !is_public(url) => Some("Addresses in the network of this computer can't be loaded.".into()),
        Access::Web(_) | Access::Own => None,
        Access::Outside if posting.contains(&look.tool) => None,
        // Goes only to the service that the owner set up, and they are asked each time.
        Access::Outside if look.tool == "WebSearch" => None,
        _ => Some("This agent runs no commands and changes nothing.".into()),
    });
}

fn is_of_git(path: &Path, project: &Path) -> bool {
    path.strip_prefix(project).is_ok_and(|p| p.iter().any(|part| part.eq_ignore_ascii_case(".git")))
}

/// Whether the host of an address is not plainly one of the local network. A name can still lead there, which the owner
/// has to look at.
fn is_public(url: &str) -> bool {
    let host = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = host.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            let shared = a == 100 && (64..128).contains(&b);
            !(a == 0 || shared || ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_multicast() || ip.is_broadcast())
        }
        // Only what is given out for the internet.
        Ok(IpAddr::V6(ip)) => ip.segments()[0] & 0xe000 == 0x2000,
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            let local = [".localhost", ".local", ".internal", ".lan", ".home.arpa"];
            name.contains('.') && !local.iter().any(|end| name.ends_with(end))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_public;

    #[test]
    fn the_local_network_is_not_public() {
        for url in ["https://example.com/a", "https://1.1.1.1/", "https://[2606:4700::1111]/", "https://example.com:8443?x"] {
            assert!(is_public(url), "{url}");
        }
        for url in [
            "http://localhost/", "https://router/", "https://a.local/", "https://a.internal./", "https://10.0.0.1/", "https://169.254.169.254/x",
            "https://100.64.0.1/", "https://0.0.0.0/", "http://[::1]/", "https://[fe80::1]/", "https://[fd00::1]/", "https://[::ffff:10.0.0.1]/",
        ] {
            assert!(!is_public(url), "{url}");
        }
    }
}
