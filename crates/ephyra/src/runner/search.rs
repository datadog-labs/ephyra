// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! The search: the stopping rules, the random phase, and the targeted
//! phase over the pool of kept inputs.

use std::fmt::Debug;

use {
    super::{
        Run,
        Testable,
        exec::Tested,
        stats::cap,
    },
    crate::{
        Gen,
        config::ReplayPoint,
        report::{
            Status,
            TargetSummary,
        },
        source::u01,
    },
};

impl<G, R, P> Run<G, P>
where
    G: Gen,
    G::Value: Clone + Debug,
    R: Testable,
    P: FnMut(G::Value) -> R,
{
    /// Whether the run still wants inputs: none of the stopping rules has
    /// fired. The rules, in order: the number of tests reached
    /// [`Config::tests`](crate::Config::tests); the time budget
    /// ([`Config::budget_ms`](crate::Config::budget_ms)) ran out (a run
    /// that has tried no input yet is let on once); the timeout
    /// ([`Config::timeout_ms`](crate::Config::timeout_ms)) elapsed; more
    /// inputs were discarded than
    /// [`Config::max_discard_ratio`](crate::Config::max_discard_ratio)
    /// allows; the property failed, or the generator panicked. A rule that
    /// fired is reflected in the report.
    ///
    /// With [`Config::failures`](crate::Config::failures) above 1, a
    /// failure kept by [`test`](Self::test) is first shrunk, remembered and
    /// recorded, and the run stops only once that many distinct failures
    /// are found or another rule fires. Failing inputs then count as tests.
    pub fn wants_more(&mut self) -> bool {
        if !self.carry_on() || self.report.status != Status::Passed {
            return false;
        }
        if self.report.tests + self.failed >= self.config.tests {
            return false;
        }
        !self.over_budget() && !self.timed_out_or_gave_up(self.report.discarded, self.config.tests)
    }

    /// The time budget and the timeout, shared by the random phase and the
    /// shipped loops. In a shipped loop an expired timeout takes priority.
    pub(crate) fn out_of_time(&mut self) -> bool {
        self.timed_out() || self.over_budget()
    }

    fn over_budget(&mut self) -> bool {
        // Even the shortest budget lets the loop try one input.
        if let Some(budget) = self.config.budget_ms.map(std::time::Duration::from_millis)
            && self.started.elapsed() > budget
            && (self.report.iterations > 0 || std::mem::replace(&mut self.overtime, true))
        {
            self.report.stopped_by_budget = true;
            return true;
        }
        false
    }

    pub(crate) fn timed_out(&mut self) -> bool {
        if let Some(timeout) = self.config.timeout_duration()
            && self.started.elapsed() > timeout
        {
            self.report.status = Status::TimedOut;
            return true;
        }
        false
    }

    /// The random and targeted phases share the timeout and discard rules.
    fn timed_out_or_gave_up(&mut self, discarded: u64, tests: u64) -> bool {
        if self.timed_out() {
            return true;
        }
        let max_discards = (self.config.max_discard_ratio * tests as f64).max(0.0) as u64;
        if discarded > max_discards {
            self.report.status = Status::GaveUp;
            return true;
        }
        false
    }

    /// The targeted phase's summary after `iterations`, once the pool has a best.
    pub(super) fn target_summary(&self, iterations: u64) -> Option<TargetSummary> {
        let (best_score, best) = self.pool.best.as_ref()?;
        Some(TargetSummary {
            scored: self.saw_score,
            iterations,
            improvements: self.pool.improvements,
            best_score: *best_score,
            best_debug: cap(format!("{best:?}"), self.config.report.truncate_debug_at),
        })
    }

    /// The random phase: draw, test, keep, until a stopping rule fires.
    pub(super) fn random_search(&mut self) {
        while self.wants_more() {
            let iteration = self.next_iteration();
            let point = ReplayPoint { seed: self.report.seed, iteration };
            let Some(input) = self.draw_at(point, crate::report::Origin::Random) else {
                continue;
            };
            let tested = self.test(&input);
            if tested.passed() {
                self.keep(input.value, &tested);
            }
        }
    }

    /// Keep a passing input as a seed for mutation when its score improves
    /// the pool, or when guided search is on and it reached new coverage.
    /// Returns whether it was kept.
    pub fn keep(&mut self, value: G::Value, tested: &Tested) -> bool {
        if !tested.passed() {
            return false;
        }
        let guided = self.guided();
        let by_score = tested.score.is_some_and(|s| self.pool.improves(s));
        if by_score {
            self.note_seed(&value);
            self.pool.add(value, tested.score.unwrap_or(0.0));
            true
        } else if tested.novel() && guided {
            self.note_seed(&value);
            self.pool.add_forced(value, tested.score.unwrap_or(0.0));
            true
        } else {
            false
        }
    }

    /// Keep an input as a seed with `score`, whatever the pool's threshold.
    pub fn keep_always(&mut self, value: G::Value, score: f64) {
        self.note_seed(&value);
        self.pool.add_forced(value, score);
    }

    /// Pick a seed to mutate, weighted by score; each seed has a budget of
    /// picks. `None` when the pool is empty or every budget is spent.
    pub fn pool_pick(&mut self) -> Option<G::Value> {
        self.pool.pick(&mut self.rng).map(|seed| seed.value)
    }

    /// The targeted phase: mutate the best-scoring inputs to push the score
    /// up, looking for a failure along the way.
    pub(super) fn targeted_search(&mut self) {
        if self.pool.is_empty() {
            return;
        }
        let target_tests = self.config.target.tests;
        let explore = self.config.target.explore;
        let mut iterations = 0u64;

        while iterations < target_tests {
            // The run's discard limit, `max_discard_ratio * tests`, on the run's discards:
            // the phase used to count its own against its own budget, so a run could pass
            // with many times the documented number of discards (#102).
            if self.timed_out_or_gave_up(self.report.discarded, self.config.tests) {
                break;
            }
            iterations += 1;
            let iteration = self.next_iteration();
            let input = if u01(&mut self.rng) < explore {
                let point = ReplayPoint { seed: self.report.seed, iteration };
                match self.draw_at(point, crate::report::Origin::Explore) {
                    Some(input) => input,
                    None if self.report.status != Status::Passed => break,
                    None => continue,
                }
            } else {
                let Some(seed) = self.pool.pick(&mut self.rng) else { break };
                match self.mutate_at(&seed.value, iteration) {
                    Some(input) => input,
                    None if self.report.status != Status::Passed => break,
                    None => continue,
                }
            };
            let tested = self.test(&input);
            if tested.failed() {
                if self.carry_on() {
                    continue;
                }
                break;
            }
            if tested.discarded() {
                continue;
            }
            self.keep(input.value, &tested);
        }

        if let Some(summary) = self.target_summary(iterations) {
            self.report.target = Some(summary);
        }
    }
}
