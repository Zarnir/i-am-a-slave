//! Integration tests for the Cargo preset.
//!
//! These tests *actually* shell out to `cargo build`, `cargo test`, and
//! `cargo clippy`. They are intentionally slow on cold caches (the first
//! run pulls down nothing — the fixture has zero deps — but still invokes
//! rustc several times). Acceptable for `cargo test -p slave-verify`.

use std::fs;
use std::path::Path;
use std::time::Duration;

use slave_verify::presets::cargo::CargoPreset;
use slave_verify::presets::Preset;
use tempfile::TempDir;

/// Write a minimal, dependency-free cargo library into a fresh tempdir.
/// If `passing` is true the in-crate unit test asserts a true equality;
/// if false, it asserts a false one (so `cargo test` fails).
fn write_fixture(passing: bool) -> TempDir {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path();

    fs::create_dir_all(root.join("src")).unwrap();

    let cargo_toml = r#"[package]
name = "verify-fixture"
version = "0.0.1"
edition = "2021"

[lib]
path = "src/lib.rs"

[workspace]
"#;
    fs::write(root.join("Cargo.toml"), cargo_toml).unwrap();

    // The `[workspace]` table above ensures this fixture is treated as its
    // own root and does NOT get pulled into any ambient parent workspace
    // (e.g. when run inside the slave-verify workspace itself).

    let expected = if passing { 4 } else { 5 };
    let lib_rs = format!(
        r#"pub fn add(a: i32, b: i32) -> i32 {{
    a + b
}}

#[cfg(test)]
mod tests {{
    use super::*;

    #[test]
    fn it_works() {{
        assert_eq!(add(2, 2), {expected});
    }}
}}
"#
    );
    fs::write(root.join("src").join("lib.rs"), lib_rs).unwrap();

    td
}

/// Skip helper — if `cargo` somehow is not on PATH in the test environment,
/// abort gracefully instead of failing the suite.
fn cargo_available() -> bool {
    which::which("cargo").is_ok()
}

#[tokio::test]
async fn cargo_preset_passes_on_green_fixture() {
    if !cargo_available() {
        eprintln!("skipping: cargo not on PATH");
        return;
    }
    let td = write_fixture(true);
    let verdict = CargoPreset
        .run(td.path() as &Path, Duration::from_secs(180))
        .await
        .expect("preset ran");
    assert!(
        verdict.all_passed,
        "expected pass, got: {}\nstdout:\n{}\nstderr:\n{}",
        verdict.summary, verdict.stdout, verdict.stderr
    );
    assert_eq!(verdict.exit_code, 0);
    assert!(verdict.summary.contains("passed"));
}

#[tokio::test]
async fn cargo_preset_fails_on_red_fixture() {
    if !cargo_available() {
        eprintln!("skipping: cargo not on PATH");
        return;
    }
    let td = write_fixture(false);
    let verdict = CargoPreset
        .run(td.path() as &Path, Duration::from_secs(180))
        .await
        .expect("preset ran");
    assert!(
        !verdict.all_passed,
        "expected failure, got: {}\nstdout:\n{}\nstderr:\n{}",
        verdict.summary, verdict.stdout, verdict.stderr
    );
    assert_ne!(verdict.exit_code, 0);
    // Failing test runs after build; build succeeds because the lib compiles,
    // so the section header for cargo test must be present in the combined
    // stdout.
    assert!(verdict.stdout.contains("cargo test"));
}
