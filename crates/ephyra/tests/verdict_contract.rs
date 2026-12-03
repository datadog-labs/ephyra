// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! One property: **a run's verdict matches what its inputs did.**
//!
//! The property under test is a script: each input value has an outcome (pass, fail,
//! discard, panic), returned in one of the shapes a property may return (`bool`, `()`,
//! `TestResult`, `Result<(), E>`, `Result<bool, E>`, `Result<TestResult, E>`,
//! `Result<Result<bool, E>, E>`). The run's settings are drawn too: the number of tests,
//! the discard ratio, `failures(n)`, a zero time budget, whether the property calls
//! `target` and how long the targeted phase runs, and a generator whose `filter` can give
//! up before a `map` that relies on it.
//! So is what drives the run: `check`, one of the shipped loops (`fuzz`, `target`,
//! `perf_fuzz`, with the number of tests as their fuel), or a custom search as
//! `#[ephyra::test(search = ...)]` runs it, which may return an error. And so is the
//! clock: inputs slower than a timeout or a budget, or, in instrumented builds, a run that
//! waits for another to release coverage. Whatever ends the run, the verdict must agree
//! with what the property was seen to do:
//!
//! 1. the run ends;
//! 2. it fails if and only if some input it tested failed (a false return, a failing
//!    `TestResult`, an `Err`, or a panic, at any depth of `Result`);
//! 3. it passes only on evidence: at least one passing input (unless `tests(0)`), no more
//!    discards than `max_discard_ratio * tests` (a loop's fuel replaces that limit), and
//!    no error from its search;
//! 4. it is `Aborted` only when its search returned an error and no input failed: a panic
//!    in code after a `filter` that gave up is a discard;
//! 5. it keeps its time limits, counted from when it starts testing: after an input
//!    slower than the timeout or the budget it tests no other, and one the timeout
//!    stopped says `TimedOut`; time spent waiting for another run's coverage does not
//!    count.
//!
//! It cannot be written as a `check` over `check`: a `check` inside a property deadlocks on
//! instrumented builds (#61). The cases come from a seeded `Source` instead, and a failing
//! case prints everything needed to rerun it.
//!
//! See CONTRIBUTING.md, "Bugs: a property for the class, and a regression entry".
use std::{
    cell::RefCell,
    sync::mpsc,
    time::Duration,
};

use ephyra::{
    BoxGen,
    Config,
    GenExt,
    Report,
    Run,
    Source,
    Status,
    TestResult,
    Testable,
    check,
    gens,
    loops,
};

mod common;

/// Input values are `0..VALUES`; each has its own outcome.
const VALUES: u32 = 16;
/// Cases tried.
const CASES: usize = 1000;
/// A run that has not ended by then is taken not to end.
const DEADLINE: Duration = Duration::from_secs(30);
/// The time limit of a case with slow inputs, and how long each of its inputs takes.
const LIMIT: Duration = Duration::from_millis(5);
const SLOW: Duration = Duration::from_millis(20);
/// The budget and timeout of a run that waits for coverage, and how long it waits: long
/// enough for its few fast inputs, too short once the wait is counted.
const WAITING_LIMIT: Duration = Duration::from_millis(300);
const WAIT: Duration = Duration::from_millis(600);

/// What drives the run.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Driver {
    Check,
    Fuzz,
    Target,
    PerfFuzz,
    /// `#[ephyra::test(search = ...)]` over `loops::fuzz`, the search returning an error
    /// when `true`.
    Search(bool),
}

/// What the clock does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Clock {
    /// Nothing particular.
    Plain,
    /// Every input takes `SLOW`, the timeout is `LIMIT`.
    SlowTimeout,
    /// Every input takes `SLOW`, the budget is `LIMIT`.
    SlowBudget,
    /// The run waits `WAIT` for another run's coverage, with a budget and a timeout of
    /// `WAITING_LIMIT` (instrumented builds; elsewhere there is nothing to wait for).
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Pass,
    Fail,
    Discard,
    Panic,
}

/// The return shapes, by the outcomes each can express (a shape that cannot discard
/// passes instead).
const SHAPES: &[&str] = &[
    "bool",
    "()",
    "TestResult",
    "Result<(), String>",
    "Result<bool, String>",
    "Result<TestResult, String>",
    "Result<Result<bool, String>, String>",
];

/// What an outcome means in a shape.
fn effective(shape: usize, outcome: Outcome) -> Outcome {
    let can_discard = matches!(SHAPES[shape], "TestResult" | "Result<TestResult, String>");
    if outcome == Outcome::Discard && !can_discard { Outcome::Pass } else { outcome }
}

#[derive(Clone, Debug)]
struct Case {
    seed: u64,
    shape: usize,
    outcomes: Vec<Outcome>,
    tests: u64,
    ratio: f64,
    failures: usize,
    zero_budget: bool,
    target: bool,
    driver: Driver,
    clock: Clock,
    /// `Some(n)`: the targeted phase's own count (`target.tests`). Small counts end the
    /// phase on its count, often right after a discard, where the loop's check before each
    /// input does not see it; `None` keeps the default.
    target_tests: Option<u64>,
    /// `Some(allowed)`: the generator filters to the allowed values, then a `map` asserts
    /// the filter held (it panics on the value a filter that gave up returns).
    filtered: Option<Vec<bool>>,
}

fn draw_case(g: &mut Source) -> Case {
    let outcome = |g: &mut Source| {
        match g.int(0u8..10) {
            0..=4 => Outcome::Pass,
            5..=6 => Outcome::Discard,
            7..=8 => Outcome::Fail,
            _ => Outcome::Panic,
        }
    };
    // Three kinds of table, each common: one outcome throughout (where runs end oddly),
    // passes and discards only (runs that get as far as the targeted phase), and any mix.
    let outcomes: Vec<Outcome> = match g.int(0u8..3) {
        0 => vec![outcome(g); VALUES as usize],
        1 => (0..VALUES).map(|_| if g.bool() { Outcome::Pass } else { Outcome::Discard }).collect(),
        _ => (0..VALUES).map(|_| outcome(g)).collect(),
    };
    let allowed_share = g.int(0u8..=3);
    let mut case = Case {
        seed: g.int(0u64..=u64::MAX),
        shape: g.int(0..SHAPES.len()),
        outcomes,
        tests: [0, 1, 2, 5, 10, 40][g.int(0usize..6)],
        ratio: [0.0, 0.5, 1.0, 2.0, 10.0][g.int(0usize..5)],
        failures: g.int(1usize..=3),
        zero_budget: g.int(0u8..4) == 0,
        target: g.bool(),
        driver: match g.int(0u8..6) {
            0 | 1 => Driver::Check,
            2 => Driver::Fuzz,
            3 => Driver::Target,
            4 => Driver::PerfFuzz,
            _ => Driver::Search(g.bool()),
        },
        clock: match g.int(0u8..40) {
            0..=2 => Clock::SlowTimeout,
            3..=5 => Clock::SlowBudget,
            6 if cfg!(ephyra_instrumented) => Clock::Waiting,
            _ => Clock::Plain,
        },
        target_tests: [Some(1), Some(2), Some(5), None][g.int(0usize..4)],
        filtered: g.bool().then(|| (0..VALUES).map(|_| g.int(0u8..3) < allowed_share).collect()),
    };
    if case.clock != Clock::Plain {
        // The time limits are the clock's. Slow inputs pass or discard, so that no shrinking
        // (which no limit stops) runs them again, and do not steer a targeted phase (which
        // has a budget of its own).
        case.zero_budget = false;
        case.filtered = None;
        case.tests = case.tests.min(10);
    }
    if matches!(case.clock, Clock::SlowTimeout | Clock::SlowBudget) {
        case.target = false;
        for o in &mut case.outcomes {
            if matches!(o, Outcome::Fail | Outcome::Panic) {
                *o = Outcome::Pass;
            }
        }
    }
    case
}

/// The case's configuration.
fn config(case: &Case) -> Config {
    let mut config = Config::default()
        .seed(case.seed)
        .tests(case.tests)
        .max_discard_ratio(case.ratio)
        .failures(case.failures)
        .no_regressions();
    if case.zero_budget {
        config = config.budget(Duration::ZERO);
    }
    if let Some(n) = case.target_tests {
        config.target.tests = n;
    }
    match case.clock {
        Clock::Plain => config,
        Clock::SlowTimeout => config.timeout(LIMIT),
        Clock::SlowBudget => config.budget(LIMIT),
        Clock::Waiting => config.budget(WAITING_LIMIT).timeout(WAITING_LIMIT),
    }
}

/// Drive `property` over `generator` the case's way.
fn drive<R: Testable>(
    case: &Case,
    config: &Config,
    generator: BoxGen<u32>,
    property: impl FnMut(u32) -> R,
) -> Report {
    let fuel = case.tests;
    match case.driver {
        Driver::Check => check(config, generator, property),
        Driver::Search(fails) => {
            ephyra::__search::drive(config, generator, property, |run| {
                loops::fuzz(run, &mut loops::Fifo::new(), fuel);
                fails.then(|| "the search returned an error: no corpus".to_string())
            })
        },
        driver => {
            let mut run = Run::new(config, generator, property);
            if !run.remembered() {
                let pool = &mut loops::Fifo::new();
                match driver {
                    Driver::Fuzz => loops::fuzz(&mut run, pool, fuel),
                    Driver::Target => loops::target(&mut run, pool, fuel),
                    _ => loops::perf_fuzz(&mut run, pool, fuel),
                }
            }
            run.finish()
        },
    }
}

/// Run the case's property under its settings. Returns the report and the effective
/// outcome of every input the property was called on.
fn run(case: &Case) -> (Report, Vec<Outcome>) {
    let config = config(case);
    let seen = RefCell::new(Vec::new());
    let outcome_of = |x: u32| {
        let o = case.outcomes[x as usize];
        seen.borrow_mut().push(effective(case.shape, o));
        if matches!(case.clock, Clock::SlowTimeout | Clock::SlowBudget) {
            std::thread::sleep(SLOW);
        }
        if case.target {
            ephyra::target(f64::from(x));
        }
        o
    };
    let generator = match &case.filtered {
        None => gens::int(0..VALUES).boxed(),
        Some(allowed) => {
            let (a, b) = (allowed.clone(), allowed.clone());
            gens::int(0..VALUES)
                .filter("allowed", move |x| a[*x as usize])
                .map(move |x| {
                    assert!(b[x as usize], "the filter held");
                    x
                })
                .boxed()
        },
    };
    let report = match SHAPES[case.shape] {
        "bool" => {
            drive(case, &config, generator, |x| {
                match outcome_of(x) {
                    Outcome::Fail => false,
                    Outcome::Panic => panic!("boom"),
                    _ => true,
                }
            })
        },
        "()" => {
            drive(case, &config, generator, |x| {
                match outcome_of(x) {
                    Outcome::Fail => panic!("assertion failed"),
                    Outcome::Panic => panic!("boom"),
                    _ => {},
                }
            })
        },
        "TestResult" => {
            drive(case, &config, generator, |x| {
                match outcome_of(x) {
                    Outcome::Pass => TestResult::Pass,
                    Outcome::Fail => TestResult::fail("no"),
                    Outcome::Discard => TestResult::discard("skip"),
                    Outcome::Panic => panic!("boom"),
                }
            })
        },
        "Result<(), String>" => {
            drive(case, &config, generator, |x| {
                match outcome_of(x) {
                    Outcome::Fail => Err("no".to_string()),
                    Outcome::Panic => panic!("boom"),
                    _ => Ok(()),
                }
            })
        },
        "Result<bool, String>" => {
            drive(case, &config, generator, |x| -> Result<bool, String> {
                match outcome_of(x) {
                    // the false value, not an Err: the verdict is in the Ok
                    Outcome::Fail => Ok(false),
                    Outcome::Panic => panic!("boom"),
                    _ => Ok(true),
                }
            })
        },
        "Result<TestResult, String>" => {
            drive(case, &config, generator, |x| -> Result<TestResult, String> {
                match outcome_of(x) {
                    Outcome::Pass => Ok(TestResult::Pass),
                    Outcome::Fail => Ok(TestResult::fail("no")),
                    Outcome::Discard => Ok(TestResult::discard("skip")),
                    Outcome::Panic => panic!("boom"),
                }
            })
        },
        "Result<Result<bool, String>, String>" => {
            drive(case, &config, generator, |x| -> Result<Result<bool, String>, String> {
                match outcome_of(x) {
                    Outcome::Fail if x % 2 == 0 => Ok(Ok(false)),
                    Outcome::Fail => Ok(Err("inner".to_string())),
                    Outcome::Panic => panic!("boom"),
                    _ => Ok(Ok(true)),
                }
            })
        },
        other => unreachable!("{other}"),
    };
    let seen = seen.into_inner();
    (report, seen)
}

/// Run the case, after starting another run that holds coverage for `WAIT` when its clock
/// says so.
fn run_on_its_clock(case: &Case) -> (Report, Vec<Outcome>) {
    if case.clock != Clock::Waiting {
        return run(case);
    }
    let config = Config::default().seed(case.seed).tests(1).no_regressions();
    let other = std::thread::spawn(move || {
        check(&config, gens::bool(), |_| std::thread::sleep(WAIT));
    });
    // Let the other run take coverage first.
    std::thread::sleep(WAIT / 6);
    let ran = run(case);
    other.join().expect("the other run passes");
    ran
}

/// Clauses 2-5 for one finished run.
fn verdict_agrees(case: &Case, report: &Report, seen: &[Outcome]) -> Result<(), String> {
    let failed = seen.iter().any(|o| matches!(o, Outcome::Fail | Outcome::Panic));
    let passes = seen.iter().filter(|o| **o == Outcome::Pass).count();
    let limit = (case.ratio * case.tests as f64) as u64;
    let in_loop = case.driver != Driver::Check;
    let search_failed = case.driver == Driver::Search(true);
    match report.status {
        Status::Aborted if search_failed && !failed => {},
        Status::Aborted => {
            return Err(report.to_string().lines().next().unwrap_or("ABORTED").to_string());
        },
        Status::Failed if !failed => return Err("FAILED, but no input it tested failed".into()),
        Status::Failed => {},
        _ if failed => {
            return Err(format!("{:?}, but an input failed (seen {seen:?})", report.status));
        },
        Status::Passed if case.tests > 0 && passes == 0 => {
            return Err(format!(
                "PASSED without a passing input ({} tests, {} discarded)",
                report.tests, report.discarded
            ));
        },
        Status::Passed if !in_loop && report.discarded > limit => {
            return Err(format!(
                "PASSED with {} discards, above the limit {} ({} x {} tests)",
                report.discarded, limit, case.ratio, case.tests
            ));
        },
        Status::Passed if search_failed => {
            return Err("PASSED, but its search returned an error".into());
        },
        _ => {},
    }
    // 5: the time limits.
    match case.clock {
        Clock::Plain => Ok(()),
        Clock::SlowTimeout | Clock::SlowBudget if seen.len() > 1 => {
            Err(format!(
                "tested {} inputs, each slower than its {LIMIT:?} limit ({:?})",
                seen.len(),
                report.status
            ))
        },
        Clock::SlowTimeout if case.tests > 1 && report.status != Status::TimedOut => {
            Err(format!("{:?} after its timeout, not TimedOut", report.status))
        },
        Clock::SlowBudget if case.tests > 1 && !report.stopped_by_budget => {
            Err(format!("{:?} after its budget, but not stopped by it", report.status))
        },
        Clock::SlowBudget if report.status == Status::TimedOut => {
            Err("TimedOut with a budget and no timeout".into())
        },
        Clock::Waiting if report.stopped_by_budget || report.status == Status::TimedOut => {
            Err(format!(
                "{:?} (stopped by the budget: {}) after {} inputs: waiting {WAIT:?} for \
                 coverage counted toward its {WAITING_LIMIT:?} limits",
                report.status,
                report.stopped_by_budget,
                seen.len()
            ))
        },
        _ => Ok(()),
    }
}

/// Clause 1, then 2-5: the run, on a thread, must end before the deadline.
fn holds(case: &Case) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let c = case.clone();
    std::thread::spawn(move || {
        let (report, seen) = run_on_its_clock(&c);
        let _ = tx.send(verdict_agrees(&c, &report, &seen));
    });
    match rx.recv_timeout(DEADLINE) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("did not end within {DEADLINE:?}")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("the check itself panicked".into()),
    }
}

#[test]
fn a_runs_verdict_matches_what_its_inputs_did() {
    let mut g = Source::new(common::seed(63), 0);
    for i in 0..common::scaled(CASES as u64) {
        let case = draw_case(&mut g);
        if let Err(why) = holds(&case) {
            panic!("case {i}, {}: {why}{}\n{case:#?}", SHAPES[case.shape], common::rerun());
        }
    }
}
