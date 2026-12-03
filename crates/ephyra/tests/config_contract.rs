// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! Settings with the same name at different depths resolve independently.
#![cfg(feature = "json")]

use {
    ephyra::{
        Config,
        check,
        gens,
    },
    serde_json::json,
};

#[test]
fn each_setting_uses_the_last_layer_that_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let timeout = gens::option(gens::edges(0u64..=u64::MAX));
    // For the file, None omits the key and Some(None) writes null.
    let layers = (timeout.clone(), gens::option(timeout.clone()), timeout);
    let cases = Config::default().seed(45).tests(128).no_regressions();
    check(&cases, (layers.clone(), layers), |(run, shrink)| {
        let (run_code, run_file, run_var) = run;
        let (shrink_code, shrink_file, shrink_var) = shrink;
        let mut code = Config { timeout_ms: run_code, ..Config::default() };
        code.shrink.timeout_ms = shrink_code;

        let mut file = json!({ "shrink": {} });
        if let Some(value) = run_file {
            file["timeout_ms"] = json!(value);
        }
        if let Some(value) = shrink_file {
            file["shrink"]["timeout_ms"] = json!(value);
        }
        std::fs::write(&path, file.to_string()).unwrap();
        let mut vars = vec![("EPHYRA_CONFIG".to_string(), path.to_str().unwrap().to_string())];
        if let Some(value) = run_var {
            vars.push(("EPHYRA_TIMEOUT_MS".to_string(), value.to_string()));
        }
        if let Some(value) = shrink_var {
            vars.push(("EPHYRA_SHRINK_TIMEOUT_MS".to_string(), value.to_string()));
        }

        let (config, problems) = code.apply_env_vars(vars);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(config.timeout_ms, run_var.or(run_file.unwrap_or(run_code)));
        assert_eq!(config.shrink.timeout_ms, shrink_var.or(shrink_file.unwrap_or(shrink_code)));
    })
    .assert_passed();
}
