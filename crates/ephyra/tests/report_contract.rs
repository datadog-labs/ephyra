// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! One property: **what a report says is true.**
//!
//! A report is what a user acts on: they read the message, debug the counterexample, and
//! paste the replay point or the seed to get the failure back. Each case is a scripted
//! property over the values `0..16`: per value it passes, returns false, panics at one of
//! two sites written on one line, fails through `resume_unwind` after a panic it handled
//! itself, or fails through `resume_unwind` with a string payload; and the generator may
//! panic on some values. For every report:
//!
//! 1. the message is what the property does on the reported counterexample;
//! 2. the counterexample fails the way the input that was found did: the same kind and, for
//!    a panic, the same site (shrinking does not trade the failure for one nearby);
//! 3. replaying the reported point gives the same verdict and the same input, whatever the
//!    run's own seed (the point is the input: a run that only finds it again by searching
//!    from the same seed proves nothing);
//! 4. replaying the point after the generator or the property starts discarding its input
//!    says the input was discarded, and the run does not pass on it;
//! 5. rerunning the whole search with the reported seed finds the same input, also when
//!    the report came from a replay;
//! 6. the checkers of hooks (`check_shrinker`, `check_mutator`) report counterexamples
//!    inside the support they were given. A random mutator receives the configured
//!    filter limit. Replaying the reported point reproduces the mutator failure.
//!
//! A run that does not fail reports too. Each case also runs a property that passes or
//! discards, records a numeric feature, and sometimes has a zero time budget:
//!
//! 7. the summary line gives the run's verdict, counts and seed, and mentions the time
//!    budget only when it was reached;
//! 8. each feature summary counts every value the passing tests recorded, once: its count,
//!    minimum and maximum are theirs, its mean, median and 90th percentile lie among them,
//!    and its histogram puts each value in exactly one bucket between the minimum and the
//!    maximum, including near `2^53` and `f64::MAX`.
//!
//! No `check` runs inside a property (it deadlocks instrumented builds, #61): the cases
//! come from a seeded `Source`, and a failing case prints everything needed to rerun it.
//!
//! See CONTRIBUTING.md, "Bugs: a property for the class, and a regression entry".
use std::panic::{
    catch_unwind,
    resume_unwind,
};

use ephyra::{
    BoxGen,
    Config,
    GenExt,
    ReplayPoint,
    Report,
    Source,
    Status,
    TestResult,
    check,
    check_mutator,
    check_shrinker,
    gens,
    report::FailureKind,
};

mod common;

const VALUES: u32 = 16;
const CASES: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Pass,
    False,
    /// The first of two panics on one line.
    SiteA,
    /// The second of two panics on one line.
    SiteB,
    /// A panic the property catches itself, then a failure through `resume_unwind`.
    HandledThenResumed,
    /// A failure through `resume_unwind` with a `String` payload.
    Resumed,
}

/// The message a failing outcome reports on `x`.
fn message(outcome: Outcome, x: u32) -> Option<String> {
    match outcome {
        Outcome::Pass | Outcome::False => None,
        Outcome::SiteA => Some(format!("site a on {x}")),
        Outcome::SiteB => Some(format!("site b on {x}")),
        Outcome::HandledThenResumed => Some(format!("worker failed on {x}")),
        Outcome::Resumed => Some(format!("payload of {x}")),
    }
}

/// How a failure is told apart from another, as the docs define it: its kind and, for a
/// panic, its site. Messages are not compared (they usually show the input), so the two
/// failures through `resume_unwind`, which have no site on this thread, are one way to fail.
fn way(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Pass => "pass",
        Outcome::False => "returned false",
        Outcome::SiteA => "panic at site a",
        Outcome::SiteB => "panic at site b",
        Outcome::HandledThenResumed | Outcome::Resumed => "panic with no site",
    }
}

/// Two panic sites on one line, as `a.unwrap() + b.expect("b")` puts them.
#[rustfmt::skip]
fn two_sites(x: u32, a: bool, b: bool) { if a { panic!("site a on {x}") } else if b { panic!("site b on {x}") } }

/// The scripted property.
fn property(outcome: Outcome, x: u32) -> bool {
    match outcome {
        Outcome::Pass => true,
        Outcome::False => false,
        Outcome::SiteA => {
            two_sites(x, true, false);
            true
        },
        Outcome::SiteB => {
            two_sites(x, false, true);
            true
        },
        Outcome::HandledThenResumed => {
            assert!(catch_unwind(|| panic!("handled inside the property")).is_err());
            resume_unwind(Box::new(format!("worker failed on {x}")))
        },
        Outcome::Resumed => resume_unwind(Box::new(format!("payload of {x}"))),
    }
}

#[derive(Clone, Debug)]
struct Case {
    seed: u64,
    tests: u64,
    outcomes: Vec<Outcome>,
    /// Values the generator panics on.
    generator_panics: Vec<bool>,
}

fn draw_case(g: &mut Source) -> Case {
    const ALL: [Outcome; 6] = [
        Outcome::Pass,
        Outcome::False,
        Outcome::SiteA,
        Outcome::SiteB,
        Outcome::HandledThenResumed,
        Outcome::Resumed,
    ];
    // mostly passing tables, each with a few failures of one or two kinds, so that
    // shrinking has a way to go and other kinds of failure lie on its way
    let kinds = [ALL[g.int(1usize..6)], ALL[g.int(1usize..6)]];
    let outcomes = (0..VALUES)
        .map(|_| if g.int(0u8..3) == 0 { kinds[g.int(0usize..2)] } else { Outcome::Pass })
        .collect();
    let generator_panics = (0..VALUES).map(|_| g.int(0u8..8) == 0 && g.int(0u8..3) == 0).collect();
    Case {
        seed: g.int(0u64..=u64::MAX),
        tests: [5, 20, 100][g.int(0usize..3)],
        outcomes,
        generator_panics,
    }
}

fn generator(case: &Case) -> BoxGen<u32> {
    let panics = case.generator_panics.clone();
    gens::int(0..VALUES)
        .iso(
            move |x| {
                assert!(!panics[x as usize], "the generator cannot make {x}");
                x
            },
            |x: &u32| *x,
        )
        .boxed()
}

fn run(case: &Case, config: &Config) -> Report {
    let outcomes = case.outcomes.clone();
    check(config, generator(case), move |x| property(outcomes[x as usize], x))
}

fn config(case: &Case) -> Config {
    Config::default().tests(case.tests).no_regressions()
}

/// The value a counterexample's `Debug` text shows.
fn value(debug: &str) -> u32 {
    debug.parse().unwrap_or_else(|_| panic!("not a u32: {debug}"))
}

/// Clauses 1-4 for one case.
fn report_is_true(case: &Case) -> Result<(), String> {
    let first = run(case, &config(case).seed(case.seed));
    match first.status {
        Status::Failed => {
            let failure = first.failure.as_ref().expect("a failed run has a failure");
            let original = value(&failure.original.debug);
            let shrunk = failure.shrunk.as_ref().map_or(original, |s| value(&s.debug));
            let (found, reported) =
                (case.outcomes[original as usize], case.outcomes[shrunk as usize]);
            // 1
            if failure.message != message(reported, shrunk) {
                return Err(format!(
                    "message {:?}, but the property on {shrunk} fails with {:?}",
                    failure.message,
                    message(reported, shrunk)
                ));
            }
            if failure.flaky {
                return Err(format!(
                    "FLAKY, but the property is deterministic ({reported:?} on {shrunk})"
                ));
            }
            // 2
            if way(found) != way(reported) {
                return Err(format!(
                    "{original} failed with {found:?}, shrunk to {shrunk}, which fails with {reported:?}"
                ));
            }
            // 3
            let point = failure.replay.ok_or("a failure with no replay point")?;
            let replayed = run(case, &config(case).seed(case.seed.wrapping_add(1)).replay(point));
            let again = replayed.failure.as_ref().map(|f| value(&f.original.debug));
            if replayed.status != Status::Failed || again != Some(original) {
                return Err(format!(
                    "replaying {}:{} gave {:?} on {again:?}, not the failure on {original}",
                    point.seed, point.iteration, replayed.status
                ));
            }
            // 4: replaying the point after the generator or the property starts rejecting
            // its input says it was discarded, and the run does not pass on it
            for reject_in_generator in [false, true] {
                let generator =
                    gens::constant(original).filter("excluded", move |_| !reject_in_generator);
                let config = config(case).tests(0).replay(point);
                let replay = check(&config, generator, |_| TestResult::discard("excluded"));
                let warned = replay.health.iter().any(|w| w.kind == "replay_discarded");
                let recorded = replay.replay.as_ref().is_some_and(|r| r.discarded);
                let text = replay.to_string();
                if !warned
                    || !recorded
                    || replay.status == Status::Passed
                    || text.contains(&format!("replay point {point} passed"))
                {
                    return Err(format!("replay claimed a discarded input passed: {replay}"));
                }
            }
            // 5: a report that came from a replay names the seed that reproduces it
            let from_replay = run(case, &config(case).replay(point));
            let rerun = run(case, &config(case).seed(from_replay.seed));
            let rerun_original = rerun.failure.as_ref().map(|f| value(&f.original.debug));
            if rerun_original != Some(original) {
                return Err(format!(
                    "a replay of {}:{} reported seed {}; rerunning it found {rerun_original:?}, not {original}",
                    point.seed, point.iteration, from_replay.seed
                ));
            }
            Ok(())
        },
        Status::Aborted => {
            let abort = first.abort.as_ref().expect("an aborted run has an abort");
            // 3, for an abort: the point it printed aborts again
            let point = ReplayPoint { seed: first.seed, iteration: abort.iteration };
            let replayed = run(case, &config(case).seed(case.seed.wrapping_add(1)).replay(point));
            if replayed.status != Status::Aborted {
                return Err(format!(
                    "aborted at {}:{} ({}), but replaying that point gave {:?}",
                    point.seed, point.iteration, abort.message, replayed.status
                ));
            }
            Ok(())
        },
        _ => Ok(()),
    }
}

/// Clause 6: a checker given a hook that leaves the support reports a counterexample inside
/// it. `escape` is the value the hook offers, inside or outside `lo..=hi`.
fn checkers_report_inside_the_support(g: &mut Source) -> Result<(), String> {
    let lo = g.int(0i32..=50);
    let hi = lo + g.int(0i32..=50);
    let escape = g.int(-20i32..=120);
    let inside = move |x: &i32| (lo..=hi).contains(x);
    let attempts = g.int(1..=200);
    let config =
        Config::default().seed(g.int(..)).tests(50).filter_max_attempts(attempts).no_regressions();
    let shrinker = gens::int(lo..=hi).with_shrink(move |x, visit| {
        if *x != escape { visit(escape) } else { std::ops::ControlFlow::Continue(()) }
    });
    let mutator = gens::int(lo..=hi)
        .with_mutate(move |x, source| {
            assert_eq!(source.filter_max_attempts(), attempts);
            if source.bool() { escape } else { *x }
        })
        .boxed();
    let checked = check_mutator(&config, mutator.clone(), inside);
    if let Some(failure) = &checked.failure {
        if failure.flaky || failure.kind == FailureKind::Panic || inside(&escape) {
            return Err(format!("unexpected mutator failure: {checked}"));
        }
        let point = failure.replay.ok_or("mutator failure without a replay point")?;
        let replay = config.clone().seed(point.seed.wrapping_add(1)).tests(0).replay(point);
        let replayed = check_mutator(&replay, mutator, inside);
        let again = replayed.failure.as_ref().ok_or("mutator failure did not replay")?;
        if again.flaky
            || again.counterexample() != failure.counterexample()
            || again.message != failure.message
        {
            return Err(format!("mutator failure changed on replay: {checked}\n{replayed}"));
        }
    }
    let reports = [
        ("check_shrinker", check_shrinker(&config, shrinker, inside, |x| x.unsigned_abs() as u64)),
        ("check_mutator", checked),
    ];
    for (name, report) in reports {
        let Some(failure) = &report.failure else { continue };
        let shown = failure.shrunk.as_ref().unwrap_or(&failure.original);
        let x: i32 = shown.debug.parse().map_err(|_| format!("{name}: {}", shown.debug))?;
        if !inside(&x) {
            return Err(format!("{name} on int({lo}..={hi}) reported {x}, outside the support"));
        }
    }
    Ok(())
}

/// Feature values that are hard to summarise: near `2^53`, where adding one no longer moves
/// a float, near `f64::MAX`, where the span overflows, and fractions that round between
/// bucket edges.
fn draw_feature_values(g: &mut Source) -> Vec<Option<f64>> {
    let centers = [0.0, 0.1, -(2f64.powi(53)), 1e16, f64::MAX, f64::MIN];
    let center = if g.bool() { centers[g.int(0usize..centers.len())] } else { g.f64() };
    let scales = [1.0, 0.01, 0.1, 5e-324, 1e14, 1e307];
    let scale = scales[g.int(0usize..scales.len())];
    let integral = g.bool();
    (0..VALUES)
        .map(|_| {
            let offset = if integral { f64::from(g.int(-20i32..=20)) } else { g.f64() };
            Some(center + scale * offset).filter(|v| v.is_finite())
        })
        .collect()
}

/// Clauses 7 and 8 for a run that does not fail: its summary line and its feature summaries
/// are what its tests did.
fn summaries_are_true(g: &mut Source) -> Result<(), String> {
    let values = draw_feature_values(g);
    let discards: Vec<bool> = (0..VALUES).map(|_| g.int(0u8..4) == 0).collect();
    let budget = g.int(0u8..4) == 0;
    let mut config = Config::default().seed(g.int(..)).tests(g.int(1u64..=60)).no_regressions();
    if budget {
        config = config.budget(std::time::Duration::ZERO);
    }
    let passed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let report = {
        let (values, discards, passed) = (values.clone(), discards.clone(), passed.clone());
        check(&config, gens::int(0..VALUES), move |x| {
            if let Some(v) = values[x as usize] {
                ephyra::feature("v", v);
            }
            if discards[x as usize] {
                return TestResult::discard("skipped");
            }
            passed.lock().unwrap().extend(values[x as usize]);
            TestResult::Pass
        })
    };
    let passed = std::mem::take(&mut *passed.lock().unwrap());
    // 7: the first line says what the fields say, and names the budget only when it was
    // reached; it does not say the budget stopped a run that gave up for its own reasons
    let text = report.to_string();
    let head = text.lines().next().unwrap_or_default();
    let said = match report.status {
        Status::Passed => {
            format!(
                "ok, {} tests passed ({} distinct, {} discarded)",
                report.tests, report.unique_tests, report.discarded
            )
        },
        Status::GaveUp => {
            format!(
                "GAVE UP after {} discarded inputs ({} tests passed)",
                report.discarded, report.tests
            )
        },
        status => return Err(format!("a run that cannot fail ended {status:?}: {report}")),
    };
    if !head.contains(&said)
        || !head.contains(&format!("seed {}", report.seed))
        || head.contains("(time budget reached)") != report.stopped_by_budget
        || (report.stopped_by_budget && !budget)
    {
        return Err(format!("the summary line does not say what the run did: {head}\n{report:?}"));
    }
    // 8: a feature summary counts every value a passing test recorded, once
    let Some(summary) = report.features.get("v") else {
        return if passed.is_empty() { Ok(()) } else { Err(format!("no summary of {passed:?}")) };
    };
    let (min, max) = passed
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    let at = |q: f64| passed.contains(&q);
    if summary.count != passed.len() as u64
        || (summary.min, summary.max) != (min, max)
        || !(min..=max).contains(&summary.mean)
        || !at(summary.median)
        || !at(summary.p90)
    {
        return Err(format!("{summary:?} does not summarise {passed:?}"));
    }
    let buckets = &summary.histogram;
    if !(1..=8).contains(&buckets.len())
        || buckets[0].from != min
        || buckets[buckets.len() - 1].to != max
    {
        return Err(format!("histogram {buckets:?} does not span {min}..={max}"));
    }
    for (i, bucket) in buckets.iter().enumerate() {
        // a bucket holds `from..=to`, but a value on a shared edge belongs to the next one
        let next = buckets.get(i + 1).map_or(f64::INFINITY, |next| next.from);
        let holds = |v: f64| bucket.from <= v && v <= bucket.to && v < next;
        let count = passed.iter().filter(|&&v| holds(v)).count() as u64;
        if !(bucket.from <= bucket.to && bucket.to <= next) || count != bucket.count {
            return Err(format!("bucket {i} of {buckets:?} holds {count} of {passed:?}"));
        }
    }
    if buckets.iter().map(|b| b.count).sum::<u64>() != summary.count {
        return Err(format!("histogram {buckets:?} does not count {passed:?} once each"));
    }
    Ok(())
}

#[test]
fn what_a_report_says_is_true() {
    let mut g = Source::new(common::seed(58), 0);
    for i in 0..common::scaled(CASES as u64) {
        let case = draw_case(&mut g);
        if let Err(why) = report_is_true(&case) {
            panic!("case {i}: {why}{}\n{case:?}", common::rerun());
        }
        if let Err(why) = checkers_report_inside_the_support(&mut g) {
            panic!("case {i}: {why}{}", common::rerun());
        }
        if let Err(why) = summaries_are_true(&mut g) {
            panic!("case {i}: {why}");
        }
    }
}
