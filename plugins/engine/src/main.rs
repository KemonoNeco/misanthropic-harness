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

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args: Option<Vec<String>> = std::env::args_os().skip(1).map(|a| a.into_string().ok()).collect();
    let Some(args) = args else {
        eprintln!("One of the arguments has characters that can't be used here.");
        return std::process::ExitCode::from(2);
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let start = args.iter().any(|a| a == "start");
    tokio::spawn(async move {
        // The first one ends what runs in good order, the second one at once.
        while tokio::signal::ctrl_c().await.is_ok() {
            if stop.send_replace(true) && !start {
                std::process::exit(130);
            }
        }
    });
    let mut show = |text: &str| println!("{text}");
    match misan_plugin_engine::cli::run(&args, misan_plugin_engine::servers::all(), &mut agrees, stopped, &mut show).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}
