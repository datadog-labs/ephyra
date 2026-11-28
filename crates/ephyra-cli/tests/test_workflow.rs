// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! `ephyra test` end to end, on a throwaway consumer package: it runs the
//! project as `cargo test` does.

#[cfg(unix)]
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_ephyra"));
    command
        .arg("test")
        // Shared with the check workflow, so the ephyra library builds once.
        .args(["--target-dir", concat!(env!("CARGO_TARGET_TMPDIR"), "/check-workflow")])
        .env_remove("EPHYRA_REGRESSIONS_DIR")
        .current_dir(dir);
    command
}

/// `ephyra test` in `dir`, with no rustc flags from the machine.
fn without_flags(dir: &Path) -> Command {
    let mut command = ephyra_test(dir);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().ends_with("RUSTFLAGS") || name == "CARGO_BUILD_TARGET" {
            command.env_remove(name);
        }
    }
    command.env("CARGO_HOME", dir.join("home"));
    command
}

fn run(command: &mut Command) -> (Option<i32>, String) {
    let Output { status, stdout, stderr } = command.output().unwrap();
    let output =
        format!("{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    (status.code(), output)
}

#[cfg(unix)]
#[test]
fn saved_failures_stay_where_cargo_test_keeps_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    common::write_consumer(root, "saved_failures_consumer");
    let source = "#[ephyra::test]\nfn never(x: u8) -> bool { x.count_ones() > 8 }\n";
    fs::write(root.join("tests/props.rs"), source).unwrap();

    // As from a workspace root: not the directory `cargo test` runs tests in.
    let here = root.join("tests");
    let (code, output) = run(ephyra_test(&here).args(["--no-instrument", "--test", "props"]));
    assert_eq!(code, Some(101), "{output}");
    assert!(here.join(".ephyra/reports.jsonl").exists(), "{output}");
    assert!(root.join(".ephyra/regressions/never.jsonl").exists(), "{output}");

    let chosen = root.join("chosen");
    let (code, output) = run(ephyra_test(&here)
        .args(["--no-instrument", "--test", "props"])
        .env("EPHYRA_REGRESSIONS_DIR", &chosen));
    assert_eq!(code, Some(101), "{output}");
    assert!(chosen.join("never.jsonl").exists(), "{output}");
}

/// The consumer's build script sees Cargo's effective flags plus instrumentation.
#[test]
fn builds_add_instrumentation_to_the_flags_cargo_uses() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (file, text) in [
        (
            "Cargo.toml",
            "[package]\nname=\"flags_consumer\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[workspace]\n",
        ),
        ("src/lib.rs", ""),
        (
            "build.rs",
            "fn main() {\nprintln!(\"cargo::rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS\");\n\
             let flags = std::env::var(\"CARGO_ENCODED_RUSTFLAGS\").unwrap();\n\
             std::fs::write(\"flags\", flags.replace('\\x1f', \"|\")).unwrap();\n}\n",
        ),
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let config = r#"build.rustflags = ['--cfg', 'words="with instrument-coverage"']"#;
    let target = ["--config", "target.'cfg(all())'.rustflags=[\"--cfg\", \"of_the_target\"]"];
    let built = root.join("built");
    let exported = ("RUSTFLAGS", "--cfg a");
    let encoded = ("CARGO_ENCODED_RUSTFLAGS", "--cfg\x1fwords=\"b c\"");
    fs::create_dir(root.join(".cargo")).unwrap();
    for (config, arguments, variables, flags) in [
        ("", &[][..], &[][..], ""),
        // Each of these replaces what comes before it.
        (config, &["--locked"], &[], "--cfg|words=\"with instrument-coverage\"|"),
        (config, &target, &[], "--cfg|of_the_target|"),
        (config, &target, &[exported], "--cfg|a|"),
        (config, &target, &[exported, encoded], "--cfg|words=\"b c\"|"),
        (
            "build.rustflags = ['-Cinstrument-coverage=off']",
            &["--offline", "--frozen"],
            &[],
            "-Cinstrument-coverage=off|",
        ),
    ] {
        fs::write(root.join(".cargo/config.toml"), config).unwrap();
        let (code, output) = run(without_flags(root)
            .arg("--target-dir")
            .arg(&built)
            .args(arguments)
            .arg("--no-run")
            .env("CARGO_RESOLVER_LOCKFILE_PATH", root.join("locked/Cargo.lock"))
            .envs(variables.iter().copied()));
        assert_eq!(code, Some(0), "{output}");
        assert_eq!(
            fs::read_to_string(root.join("flags")).unwrap(),
            format!("{flags}-C|instrument-coverage"),
            "{output}"
        );
    }
    assert!(built.join("CACHEDIR.TAG").exists(), "cargo did not create the target directory");
    // Cargo runs what a build directory holds, and `.ephyra` can come from elsewhere.
    assert!(!root.join(".ephyra/rustflags/target").exists(), "cargo builds in the artifacts");
}

#[test]
fn an_unavailable_probe_keeps_configured_tests_and_existing_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='gated'\nversion='0.0.0'\nedition='2024'\n[lib]\npath='lib.rs'\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        root.join("lib.rs"),
        "#![allow(unexpected_cfgs)]\n#[cfg(gated)]\n#[test]\nfn gated() { panic!(\"gated test ran\"); }",
    )
    .unwrap();
    let probe = root.join(".ephyra/rustflags");
    fs::create_dir_all(&probe).unwrap();
    fs::write(probe.join("Cargo.toml"), "# belongs to the user").unwrap();

    let (code, output) =
        run(without_flags(root).args(["--lib", "--config", "build.rustflags=['--cfg=gated']"]));
    assert_eq!(code, Some(101), "{output}");
    assert!(output.contains("gated test ran"), "{output}");
    assert!(output.contains("without adding coverage instrumentation"), "{output}");
    assert_eq!(fs::read_to_string(probe.join("Cargo.toml")).unwrap(), "# belongs to the user");
}
