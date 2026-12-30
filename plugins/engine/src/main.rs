use std::io::{IsTerminal, Write};

/// Asks the user in the terminal. A program that an agent started has none, so it can't agree to anything.
fn agrees(question: &str) -> bool {
    let input = std::io::stdin();
    if !input.is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("This changes your settings, so it needs your yes in a terminal.");
        return false;
    }
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    input.read_line(&mut line).is_ok() && matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

/// Whether whoever started this wants it to go on without a terminal, as `nohup` does.
#[cfg(unix)]
fn outlives_the_terminal() -> bool {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    match status.lines().find_map(|l| l.strip_prefix("SigIgn:")).and_then(|n| u64::from_str_radix(n.trim(), 16).ok()) {
        Some(ignored) => ignored & 1 == 1,
        // Elsewhere, nobody says so. `nohup` always leads what is printed away from the terminal.
        None => !std::io::stdout().is_terminal(),
    }
}

/// Waits until the system wants this to end, and gives the exit code for that. Without this, a server would be left running.
#[cfg(unix)]
async fn told_to_end() -> u8 {
    use tokio::signal::unix::{signal, SignalKind};
    let mut hangup = if outlives_the_terminal() { None } else { signal(SignalKind::hangup()).ok() };
    let closed = async {
        match &mut hangup {
            Some(h) => h.recv().await,
            None => std::future::pending().await,
        }
    };
    let Ok(mut terminate) = signal(SignalKind::terminate()) else { return std::future::pending().await };
    tokio::select! {
        _ = terminate.recv() => 143,
        _ = closed => 129,
    }
}

/// Windows ends all that belongs to a measurement along with this program.
#[cfg(not(unix))]
async fn told_to_end() -> u8 {
    std::future::pending().await
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args: Option<Vec<String>> = std::env::args_os().skip(1).map(|a| a.into_string().ok()).collect();
    let Some(args) = args else {
        eprintln!("One of the arguments has characters that can't be used here.");
        return std::process::ExitCode::from(2);
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let start = args.iter().any(|a| a == "start");
    let (end, mut ended) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        let told = told_to_end();
        tokio::pin!(told);
        let code = loop {
            tokio::select! {
                // The first one ends what runs in good order, the second one at once. A server that was started for the user hears them itself.
                r = tokio::signal::ctrl_c() => if r.is_err() {
                    break told.await;
                } else if stop.send_replace(true) && !start {
                    break 130;
                },
                code = &mut told => break code,
            }
        };
        end.send_replace(Some(code));
        // At a question, nothing else goes on, and no server runs.
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        std::process::exit(code.into());
    });
    let (mut show, mut agrees) = (|text: &str| println!("{text}"), agrees);
    let at_once = async {
        match ended.wait_for(Option::is_some).await {
            Ok(code) => code.unwrap_or(1),
            Err(_) => std::future::pending().await,
        }
    };
    let ran = tokio::select! {
        ran = misan_plugin_engine::cli::run(&args, misan_plugin_engine::servers::all(), &mut agrees, stopped, &mut show) => Ok(ran),
        code = at_once => Err(code),
    };
    // What ran is dropped by now, and a server with it. A file that is still being read is not waited for.
    let ran = ran.unwrap_or_else(|code| std::process::exit(code.into()));
    match ran {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}
