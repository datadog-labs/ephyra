// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! What `#[ephyra::test(search = ...)]` makes of the value its search
//! returns.
#![cfg(feature = "derive")]

use ephyra::{
    Config,
    loops::{
        Fifo,
        fuzz,
    },
};

fn quiet() -> Config {
    Config::default().seed(1).tests(5).no_regressions()
}

fn corpus() -> Result<u64, String> {
    Err("no corpus".to_string())
}

#[ephyra::test(config = quiet(), search = |run| -> Result<(), String> {
    fuzz(run, &mut Fifo::new(), corpus()?);
    Ok(())
})]
#[should_panic(expected = "the search returned an error: \"no corpus\"")]
fn an_error_fails_the_test(_x: u8) {}

#[cfg(feature = "json")]
#[test]
fn json_records_a_search_error_as_an_abort() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.jsonl");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "an_error_fails_the_test"])
        .env("EPHYRA_REPORT_JSON", &path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(report["status"], "Aborted");
    assert_eq!(report["tests"], 0);
    assert_eq!(report["abort"]["message"], "the search returned an error: \"no corpus\"");
    assert!(report["health"].as_array().unwrap().iter().any(|w| w["kind"] == "search_error"));
}

struct NoDebug;

#[ephyra::test(config = quiet(), search = |_run| Err::<(), _>(NoDebug))]
#[should_panic(expected = "ephyra: ABORTED, search error")]
fn an_error_need_not_be_debug(_x: u8) {}

#[ephyra::test(
    config = quiet(),
    gen = |_: &mut ephyra::Source| -> u8 { panic!("broken generator") },
    search = |run| run.draw().ok_or("no input")
)]
#[should_panic(expected = "ephyra: ABORTED, the generator panicked: broken generator")]
fn a_generator_panic_remains_the_cause_of_the_abort(_x: u8) {}

#[ephyra::test(config = quiet(), search = |run| {
    fuzz(run, &mut Fifo::new(), 5);
    Err::<(), _>("stopped")
})]
#[should_panic(expected = "ephyra: FAILED")]
fn fails_in_both_ways(_x: u8) -> bool {
    false
}

#[test]
fn the_failure_of_the_property_comes_first() {
    let panic = std::panic::catch_unwind(fails_in_both_ways).unwrap_err();
    let report = panic.downcast::<String>().unwrap();
    assert!(report.starts_with("ephyra: FAILED, property returned false"), "{report}");
    assert!(
        report.contains("warning [search_error]: the search returned an error: \"stopped\""),
        "{report}"
    );
}

#[ephyra::test(config = quiet(), search = |run| -> Result<(), NoDebug> {
    fuzz(run, &mut Fifo::new(), 5);
    Ok(())
})]
fn an_ok_passes(_x: u8) {}

#[ephyra::test(config = quiet(), search = |run| {
    fuzz(run, &mut Fifo::new(), 5);
    None::<NoDebug>
})]
fn any_other_value_passes(_x: u8) {}
