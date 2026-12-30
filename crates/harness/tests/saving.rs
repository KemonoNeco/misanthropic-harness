//! What a plugin keeps of a session holds no keys.
use misan_harness::settings::Settings;

/// Both the keys that are known and those that nobody told the harness of.
#[test]
fn a_text_for_saving_holds_no_key() {
    let dir = tempfile::tempdir().unwrap();
    let s = Settings::new(dir.path()).unwrap();
    s.hide_key("MAIL", "correct-horse-battery");
    let unknown = format!("ghp_{}", "a1B2".repeat(9));
    let text = format!("the pass is correct-horse-battery and {unknown}, \u{e9}nd {}", unknown.replace("ghp_", "ghp\\u005f"));
    let clean = s.for_saving(&text);
    assert!(!clean.contains("correct-horse") && !clean.contains("a1B2a1B2"), "{clean}");
    assert!(clean.starts_with("the pass is ") && clean.contains("MAIL"), "{clean}");
    assert_eq!(s.for_saving(&clean), clean, "it is safe to do twice");
    // A key that the program learns of later counts for texts from then on.
    assert_eq!(s.for_saving("later-known-word"), "later-known-word");
    s.clone().hide_key("LATER", "later-known-word");
    assert!(!s.for_saving("later-known-word").contains("later-known"));
    for same in ["", "plain words", "\u{202e}\0\n"] {
        assert_eq!(s.for_saving(same), same);
    }
}
