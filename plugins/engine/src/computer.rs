//! What this computer has: graphics cards, memory, processors and its system.

use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::time::Duration;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Card {
    pub name: String,
    pub memory_mb: u64,
    /// The version of its driver.
    pub driver: String,
}

/// What stays the same while the computer runs. `None` if it could not be found out.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Computer {
    /// None at all is not the same as not known.
    pub cards: Option<Vec<Card>>,
    pub memory_mb: Option<u64>,
    /// Processor cores, without counting those twice that do two things at once.
    pub cores: Option<u64>,
    /// Such as `linux x86_64 6.18.44`.
    pub system: String,
}

/// What the computer does right now.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Now {
    /// What is free on all cards together, and how much the busiest of them has to do in percent.
    pub card_free_mb: Option<u64>,
    pub card_percent: Option<u64>,
    pub memory_free_mb: Option<u64>,
    pub processor_percent: Option<u64>,
}

/// The most time that one question may take.
const WAIT: Duration = Duration::from_secs(20);

/// What a program prints. `None` if it is not there, fails or takes too long.
async fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut ask = tokio::process::Command::new(program);
    ask.args(args).stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    ask.creation_flags(0x0800_0000); // no console window
    let out = tokio::time::timeout(WAIT, ask.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// PowerShell, which every Windows has. The numbers have no marks for thousands this way, whatever the language.
async fn windows(ask: &str) -> Option<String> {
    run("powershell", &["-NoProfile", "-NonInteractive", "-Command", ask]).await
}

const WINDOWS_CARDS: &str = "Get-CimInstance Win32_VideoController | ForEach-Object { '{0}, {1:0}, {2}' -f $_.Name, ($_.AdapterRAM / 1MB), $_.DriverVersion }";
const WINDOWS_ALL: &str = "$o = Get-CimInstance Win32_OperatingSystem; $c = Get-CimInstance Win32_Processor | Measure-Object NumberOfCores -Sum; \
    '{0} {1} {2}' -f [math]::Floor($o.TotalVisibleMemorySize / 1024), $c.Sum, $o.Version";
const WINDOWS_NOW: &str = "$o = Get-CimInstance Win32_OperatingSystem; $c = Get-CimInstance Win32_Processor | Measure-Object LoadPercentage -Average; \
    '{0} {1}' -f [math]::Floor($o.FreePhysicalMemory / 1024), [math]::Floor($c.Average)";

impl Computer {
    pub async fn look() -> Computer {
        let kind = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        let nvidia = run("nvidia-smi", &["--query-gpu=name,memory.total,driver_version", "--format=csv,noheader,nounits"]).await;
        let mut cards = nvidia.as_deref().and_then(cards_in);
        if cfg!(windows) {
            if cards.is_none() {
                cards = windows(WINDOWS_CARDS).await.as_deref().and_then(cards_in);
            }
            let all = windows(WINDOWS_ALL).await.unwrap_or_default();
            let mut all = all.split_whitespace();
            let (memory_mb, cores) = (all.next().and_then(|n| n.parse().ok()), all.next().and_then(|n| n.parse().ok()));
            return Computer { cards, memory_mb, cores, system: format!("{kind} {}", all.next().unwrap_or("of a version that is not known")) };
        }
        let read = |path: &str| std::fs::read_to_string(path).ok();
        // Other cards have their drivers in the system, whose version says which. Without `/sys` nobody knows whether there are any.
        if cards.is_none() && read("/proc/driver/nvidia/version").is_none() {
            let version = read("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string();
            cards = linux_cards(std::path::Path::new("/sys/class/drm"), &version);
        }
        let version = read("/proc/sys/kernel/osrelease").unwrap_or_default();
        let known = |s: &str| if s.is_empty() { "of a version that is not known".into() } else { s.to_string() };
        Computer {
            cards,
            memory_mb: read("/proc/meminfo").and_then(|t| memory_in(&t, "MemTotal:")),
            cores: read("/proc/cpuinfo").and_then(|t| cores_in(&t)).or_else(|| std::thread::available_parallelism().ok().map(|n| n.get() as u64)),
            system: format!("{kind} {}", known(version.trim())),
        }
    }
}

impl Now {
    pub async fn look() -> Now {
        let nvidia = run("nvidia-smi", &["--query-gpu=memory.free,utilization.gpu", "--format=csv,noheader,nounits"]).await;
        let (card_free_mb, card_percent) = nvidia.as_deref().and_then(card_now).unzip();
        let (memory_free_mb, processor_percent) = if cfg!(windows) {
            let all = windows(WINDOWS_NOW).await.unwrap_or_default();
            let mut all = all.split_whitespace().map(|n| n.parse().ok());
            (all.next().flatten(), all.next().flatten())
        } else {
            let stat = || std::fs::read_to_string("/proc/stat").ok().and_then(|t| times_in(&t));
            let before = stat();
            tokio::time::sleep(Duration::from_millis(500)).await;
            let percent = before.zip(stat()).and_then(|((busy, all), (busy2, all2))| ((busy2.checked_sub(busy)?) * 100).checked_div(all2.checked_sub(all)?));
            (std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| memory_in(&t, "MemAvailable:")), percent)
        };
        Now { card_free_mb, card_percent, memory_free_mb, processor_percent }
    }
}

/// Lines such as `NVIDIA GeForce RTX 5090, 32607, 591.44`. A name could hold a comma, the rest does not.
fn cards_in(text: &str) -> Option<Vec<Card>> {
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let mut parts = l.rsplitn(3, ',').map(str::trim);
        let (driver, memory, name) = (parts.next()?, parts.next()?, parts.next()?);
        Some(Card { name: name.into(), memory_mb: memory.parse().ok()?, driver: driver.into() })
    }).collect()
}

/// The free memory of all cards, and the work of the busiest, from lines such as `30123, 4`.
fn card_now(text: &str) -> Option<(u64, u64)> {
    let mut all = text.lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let (free, percent) = l.split_once(',')?;
        Some((free.trim().parse::<u64>().ok()?, percent.trim().parse::<u64>().ok()?))
    }).collect::<Option<Vec<_>>>()?;
    let (free, percent) = all.pop()?;
    Some(all.iter().fold((free, percent), |(f, p), (free, percent)| (f + free, p.max(*percent))))
}

/// Cards without a driver of NVIDIA. `None` if one says nothing about its memory, as those that share the memory of the computer.
fn linux_cards(folder: &std::path::Path, driver: &str) -> Option<Vec<Card>> {
    let mut all = vec![];
    let Ok(entries) = std::fs::read_dir(folder) else {
        // Without this folder, the system has no driver for any.
        return Some(vec![]);
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.strip_prefix("card").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let read = |what: &str| Some(std::fs::read_to_string(e.path().join("device").join(what)).ok()?.trim().to_string());
        let id = format!("{} {}", read("vendor")?, read("device")?);
        let bytes: u64 = read("mem_info_vram_total")?.parse().ok()?;
        all.push(Card { name: id, memory_mb: bytes / 1_048_576, driver: driver.into() });
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Some(all)
}

/// From a line such as `MemTotal:       16301232 kB`.
fn memory_in(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(name))?.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb / 1024)
}

/// Different pairs of a processor and a core in it. Some computers name none.
fn cores_in(text: &str) -> Option<u64> {
    let number = |l: &str, name: &str| l.strip_prefix(name)?.split_once(':')?.1.trim().parse::<u64>().ok();
    let (mut chip, mut all) = (0, std::collections::BTreeSet::new());
    for l in text.lines() {
        if let Some(n) = number(l, "physical id") {
            chip = n;
        } else if let Some(n) = number(l, "core id") {
            all.insert((chip, n));
        }
    }
    Some(all.len() as u64).filter(|n| *n > 0)
}

/// How long all processors worked, and how long that is with the time in which they did nothing.
fn times_in(text: &str) -> Option<(u64, u64)> {
    let all: Vec<u64> = text.lines().next()?.strip_prefix("cpu ")?.split_whitespace().map_while(|n| n.parse().ok()).collect();
    let sum: u64 = all.iter().take(8).sum();
    Some((sum - all.get(3)? - all.get(4)?, sum))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_driver_and_the_system_say_is_read() {
        let cards = cards_in("NVIDIA GeForce RTX 5090, 32607, 591.44\r\nA, B, 8192, 1.2\r\n").unwrap();
        assert_eq!(cards[0], Card { name: "NVIDIA GeForce RTX 5090".into(), memory_mb: 32_607, driver: "591.44".into() });
        assert_eq!(cards[1].name, "A, B");
        // A driver that does not know something says so in words.
        assert_eq!(cards_in("Some card, [N/A], 591.44"), None);
        assert_eq!((card_now("30123, 4\n1000, 90\n"), card_now("[N/A], 1"), card_now("")), (Some((31_123, 90)), None, None));
        assert_eq!(memory_in("MemTotal:       16301232 kB\nMemFree: 1 kB\n", "MemTotal:"), Some(15_919));
        let two = "processor : 0\nphysical id\t: 0\ncore id\t\t: 0\n\nprocessor : 1\nphysical id\t: 0\ncore id\t\t: 0\n\nprocessor : 2\nphysical id\t: 0\ncore id\t\t: 1\n";
        assert_eq!((cores_in(two), cores_in("processor : 0\n")), (Some(2), None));
        assert_eq!(times_in("cpu  10 0 10 70 10 0 0 0 0 0\ncpu0 1 1 1 1\n"), Some((20, 100)));
    }

    #[test]
    fn a_card_that_does_not_name_its_memory_makes_the_cards_not_known() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(linux_cards(&dir.path().join("none"), "6"), Some(vec![]));
        let device = dir.path().join("card0/device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(dir.path().join("card0-HDMI-1")).unwrap();
        std::fs::write(device.join("vendor"), "0x1002\n").unwrap();
        std::fs::write(device.join("device"), "0x744c\n").unwrap();
        assert_eq!(linux_cards(dir.path(), "6"), None);
        std::fs::write(device.join("mem_info_vram_total"), "25753026560\n").unwrap();
        assert_eq!(linux_cards(dir.path(), "6"), Some(vec![Card { name: "0x1002 0x744c".into(), memory_mb: 24_560, driver: "6".into() }]));
    }

    #[tokio::test]
    async fn this_computer_says_something() {
        let c = Computer::look().await;
        assert!(c.memory_mb.is_some_and(|m| m > 100) && c.cores.is_some_and(|n| n > 0), "{c:?}");
        assert!(Now::look().await.memory_free_mb.is_some_and(|m| m > 0));
    }
}
