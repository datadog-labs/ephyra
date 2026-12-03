// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! One property: **each setting uses the last layer that names it.**
//!
//! A run's settings come in layers: the `Config` written in code, then the file named by
//! `EPHYRA_CONFIG`, then the individual `EPHYRA_*` variables. For every setting, at any
//! depth, the run must use the value of the last layer that names it, and the code's value
//! when none does. A file names a setting by having its key, `null` included (it clears an
//! optional setting); it leaves every setting it does not name alone (#45). A variable that
//! sets several settings (`EPHYRA_REGRESSIONS`) names each of them.
//!
//! The `#[ephyra::test]` attributes are a layer over `config = ...`, applied in the order
//! written whatever the position of `config` (#55); `moving_config_preserves_the_expansion`
//! in `ephyra-macros` checks that layer, over every order of the arguments.
//!
//! See CONTRIBUTING.md, "Bugs: a property for the class, and a regression entry".
#![cfg(feature = "json")]

use std::collections::BTreeMap;

use {
    ephyra::{
        Config,
        Source,
        check,
    },
    serde_json::{
        Value,
        json,
    },
};

/// The kinds of value a setting holds.
#[derive(Clone, Copy, Debug)]
enum Kind {
    /// A count, at least 1 (some settings raise 0 to 1).
    Count,
    /// `None` or a count.
    MaybeCount,
    Ratio,
    Flag,
    Text,
    MaybeText,
    /// `None` or a replay point, `seed:iteration` in a variable.
    MaybePoint,
}

use Kind::*;

/// Every setting the file can name, by its path in the JSON form of `Config`, its kind,
/// and the variable that sets it, if any. `coverage.targets` (a list) is left out.
const SETTINGS: &[(&str, Kind, Option<&str>)] = &[
    ("tests", Count, Some("EPHYRA_TESTS")),
    ("budget_ms", MaybeCount, Some("EPHYRA_BUDGET_MS")),
    ("seed", MaybeCount, Some("EPHYRA_SEED")),
    ("max_size", Count, Some("EPHYRA_MAX_SIZE")),
    ("max_discard_ratio", Ratio, Some("EPHYRA_MAX_DISCARD_RATIO")),
    ("timeout_ms", MaybeCount, Some("EPHYRA_TIMEOUT_MS")),
    ("filter_max_attempts", Count, Some("EPHYRA_FILTER_MAX_ATTEMPTS")),
    ("name", MaybeText, Some("EPHYRA_NAME")),
    ("replay", MaybePoint, Some("EPHYRA_REPLAY")),
    ("failures", Count, Some("EPHYRA_FAILURES")),
    ("shrink.enabled", Flag, Some("EPHYRA_SHRINK")),
    ("shrink.max_steps", Count, Some("EPHYRA_SHRINK_MAX_STEPS")),
    ("shrink.timeout_ms", MaybeCount, Some("EPHYRA_SHRINK_TIMEOUT_MS")),
    ("target.tests", Count, Some("EPHYRA_TARGET_TESTS")),
    ("target.pool_size", Count, Some("EPHYRA_TARGET_POOL_SIZE")),
    ("target.energy", Count, None),
    ("target.explore", Ratio, None),
    ("coverage.enabled", Flag, Some("EPHYRA_COVERAGE")),
    ("coverage.filter", Text, Some("EPHYRA_COVERAGE_FILTER")),
    ("coverage.guided", Flag, Some("EPHYRA_COVERAGE_GUIDED")),
    ("coverage.profraw_dir", MaybeText, Some("EPHYRA_PROFRAW_DIR")),
    ("coverage.min_cover", Ratio, Some("EPHYRA_MIN_COVER")),
    ("coverage.targets_file", MaybeText, Some("EPHYRA_COVERAGE_TARGETS")),
    ("coverage.html", MaybeText, Some("EPHYRA_COVERAGE_HTML")),
    ("locate.enabled", Flag, Some("EPHYRA_LOCATE")),
    ("locate.neighbourhood", Count, Some("EPHYRA_LOCATE_NEIGHBOURHOOD")),
    ("locate.top", Count, Some("EPHYRA_LOCATE_TOP")),
    ("regressions.dir", Text, Some("EPHYRA_REGRESSIONS_DIR")),
    ("regressions.save", Flag, Some("EPHYRA_REGRESSIONS")),
    ("regressions.replay", Flag, Some("EPHYRA_REGRESSIONS")),
    ("report.truncate_debug_at", Count, Some("EPHYRA_TRUNCATE_DEBUG_AT")),
    ("report.json_path", MaybeText, Some("EPHYRA_REPORT_JSON")),
    ("report.samples", Count, Some("EPHYRA_SAMPLES")),
    ("report.observations", MaybeText, Some("EPHYRA_OBSERVATIONS")),
];

/// A value of `kind`, as JSON; `null` for an optional setting that is not `present`.
fn value(g: &mut Source, kind: Kind, present: bool) -> Value {
    let text = |g: &mut Source| ["a", "b2", "dir/x", "ω"][g.int(0usize..4)].to_string();
    match kind {
        Count => json!(g.int(1u64..=1000)),
        Ratio => json!([0.0, 0.25, 1.5, 10.0][g.int(0usize..4)]),
        Flag => json!(g.bool()),
        Text => json!(text(g)),
        _ if !present => Value::Null,
        MaybeCount => json!(g.int(0u64..=u64::MAX)),
        MaybeText => json!(text(g)),
        MaybePoint => json!({ "seed": g.int(0u64..=u64::MAX), "iteration": g.int(0u64..=99) }),
    }
}

/// The variable's text for a value of `kind` (never `null`: a variable cannot clear).
fn as_variable(kind: Kind, value: &Value) -> String {
    match (kind, value) {
        (MaybePoint, v) => format!("{}:{}", v["seed"], v["iteration"]),
        (_, Value::String(s)) => s.clone(),
        (_, v) => v.to_string(),
    }
}

fn get<'a>(config: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(config, |v, key| &v[key])
}

fn set(config: &mut Value, path: &str, value: Value) {
    let mut v = config;
    for key in path.split('.') {
        v = &mut v[key];
    }
    *v = value;
}

/// One case: the code's value of every setting, the file's (absent, or a value that may be
/// `null`), and the variables set.
#[derive(Clone, Debug)]
struct Layers {
    code: Vec<Value>,
    file: Vec<Option<Value>>,
    vars: BTreeMap<&'static str, Value>,
}

fn layers(g: &mut Source) -> Layers {
    let mut vars = BTreeMap::new();
    for &(_, kind, var) in SETTINGS {
        if let Some(var) = var
            && !vars.contains_key(var)
            && g.int(0u8..3) == 0
        {
            vars.insert(var, value(g, kind, true));
        }
    }
    let mut code = Vec::new();
    let mut file = Vec::new();
    for &(_, kind, _) in SETTINGS {
        let present = g.bool();
        code.push(value(g, kind, present));
        let named = g.int(0u8..3) == 0;
        let present = g.int(0u8..4) > 0;
        file.push(named.then(|| value(g, kind, present)));
    }
    Layers { code, file, vars }
}

#[test]
fn each_setting_uses_the_last_layer_that_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let cases = Config::default().seed(45).tests(256).no_regressions();
    check(&cases, layers, |layers| -> Result<(), String> {
        // The code's layer, written through the JSON form so that every setting is reached;
        // the file's layer names only what the case says, with groups for nested settings.
        let mut code = serde_json::to_value(Config::default()).unwrap();
        let mut file = json!({});
        for (i, &(name, _, _)) in SETTINGS.iter().enumerate() {
            set(&mut code, name, layers.code[i].clone());
            if let Some(v) = &layers.file[i] {
                set(&mut file, name, v.clone());
            }
        }
        let code: Config = serde_json::from_value(code).map_err(|e| e.to_string())?;
        std::fs::write(&path, file.to_string()).unwrap();
        let mut vars = vec![("EPHYRA_CONFIG".to_string(), path.to_str().unwrap().to_string())];
        for (var, v) in &layers.vars {
            let kind = SETTINGS.iter().find(|s| s.2 == Some(var)).unwrap().1;
            vars.push((var.to_string(), as_variable(kind, v)));
        }

        let (config, problems) = code.apply_env_vars(vars);
        if !problems.is_empty() {
            return Err(format!("problems: {problems:?}"));
        }
        let config = serde_json::to_value(&config).unwrap();
        for (i, &(name, _, var)) in SETTINGS.iter().enumerate() {
            let expected = var
                .and_then(|var| layers.vars.get(var))
                .or(layers.file[i].as_ref())
                .unwrap_or(&layers.code[i]);
            let got = get(&config, name);
            if got != expected {
                return Err(format!(
                    "{name} is {got}, the last layer that names it says {expected}"
                ));
            }
        }
        Ok(())
    })
    .assert_passed();
}
