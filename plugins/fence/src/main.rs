#[cfg(windows)]
fn main() {
    use misan_plugin_fence::windows::{Container, Reach};
    let all: Vec<_> = std::env::args().skip(1).collect();
    let mut args = all.iter();
    let c = Container::new("misan-fence-trial").unwrap();
    let folder = std::env::current_dir().unwrap();
    match args.next().unwrap().as_str() {
        "write" => args.for_each(|p| c.grant(p.as_ref(), Some(Reach::Write)).unwrap()),
        "read" => args.for_each(|p| c.grant(p.as_ref(), Some(Reach::Read)).unwrap()),
        "pass" => args.for_each(|p| println!("{p}: {:?}", c.grant(p.as_ref(), Some(Reach::Pass)))),
        "revoke" => args.for_each(|p| c.grant(p.as_ref(), None).unwrap()),
        "forget" => c.forget(),
        "run" => match c.run(args.next().unwrap().as_ref(), &folder) {
            Ok(code) => std::process::exit(code as i32),
            Err(e) => {
                eprintln!("fence: {e}");
                std::process::exit(126)
            }
        },
        _ => {}
    }
}
#[cfg(not(windows))]
fn main() {}
