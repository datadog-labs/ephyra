// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! A custom search error fails the test while preserving an earlier failure.
#![cfg(feature = "derive")]

use std::cell::{
    Cell,
    RefCell,
};

use ephyra::{
    Config,
    TestResult,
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

thread_local! {
    static INPUT: RefCell<TestResult> = const { RefCell::new(TestResult::Pass) };
    static SEARCH: Cell<Result<(), &'static str>> = const { Cell::new(Ok(())) };
}

#[ephyra::test(config = quiet(), search = |run| {
    let input = run.draw().unwrap();
    run.test(&input);
    SEARCH.get()
})]
#[ignore = "called with each pair of outcomes by the verdict test"]
fn one_input(_x: u8) -> TestResult {
    INPUT.with_borrow(Clone::clone)
}

#[test]
fn the_verdict_accounts_for_both_the_input_and_the_search() {
    for (input, failure) in [
        (TestResult::Pass, None),
        (TestResult::fail("broken"), Some("ephyra: FAILED, property failed: broken")),
        (TestResult::discard("skip"), Some("ephyra: GAVE UP")),
    ] {
        INPUT.set(input);
        for search in [Ok(()), Err("stopped")] {
            SEARCH.set(search);
            let result = std::panic::catch_unwind(one_input);
            let expected = failure.or(search.is_err().then_some("ephyra: ABORTED, search error"));
            if let Some(expected) = expected {
                let report = result.expect_err(expected).downcast::<String>().unwrap();
                assert!(report.starts_with(expected), "{report}");
                assert_eq!(report.contains("warning [search_error]"), search.is_err(), "{report}");
            } else {
                result.unwrap();
            }
        }
    }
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
