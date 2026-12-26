// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! The coverage report of a library, from a separate test crate, and one property:
//! **what coverage says is true.**
//!
//! Coverage is what a user aims the next generator at: a function the report calls never
//! reached is where to look, and guided search and fault localization rank inputs by the
//! counters they hit. Each case draws, for the functions of [`subjects`], how many times each
//! is called (crossing 256, where a counter's low byte wraps). Then:
//!
//! 1. each function's counter reads exactly the number of times it ran (a counter read from
//!    the wrong address, #79, reads `5 << 56` for 5, or a hit on the next function for 256);
//! 2. a run whose inputs call only some of them reports, of [`subjects`], exactly the
//!    others and the functions nothing ever calls as never reached: a function without
//!    counters still counts (#80);
//! 3. it counts every subject as selected and the ones the inputs called as reached;
//! 4. the grid page holds the run's data whatever text is in it: the element that carries
//!    it, ended where an HTML parser ends it, is JSON with the property's name, the sample
//!    and this file's lines (#124).
//!
//! See CONTRIBUTING.md, "Bugs: a property for the class, and a regression entry".

#![cfg(all(ephyra_instrumented, feature = "coverage"))]

use ephyra::{
    Config,
    GenExt,
    Source,
    check,
    config::CoverageTarget,
    coverage::{
        Functions,
        Summary,
        snapshot,
    },
    gens,
};

/// The coverage of a property that calls `label` of `ephyra::runner::labels`
/// and nothing else of that module.
fn coverage(filter: &str, targets: &[&str]) -> Summary {
    let mut config = Config::default().tests(10).seed(1).no_regressions();
    config.coverage.filter = filter.to_string();
    config.coverage.targets =
        targets.iter().map(|file| CoverageTarget::new(*file, 1..=u32::MAX)).collect();
    config.coverage.targets_file = None;
    let report = check(&config, gens::int(0i32..=9).filter("not 3", |x| *x != 3), |x| {
        ephyra::label(if x > 4 { "large" } else { "small" });
        true
    });
    report.coverage.expect("instrumented")
}

fn lists(functions: &[String], function: &str) -> bool {
    functions.iter().any(|name| {
        name.strip_prefix(function).is_some_and(|rest| rest.is_empty() || rest.starts_with("::<"))
    })
}

#[test]
fn functions_that_nothing_calls_are_never_reached() {
    let coverage = coverage("ephyra::runner::labels", &[]);
    assert!(lists(&coverage.unreached, "ephyra::runner::labels::target"), "{coverage:?}");
    let label = lists(&coverage.unreached, "ephyra::runner::labels::label");
    assert!(!label, "`label::<&str>` ran, so `label::<_>` did: {coverage:?}");
    assert!(coverage.functions_total >= coverage.functions_reached + coverage.unreached.len());
}

#[test]
fn targets_add_functions_that_nothing_calls() {
    let files = ["src/runner/labels.rs", "src/gens/mod.rs", "src/lib.rs"];
    let coverage = coverage("ephyra::runner::labels::label", &files);
    let outside_the_filter = "ephyra::runner::labels::target";
    assert!(lists(&coverage.unreached, outside_the_filter), "{coverage:?}");
    let [_, gens, lib] = &coverage.targets[..] else { panic!("{coverage:?}") };
    assert!(gens.functions.iter().any(|name| name.contains("GenExt>::filter::<")), "{gens:?}");
    let uninstantiated = lists(&gens.functions, "<_ as ephyra::gens::GenExt>::filter");
    assert!(!uninstantiated, "another instantiation has code: {gens:?}");
    // Every dependency has a `src/lib.rs`.
    let with_code = |name: &String| Functions::get().all().iter().any(|f| f.name == *name);
    for name in lib.functions.iter().filter(|name| !name.contains("ephyra")) {
        assert!(with_code(name), "nothing calls {name} of a dependency");
    }
}

/// The functions the property calls, each a single counter. `nothing_calls` and
/// `nothing_instantiates` never run in any case, so the compiler leaves them without
/// counters.
mod subjects {
    macro_rules! subjects {
        ($($name:ident),*) => {
            $(
                #[inline(never)]
                pub fn $name(x: u32) -> u32 {
                    std::hint::black_box(x).wrapping_mul(31)
                }
            )*
            pub const ALL: &[(&str, fn(u32) -> u32)] = &[$((stringify!($name), $name)),*];
        };
    }
    subjects!(f0, f1, f2, f3, f4, f5, f6, f7);

    #[allow(dead_code)]
    pub fn nothing_calls(x: u32) -> u32 {
        x ^ 1
    }

    #[allow(dead_code)]
    pub fn nothing_instantiates<T: Copy>(x: T) -> T {
        x
    }

    pub const NEVER: &[&str] = &["nothing_calls", "nothing_instantiates"];
}

const MODULE: &str = "coverage::subjects";

/// Clause 1: called directly, each counter reads the number of calls.
fn counts_are_exact(g: &mut Source) -> Result<(), String> {
    let functions = Functions::get().all();
    for &(name, f) in subjects::ALL {
        let path = format!("{MODULE}::{name}");
        let function = functions
            .iter()
            .find(|function| function.name == path)
            .ok_or_else(|| format!("no counters for {path}"))?;
        let n = [0, 1, 5, 255, 256, 257, 511, 1000][g.int(0usize..8)];
        let before = snapshot().ok_or("instrumented, but no snapshot")?;
        for x in 0..n {
            std::hint::black_box(f(std::hint::black_box(x)));
        }
        let delta = before.delta(&snapshot().ok_or("no snapshot")?);
        let read = delta.within(&function.counters).hits().iter().map(|(_, n)| n).sum::<u64>();
        if read != u64::from(n) || (n > 0 && !delta.touches(function.counters.start)) {
            return Err(format!("{path} ran {n} times; its counters read {read}"));
        }
    }
    Ok(())
}

/// Clauses 2 and 3: a run that calls the subjects in `called` reports the rest as never
/// reached.
fn reach_is_true(g: &mut Source) -> Result<(), String> {
    let called: Vec<bool> = subjects::ALL.iter().map(|_| g.bool()).collect();
    let calls = g.int(1u32..=300);
    let mut config = Config::default().tests(g.int(1u64..=5)).seed(g.int(..)).no_regressions();
    config.coverage.filter = MODULE.to_string();
    let report = {
        let called = called.clone();
        check(&config, gens::int(0u32..=9), move |x| {
            for (&(_, f), _) in subjects::ALL.iter().zip(&called).filter(|(_, on)| **on) {
                for i in 0..calls {
                    std::hint::black_box(f(x ^ i));
                }
            }
            true
        })
    };
    let coverage = report.coverage.as_ref().ok_or("instrumented, but no coverage")?;
    let names = |on: bool| {
        subjects::ALL
            .iter()
            .zip(&called)
            .filter(move |(_, c)| **c == on)
            .map(|((name, _), _)| *name)
    };
    let mut never: Vec<&str> = names(false).chain(subjects::NEVER.iter().copied()).collect();
    never.sort_unstable();
    let mut said: Vec<&str> = coverage
        .unreached
        .iter()
        .filter_map(|name| name.strip_prefix(MODULE)?.strip_prefix("::"))
        .map(|name| name.split("::<").next().unwrap_or(name))
        .collect();
    said.sort_unstable();
    let total = subjects::ALL.len() + subjects::NEVER.len();
    // The summary also counts the property's own closures, which the runner always tracks.
    if said != never
        || coverage.functions_reached < names(true).count()
        || coverage.functions_total < total
    {
        return Err(format!(
            "called {:?} {calls} times each; never reached should be {never:?} of {total}: {coverage:?}",
            names(true).collect::<Vec<_>>()
        ));
    }
    Ok(())
}

/// What a name, a sample or a source line can hold that means something to an HTML parser
/// inside a `<script>` element. The page embeds this file too, so the order matters: no
/// script tag follows an open comment here, and the drawn text decides each case.
const MARKUP: &[&str] =
    &["<script>", "<script ", "</script>", "<", "/", "!", "-", ">", "\\", "\"", "x", "<!--", "-->"];

/// The content of a `<script>` element, given the page from its start on, as an HTML parser
/// reads it: in a comment, a script's start tag takes the next end tag for itself. `None`
/// when no end tag is left for the element.
fn script_content(page: &str) -> Option<&str> {
    let lower = page.to_ascii_lowercase();
    let tag = |rest: &str, name: &str| {
        rest.strip_prefix(name).is_some_and(|rest| {
            rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        })
    };
    let (mut comment, mut nested) = (false, false);
    for (i, _) in lower.match_indices(['<', '-']) {
        let rest = &lower[i..];
        if tag(rest, "</script") {
            if !nested {
                return Some(&page[..i]);
            }
            nested = false;
        } else if comment && tag(rest, "<script") {
            nested = true;
        } else if rest.starts_with("<!--") {
            comment = true;
        } else if rest.starts_with("-->") {
            (comment, nested) = (false, false);
        }
    }
    None
}

/// The data in the grid page of a run named `text` whose only sample is `text`.
fn grid_data(text: &str) -> Result<serde_json::Value, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut config = Config::default().tests(1).seed(1).name(text).no_regressions();
    config.coverage.filter = MODULE.to_string();
    config.coverage.html = Some(dir.path().to_path_buf());
    let report = check(&config, gens::constant(text.to_string()), |_| subjects::f0(1) == 31);
    let path = report.coverage_html.as_ref().ok_or("instrumented, but no grid page")?;
    let page = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (_, rest) = page
        .split_once("<script id=\"data\" type=\"application/json\">")
        .ok_or("the page has no data element")?;
    let content =
        script_content(rest).ok_or_else(|| format!("{text:?} leaves the data element open"))?;
    serde_json::from_str(content)
        .map_err(|e| format!("with {text:?} the data element is not JSON: {e}"))
}

/// Clause 4: the grid page holds the run's data, whatever text is in it.
fn grid_page_is_whole(g: &mut Source) -> Result<(), String> {
    let text: String = (0..g.int(0usize..=12)).map(|_| *g.pick(MARKUP)).collect();
    let data = grid_data(&text)?;
    let source: Vec<&str> = include_str!("coverage.rs").lines().collect();
    let files = data["files"].as_array().ok_or("no files")?;
    if data["property"] != text
        || data["samples"][0]["debug"] != format!("{text:?}")
        || !files.iter().any(|file| file["source"] == serde_json::json!(source))
    {
        return Err(format!("the page changed the name, the sample or the source: {text:?}"));
    }
    Ok(())
}

#[test]
fn a_sample_that_opens_a_comment_and_a_script_stays_in_the_grids_data() {
    // Spelled in two steps because the page embeds this file.
    let sample = "<?--<script>".replace('?', "!");
    let data = grid_data(&sample).unwrap_or_else(|why| panic!("{why}"));
    assert_eq!(data["samples"][0]["debug"], format!("{sample:?}"));
}

#[test]
fn what_coverage_says_is_true() {
    let mut g = Source::new(79, 0);
    for i in 0..20 {
        if let Err(why) = counts_are_exact(&mut g) {
            panic!("case {i}: {why}");
        }
        if let Err(why) = reach_is_true(&mut g) {
            panic!("case {i}: {why}");
        }
        if let Err(why) = grid_page_is_whole(&mut g) {
            panic!("case {i}: {why}");
        }
    }
}
