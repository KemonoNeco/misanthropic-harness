//! What uses the graphics card. Windows knows how much memory each program has there, the driver how much each has it work.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::time::Duration;

/// How a program uses the card.
#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub name: String,
    pub percent: u32,
    pub memory_mb: u64,
}

/// The most time that one question may take.
const WAIT: Duration = Duration::from_secs(10);
/// They put all windows on the screen, and so have the memory of others and work for them.
const SYSTEM: [&str; 2] = ["dwm.exe", "csrss.exe"];
/// Less memory than this is not worth asking for the name of the program.
const SMALL_MB: u64 = 500;

async fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut ask = tokio::process::Command::new(program);
    ask.args(args).stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    ask.creation_flags(0x0800_0000); // no console window
    let out = tokio::time::timeout(WAIT, ask.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What was found at one look.
pub struct Looked {
    pub all: Vec<Use>,
    /// Whether the memory could be read. Without it, a game in its menu can't be told from a free card.
    pub with_memory: bool,
}

/// Gives each process with the one that started it, and when it began.
const PROCESSES: &str = "Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,CreationDate | \
    ForEach-Object { '{0} {1} {2}' -f $_.ProcessId, $_.ParentProcessId, $_.CreationDate.Ticks }";

/// All programs that use the card, but for the one that listens at this port, this one, and what these two started. Nothing if that can't be
/// found out.
pub async fn others(port: u16) -> Option<Looked> {
    if !cfg!(windows) {
        return None;
    }
    let (work, memory, ports) = tokio::join!(
        run("nvidia-smi", &["pmon", "-c", "1", "-s", "u"]),
        run("typeperf", &[r"\GPU Process Memory(*)\Dedicated Usage", "-sc", "1"]),
        run("netstat", &["-ano"]),
    );
    let mut own = listens(&ports?, port);
    let mut all: BTreeMap<u32, Use> = work_of(&work?);
    let memory = memory.map(|m| memory_of(&m)).unwrap_or_default();
    // The desktop always has some.
    let with_memory = !memory.is_empty();
    for (pid, memory_mb) in memory {
        if let Some(u) = all.get_mut(&pid) {
            u.memory_mb = memory_mb;
        } else if memory_mb >= SMALL_MB {
            all.insert(pid, Use { name: String::new(), percent: 0, memory_mb });
        }
    }
    all.retain(|pid, _| !own.contains(pid));
    // The driver cuts long names, and does not list all programs.
    for (pid, u) in all.iter_mut().filter(|(_, u)| u.percent > 0 || u.memory_mb >= SMALL_MB) {
        let list = run("tasklist", &["/fo", "csv", "/nh", "/fi", &format!("PID eq {pid}")]).await;
        if let Some(name) = list.as_deref().and_then(name_in) {
            u.name = name;
        }
    }
    all.retain(|_, u| !u.name.is_empty() && !SYSTEM.iter().any(|s| u.name.eq_ignore_ascii_case(s)));
    // Asking for this takes longest, so only if it matters.
    if crate::busy_with(all.values()).is_some() {
        let processes = run("powershell", &["-NoProfile", "-NonInteractive", "-Command", PROCESSES]).await?;
        own.insert(std::process::id());
        let own = with_children(&processes, own);
        all.retain(|pid, _| !own.contains(pid));
    }
    Some(Looked { all: all.into_values().collect(), with_memory })
}

/// These processes and all that they started, from lines such as `4242 1234 639338453245210710`. Numbers are used again, so a process that
/// began before the one with the number of its parent is not its child.
fn with_children(text: &str, mut own: BTreeSet<u32>) -> BTreeSet<u32> {
    let one = |l: &str| {
        let mut parts = l.split_whitespace();
        Some((parts.next()?.parse::<u32>().ok()?, (parts.next()?.parse::<u32>().ok()?, parts.next()?.parse::<i64>().ok()?)))
    };
    let all: BTreeMap<u32, (u32, i64)> = text.lines().filter_map(one).collect();
    loop {
        let is_child = |pid: &u32, parent: &u32, began: i64| !own.contains(pid) && own.contains(parent) && all.get(parent).is_some_and(|p| p.1 <= began);
        let new: Vec<u32> = all.iter().filter(|(pid, (parent, began))| is_child(pid, parent, *began)).map(|(pid, _)| *pid).collect();
        if new.is_empty() {
            return own;
        }
        own.extend(new);
    }
}

/// Lines such as `0  3848  C+G  5  0  -  -  -  -  claude.exe`: the card, the process, its kind and how much it has the card work.
fn work_of(text: &str) -> BTreeMap<u32, Use> {
    let mut all = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let mut parts = line.split_whitespace().skip(1);
        let (Some(pid), _, Some(percent)) = (parts.next().and_then(|p| p.parse().ok()), parts.next(), parts.next()) else { continue };
        // Past what it moves in memory, encodes, decodes and so on, all of them numbers or dashes.
        let name = parts.skip_while(|p| *p == "-" || p.parse::<u32>().is_ok()).collect::<Vec<_>>().join(" ");
        let u = all.entry(pid).or_insert(Use { name, percent: 0, memory_mb: 0 });
        u.percent += percent.parse::<u32>().unwrap_or(0);
    }
    all
}

/// A line with names such as `\\PC\GPU Process Memory(pid_1780_luid_0x0_0x1_phys_0)\Dedicated Usage`, and one with the bytes.
fn memory_of(text: &str) -> BTreeMap<u32, u64> {
    let mut lines = text.lines().filter(|l| l.starts_with('"')).map(|l| l.trim().trim_matches('"').split("\",\"").collect::<Vec<_>>());
    let (Some(names), Some(values)) = (lines.next(), lines.next()) else { return BTreeMap::new() };
    let mut all = BTreeMap::new();
    for (name, value) in names.iter().zip(values) {
        let pid = name.split_once("(pid_").and_then(|(_, rest)| rest.split('_').next()).and_then(|p| p.parse::<u32>().ok());
        if let (Some(pid), Ok(bytes)) = (pid, value.trim().parse::<f64>()) {
            *all.entry(pid).or_insert(0) += (bytes / 1_048_576.0) as u64;
        }
    }
    all
}

/// The processes that listen at this port, from lines such as `TCP  127.0.0.1:8080  0.0.0.0:0  LISTENING  9580`. The word for it is
/// in the language of the user, but only such a line has port 0 at its other end.
fn listens(text: &str, port: u16) -> BTreeSet<u32> {
    let port = format!(":{port}");
    let lines = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>());
    lines.filter(|l| l.len() >= 4 && l[1].ends_with(&port) && l[2].ends_with(":0")).filter_map(|l| l.last()?.parse().ok()).collect()
}

/// From a line such as `"game.exe","1234","Console","1","4,000 K"`.
fn name_in(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.trim().strip_prefix('"')?.split_once("\",\"")).map(|(name, _)| name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_programs_of_windows_and_the_driver_say_is_read() {
        let pmon = "# gpu         pid   type     sm    mem    enc    dec    jpg    ofa    command \n\
            # Idx           #    C/G      %      %      %      %      %      %    name \n\
            \x20   0       3848   C+G      5     10      -      -      -      -    claude.exe     \n\
            \x20   0       9944   C+G      -      -      -      -      -      -    NVIDIA Overlay.\n\
            \x20   0          -     -      -      -      -      -      -      -    -              \n";
        let work = work_of(pmon);
        assert_eq!(work.len(), 2);
        assert_eq!(work[&3848], Use { name: "claude.exe".into(), percent: 5, memory_mb: 0 });
        assert_eq!(work[&9944], Use { name: "NVIDIA Overlay.".into(), percent: 0, memory_mb: 0 });

        let perf = "\r\n\"(PDH-CSV 4.0)\",\"\\\\PC\\GPU Process Memory(pid_1780_luid_0x0_0x1_phys_0)\\Dedicated Usage\",\"\\\\PC\\GPU Process \
            Memory(pid_7_luid_0x0_0x1_phys_0)\\Dedicated Usage\"\r\n\"12/26/2026 16:50:00.000\",\"3601420288.000000\",\"1048576.000000\"\r\n\
            Exiting, please wait...\r\nThe command completed successfully.\r\n";
        assert_eq!(memory_of(perf), BTreeMap::from([(1780, 3434), (7, 1)]));
        assert!(memory_of("Error: No valid counters.\r\n").is_empty());

        let ports = "  Proto  Local Address  Foreign Address  State  PID\r\n  TCP    127.0.0.1:18080   0.0.0.0:0   LISTENING   1\r\n  \
            TCP    127.0.0.1:8080   127.0.0.1:50567   TIME_WAIT   0\r\n  TCP    127.0.0.1:8080   0.0.0.0:0   ABHÖREN   9580\r\n  \
            TCP    [::1]:8080   [::]:0   ABHÖREN   77\r\n  UDP    0.0.0.0:8080   *:*   5\r\n";
        assert_eq!((listens(ports, 8080), listens(ports, 80)), (BTreeSet::from([77, 9580]), BTreeSet::new()));

        assert_eq!(name_in("\"a game.exe\",\"1234\",\"Console\",\"1\",\"4,000 K\"\r\n").as_deref(), Some("a game.exe"));
        assert_eq!(name_in("INFO: No tasks are running which match the specified criteria.\r\n"), None);
    }

    #[test]
    fn what_a_process_started_belongs_to_it() {
        // 40 has the number of its long gone parent, which 10 got after it.
        let all = "10 1 100\r\n20 10 110\r\n30 20 120\r\n40 10 50\r\n50 1 130\r\nnonsense\r\n";
        assert_eq!(with_children(all, BTreeSet::from([10])), BTreeSet::from([10, 20, 30]));
        assert_eq!(with_children("", BTreeSet::from([10])), BTreeSet::from([10]));
    }

    /// `MISAN_PORT=8080 cargo test -p misan-plugin-gpu-pause this_computer -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs a graphics card"]
    async fn this_computer() {
        let port = std::env::var("MISAN_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(0);
        let Looked { all, with_memory } = others(port).await.expect("it can be read");
        assert!(with_memory);
        println!("busy with {:?}", crate::busy_with(&all));
        all.iter().filter(|u| u.percent > 0 || u.memory_mb >= 100).for_each(|u| println!("{u:?}"));
    }
}
