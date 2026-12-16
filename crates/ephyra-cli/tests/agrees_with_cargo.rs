// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! The class property of the `ephyra` command's runs: `ephyra test` and
//! `ephyra check` act on a package as cargo builds and runs it.
//!
//! Its domain is a few knobs with a few values each, so it is enumerated
//! rather than drawn: the cases form a pairwise covering array (every pair of
//! values of two knobs occurs in some case). No value hides another knob's
//! effect, so each bug of the class shows in every case that has the one or two
//! values it needs.

// Not every helper is used here.
#[allow(dead_code)]
mod common;

use std::{
    cmp::Reverse,
    collections::{
        BTreeMap,
        BTreeSet,
    },
    fs,
    path::{
        Path,
        PathBuf,
    },
    process::{
        Command,
        Output,
    },
};

/// The `[lib]` table's kind.
const LIBRARIES: [&str; 5] = [
    "",
    "crate-type = [\"cdylib\", \"rlib\"]",
    "crate-type = [\"staticlib\", \"lib\"]",
    "crate-type = [\"dylib\"]",
    "proc-macro = true",
];

/// Where a package's rustc flags (`--cfg gated`) come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flags {
    None,
    /// `build.rustflags` in `.cargo/config.toml`
    ConfigFile,
    /// `--config build.rustflags=...` on the command line
    ConfigArgument,
    Rustflags,
    EncodedRustflags,
}

const FLAGS: [Flags; 5] = [
    Flags::None,
    Flags::ConfigFile,
    Flags::ConfigArgument,
    Flags::Rustflags,
    Flags::EncodedRustflags,
];

/// Cargo's arguments. Each runs the property `never`.
const CARGO: [&[&str]; 3] = [&[], &["--test", "props"], &["--tests"]];

/// The test harness's arguments. None of them filters out `never`.
const HARNESS: [&[&str]; 5] =
    [&[], &["--nocapture"], &["--test-threads=1"], &["--exact", "never"], &["--skip", "plain"]];

/// Where the command runs: from the package or its `tests/`, with the default
/// artifact directory or `--dir artifacts`.
const PLACES: [(&str, Option<&str>); 4] =
    [("", None), ("tests", None), ("", Some("artifacts")), ("tests", Some("artifacts"))];

/// The number of values of each knob of a [`Case`], in its order.
const KNOBS: [usize; 7] =
    [LIBRARIES.len(), 2, FLAGS.len(), 2, CARGO.len(), HARNESS.len(), PLACES.len()];

/// A package, and how it is run.
#[derive(Debug)]
struct Case {
    library: &'static str,
    broken_generator: bool,
    flags: Flags,
    /// `cargo test` failed `never` before, and saved the input.
    saved_failure: bool,
    cargo: &'static [&'static str],
    harness: &'static [&'static str],
    place: (&'static str, Option<&'static str>),
}

impl Case {
    fn of(row: &[usize]) -> Case {
        Case {
            library: LIBRARIES[row[0]],
            broken_generator: row[1] == 1,
            flags: FLAGS[row[2]],
            saved_failure: row[3] == 1,
            cargo: CARGO[row[4]],
            harness: HARNESS[row[5]],
            place: PLACES[row[6]],
        }
    }

    fn gated(&self) -> bool {
        self.flags != Flags::None
    }

    /// The case's `--config`, if it gives its flags so.
    fn config_arguments(&self) -> Vec<&'static str> {
        match self.flags {
            Flags::ConfigArgument => vec!["--config", "build.rustflags=[\"--cfg\", \"gated\"]"],
            _ => vec![],
        }
    }

    /// `ephyra`'s own options for where it puts its artifacts.
    fn dir_arguments(&self) -> Vec<&'static str> {
        self.place.1.map(|dir| vec!["--dir", dir]).unwrap_or_default()
    }
}

/// Rows in which every pair of values of two knobs occurs at least once. Each
/// row starts from a pair not covered yet, and takes, knob by knob, the value
/// that covers the most pairs not covered yet (the lowest, on a tie).
fn pairwise(sizes: &[usize]) -> Vec<Vec<usize>> {
    let n = sizes.len();
    let mut uncovered = BTreeSet::new();
    for a in 0..n {
        for b in a + 1..n {
            for x in 0..sizes[a] {
                for y in 0..sizes[b] {
                    uncovered.insert((a, x, b, y));
                }
            }
        }
    }
    let mut rows = Vec::new();
    while let Some(&(a, x, b, y)) = uncovered.iter().next() {
        let mut row = vec![None; n];
        row[a] = Some(x);
        row[b] = Some(y);
        for k in 0..n {
            if row[k].is_some() {
                continue;
            }
            let gain = |v: usize| {
                let fixed = row.iter().enumerate().filter_map(|(j, w)| w.map(|w| (j, w)));
                fixed
                    .filter(|&(j, w)| {
                        let pair = if j < k { (j, w, k, v) } else { (k, v, j, w) };
                        uncovered.contains(&pair)
                    })
                    .count()
            };
            row[k] = (0..sizes[k]).max_by_key(|&v| (gain(v), Reverse(v)));
        }
        let row: Vec<usize> = row.into_iter().map(Option::unwrap).collect();
        for a in 0..n {
            for b in a + 1..n {
                uncovered.remove(&(a, row[a], b, row[b]));
            }
        }
        rows.push(row);
    }
    rows
}

#[test]
fn the_cases_cover_every_pair_of_knob_values() {
    let rows = pairwise(&KNOBS);
    for a in 0..KNOBS.len() {
        for b in a + 1..KNOBS.len() {
            for x in 0..KNOBS[a] {
                for y in 0..KNOBS[b] {
                    assert!(rows.iter().any(|r| r[a] == x && r[b] == y), "knobs {a}={x}, {b}={y}");
                }
            }
        }
    }
    // The two largest knobs need 25 cases; the greedy rows stay close.
    assert!(rows.len() <= 35, "{} cases", rows.len());
}

/// A package with a library (a predicate, its generator, a test and a test
/// that only `--cfg gated` builds), a property that never holds, and a build
/// script that writes the rustc flags it was built with to `$FLAGS_OUT`.
fn write_package(root: &Path, library: &str, broken_generator: bool) {
    common::write_manifest(root, "agrees", &format!("[lib]\n{library}\n[workspace]\n"));
    let last = if broken_generator { 200 } else { 9 };
    for (file, text) in [
        (
            "src/lib.rs",
            format!(
                "#![allow(unexpected_cfgs, dead_code)]\n\
                 #[ephyra::generator]\nfn small(n: &u8) -> bool {{ *n < 10 }}\n\
                 #[ephyra::generator(small)]\n\
                 fn smalls() -> impl ephyra::Gen<Value = u8> {{ ephyra::gens::int(0u8..={last}) }}\n\
                 #[cfg(test)]\nmod tests {{\n    #[test]\n    fn plain() {{}}\n    \
                 #[cfg(gated)]\n    #[test]\n    fn gated() {{ panic!(\"gated test ran\") }}\n}}\n"
            ),
        ),
        (
            "tests/props.rs",
            "#[ephyra::test]\nfn never(x: u8) -> bool { x.count_ones() > 8 }\n".to_string(),
        ),
        (
            "build.rs",
            "fn main() {\n    println!(\"cargo::rerun-if-env-changed=FLAGS_OUT\");\n    \
             if let Ok(out) = std::env::var(\"FLAGS_OUT\") {\n        \
             let flags = std::env::var(\"CARGO_ENCODED_RUSTFLAGS\").unwrap_or_default();\n        \
             std::fs::write(out, flags).unwrap();\n    }\n}\n"
                .to_string(),
        ),
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    // The workspace's lockfile, so that a package resolves nothing from the network.
    fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"), root.join("Cargo.lock"))
        .unwrap();
}

/// The builds share a target directory per set of rustc flags, so that ephyra
/// and its dependencies build once for each.
fn target(gated: bool, instrumented: bool) -> PathBuf {
    let name = format!(
        "{}-{}",
        if gated { "gated" } else { "plain" },
        if instrumented { "instrumented" } else { "uninstrumented" }
    );
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("agrees").join(name)
}

/// `command` in `cwd`, with only the case's flags: none from the machine.
fn prepare(command: &mut Command, cwd: &Path, flags: Flags, target: &Path) {
    command.current_dir(cwd);
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.ends_with("RUSTFLAGS")
            || name.starts_with("EPHYRA_")
            || name == "CARGO_BUILD_TARGET"
            // `cargo test` sets these for this test, and a user's shell does not.
            || name == "LD_LIBRARY_PATH"
            || name == "DYLD_FALLBACK_LIBRARY_PATH"
        {
            command.env_remove(&*name);
        }
    }
    command.env("CARGO_TARGET_DIR", target).env("CARGO_BUILD_BUILD_DIR", target.join("build"));
    match flags {
        Flags::Rustflags => {
            command.env("RUSTFLAGS", "--cfg gated");
        },
        Flags::EncodedRustflags => {
            command.env("CARGO_ENCODED_RUSTFLAGS", "--cfg\x1fgated");
        },
        _ => {},
    }
}

/// What a run of tests did, as the test harness printed it: the exit code,
/// the tests it started, and each binary's result line (without its time).
#[derive(Debug, PartialEq, Eq)]
struct Ran {
    code: Option<i32>,
    started: Vec<String>,
    results: Vec<String>,
}

fn ran(output: &Output) -> (Ran, String) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    let mut started = Vec::new();
    let mut results = Vec::new();
    for line in stdout.lines() {
        if let Some(result) = line.strip_prefix("test result: ") {
            results.push(result.split("; finished in").next().unwrap_or(result).to_string());
        } else if let Some((name, _)) =
            line.strip_prefix("test ").and_then(|l| l.split_once(" ... "))
        {
            started.push(name.to_string());
        }
    }
    started.sort();
    (Ran { code: output.status.code(), started, results }, text)
}

/// The rustc flags a build passed to the build script, one per element.
fn read_flags(path: &Path) -> Vec<String> {
    let flags = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    flags.split('\x1f').filter(|f| !f.is_empty()).map(String::from).collect()
}

/// A package of each kind, built once and run in all of its cases.
struct Package {
    _dir: tempfile::TempDir,
    root: PathBuf,
    /// What `cargo test` saved when `never` failed, once it has.
    saved: Option<String>,
}

impl Package {
    fn new(library: &str, broken_generator: bool) -> Package {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write_package(&root, library, broken_generator);
        Package { _dir: dir, root, saved: None }
    }

    /// The failure a user's earlier `cargo test` would have saved.
    fn saved_failure(&mut self) -> String {
        if self.saved.is_none() {
            let mut cargo = Command::new(env!("CARGO"));
            cargo.args(["test", "--test", "props"]);
            prepare(&mut cargo, &self.root, Flags::None, &target(false, false));
            let (saved, output) = ran(&cargo.output().unwrap());
            assert_eq!(saved.code, Some(101), "the first run fails\n{output}");
            let file = self.root.join(".ephyra/regressions/never.jsonl");
            self.saved = Some(fs::read_to_string(&file).expect(&output));
        }
        self.saved.clone().unwrap()
    }

    /// Set the package up as `case` has it: its config file and saved failure.
    fn arrange(&mut self, case: &Case) {
        // The saved failure first: its run is with no configured flags.
        let config = self.root.join(".cargo/config.toml");
        let _ = fs::remove_file(&config);
        let saved = self.root.join(".ephyra/regressions/never.jsonl");
        if case.saved_failure {
            let failure = self.saved_failure();
            fs::write(&saved, failure).unwrap();
        } else {
            let _ = fs::remove_file(&saved);
        }
        if case.flags == Flags::ConfigFile {
            fs::create_dir_all(config.parent().unwrap()).unwrap();
            fs::write(&config, "build.rustflags = [\"--cfg\", \"gated\"]\n").unwrap();
        }
    }
}

/// Whatever the package's kind of library, where its rustc flags come from,
/// whether a failure was saved, the cargo and harness arguments, and where
/// the command runs:
///
/// - `ephyra test` starts the tests `cargo test` starts, each test binary
///   ends as it does under `cargo test`, and so does the run;
/// - it builds with the rustc flags cargo would, and `-C instrument-coverage`;
/// - `ephyra check` checks the library's generator: it passes a sound one and
///   fails a broken one.
#[test]
fn ephyra_test_and_check_act_as_cargo_builds_and_runs() {
    let mut cases: Vec<Case> = pairwise(&KNOBS).iter().map(|row| Case::of(row)).collect();
    // A package's cases one after the other, and its builds once for each target.
    cases.sort_by_key(|case| (case.library, case.broken_generator, case.gated()));
    let mut packages: BTreeMap<(&str, bool), Package> = BTreeMap::new();
    for (number, case) in cases.iter().enumerate() {
        let package = packages
            .entry((case.library, case.broken_generator))
            .or_insert_with(|| Package::new(case.library, case.broken_generator));
        package.arrange(case);
        let root = package.root.clone();
        let cwd = root.join(case.place.0);
        let context = format!("case {number}: {case:?}");
        let flags_out = |tool: &str| root.join(format!("flags-{tool}-{number}"));
        let cargo_arguments = [case.cargo, case.config_arguments().as_slice()].concat();

        // With no new inputs, only a saved failure fails `never`.
        let mut cargo = Command::new(env!("CARGO"));
        cargo.arg("test").args(&cargo_arguments).arg("--").args(case.harness);
        prepare(&mut cargo, &cwd, case.flags, &target(case.gated(), false));
        cargo.env("EPHYRA_TESTS", "0").env("FLAGS_OUT", flags_out("cargo"));
        let (expected, cargo_output) = ran(&cargo.output().unwrap());

        let mut ephyra = common::ephyra();
        ephyra.arg("test").args(case.dir_arguments());
        ephyra.args(&cargo_arguments).arg("--").args(case.harness);
        prepare(&mut ephyra, &cwd, case.flags, &target(case.gated(), true));
        ephyra.env("EPHYRA_TESTS", "0").env("FLAGS_OUT", flags_out("ephyra"));
        let (got, ephyra_output) = ran(&ephyra.output().unwrap());
        assert_eq!(
            got, expected,
            "{context}: `ephyra test` ran\n{ephyra_output}\n`cargo test` ran\n{cargo_output}"
        );

        let built = read_flags(&flags_out("cargo"));
        assert_eq!(built.contains(&"gated".to_string()), case.gated(), "{context}\n{cargo_output}");
        let mut instrumented = built;
        instrumented.extend(["-C", "instrument-coverage"].map(String::from));
        assert_eq!(
            read_flags(&flags_out("ephyra")),
            instrumented,
            "{context}: `ephyra test` built with other flags than cargo's\n{ephyra_output}"
        );

        let mut check = common::ephyra();
        check.arg("check").args(case.dir_arguments());
        check.args(["--no-instrument", "--tests", "300", "--"]).args(case.config_arguments());
        if case.harness == ["--nocapture"] {
            check.args(["--", "--nocapture"]);
        }
        prepare(&mut check, &cwd, case.flags, &target(case.gated(), false));
        let output = check.output().unwrap();
        let (_, check_output) = ran(&output);
        let (code, summary) = if case.broken_generator {
            (1, "ephyra check: 0 passed, 1 failed")
        } else {
            (0, "ephyra check: 1 passed, 0 failed")
        };
        assert!(
            output.status.code() == Some(code) && check_output.contains(summary),
            "{context}: `ephyra check` should end with {code} and `{summary}`\n{check_output}"
        );
    }
}
