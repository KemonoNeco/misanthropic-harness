//! Plays llama-server in the tests. A file beside the model says what goes wrong, and each start is written to a log there.
//! It works out how fast it is from its settings, so that nothing has to wait.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;

const HELP: &str = "----- common params -----

-h,    --help, --usage                  print usage and exit
-c,    --ctx-size N                     size of the prompt context
-b,    --batch-size N                   logical maximum batch size
-ub,   --ubatch-size N                  physical maximum batch size
-t,    --threads N                      number of CPU threads to use
-tb,   --threads-batch N                number of threads to use during batch processing
-np,   --parallel N                     number of server slots
-cram, --cache-ram N                    set the maximum cache size in MiB
--spec-type none,ngram-mod              comma-separated list of types
--cache-disk PATH                       save prompts here
--draft N                               the argument has been removed.
--port PORT                             port to listen
-m,    --model FNAME                    model path to load
";

struct Machine {
    options: Vec<(String, String)>,
    /// What it had to read so far, for its cache.
    seen: Vec<String>,
    /// How much faster or slower it is, from the file.
    speed: f64,
    /// The size of a conversation, if it is not the one that it was told.
    context: Option<u64>,
    /// Whether it says how much came from its cache.
    tells_cached: bool,
    dies: bool,
    /// The system ends it at the first request.
    killed: bool,
}

/// Ends it as Linux ends a program once memory runs out: at once, and without a word.
fn end_as_the_system_does() {
    let _ = std::process::Command::new("kill").args(["-9", &std::process::id().to_string()]).status();
}

impl Machine {
    fn option(&self, name: &str) -> Option<&str> {
        self.options.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn reply(&mut self, body: &Value) -> Vec<Value> {
        let prompt: String = body["messages"].as_array().unwrap().iter().map(|m| m["content"].as_str().unwrap_or_default()).collect::<Vec<_>>().join("\n");
        let same = |old: &String| old.bytes().zip(prompt.bytes()).take_while(|(a, b)| a == b).count() / 4;
        let cached = self.seen.iter().map(same).max().unwrap_or(0) as u64;
        let input = prompt.len() as u64 / 4 + 1;
        self.seen.push(prompt);
        let read = input - cached.min(input - 1);
        let write = body["max_completion_tokens"].as_u64().or(body["max_tokens"].as_u64()).unwrap_or(16);
        let reads = self.speed * if self.option("ubatch-size") == Some("2048") { 1500.0 } else { 1000.0 };
        let writes = self.speed * if self.option("spec-type") == Some("ngram-mod") { 60.0 } else { 40.0 };
        let timings = json!({"prompt_n": read, "prompt_ms": read as f64 * 1000.0 / reads, "predicted_n": write, "predicted_ms": write as f64 * 1000.0 / writes});
        let mut usage = json!({"prompt_tokens": input, "completion_tokens": write});
        if self.tells_cached {
            usage["prompt_tokens_details"] = json!({"cached_tokens": input - read});
        }
        vec![
            json!({"choices": [{"index": 0, "delta": {"content": "x"}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "length"}], "usage": usage, "timings": timings}),
        ]
    }
}

fn answer(to: &mut TcpStream, machine: &mut Machine) -> std::io::Result<()> {
    let mut from = BufReader::new(to.try_clone()?);
    let mut line = String::new();
    from.read_line(&mut line)?;
    let (path, mut length) = (line.split(' ').nth(1).unwrap_or_default().to_string(), 0);
    loop {
        let mut header = String::new();
        from.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case("content-length")) {
            length = value.trim().parse().unwrap_or_else(|_| panic!("{name}"));
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let context = machine.context.or_else(|| machine.option("ctx-size")?.parse().ok()).unwrap_or(8192);
    let (kind, text) = match path.as_str() {
        "/health" => ("application/json", json!({"status": "ok"}).to_string()),
        "/v1/models" => ("application/json", json!({"data": [{"id": "stand-in", "meta": {"n_ctx": context}}]}).to_string()),
        _ => {
            if machine.killed {
                end_as_the_system_does();
            }
            if machine.dies {
                eprintln!("ggml_backend_cuda_buffer_type_alloc_buffer: cudaMalloc failed: out of memory");
                std::process::exit(1);
            }
            let events = machine.reply(&serde_json::from_slice(&body).unwrap());
            ("text/event-stream", events.iter().map(|e| format!("data: {e}\n\n")).chain(["data: [DONE]\n\n".into()]).collect())
        }
    };
    write!(to, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len())
}

/// The long name of an option, if it is written as `HELP` has it. As the real one, it takes no short name with two dashes.
fn known(word: &str) -> Option<String> {
    let names = |line: &str| line.split_whitespace().take_while(|w| w.starts_with('-')).map(|w| w.trim_end_matches(',').to_string()).collect::<Vec<_>>();
    let all = HELP.lines().filter(|l| l.starts_with('-')).map(names).find(|all| all.iter().any(|name| name == word))?;
    all.iter().find_map(|name| name.strip_prefix("--")).map(String::from)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args[0].as_str() {
        "--help" => return print!("{HELP}"),
        "--version" => return eprintln!("version: 1.0 (build 1, commit abc)"),
        _ => {}
    }
    let mut options = vec![];
    let mut all = args.iter().peekable();
    while let Some(word) = all.next() {
        let Some(name) = known(word) else {
            eprintln!("error: invalid argument: {word}");
            std::process::exit(1);
        };
        options.push((name, all.next_if(|v| known(v).is_none() && !v.starts_with("--")).cloned().unwrap_or_default()));
    }
    let of = |name: &str| options.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let model = of("model").unwrap();
    let folder = Path::new(&model).parent().unwrap();
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(folder.join("starts.log")).unwrap();
    writeln!(log, "{}", args.join(" ")).unwrap();
    let behaves: Value = std::fs::read(folder.join("behaves.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if let Some(text) = behaves["prints"].as_str() {
        println!("{text}");
    }
    let without_memory = |list: &Value| list.as_array().into_iter().flatten().filter_map(Value::as_str).any(|o| of(o).is_some());
    if without_memory(&behaves["killed_while_loading_with"]) {
        end_as_the_system_does();
    }
    let mut machine = Machine {
        speed: behaves["speed"].as_f64().unwrap_or(1.0),
        context: behaves["context"].as_u64(),
        tells_cached: behaves["tells_cached"].as_bool().unwrap_or(true),
        dies: without_memory(&behaves["no_memory_with"]),
        killed: without_memory(&behaves["killed_with"]),
        seen: vec![],
        options: options.clone(),
    };
    let listener = TcpListener::bind(("127.0.0.1", of("port").unwrap().parse().unwrap())).unwrap();
    for to in listener.incoming() {
        let _ = to.and_then(|mut to| answer(&mut to, &mut machine));
    }
}
