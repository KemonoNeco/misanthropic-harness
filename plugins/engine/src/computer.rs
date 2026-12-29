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
    /// How many threads they can work on at once, with those that do two. Results from before it was noted don't have it.
    #[serde(default)]
    pub threads: Option<u64>,
    /// How many of the cores are fast, where the system tells two kinds apart. Servers leave out the slow ones there, since the fast ones
    /// would wait for them.
    #[serde(default)]
    pub fast_cores: Option<u64>,
    /// Such as `linux x86_64 6.18.44`.
    pub system: String,
}

/// What the computer does right now.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Now {
    /// What is free on each card, in the order of [`Computer::cards`], and how much the busiest of them has to do in percent.
    pub cards_free_mb: Option<Vec<u64>>,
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

/// The bytes of a card stand in the registry, where its driver keeps its settings. `AdapterRAM` can't say more than 4 GB.
const WINDOWS_CARDS: &str = "$r = 'HKLM:\\SYSTEM\\CurrentControlSet\\'; Get-CimInstance Win32_VideoController | ForEach-Object { \
    $d = (Get-ItemProperty -LiteralPath ($r + 'Enum\\' + $_.PNPDeviceID)).Driver; \
    $m = (Get-ItemProperty -LiteralPath ($r + 'Control\\Class\\' + $d)).'HardwareInformation.qwMemorySize'; \
    '{0}, {1}, {2}' -f $_.Name, $m, $_.DriverVersion }";
const WINDOWS_ALL: &str = "$o = Get-CimInstance Win32_OperatingSystem; $c = Get-CimInstance Win32_Processor; \
    '{0},{1},{2},{3}' -f $o.TotalVisibleMemorySize, ($c | Measure-Object NumberOfCores -Sum).Sum, \
    ($c | Measure-Object NumberOfLogicalProcessors -Sum).Sum, $o.Version";
const WINDOWS_NOW: &str = "$o = Get-CimInstance Win32_OperatingSystem; $c = Get-CimInstance Win32_Processor | Measure-Object LoadPercentage -Average; \
    '{0} {1}' -f [math]::Floor($o.FreePhysicalMemory / 1024), [math]::Floor($c.Average)";

impl Computer {
    pub async fn look() -> Computer {
        let kind = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        let nvidia = run("nvidia-smi", &["--query-gpu=name,memory.total,driver_version", "--format=csv,noheader,nounits"]).await;
        let mut cards = nvidia.as_deref().and_then(|t| cards_in(t, 1));
        if cfg!(windows) {
            if cards.is_none() {
                cards = windows(WINDOWS_CARDS).await.as_deref().and_then(|t| cards_in(t, 1_048_576));
            }
            return windows_in(&windows(WINDOWS_ALL).await.unwrap_or_default(), cards, &kind);
        }
        let read = |path: &str| std::fs::read_to_string(path).ok();
        // Other cards have their drivers in the system, whose version says which. Without `/sys` nobody knows whether there are any.
        if cards.is_none() && read("/proc/driver/nvidia/version").is_none() {
            let version = read("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string();
            cards = linux_cards(std::path::Path::new("/sys/class/drm"), &version);
        }
        let version = read("/proc/sys/kernel/osrelease").unwrap_or_default();
        let known = |s: &str| if s.is_empty() { "of a version that is not known".into() } else { s.to_string() };
        let (all, threads) = (read("/proc/cpuinfo").unwrap_or_default(), std::thread::available_parallelism().ok().map(|n| n.get() as u64));
        Computer {
            cards,
            memory_mb: read("/proc/meminfo").and_then(|t| memory_in(&t, "MemTotal:")),
            cores: cores_in(&all).or(threads),
            threads: threads_in(&all).or(threads),
            // It is only there if there are two kinds.
            fast_cores: read("/sys/devices/cpu_core/cpus").and_then(|t| fast_in(&t)),
            system: format!("{kind} {}", known(version.trim())),
        }
    }
}

impl Now {
    pub async fn look() -> Now {
        let nvidia = run("nvidia-smi", &["--query-gpu=memory.free,utilization.gpu", "--format=csv,noheader,nounits"]).await;
        let (cards_free_mb, card_percent) = nvidia.as_deref().and_then(card_now).unzip();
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
        Now { cards_free_mb, card_percent, memory_free_mb, processor_percent }
    }

    /// What is free on all cards together.
    pub fn card_free_mb(&self) -> Option<u64> {
        self.cards_free_mb.as_ref().map(|all| all.iter().sum())
    }
}

/// Lines such as `NVIDIA GeForce RTX 5090, 32607, 591.44`, with so many of the numbers in a megabyte. A name could hold a comma, the
/// rest does not. `None` if one of the cards says nothing about its memory.
fn cards_in(text: &str, in_mb: u64) -> Option<Vec<Card>> {
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let mut parts = l.rsplitn(3, ',').map(str::trim);
        let (driver, memory, name) = (parts.next()?, parts.next()?, parts.next()?);
        let memory_mb = memory.parse::<u64>().ok().filter(|n| *n > 0)? / in_mb;
        Some(Card { name: name.into(), memory_mb, driver: driver.into() })
    }).collect()
}

/// From a line such as `66953412,16,32,10.0.26200`, with the memory in kilobytes.
fn windows_in(text: &str, cards: Option<Vec<Card>>, kind: &str) -> Computer {
    let mut all = text.trim().split(',');
    let mut number = || all.next().and_then(|n| n.trim().parse::<u64>().ok()).filter(|n| *n > 0);
    let (memory, cores, threads) = (number(), number(), number());
    let version = all.next().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("of a version that is not known");
    Computer { cards, memory_mb: memory.map(|kb| kb / 1024), cores, threads, fast_cores: None, system: format!("{kind} {version}") }
}

/// The free memory of each card, and the work of the busiest, from lines such as `30123, 4`.
fn card_now(text: &str) -> Option<(Vec<u64>, u64)> {
    let all = text.lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let (free, percent) = l.split_once(',')?;
        Some((free.trim().parse().ok()?, percent.trim().parse().ok()?))
    }).collect::<Option<Vec<(u64, u64)>>>()?;
    let most = all.iter().map(|(_, percent)| *percent).max()?;
    Some((all.into_iter().map(|(free, _)| free).collect(), most))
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

/// Linux lists each of them as a processor.
fn threads_in(text: &str) -> Option<u64> {
    let all = text.lines().filter(|l| l.split(':').next().is_some_and(|name| name.trim() == "processor"));
    Some(all.count() as u64).filter(|n| *n > 0)
}

/// How many fast cores there are, from the numbers of their threads, such as `0-15` or `0,2-5`. Two that follow each other count as one
/// core, as they do for the servers.
fn fast_in(text: &str) -> Option<u64> {
    let mut all = std::collections::BTreeSet::new();
    for part in text.trim().split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        all.extend(first.parse::<u64>().ok()?..=last.parse().ok()?);
    }
    let (mut count, mut next) = (0, 0);
    for thread in all {
        if thread >= next {
            (count, next) = (count + 1, thread + 2);
        }
    }
    Some(count)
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
        let cards = cards_in("NVIDIA GeForce RTX 5090, 32607, 591.44\r\nA, B, 8192, 1.2\r\n", 1).unwrap();
        assert_eq!(cards[0], Card { name: "NVIDIA GeForce RTX 5090".into(), memory_mb: 32_607, driver: "591.44".into() });
        assert_eq!(cards[1].name, "A, B");
        // A driver that does not know something says so in words.
        assert_eq!(cards_in("Some card, [N/A], 591.44", 1), None);
        assert_eq!((card_now("30123, 4\n1000, 90\n"), card_now("[N/A], 1"), card_now("")), (Some((vec![30_123, 1000], 90)), None, None));
        assert_eq!(memory_in("MemTotal:       16301232 kB\nMemFree: 1 kB\n", "MemTotal:"), Some(15_919));
        let two = "processor : 0\nphysical id\t: 0\ncore id\t\t: 0\n\nprocessor : 1\nphysical id\t: 0\ncore id\t\t: 0\n\nprocessor : 2\nphysical id\t: 0\ncore id\t\t: 1\n";
        assert_eq!((cores_in(two), cores_in("processor : 0\n")), (Some(2), None));
        assert_eq!((threads_in(two), threads_in("model name : x\n")), (Some(3), None));
        assert_eq!((fast_in("0-15\n"), fast_in("0,2-5,8"), fast_in(""), fast_in("0-x")), (Some(8), Some(4), None, None));
        assert_eq!(times_in("cpu  10 0 10 70 10 0 0 0 0 0\ncpu0 1 1 1 1\n"), Some((20, 100)));
    }

    /// Q3, for a computer with Windows and a card without `nvidia-smi`.
    #[test]
    fn windows_says_how_large_a_card_is_or_the_cards_are_not_known() {
        // More than the 4 GB that fit into the 32 bits of `AdapterRAM`.
        assert!(WINDOWS_CARDS.contains("HardwareInformation.qwMemorySize") && !WINDOWS_CARDS.contains("AdapterRAM"));
        let one = "AMD Radeon RX 7900 XTX, 25753026560, 32.0.21025.1024\r\n";
        assert_eq!(cards_in(one, 1_048_576).unwrap(), [Card { name: "AMD Radeon RX 7900 XTX".into(), memory_mb: 24_560, driver: "32.0.21025.1024".into() }]);
        // One of two that says nothing, or 0.
        for other in ["Some screen over the network, , 10.0.26100.1\r\n", "Some screen, 0, 1.0\r\n"] {
            assert_eq!(cards_in(&format!("{one}{other}"), 1_048_576), None);
        }
        let c = windows_in("66953412,16,32,10.0.26200\r\n", None, "windows x86_64");
        assert_eq!((c.memory_mb, c.cores, c.threads, c.system.as_str()), (Some(65_384), Some(16), Some(32), "windows x86_64 10.0.26200"));
        let c = windows_in(",,,\r\n", None, "windows x86_64");
        assert_eq!((c.memory_mb, c.cores, c.threads, c.system.as_str()), (None, None, None, "windows x86_64 of a version that is not known"));
    }

    /// Q4: a result from before the threads were noted can still be read.
    #[test]
    fn an_older_result_without_the_threads_can_be_read() {
        let old: Computer = serde_json::from_str(r#"{"cards": [], "memory_mb": 1, "cores": 2, "system": "x"}"#).unwrap();
        assert_eq!((old.cores, old.threads, old.fast_cores), (Some(2), None, None));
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
        assert!(c.memory_mb.is_some_and(|m| m > 100) && c.cores.is_some_and(|n| n > 0) && c.threads >= c.cores, "{c:?}");
        assert!(Now::look().await.memory_free_mb.is_some_and(|m| m > 0));
    }
}
