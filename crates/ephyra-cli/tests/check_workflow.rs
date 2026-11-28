// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! `ephyra check` end to end, on a throwaway consumer package: it lists
//! what the source index finds, runs generator and strategy checks, reports
//! predicates that still need a generator, and fails a broken generator.

mod common;

use std::{
    fs,
    path::Path,
    process::{
        Command,
        Output,
    },
};

const PROPERTIES: &str = r#"
use ephyra::{gens, Gen, TestResult};

#[ephyra::generator]
fn positive(value: &u8) -> bool {
    *value > 0
}

#[ephyra::generator(positive, metrics = byte_metrics)]
fn positive_bytes() -> impl Gen<Value = u8> {
    gens::int(LOW..=255)
}

fn byte_metrics(value: &u8, _size: usize) -> Vec<(&'static str, f64)> {
    vec![("byte value", f64::from(*value))]
}

// A predicate no generator uses yet: what `needs a generator` reports. The
// consumer is built with the caller's RUSTFLAGS, `-D warnings` in CI.
#[allow(dead_code)]
#[ephyra::generator]
fn even(value: &u8) -> bool {
    value % 2 == 0
}

fn ordered_pairs() -> impl Gen<Value = (u8, u8)> {
    gens::dependent(gens::int(0u8..=254), |lo| gens::int(*lo + 1..=255))
}

#[ephyra::test(tests = 20, gen = ordered_pairs())]
fn midpoints_lie_between(lo: u8, hi: u8) -> TestResult {
    ephyra::assume!(lo < hi);
    let mid = lo + (hi - lo) / 2;
    TestResult::check(lo <= mid && mid < hi, "the midpoint left the range")
}

// Never discards, so `positive_bytes`' own check covers its strategy.
#[ephyra::test(tests = 20)]
fn doubling_keeps_positive(#[ephyra(gen = positive_bytes())] byte: u8) {
    assert!(u16::from(byte) * 2 > 0);
}
"#;

fn write_properties(root: &Path, low: u8) {
    fs::write(root.join("tests/props.rs"), PROPERTIES.replace("LOW", &format!("{low}u8"))).unwrap();
}

fn ephyra(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let Output { status, stdout, stderr } = Command::new(env!("CARGO_BIN_EXE_ephyra"))
        .args(args)
        // Share the build across runs, but keep the test binaries and dylibs
        // in separate directories on Cargo versions that support this.
        .env("CARGO_TARGET_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/check-workflow"))
        .env("CARGO_BUILD_BUILD_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/check-build"))
        // `cargo test` sets these for this test, and a user's shell does not.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_FALLBACK_LIBRARY_PATH")
        .current_dir(root)
        .output()
        .unwrap();
    let output =
        format!("{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    (status.code(), output)
}

#[test]
fn check_lists_runs_and_fails_generators_and_strategies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    common::write_consumer(root, "check_workflow_consumer");
    write_properties(root, 1);

    let (code, listed) = ephyra(root, &["check", "--list"]);
    assert_eq!(code, Some(2), "{listed}");
    for line in [
        "predicate  positive (",
        "generator  positive_bytes (",
        "generator of u8 for `positive`",
        "property   midpoints_lie_between (",
        "with strategy `ordered_pairs()`",
        "property   doubling_keeps_positive (",
        "with strategy `positive_bytes()` (never discards, so not checked)",
        "needs a generator: even (",
    ] {
        assert!(listed.contains(line), "missing `{line}` in:\n{listed}");
    }
    assert!(!listed.contains("== checking"), "--list builds nothing:\n{listed}");

    let (code, checked) =
        ephyra(root, &["check", "--no-instrument", "--tests", "300", "--", "--", "--nocapture"]);
    assert_eq!(code, Some(2), "checks pass, but `even` needs a generator:\n{checked}");
    assert!(checked.contains("ephyra check: 2 passed, 0 failed"), "{checked}");
    assert!(checked.contains("byte value"), "the metrics are reported:\n{checked}");
    assert!(checked.contains("300 tests passed"), "{checked}");
    let reports = fs::read_to_string(root.join(".ephyra/reports.jsonl")).unwrap();
    assert!(reports.contains("\"positive_bytes\""), "{reports}");

    write_properties(root, 0);
    let (code, failed) =
        ephyra(root, &["check", "positive_bytes", "--no-instrument", "--tests", "300"]);
    assert_eq!(code, Some(1), "{failed}");
    // Zero shows up as a generated value or as a shrink candidate of one.
    assert!(failed.contains("the predicate returned false"), "{failed}");
    assert!(failed.contains("counterexample:"), "{failed}");
    assert!(failed.contains("ephyra check: 0 passed, 1 failed"), "{failed}");

    let (code, unknown) = ephyra(root, &["check", "no_such_generator", "--list"]);
    assert_eq!(code, Some(1), "{unknown}");
}

/// The first crate type does not affect discovery. Calling into `dylib_only`
/// also requires the loader to find that dependency when listing and running checks.
#[test]
fn check_runs_the_checks_of_every_library_kind() {
    let kinds = [
        (
            "cdylib_first",
            "crate-type = [\"cdylib\", \"rlib\"]\n[dependencies.dylib_only]\npath = \"../dylib_only\"",
        ),
        ("dylib_only", "crate-type = [\"dylib\"]"),
        ("staticlib_first", "crate-type = [\"staticlib\", \"lib\"]"),
        ("macros", "proc-macro = true"),
    ];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("Cargo.toml"), "[workspace]\nmembers=[\"crates/*\"]\nresolver=\"3\"\n")
        .unwrap();
    for (name, kind) in kinds {
        let member = root.join("crates").join(name);
        fs::create_dir_all(member.join("src")).unwrap();
        common::write_manifest(&member, name, &format!("[lib]\n{kind}\n"));
        let visibility = if name == "dylib_only" { "pub " } else { "" };
        let predicate = if name == "cdylib_first" { "dylib_only::even(n)" } else { "n % 2 == 0" };
        let source = format!(
            "#[ephyra::generator]\n{visibility}fn even(n: &u32) -> bool {{ {predicate} }}\n\
             #[ephyra::generator(even)]\n{visibility}fn evens() -> impl ephyra::Gen<Value = u32> \
             {{ ephyra::gens::pick_from(vec![0, 2, 4]) }}\n",
        );
        fs::write(member.join("src/lib.rs"), source).unwrap();
    }

    let (code, checked) = ephyra(root, &["check", "--no-instrument", "--tests", "300"]);
    assert_eq!(code, Some(0), "{checked}");
    assert!(checked.contains("ephyra check: 4 passed, 0 failed"), "{checked}");
}
