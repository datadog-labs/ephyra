// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! Run the ignored tests in child processes to check what the Rust test
//! harness shows on stdout and stderr.
#![cfg(feature = "derive")]

use std::process::Command;

use ephyra::{
    Config,
    cover,
};

#[ephyra::test(tests = 50, config = Config::default().no_regressions())]
#[ignore = "run in a child process"]
fn quiet(x: u8) {
    let _ = x;
}

#[ephyra::test(tests = 50, config = Config::default().no_regressions())]
#[ignore = "run in a child process"]
fn uncovered(x: u8) {
    cover(u16::from(x) > 255, "two bytes");
}

#[cfg(feature = "json")]
#[test]
#[ignore = "run in a child process"]
fn remembered() {
    let dir = tempfile::tempdir().unwrap();
    let entry = ephyra::regressions::Entry {
        name: "remembered".into(),
        seed: 1,
        iteration: 0,
        mutations: Vec::new(),
        debug: "1".into(),
        shrunk: None,
        created: 0,
    };
    ephyra::regressions::save(dir.path(), &entry).unwrap();
    let config = Config::default().tests(50).regressions_dir(dir.path());
    ephyra::check(&config, ephyra::gens::constant(2u8), |_| true).assert_passed();
}

/// Standard output and standard error of the test `name`, which must pass.
fn run(name: &str, flags: &[&str], env: &[(&str, &str)]) -> (String, String) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    for (key, _) in std::env::vars() {
        if key.starts_with("EPHYRA_") || key.starts_with("RUST_TEST_") {
            command.env_remove(key);
        }
    }
    let output = command
        .args([name, "--exact", "--ignored"])
        .args(flags)
        // An instrumented build has warnings of its own.
        .env("EPHYRA_COVERAGE", "0")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let [stdout, stderr] =
        [output.stdout, output.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
    (stdout, stderr)
}

#[test]
fn passing_output_follows_harness_flags() {
    // Exercise every capture mode with and without a property warning.
    for name in ["quiet", "uncovered"] {
        for flags in [&[][..], &["--nocapture"], &["--show-output"]] {
            let (stdout, stderr) = run(name, flags, &[]);
            if flags.is_empty() {
                assert!(!stdout.contains("ephyra:"), "{stdout}");
            } else {
                assert!(stdout.contains("ephyra: ok, 50 tests passed"), "{stdout}");
                assert_eq!(stdout.contains("warning [cover]"), name == "uncovered", "{stdout}");
            }
            if name == "uncovered" {
                assert!(stderr.contains("warning [cover]"), "{stderr}");
            } else {
                assert!(!stderr.contains("ephyra:"), "{stderr}");
            }
        }
    }
}

#[test]
fn warnings_about_what_was_asked_are_not_captured() {
    let env = [("EPHYRA_TESTS", "1_000_000"), ("EPHYRA_SEEDS", "3"), ("EPHYRA_REPLAY", "1:2")];
    let (stdout, stderr) = run("uncovered", &[], &env);
    assert!(!stdout.contains("ephyra:"), "{stdout}");
    for line in [
        "\nephyra: `uncovered` passed, with warnings",
        "  replay point 1:2 did not fail",
        "  warning [config_env]: EPHYRA_SEEDS is not a ephyra setting",
        "  warning [config_env]: EPHYRA_TESTS=1_000_000: expected an integer, ignored",
        "  warning [cover]: cover `two bytes` was met by 0.0% of passing tests",
    ] {
        assert!(stderr.contains(line), "missing `{line}` in:\n{stderr}");
    }
}

#[cfg(feature = "json")]
#[test]
fn a_stale_regression_is_not_captured() {
    let (stdout, stderr) = run("remembered", &["--show-output"], &[]);
    assert!(!stdout.contains("ephyra:"), "{stdout}");
    assert!(stderr.contains("ephyra: `remembered` passed, with warnings"), "{stderr}");
    assert!(stderr.contains("no longer matches the generator"), "{stderr}");
    assert!(!stderr.contains("low_distinct_inputs"), "{stderr}");
}
