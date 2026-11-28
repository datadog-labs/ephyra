// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! End-to-end tests for `ephyra test` in a temporary package.
#![cfg(unix)]

mod common;

use std::{
    fs,
    path::Path,
    process::{
        Command,
        Output,
    },
};

/// `ephyra test` in `dir`, with options and cargo arguments to add.
fn ephyra_test(dir: &Path) -> Command {
    let mut command = common::ephyra();
    command
        .arg("test")
        // Shared with the check workflow, so the ephyra library builds once.
        .args(["--target-dir", concat!(env!("CARGO_TARGET_TMPDIR"), "/check-workflow")])
        .current_dir(dir);
    command
}

fn run(command: &mut Command) -> (Option<i32>, String) {
    let Output { status, stdout, stderr } = command.output().unwrap();
    let output =
        format!("{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    (status.code(), output)
}

#[test]
fn saved_failures_stay_where_cargo_test_keeps_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    common::write_consumer(root, "saved_failures_consumer");
    let source = "#[ephyra::test]\nfn never(x: u8) -> bool { x.count_ones() > 8 }\n";
    fs::write(root.join("tests/props.rs"), source).unwrap();

    // Cargo runs the property from the package root even when invoked from tests/.
    let here = root.join("tests");
    let args = ["--no-instrument", "--test", "props"];
    let (code, output) = run(ephyra_test(&here).args(args));
    assert_eq!(code, Some(101), "{output}");
    assert!(here.join(".ephyra/reports.jsonl").exists(), "{output}");
    assert!(root.join(".ephyra/regressions/never.jsonl").exists(), "{output}");

    // With no new inputs, only replay can fail the property.
    let (code, output) =
        run(ephyra_test(&here).args(["--dir", "artifacts"]).args(args).env("EPHYRA_TESTS", "0"));
    assert_eq!(code, Some(101), "{output}");
    assert!(output.contains("1 stored input(s) replayed"), "{output}");

    let chosen = root.join("chosen");
    let (code, output) = run(ephyra_test(&here).args(args).env("EPHYRA_REGRESSIONS_DIR", &chosen));
    assert_eq!(code, Some(101), "{output}");
    assert!(chosen.join("never.jsonl").exists(), "{output}");
}
