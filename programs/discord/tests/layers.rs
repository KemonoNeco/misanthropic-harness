//! The assistant must not know of Discord, and this program must not do the work of the assistant: it is a way to talk with it.

use serde_json::Value;
use std::path::Path;

/// What a package of this workspace is built with, but for its tests.
fn needs(metadata: &Value, package: &str) -> Vec<String> {
    let all = metadata["packages"].as_array().unwrap();
    let package = all.iter().find(|p| p["name"] == package).unwrap_or_else(|| panic!("there is no {package}"));
    let built = package["dependencies"].as_array().unwrap().iter().filter(|d| d["kind"] != "dev");
    built.map(|d| d["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn the_assistant_and_discord_are_apart() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.args(["metadata", "--no-deps", "--offline", "--format-version", "1", "--manifest-path"]).arg(manifest);
    let out = cargo.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let metadata: Value = serde_json::from_slice(&out.stdout).unwrap();

    let assistant = needs(&metadata, "misan-assistant");
    assert!(assistant.iter().any(|d| d == "misan-plugin-growth"));
    let of_discord: Vec<_> = assistant.iter().filter(|d| d.contains("discord") || *d == "serenity").collect();
    assert!(of_discord.is_empty(), "the assistant needs {of_discord:?}");

    let discord = needs(&metadata, "misan-discord");
    assert!(discord.iter().any(|d| d == "misan-assistant"));
    let plugins: Vec<_> = discord.iter().filter(|d| d.starts_with("misan-plugin-")).collect();
    // The pause is only shown and switched here. All that learns or works by itself comes with the assistant.
    assert_eq!(plugins, ["misan-plugin-discord-server", "misan-plugin-gpu-pause"]);
}
