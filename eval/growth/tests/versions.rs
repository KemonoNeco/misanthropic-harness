//! Results of different versions of the plugin or the harness must not be mixed.

#[allow(dead_code)]
#[path = "../build.rs"]
mod build;

use misan_measure_growth::run::VERSION;

#[test]
fn the_version_changes_with_the_code_that_is_measured() {
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().join("src");
    let write = |name: &str, text: &str| {
        std::fs::create_dir_all(place.join("part")).unwrap();
        std::fs::write(place.join(name), text).unwrap();
        build::mark(&[&place])
    };
    write("lib.rs", "mod part;\n");
    let first = write("part/a.rs", "one\n");
    assert_eq!(write("part/a.rs", "one\r\n"), first, "line ends don't count");
    assert_ne!(write("part/a.rs", "two\n"), first);
    std::fs::rename(place.join("part/a.rs"), place.join("part/b.rs")).unwrap();
    assert_ne!(write("part/b.rs", "one\n"), first, "the place counts");
}

#[test]
fn the_version_has_the_mark_of_this_build() {
    let (version, mark) = VERSION.split_once('+').unwrap();
    assert_eq!((version, mark.len()), (env!("CARGO_PKG_VERSION"), 16));
}
