//! Lets Windows start the program once an hour while it is closed, so that it can do what is due. Only for programs whose user
//! asked for that. Without it, the work is caught up when the program is opened.
//!
//! The task belongs to the user who turns it on, needs no rights of an administrator, and only runs while that user is logged
//! on. A program that shows a console window shows it then too, so name one without a window if there is one.
//!
//! These functions wait for a program of Windows, so call them on a thread that may block. On other systems they return an error.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// What a program should understand as "do what is due and end".
pub const ARGUMENTS: [&str; 2] = ["upkeep", "--due"];

/// A task in the Windows Task Scheduler.
pub struct Hourly {
    name: String,
    program: PathBuf,
    arguments: Vec<String>,
    run: Box<Run>,
}

/// What `schtasks` said, and whether it did what it should.
struct Said {
    ok: bool,
    text: String,
}

type Run = dyn Fn(&[&str]) -> io::Result<Said> + Send + Sync;

impl Hourly {
    /// `name` is for the list of tasks: letters, digits, spaces, `-` and `_`. All users of the computer share these names.
    /// `program` is the whole path. It is started with [`ARGUMENTS`].
    pub fn new(name: &str, program: &Path) -> io::Result<Hourly> {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_');
        if name.trim() != name || name.is_empty() || !name.chars().all(plain) {
            return Err(wrong(format!("{name:?} can't be the name of a task. Use letters, digits, spaces, - and _.")));
        }
        let arguments = ARGUMENTS.map(String::from).into();
        Ok(Hourly { name: name.into(), program: program.into(), arguments, run: Box::new(schtasks) })
    }

    /// Adds an argument at the end, such as the folder that the program should use.
    pub fn argument(mut self, more: &str) -> Hourly {
        self.arguments.push(more.into());
        self
    }

    /// What the task would start: the program, and its arguments in one line as Windows gets them. An error says why it can't.
    pub fn starts(&self) -> io::Result<(PathBuf, String)> {
        line(&self.program, &self.arguments).map(|l| (self.program.clone(), l))
    }

    /// Makes the task, or replaces the one of this name.
    pub fn turn_on(&self) -> io::Result<()> {
        let text = task(&self.program, &self.arguments)?;
        let mut file = tempfile::Builder::new().prefix("upkeep-").suffix(".xml").tempfile()?;
        // schtasks wants what the first line of the file says: UTF-16, with the mark for it.
        let bytes: Vec<u8> = "\u{feff}".encode_utf16().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        file.write_all(&bytes)?;
        // Closed, since schtasks can't open it otherwise, but still removed at the end.
        let path = file.into_temp_path();
        self.ask(&["/Create", "/TN", &self.name, "/XML", &path.to_string_lossy(), "/F"]).map(drop)
    }

    /// Removes the task. It is no error if there is none.
    pub fn turn_off(&self) -> io::Result<()> {
        if !self.is_on()? {
            return Ok(());
        }
        self.ask(&["/Delete", "/TN", &self.name, "/F"])?;
        if self.is_on()? {
            return Err(io::Error::other(format!("Windows still has the task {}, though it should have removed it.", self.name)));
        }
        Ok(())
    }

    /// Whether there is such a task. It can belong to another user.
    pub fn is_on(&self) -> io::Result<bool> {
        // What schtasks says about a single task that is not there depends on the language, so this looks at the list.
        let all = self.ask(&["/Query", "/FO", "CSV", "/NH"])?;
        let ours = format!("\"\\{}\",", self.name).to_lowercase();
        Ok(all.lines().any(|l| l.to_lowercase().starts_with(&ours)))
    }

    fn ask(&self, arguments: &[&str]) -> io::Result<String> {
        let said = (self.run)(arguments)?;
        if said.ok {
            return Ok(said.text);
        }
        Err(io::Error::other(format!("The Windows Task Scheduler refused: {}", said.text.trim())))
    }
}

fn wrong(text: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

#[cfg(windows)]
fn schtasks(arguments: &[&str]) -> io::Result<Said> {
    let mut c = std::process::Command::new("schtasks.exe");
    c.args(arguments).stdin(std::process::Stdio::null());
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // no console window
    let out = c.output()?;
    let text = if out.status.success() { &out.stdout } else { &out.stderr };
    Ok(Said { ok: out.status.success(), text: String::from_utf8_lossy(text).into() })
}

#[cfg(not(windows))]
fn schtasks(_: &[&str]) -> io::Result<Said> {
    let text = "Starting the program every hour only works on Windows. What is due is done when the program is opened.";
    Err(io::Error::new(io::ErrorKind::Unsupported, text))
}

/// The task as the Task Scheduler reads it. Without a user, it belongs to the one who makes it.
fn task(program: &Path, arguments: &[String]) -> io::Result<String> {
    let line = line(program, arguments)?;
    Ok(TASK.replace("{program}", &escaped(&program.to_string_lossy())).replace("{arguments}", &escaped(&line)))
}

/// The arguments in one line, if the Task Scheduler can start this.
fn line(program: &Path, arguments: &[String]) -> io::Result<String> {
    let path = program.to_str().ok_or_else(|| wrong("The path of the program holds signs that can't be written down.".into()))?;
    if !program.is_absolute() {
        return Err(wrong(format!("{path} is not the whole path of a program.")));
    }
    let line = arguments.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(" ");
    for text in [path, &line] {
        // Windows would put something else in their place.
        if text.contains("$(") || text.matches('%').count() > 1 {
            return Err(wrong(format!("The Task Scheduler can't start {text}, since it reads % and $( in its own way.")));
        }
        if text.contains(char::is_control) {
            return Err(wrong("The path of the program or an argument holds a sign that can't be shown.".into()));
        }
    }
    Ok(line)
}

/// Runs each hour on the hour, and as soon as possible if the computer was off then. A second one never starts beside the first.
const TASK: &str = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Does the upkeep that is due while the program is closed.</Description>
  </RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <Repetition>
        <Interval>PT1H</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2026-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT4H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#;

/// An argument as programs on Windows take their command line apart: in quotes if it needs them, with a backslash before
/// each quote and before each backslash that stands in front of one.
fn quoted(argument: &str) -> String {
    if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
        return argument.into();
    }
    let (mut text, mut slashes) = (String::from("\""), 0);
    for c in argument.chars() {
        if c == '"' {
            text += &"\\".repeat(slashes + 1);
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        text.push(c);
    }
    text + &"\\".repeat(slashes) + "\""
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// None of these reaches the real Task Scheduler.
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const PROGRAM: &str = if cfg!(windows) { r"C:\Program Files\A & B's\misan.exe" } else { "/opt/A & B's/misan" };

    fn between<'a>(text: &'a str, tag: &str) -> &'a str {
        let (_, rest) = text.split_once(&format!("<{tag}>")).unwrap();
        rest.split_once(&format!("</{tag}>")).unwrap().0
    }

    /// Takes a command line apart like the C library of Windows does.
    fn parts(line: &str) -> Vec<String> {
        let (mut all, mut now, mut inside, mut slashes) = (vec![], None::<String>, false, 0);
        for c in line.chars() {
            if c == '\\' {
                slashes += 1;
                continue;
            }
            if slashes > 0 {
                let kept = if c == '"' { slashes / 2 } else { slashes };
                now.get_or_insert_default().push_str(&"\\".repeat(kept));
            }
            let plain_quote = c == '"' && slashes % 2 == 1;
            slashes = 0;
            match c {
                '"' if !plain_quote => {
                    now.get_or_insert_default();
                    inside = !inside;
                }
                ' ' if !inside => all.extend(now.take()),
                _ => now.get_or_insert_default().push(c),
            }
        }
        if slashes > 0 {
            now.get_or_insert_default().push_str(&"\\".repeat(slashes));
        }
        all.extend(now);
        all
    }

    #[test]
    fn the_task_runs_every_hour_for_this_user_alone_and_without_more_rights() {
        let text = task(Path::new(PROGRAM), &ARGUMENTS.map(String::from)).unwrap();
        assert_eq!(between(&text, "Command"), PROGRAM.replace('&', "&amp;"));
        assert_eq!(between(&text, "Arguments"), "upkeep --due");
        assert_eq!(between(&text, "Interval"), "PT1H");
        assert_eq!(between(&text, "LogonType"), "InteractiveToken");
        assert_eq!(between(&text, "RunLevel"), "LeastPrivilege");
        assert_eq!(between(&text, "StartWhenAvailable"), "true");
        assert_eq!(between(&text, "MultipleInstancesPolicy"), "IgnoreNew");
        assert!(!text.contains("Duration>P") && !text.contains("LogonTrigger") && !text.contains("UserId"));
    }

    #[test]
    fn arguments_with_spaces_quotes_and_backslashes_arrive_as_they_were() {
        let odd = ["", "a b", r"F:\my store\", r#"say "hi""#, r#"\"#, r#"a\\"b"#, r"C:\plain\path", "<&>"];
        let list: Vec<String> = ARGUMENTS.iter().chain(&odd).map(|a| a.to_string()).collect();
        let text = task(Path::new(PROGRAM), &list).unwrap();
        let line = between(&text, "Arguments").replace("&lt;", "<").replace("&gt;", ">");
        let line = line.replace("&quot;", "\"").replace("&amp;", "&");
        assert_eq!(parts(&line), list);
    }

    #[test]
    fn what_windows_would_read_in_another_way_is_an_error() {
        let base = Path::new(PROGRAM).parent().unwrap();
        for program in ["misan.exe".into(), base.join("%TEMP%"), base.join("$(Arg0)"), base.join("a\nb")] {
            assert!(task(&program, &[]).is_err(), "{program:?}");
        }
        assert!(task(&base.join("100%"), &[]).is_ok());
        for name in ["", " a", r"a\b", "a/b", "\"", "a*"] {
            assert!(Hourly::new(name, Path::new(PROGRAM)).is_err(), "{name:?}");
        }
    }

    /// Stands in for `schtasks`, with the names of the tasks that are there.
    fn pretend(tasks: &Arc<Mutex<Vec<String>>>, made: &Arc<Mutex<Vec<u8>>>) -> Box<Run> {
        let (tasks, made) = (tasks.clone(), made.clone());
        Box::new(move |a| {
            let mut tasks = tasks.lock().unwrap();
            let text = match a[0] {
                "/Query" => tasks.iter().map(|t| format!("\"\\{t}\",\"N/A\",\"Ready\"\r\n")).collect(),
                "/Create" => {
                    assert_eq!((a[1], a[3], a[5]), ("/TN", "/XML", "/F"));
                    *made.lock().unwrap() = std::fs::read(a[4]).unwrap();
                    tasks.push(a[2].into());
                    String::new()
                }
                "/Delete" if tasks.iter().any(|t| t == a[2]) => {
                    tasks.retain(|t| t != a[2]);
                    String::new()
                }
                _ => return Ok(Said { ok: false, text: "no".into() }),
            };
            Ok(Said { ok: true, text })
        })
    }

    #[test]
    fn turning_it_off_leaves_no_task_of_ours_and_all_others() {
        let (tasks, made) = (Arc::new(Mutex::new(vec!["My upkeep too".to_string()])), Arc::default());
        let mut hourly = Hourly::new("My upkeep", Path::new(PROGRAM)).unwrap().argument("ä b");
        hourly.run = pretend(&tasks, &made);
        assert!(!hourly.is_on().unwrap());
        hourly.turn_off().unwrap();
        hourly.turn_on().unwrap();
        assert!(hourly.is_on().unwrap());
        let words: Vec<u16> = made.lock().unwrap().chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        let text = String::from_utf16(&words).unwrap();
        assert!(text.starts_with("\u{feff}<?xml") && text.contains("upkeep --due &quot;ä b&quot;"), "{text}");
        hourly.turn_off().unwrap();
        assert!(!hourly.is_on().unwrap());
        assert_eq!(*tasks.lock().unwrap(), ["My upkeep too"]);
        hourly.run = Box::new(|_| Ok(Said { ok: false, text: "Access is denied.\r\n".into() }));
        assert!(hourly.turn_on().unwrap_err().to_string().ends_with("refused: Access is denied."));
        assert!(hourly.is_on().is_err() && hourly.turn_off().is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn other_systems_say_that_it_does_not_work_there() {
        let hourly = Hourly::new("My upkeep", Path::new(PROGRAM)).unwrap();
        assert_eq!(hourly.turn_on().unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
