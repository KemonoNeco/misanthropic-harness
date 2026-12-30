//! A database of a user can have been made by any earlier version of this program, and with each part of it at another age. All of them have
//! to end with the same tables. Two branches that both add "the second step" would each pass their own tests and break such a database.

use misan_database::testing::{ask, place, steps};
use misan_database::{Database, Place};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

/// Opens each part that has tables of its own, so that its steps are known.
fn all_parts(home: &Path) -> BTreeMap<String, Vec<String>> {
    let sessions = home.join("sessions");
    let db = Database::open(place(&sessions)).unwrap();
    misan_harness::store::Store::in_database(&sessions, place(&sessions)).unwrap();
    db.shared("test", || Ok(String::new())).unwrap();
    misan_plugin_goals::Goals::open(&db).unwrap();
    misan_plugin_traffic::Store::open(&db, &home.join("traffic")).unwrap();
    misan_plugin_security::Records::open(db).unwrap();
    steps()
}

/// Everything that the database has but for its content: columns, rules, indexes, triggers and functions.
fn shape(place: &Place) -> Vec<String> {
    let mut all = ask(place, "
        SELECT 'column ' || table_name || ' ' || column_name || ' ' || data_type || ' ' || is_nullable || ' ' || coalesce(column_default, '')
            FROM information_schema.columns WHERE table_schema = 'misan'
        UNION ALL SELECT 'rule ' || conrelid::regclass || ' ' || conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
            WHERE connamespace = 'misan'::regnamespace
        UNION ALL SELECT 'index ' || indexdef FROM pg_indexes WHERE schemaname = 'misan'
        UNION ALL SELECT 'trigger ' || pg_get_triggerdef(t.oid) FROM pg_trigger t JOIN pg_class c ON c.oid = tgrelid
            WHERE relnamespace = 'misan'::regnamespace AND NOT tgisinternal
        UNION ALL SELECT 'function ' || pg_get_functiondef(oid) FROM pg_proc WHERE pronamespace = 'misan'::regnamespace AND prokind = 'f'
        UNION ALL SELECT 'kept ' || attrelid::regclass || ' ' || attname || ' ' || coalesce(attstattarget, -1) FROM pg_attribute JOIN pg_class c ON c.oid = attrelid
            WHERE relnamespace = 'misan'::regnamespace AND attnum > 0 AND NOT attisdropped");
    all.sort();
    all
}

/// Of all parts in the order in which a program makes them, with this one first at an earlier age.
fn made(all: &BTreeMap<String, Vec<String>>, part: &str, age: usize) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(place(dir.path())).unwrap();
    let bring = |part: &str, steps: &[String]| {
        let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
        db.migrate(part, &steps).unwrap_or_else(|e| panic!("{part}, {} steps: {e}", steps.len()));
    };
    // Security testing refers to the tables of goals, so what stands before a part is there already.
    all.iter().take_while(|(p, _)| *p != part).for_each(|(p, steps)| bring(p, steps));
    if age > 0 {
        bring(part, &all[part][..age]);
    }
    all.iter().for_each(|(part, steps)| bring(part, steps));
    shape(&place(dir.path()))
}

#[test]
fn a_database_of_any_age_ends_with_the_same_tables() {
    let home = tempfile::tempdir().unwrap();
    let all = all_parts(home.path());
    for part in ["database", "sessions", "shared", "goals", "traffic", "security"] {
        assert!(all.contains_key(part), "{part} has no tables any more, or another name: {:?}", all.keys());
    }
    let new = made(&all, "database", 0);
    assert!(new.len() > 100, "{new:?}");
    for (part, steps) in &all {
        for age in 1..=steps.len() {
            let old = made(&all, part, age);
            let (gone, more): (Vec<_>, Vec<_>) = (new.iter().filter(|l| !old.contains(l)).collect(), old.iter().filter(|l| !new.contains(l)).collect());
            assert!(gone.is_empty() && more.is_empty(), "{part} from step {age}: missing {gone:#?}, too much {more:#?}");
        }
    }
}

/// FNV-1a, which is the same on every system.
fn sum(text: &str) -> u64 {
    text.replace("\r\n", "\n").bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// A step that a user's database went through never runs again, so it must stay as it is, and a new one comes after it. The file makes two
/// branches that add one at the same place meet when they are joined.
#[test]
fn no_step_changes_and_a_new_one_comes_last() {
    let home = tempfile::tempdir().unwrap();
    let mut now = String::new();
    for (part, steps) in all_parts(home.path()) {
        for (i, step) in steps.iter().enumerate() {
            writeln!(now, "{part} {} {:016x}", i + 1, sum(step)).unwrap();
        }
    }
    let known = include_str!("tables.txt").replace("\r\n", "\n");
    assert!(now == known, "The steps are not those of programs/misan/tests/tables.txt any more. If one is new, add its line. If one changed, a \
        database that has it already would never get the change: put it back and add a new step at the end, unless no version with it was ever \
        in use.\nIn the file:\n{known}\nNow:\n{now}");
}
