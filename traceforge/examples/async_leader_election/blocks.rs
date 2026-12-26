//! Phase-block execution and comparison of reachable joint states.

use super::*;
use std::collections::HashSet;
use std::time::{Duration, Instant};

type Joint = ProtocolState<State, LeaderRound>;
type Exploration = BlockExploration<State, LeaderRound>;

// A graph satisfying several possible crossings must still count only once.
fn completed(result: &Exploration) -> (usize, Vec<(Block, usize)>) {
    let blocks = result
        .blocks
        .iter()
        .map(|b| (b.block.clone(), b.execs))
        .collect();
    (result.execs, blocks)
}

#[derive(Default)]
struct Totals {
    elapsed: Duration,
    must_runs: usize,
    witness_plans: usize,
    cache_hits: usize,
    execs: usize,
    blocked: usize,
    pruned: usize,
    skipped: usize,
    retained: usize,
    // This union is for reporting only. No set is reused to explore a partition.
    finals: HashSet<Joint>,
}

impl Totals {
    fn record(
        &mut self,
        mode: &str,
        part: &Partition,
        result: Exploration,
        show_witness: bool,
    ) -> HashSet<Joint> {
        if let Some(b) = result.impossible_boundary {
            self.skipped += 1;
            println!(
                "{mode:<6} {:>2}  Skipped {:?}, no reception can cross boundary {b}",
                part.k(),
                part.blocks()
            );
        }
        for b in &result.blocks {
            self.witness_plans += b.witness_plans;
            let extra = if show_witness {
                format!(" {:>7} {:>7}", b.witness_plans, b.must_runs())
            } else {
                String::new()
            };
            println!(
                "{mode:<6} {:>2}  {:>3}..{:<3} {:>8} {:>6} {:>10} {:>10} {:>8} {:>8}{extra}",
                part.k(),
                b.block.start,
                b.block.end,
                b.inputs,
                b.cache_hits,
                b.execs,
                b.retained,
                b.blocked,
                b.pruned
            );
        }
        self.must_runs += result.must_runs();
        self.cache_hits += result.cache_hits();
        self.execs += result.execs;
        self.blocked += result.blocked;
        self.pruned += result.pruned;
        self.retained += result.outcomes.len();
        let states: HashSet<_> = result.outcomes.into_iter().collect();
        for joint in &states {
            assert!(joint.processes.iter().all(|p| p.status.is_some()));
            assert!(
                agreement(joint.processes.iter().map(|p| &p.state)),
                "disagreement in {joint:?}"
            );
        }
        self.finals.extend(states.iter().cloned());
        states
    }

    fn attempts(&self) -> usize {
        self.execs + self.blocked + self.pruned
    }

    fn print(&self, setting: &str, mode: &str) {
        println!("{setting} {mode}   {} Must runs, {} completed block executions, {} blocked, {} pruned, {} attempts, {:.3}s exploring",
            self.must_runs, self.execs, self.blocked, self.pruned, self.attempts(), self.elapsed.as_secs_f64());
        println!(
            "            {} final outcomes across partitions, {} distinct joint final states",
            self.retained,
            self.finals.len()
        );
    }
}

pub(super) fn run<const STRICT: bool>(
    config: Config,
    explorer: PartitionExplorer<LeaderRound>,
    options: Options,
) {
    let passes = match options.pass {
        Some(k) => k..=k,
        None => 0..=explorer.axis().size() - 1,
    };
    #[cfg(feature = "symbolic")]
    if options.plan {
        let mut analysis = BlockFeasibility::new(explorer.axis(), accepts_policy::<STRICT>());
        for k in passes {
            for part in explorer.partitions(k) {
                let blocks = part.blocks();
                match analysis.check_partition(&part) {
                    Some(b) => println!("k={k}  {blocks:?}  skip (impossible boundary {b})"),
                    None => println!("k={k}  {blocks:?}  explore"),
                }
            }
        }
        println!("Z3 checks = {}, Must runs = 0", analysis.checks());
        return;
    }

    let driver = BlockDriver::new(explorer.axis().clone());
    let initial = ProtocolState::initial(N, |_| State::default());
    // Keep the table alive across the entire pass loop, including changes of k.
    let new_table = || {
        SummaryExplorer::new(
            driver.clone(),
            config.clone(),
            initial.clone(),
            step::<STRICT>,
        )
    };
    let mut summaries = options.summarize.then(new_table);
    let mut reference = (options.compare && (options.prune || options.witness)).then(new_table);
    #[cfg(feature = "symbolic")]
    if options.prune {
        let prune = |s: SummaryExplorer<_, _, _>| s.with_reception(accepts_policy::<STRICT>());
        summaries = summaries.map(prune);
        if options.witness {
            reference = reference.map(prune);
        }
    }
    let setting = if options.witness {
        summaries = summaries.map(SummaryExplorer::with_witnesses);
        "Witness"
    } else if options.prune {
        "Prune"
    } else if options.summarize {
        "Reuse"
    } else {
        "Dedup"
    };
    let enabled = options.dedup || options.summarize;
    let mut off = Totals::default();
    let mut on = Totals::default();
    println!("Phase axis   New and Ack alternate from position 0");
    if options.summarize {
        println!("Boundary deduplication enabled. Reuse applies across partitions and passes.");
    }
    let extra = if options.witness {
        "   Plans    Runs"
    } else {
        ""
    };
    println!(
        "{setting:<7} k     Block   Inputs   Hits  Completed   Retained  Blocked   Pruned{extra}"
    );
    for k in passes {
        for part in explorer.partitions(k) {
            if options.summarize {
                println!("Exploring k={k}  {:?}", part.blocks());
            }
            let dedup = || {
                driver.explore_partition_dedup(
                    config.clone(),
                    initial.clone(),
                    &part,
                    step::<STRICT>,
                )
            };
            let mut expected_counts = None;
            let baseline = if !enabled || options.compare {
                let start = Instant::now();
                let result = if let Some(table) = &mut reference {
                    table.explore_partition(&part)
                } else if options.summarize {
                    dedup()
                } else {
                    driver.explore_partition(config.clone(), initial.clone(), &part, step::<STRICT>)
                };
                off.elapsed += start.elapsed();
                if options.witness {
                    expected_counts = Some(completed(&result));
                }
                Some(off.record("off", &part, result, options.witness))
            } else {
                None
            };
            if enabled || options.compare {
                let start = Instant::now();
                let result = match &mut summaries {
                    Some(table) => table.explore_partition(&part),
                    None => dedup(),
                };
                on.elapsed += start.elapsed();
                if let Some(expected) = expected_counts {
                    assert_eq!(
                        completed(&result),
                        expected,
                        "different completed counts for {part:?}"
                    );
                }
                let states = on.record("on", &part, result, options.witness);
                if let Some(expected) = baseline {
                    assert_eq!(states, expected, "different final states for {part:?}");
                }
            }
        }
    }
    if !enabled || options.compare {
        off.print(setting, "off");
    }
    if enabled || options.compare {
        on.print(setting, "on ");
    }
    if options.witness {
        println!("{} witness plans", on.witness_plans);
    }
    if let Some(table) = summaries {
        #[cfg(feature = "symbolic")]
        if options.prune {
            println!(
                "Z3 checks = {}, partitions skipped before Must = {}",
                table.feasibility_checks(),
                on.skipped
            );
        }
        println!(
            "{} cache hits, {} stored summaries",
            on.cache_hits,
            table.len()
        );
    }
    if options.compare && options.witness {
        println!("Same joint final states in every partition. Completed counts match per partition and block.");
        println!(
            "Change with witnesses = {:+} Must runs, {:+} attempts",
            on.must_runs as i128 - off.must_runs as i128,
            on.attempts() as i128 - off.attempts() as i128,
        );
    } else if options.compare {
        println!(
            "Same joint final states in every partition. {} completed block executions and {} attempts saved.",
            off.execs as i128 - on.execs as i128,
            off.attempts() as i128 - on.attempts() as i128
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[test]
    fn one_ballot_phase_blocks_preserve_all_joint_final_states() {
        let config = Config::builder().with_progress_report(usize::MAX).build();
        let bounds = Bounds::new([1, 2]);
        let init = |_| State::default();
        let reference = Driver::new(N, bounds.clone());
        let direct = Arc::new(Mutex::new(HashMap::<Joint, usize>::new()));
        let record = direct.clone();
        let stats = verify(config.clone(), move || {
            let results = reference.run(init, step::<false>);
            check_agreement(&results);
            let processes = results
                .into_iter()
                .map(|p| ProcessState {
                    state: p.state,
                    round: p.round,
                    status: Some(p.status),
                })
                .collect();
            *record
                .lock()
                .unwrap()
                .entry(ProtocolState { processes })
                .or_default() += 1;
        });
        assert_eq!((stats.execs, stats.block), (4757, 0));

        let explorer = SplitExplorer::new(N, bounds).split_by(LeaderRoundDim::Phase);
        let driver = BlockDriver::new(explorer.axis().clone());
        let initial = Joint::initial(N, init);
        let mut witnesses = SummaryExplorer::new(
            driver.clone(),
            config.clone(),
            initial.clone(),
            step::<false>,
        )
        .with_witnesses();
        let mut plain_counts = HashMap::<Joint, usize>::new();
        let mut all_distinct = HashSet::new();
        for (k, completed, terminal, unique, pruned) in
            [(0, 3604, 3581, 80, 0), (1, 1176, 1176, 24, 3581)]
        {
            let part = explorer.partitions(k).next().unwrap();
            let plain =
                driver.explore_partition(config.clone(), initial.clone(), &part, step::<false>);
            let dedup = driver.explore_partition_dedup(
                config.clone(),
                initial.clone(),
                &part,
                step::<false>,
            );
            for result in [&plain, &dedup] {
                assert_eq!(
                    (result.execs, result.blocked, result.pruned),
                    (completed, 0, pruned)
                );
                if k == 0 {
                    // Every New exit is distinct, so neither mode skips any Ack work.
                    assert_eq!(
                        (result.blocks[0].retained, result.blocks[1].inputs),
                        (23, 23)
                    );
                }
            }
            assert_eq!(plain.outcomes.len(), terminal);
            assert_eq!(dedup.outcomes.len(), unique);
            let optimized = witnesses.explore_partition(&part);
            assert_eq!(optimized.execs, completed);
            assert_eq!(
                optimized.outcomes.iter().collect::<HashSet<_>>(),
                dedup.outcomes.iter().collect::<HashSet<_>>()
            );
            if k == 1 {
                assert_eq!(optimized.blocks[0].witness_plans, N);
                assert!(optimized.pruned + optimized.blocked < pruned);
            }
            assert_eq!(
                plain.outcomes.iter().collect::<HashSet<_>>(),
                dedup.outcomes.iter().collect::<HashSet<_>>()
            );
            for joint in plain.outcomes {
                *plain_counts.entry(joint).or_default() += 1;
            }
            all_distinct.extend(dedup.outcomes);
        }
        let reference = direct.lock().unwrap();
        assert_eq!(&plain_counts, &*reference);
        assert_eq!(all_distinct.len(), 80);
        assert_eq!(all_distinct, reference.keys().cloned().collect());
    }
}
