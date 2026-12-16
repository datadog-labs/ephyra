// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! The seed pool of the targeted phase: the best-scoring inputs seen so
//! far, each with an energy budget of mutations to spend on it.

use rand_core::RngCore;

use crate::source::uniform;

/// An input worth mutating.
#[derive(Clone, Debug)]
pub(crate) struct Seed<T> {
    pub value: T,
    pub score: f64,
    pub energy: u32,
    /// Coverage-guided corpus seed added via [`Pool::add_forced`]: kept across
    /// energy refills rather than permanently dropped once its initial energy
    /// budget is spent.
    pub corpus: bool,
    /// Monotonic insertion order (higher means more recently discovered).
    pub seq: u64,
}

/// A bounded collection of seeds ordered by score.
#[derive(Debug)]
pub(crate) struct Pool<T> {
    seeds: Vec<Seed<T>>,
    capacity: usize,
    energy: u32,
    next_seq: u64,
    /// The best-scoring input ever added, kept even after its energy is spent.
    pub best: Option<(f64, T)>,
    pub improvements: u64,
}

impl<T: Clone> Pool<T> {
    pub fn new(capacity: usize, energy: u32) -> Self {
        Pool {
            seeds: Vec::new(),
            capacity: capacity.max(1),
            energy: energy.max(1),
            next_seq: 0,
            best: None,
            improvements: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.seeds.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.seeds.len()
    }

    /// The lowest score among score-only seeds, if the score-only slots are full.
    fn threshold(&self) -> Option<f64> {
        let mut count = 0usize;
        let mut worst = f64::INFINITY;
        for seed in &self.seeds {
            if !seed.corpus {
                count += 1;
                if seed.score < worst {
                    worst = seed.score;
                }
            }
        }
        (count >= self.capacity).then_some(worst)
    }

    /// Whether an input with `score` would be worth adding.
    pub fn improves(&self, score: f64) -> bool {
        match self.threshold() {
            Some(worst) => score > worst,
            None => true,
        }
    }

    /// Add an input if its score beats the pool's worst score-only seed; evicts
    /// the worst score-only seed when full without displacing forced corpus
    /// seeds. Returns whether it set a new overall best.
    pub fn add(&mut self, value: T, score: f64) -> bool {
        self.improves(score) && self.insert(value, score, false)
    }

    /// Add an input regardless of its score (coverage-guided search keeps
    /// inputs for the code they reach, not for their score). Evicts the
    /// lowest-scoring (oldest on ties) corpus seed when full, and returns
    /// whether it set a new overall best.
    pub fn add_forced(&mut self, value: T, score: f64) -> bool {
        self.insert(value, score, true)
    }

    fn insert(&mut self, value: T, score: f64, corpus: bool) -> bool {
        let same_kind = self.seeds.iter().filter(|s| s.corpus == corpus).count();
        if same_kind >= self.capacity
            && let Some(worst) = self
                .seeds
                .iter()
                .enumerate()
                .filter(|(_, s)| s.corpus == corpus)
                .min_by(|(_, a), (_, b)| {
                    a.score.total_cmp(&b.score).then_with(|| {
                        if corpus { a.seq.cmp(&b.seq) } else { std::cmp::Ordering::Equal }
                    })
                })
                .map(|(i, _)| i)
        {
            self.seeds.swap_remove(worst);
        }
        let new_best = self.best.as_ref().is_none_or(|(best, _)| score > *best);
        if new_best {
            self.best = Some((score, value.clone()));
            self.improvements += 1;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.seeds.push(Seed { value, score, energy: self.energy, corpus, seq });
        new_best
    }

    /// Pick a seed to mutate, preferring high scores, and spend one unit of
    /// its energy. Score-only seeds whose energy is spent are dropped; corpus
    /// seeds added via [`add_forced`](Self::add_forced) keep their slot across
    /// refills so newly discovered coverage frontiers are not permanently
    /// evicted after a single energy round. When every seed is spent the
    /// energies are refilled so the search keeps going.
    pub fn pick(&mut self, rng: &mut impl RngCore) -> Option<Seed<T>> {
        if self.seeds.is_empty() {
            return None;
        }
        if self.seeds.iter().all(|s| s.energy == 0) {
            for seed in &mut self.seeds {
                seed.energy = self.energy;
            }
        }
        let mut ranked: Vec<usize> =
            (0..self.seeds.len()).filter(|&i| self.seeds[i].energy > 0).collect();
        ranked.sort_by(|&a, &b| {
            self.seeds[b].score.total_cmp(&self.seeds[a].score).then_with(|| {
                if self.seeds[a].corpus || self.seeds[b].corpus {
                    self.seeds[b].seq.cmp(&self.seeds[a].seq)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
        });
        let n = ranked.len() as u64;
        let total = n * (n + 1) / 2;
        let mut roll = uniform(rng, total - 1);
        let mut chosen = ranked[0];
        for (rank, &index) in ranked.iter().enumerate() {
            let weight = n - rank as u64;
            if roll < weight {
                chosen = index;
                break;
            }
            roll -= weight;
        }
        let seed = &mut self.seeds[chosen];
        seed.energy -= 1;
        let picked = seed.clone();
        if seed.energy == 0 && !seed.corpus && self.seeds.len() > 1 {
            self.seeds.swap_remove(chosen);
        }
        Some(picked)
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::Source,
    };

    #[test]
    fn keeps_the_best_and_evicts_the_worst() {
        let mut pool = Pool::new(2, 3);
        assert!(pool.add(1u8, 1.0));
        assert!(!pool.add(2, 0.5));
        assert!(pool.add(3, 2.0));
        assert!(!pool.improves(0.7), "pool is full of better seeds");
        assert!(!pool.add(4, 1.5), "added, but not a new overall best");
        assert_eq!(pool.len(), 2);
        assert!(!pool.improves(1.4) && pool.improves(1.6));
        assert_eq!(pool.best.as_ref().unwrap().0, 2.0);
        assert_eq!(pool.improvements, 2);
    }

    #[test]
    fn energy_is_spent_and_refilled() {
        let mut pool = Pool::new(4, 2);
        pool.add(1u8, 1.0);
        pool.add(2, 5.0);
        let mut rng = Source::new(1, 1);
        for _ in 0..20 {
            assert!(pool.pick(&mut rng).is_some(), "the pool never runs dry");
        }
        assert!(!pool.is_empty());
    }

    #[test]
    fn forced_corpus_seeds_survive_energy_refill() {
        let mut pool = Pool::new(4, 2);
        pool.add_forced(1u8, 0.0);
        pool.add_forced(2u8, 0.0);
        pool.add_forced(3u8, 0.0);
        let mut rng = Source::new(7, 1);
        let mut counts = [0u32; 4];
        // Across multiple full energy cycles, every forced corpus seed remains
        // in the pool and continues to be selected instead of being permanently
        // evicted after its first 2 picks.
        for _ in 0..60 {
            let picked = pool.pick(&mut rng).expect("pool never empty");
            counts[picked.value as usize] += 1;
        }
        assert_eq!(pool.len(), 3, "corpus seeds must not be retired on energy == 0");
        assert!(
            counts[1] > 2 && counts[2] > 2 && counts[3] > 2,
            "every corpus seed should be picked across refills: {counts:?}"
        );
    }

    #[test]
    fn forced_corpus_seeds_prefer_recent_discoveries_on_score_ties() {
        let mut pool = Pool::new(4, 100);
        pool.add_forced(1u8, 0.0);
        pool.add_forced(2u8, 0.0);
        pool.add_forced(3u8, 0.0);
        let mut rng = Source::new(42, 1);
        let mut counts = [0u32; 4];
        for _ in 0..60 {
            let picked = pool.pick(&mut rng).expect("pool non-empty");
            counts[picked.value as usize] += 1;
        }
        assert!(
            counts[3] > counts[1],
            "newer equal-score corpus seed should be weighted above older seed: {counts:?}"
        );
    }

    #[test]
    fn score_only_adds_do_not_evict_forced_corpus_seeds() {
        let mut pool = Pool::new(2, 4);
        pool.add_forced(10u8, 0.0);
        pool.add_forced(11u8, 0.0);

        // Filling and churning score-only slots with higher target() scores must
        // never evict forced coverage corpus seeds.
        for score in 1u8..=8 {
            pool.add(100 + score, f64::from(score) * 10.0);
        }

        let corpus_values: Vec<u8> =
            pool.seeds.iter().filter(|s| s.corpus).map(|s| s.value).collect();
        assert_eq!(corpus_values, vec![10, 11], "corpus seeds must survive score-only churn");
        let score_count = pool.seeds.iter().filter(|s| !s.corpus).count();
        assert_eq!(score_count, 2, "score-only seeds stay bounded by capacity");
    }

    #[test]
    fn forced_corpus_eviction_drops_oldest_low_score_seed() {
        let mut pool = Pool::new(2, 4);
        pool.add_forced(1u8, 0.0);
        pool.add_forced(2u8, 0.0);
        pool.add_forced(3u8, 0.0);

        let mut values: Vec<u8> = pool.seeds.iter().map(|s| s.value).collect();
        values.sort_unstable();
        assert_eq!(values, vec![2, 3], "oldest equal-score corpus seed should be evicted first");
    }
}
