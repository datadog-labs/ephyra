// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! Remembered inputs: the replay point and the regressions file.

use std::fmt::Debug;

use {
    super::{
        Run,
        Testable,
        exec::Skipped,
    },
    crate::{
        Gen,
        report::ReplayOutcome,
    },
};
#[cfg(feature = "json")]
use {
    super::{
        shrinking::Found,
        stats::cap,
    },
    crate::{
        config::ReplayPoint,
        report::Counterexample,
    },
};

/// How often an input that does not render as stored is regenerated. A hash
/// collection may never reproduce the saved order within this limit.
#[cfg(feature = "json")]
const REGENERATIONS: usize = 16;

#[cfg(feature = "json")]
mod order;
#[cfg(feature = "json")]
use order::reordered;

/// Prefer the saved rendering because the failure may depend on iteration
/// order. Only accept reordered entries if regenerating the input changes
/// its rendering. The flag indicates an exact match.
#[cfg(feature = "json")]
fn as_stored<T: Debug>(
    stored: &str,
    limit: usize,
    first: T,
    debug: &str,
    mut again: impl FnMut() -> Option<T>,
) -> Option<(T, bool)> {
    let prefix = stored.strip_suffix('…').filter(|shown| shown.chars().count() == limit);
    let matches = |text: &str| {
        text == stored || prefix.is_some_and(|p| text.len() > p.len() && text.starts_with(p))
    };
    if matches(debug) {
        return Some((first, true));
    }
    let mut unordered = false;
    for _ in 0..REGENERATIONS {
        let value = again()?;
        let text = format!("{value:?}");
        unordered |= text != debug;
        if matches(&text) {
            return Some((value, true));
        }
    }
    (unordered && reordered(stored, debug)).then_some((first, false))
}

impl<G, R, P> Run<G, P>
where
    G: Gen,
    G::Value: Clone + Debug,
    R: Testable,
    P: FnMut(G::Value) -> R,
{
    /// Test the remembered inputs first: the replay point
    /// ([`Config::replay`](crate::Config::replay), `EPHYRA_REPLAY`) and the
    /// property's stored regressions. Neither counts as a test. Returns
    /// whether one failed, in which case the loop should stop and
    /// [`finish`](Self::finish) reports it.
    ///
    /// With [`Config::failures`](crate::Config::failures) above 1, every
    /// stored regression is replayed and each failing one is kept like a
    /// failure [`test`](Self::test) found; `true` then means the replay
    /// point failed or that many distinct failures are already known, and
    /// on `false` the search goes on for the rest.
    pub fn remembered(&mut self) -> bool {
        if let Some(point) = self.config.replay {
            let origin = crate::report::Origin::Replay;
            let (failed, discarded) = match self.generate(point, origin) {
                Ok(input) => {
                    let (_, failure, discard) = self.test_input(&input, false);
                    if let Some(reason) = &discard {
                        self.report.warn(
                            "replay_discarded",
                            format!("the property discarded replay point {point}: {reason}"),
                        );
                    }
                    (failure, discard.is_some())
                },
                Err(Skipped::Discarded(reason, generate)) => {
                    self.report.warn(
                        "replay_discarded",
                        format!("the generator discarded replay point {point}: {reason}"),
                    );
                    self.observe_generation_discard(point, origin, &reason, generate);
                    (None, true)
                },
                // The generator panicked at the point: that is what the point reproduces,
                // as a run that reached it would have aborted. It used to count as a pass,
                // and the search went on (#97).
                Err(Skipped::Panicked(info)) => {
                    self.abort(info, point.iteration);
                    self.report.replay =
                        Some(ReplayOutcome { point, reproduced: true, discarded: false });
                    return true;
                },
            };
            self.report.replay =
                Some(ReplayOutcome { point, reproduced: failed.is_some(), discarded });
            if let Some(found) = failed {
                self.note_failure(found);
                return true;
            }
        }

        #[cfg(feature = "json")]
        if self.config.regressions.replay {
            let entries = crate::regressions::load(&self.config.regressions.dir, &self.report.name);
            if !entries.is_empty() {
                self.report.regressions.file = Some(crate::regressions::path_for(
                    &self.config.regressions.dir,
                    &self.report.name,
                ));
            }
            let limit = self.config.report.truncate_debug_at;
            for entry in entries {
                let point = ReplayPoint { seed: entry.seed, iteration: entry.iteration };
                self.report.regressions.replayed += 1;
                let Ok(mut input) = self.generate(point, crate::report::Origin::Replay) else {
                    self.report.regressions.stale += 1;
                    self.report.warn("regressions", format!("stored input {point} could not be regenerated (discarded or the generator panicked)"));
                    continue;
                };
                let debug = format!("{:?}", input.value);
                let again = || self.regenerate(point);
                let found = as_stored(&entry.debug, limit, input.value, &debug, again);
                let Some((value, same_order)) = found else {
                    let debug = cap(debug, limit);
                    self.report.regressions.stale += 1;
                    self.report.warn(
                        "regressions",
                        format!(
                            "stored input {point} no longer matches the generator (stored {}, regenerated {debug}); \
                             delete the entry or rerun the property",
                            entry.debug
                        ),
                    );
                    continue;
                };
                input.value = value;
                let at = input.at("regression", self.report.seed);
                let ran = self.run_property(input.value.clone(), at);
                if let Ok(crate::Outcome::Discard(reason)) = &ran.result {
                    self.report.regressions.stale += 1;
                    self.report.warn(
                        "regressions",
                        format!(
                            "the property discarded stored input {point}: {reason}; \
                             it no longer tests the failure"
                        ),
                    );
                    continue;
                }
                if let Some(signature) = ran.signature {
                    self.note_failure(Found { input, result: ran.result, signature });
                    if !self.carry_on() {
                        return true;
                    }
                } else if !same_order {
                    self.report.warn(
                        "regressions",
                        format!(
                            "stored input {point} did not fail, but its items were not in the \
                             stored order, which may be part of the failure"
                        ),
                    );
                }
            }
        }
        false
    }

    /// Remember the failure at `point` in the regressions file, with its
    /// renderings.
    #[cfg(feature = "json")]
    pub(super) fn remember_failure(
        &mut self,
        point: ReplayPoint,
        original: &Counterexample,
        shrunk: Option<&Counterexample>,
    ) {
        let entry = crate::regressions::Entry::new(
            &self.report.name,
            point.seed,
            point.iteration,
            original.debug.clone(),
            shrunk.map(|c| c.debug.clone()),
        );
        match crate::regressions::save(&self.config.regressions.dir, &entry) {
            Ok((path, appended)) => {
                self.report.regressions.file = Some(path);
                self.report.regressions.saved |= appended;
            },
            Err(e) => {
                self.report.warn(
                    "regressions",
                    format!("could not write {}: {e}", self.config.regressions.dir.display()),
                )
            },
        }
    }
}

#[cfg(all(test, feature = "json"))]
mod tests {
    use super::*;

    /// Renders as its text.
    struct Text(&'static str);

    impl Debug for Text {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    #[test]
    fn reordering_preserves_map_entries_and_ordered_fields() {
        assert!(!reordered("{1: true, 2: false}", "{2: true, 1: false}"));
        assert!(!reordered("{-1, 2}", "{-2, 1}"));
        assert!(!reordered("({1, 2}, [3, 4])", "({2, 1}, [4, 3])"));
        assert!(!reordered(r#"({1, 2}, "{3, 4}")"#, r#"({2, 1}, "{4, 3}")"#));
        assert!(!reordered("{2: f…", "{1: false, 2: true}"));
        assert!(!reordered("{1, 1…", "{2, 1}"));
    }

    #[test]
    fn every_visible_prefix_of_reordered_nested_entries_matches() {
        let stored = r#"({2, 1}, Row { map: {"é, \"}": {(2, 1), (1, 2)}, "x": {}}, end: '}' })"#;
        let debug = r#"({1, 2}, Row { map: {"x": {}, "é, \"}": {(1, 2), (2, 1)}}, end: '}' })"#;
        for limit in 0..=stored.chars().count() {
            let shown = cap(stored.to_owned(), limit);
            assert!(reordered(&shown, debug), "{shown}");
        }
    }

    #[test]
    fn replay_prefers_an_exact_match_and_keeps_stable_changes_stale() {
        let found = |stored: &str, renderings: &'static [&'static str]| {
            let mut texts = renderings.iter().cycle().map(|text| Text(text));
            let first = texts.next().unwrap();
            let debug = first.0;
            as_stored(stored, 8, first, debug, || texts.next()).map(|(text, same)| (text.0, same))
        };
        assert_eq!(found("[1]", &["[1]"]), Some(("[1]", true)));
        assert_eq!(found("[1]", &["[2]"]), None, "a stable rendering must match");
        assert_eq!(found("[1, 2]", &["[2, 1]"]), None, "the order of a stable one counts");
        assert_eq!(found("{1, 2}", &["{2, 1}", "{1, 2}"]), Some(("{1, 2}", true)), "the match");
        let three = &["{3, 2, 1}", "{3, 1, 2}"];
        assert_eq!(found("{1, 2, 3}", three), Some(("{3, 2, 1}", false)), "the same items");
        assert_eq!(found("{1, 2, 4}", three), None, "another item");
        assert_eq!(found("{1, 2}", three), None, "an item more");
        assert_eq!(found("{12, 34}", &["{21, 43}", "{43, 21}"]), None, "the same digits");
        assert_eq!(found("{'+', '-'}", &["{'<', '>'}", "{'>', '<'}"]), None, "other marks");
        let four = &["{4, 3, 2, 1}", "{4, 2, 3, 1}"];
        assert_eq!(found("{1, 2, 3…", four), Some(("{4, 3, 2, 1}", false)), "cut");
        assert_eq!(found("{1, 5, 3…", four), None, "another item, cut");
        assert!(as_stored("{1}", 8, Text("{2}"), "{2}", || None).is_none(), "no longer generated");
    }
}
