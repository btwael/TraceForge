//! Phase-block execution and comparison of reachable joint states.

use super::*;
use std::collections::HashSet;
use std::time::{Duration, Instant};

type Joint = ProtocolState<State, LeaderRound>;
type Exploration = BlockExploration<State, LeaderRound>;

#[derive(Default)]
struct Totals {
    elapsed: Duration,
    must_runs: usize,
    crossing_plans: usize,
    cache_hits: usize,
    symmetry_hits: usize,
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
        show_symmetry: bool,
    ) -> HashSet<Joint> {
        if let Some(b) = result.impossible_boundary {
            self.skipped += 1;
            println!(
                "{mode:<7} {:>2}  Skipped {:?}, no reception can cross boundary {b}",
                part.k(),
                part.blocks()
            );
        }
        for b in &result.blocks {
            self.crossing_plans += b.crossing_plans;
            let extra = if show_symmetry {
                format!(" {:>7}", b.symmetry_hits)
            } else {
                String::new()
            };
            println!(
                "{mode:<7} {:>2}  {:>3}..{:<3} {:>8} {:>6}{extra} {:>7} {:>7} {:>10} {:>10} {:>8} {:>8}",
                part.k(),
                b.block.start,
                b.block.end,
                b.inputs,
                b.cache_hits,
                b.crossing_plans,
                b.must_runs(),
                b.execs,
                b.retained,
                b.blocked,
                b.pruned
            );
        }
        self.must_runs += result.must_runs();
        self.cache_hits += result.cache_hits();
        self.symmetry_hits += result.symmetry_hits();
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
        println!("{setting} {mode}   {} crossing plans, {} Must runs, {} completed block executions, {} blocked, {} pruned, {} attempts, {:.3}s exploring",
            self.crossing_plans, self.must_runs, self.execs, self.blocked, self.pruned, self.attempts(), self.elapsed.as_secs_f64());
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
    // Keep independent tables across all passes. When comparing symmetry,
    // both tables use the same reception policy and pruning settings.
    let new_table = |enabled| {
        let mut table = SummaryExplorer::new(
            driver.clone(),
            config.clone(),
            initial.clone(),
            step::<STRICT>,
        );
        #[cfg(feature = "symbolic")]
        if options.prune && (enabled || options.symmetry) {
            table = table.with_reception(accepts_policy::<STRICT>());
        }
        if enabled && options.symmetry {
            table = table.with_process_symmetry();
        }
        table
    };
    let mut summaries = options.summarize.then(|| new_table(true));
    let mut reference =
        (options.compare && (options.prune || options.symmetry)).then(|| new_table(false));
    let setting = if options.symmetry {
        "Symmetry"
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
    let extra = if options.symmetry {
        println!(
            "SymHits counts cache hits with a different PID labelling. These are included in Hits."
        );
        " SymHits"
    } else {
        ""
    };
    println!(
        "{setting:<8} k     Block   Inputs   Hits{extra}   Plans    Runs  Completed   Retained  Blocked   Pruned"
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
                Some(off.record("off", &part, result, options.symmetry))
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
                let states = on.record("on", &part, result, options.symmetry);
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
    for (mode, totals, table) in [
        ("off", &off, reference.filter(|_| options.symmetry)),
        ("on ", &on, summaries),
    ] {
        let Some(table) = table else { continue };
        let prefix = if options.symmetry {
            format!("Symmetry {mode}   ")
        } else {
            String::new()
        };
        #[cfg(feature = "symbolic")]
        if options.prune {
            println!(
                "{prefix}Z3 checks = {}, partitions skipped before Must = {}",
                table.feasibility_checks(),
                totals.skipped
            );
        }
        if options.symmetry {
            println!(
                "{prefix}{} total cache hits including {} symmetry hits, {} stored summaries",
                totals.cache_hits,
                totals.symmetry_hits,
                table.len()
            );
        } else {
            println!(
                "{} cache hits, {} stored summaries",
                totals.cache_hits,
                table.len()
            );
        }
    }
    if options.compare && options.symmetry {
        println!("Agreement holds. All PID-labelled final states match per partition, including leaders, logs, rounds and status.");
        println!(
            "Change with symmetry = {:+} Must runs, {:+} completed block executions, {:+} attempts",
            on.must_runs as i128 - off.must_runs as i128,
            on.execs as i128 - off.execs as i128,
            on.attempts() as i128 - off.attempts() as i128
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
    fn renaming_updates_current_and_logged_leaders_but_preserves_ballots() {
        let mut state = State {
            leader: Some(2),
            log: vec![(1, 0), (2, 1), (5, 2)],
        };
        state.rename_pids(&[2, 0, 1]);
        assert_eq!(state.leader, Some(1));
        assert_eq!(state.log, [(1, 2), (2, 0), (5, 1)]);
    }

    #[test]
    fn agreement_checks_earlier_ballots_even_when_current_leaders_match() {
        let mut states = [
            State {
                leader: Some(2),
                log: vec![(1, 0), (2, 2)],
            },
            State {
                leader: Some(2),
                log: vec![(2, 2)],
            },
        ];
        assert!(agreement(states.iter()));
        states[1].log.insert(0, (1, 1));
        assert!(!agreement(states.iter()));
    }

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
        let new_table = || {
            SummaryExplorer::new(
                driver.clone(),
                config.clone(),
                initial.clone(),
                step::<false>,
            )
        };
        let mut summaries = new_table();
        let mut symmetric = new_table().with_process_symmetry();
        let mut plain_counts = HashMap::<Joint, usize>::new();
        let mut all_distinct = HashSet::new();
        for (k, completed, terminal, unique) in [(0, 3604, 3581, 80), (1, 1176, 1176, 24)] {
            let part = explorer.partitions(k).next().unwrap();
            let plain =
                driver.explore_partition(config.clone(), initial.clone(), &part, step::<false>);
            let dedup = driver.explore_partition_dedup(
                config.clone(),
                initial.clone(),
                &part,
                step::<false>,
            );
            let summary = summaries.explore_partition(&part);
            let renamed = symmetric.explore_partition(&part);
            for result in [&plain, &dedup, &summary] {
                assert_eq!(result.execs, completed);
                if k == 0 {
                    // The 23 New exits are distinct when process labels are fixed.
                    assert_eq!(
                        (result.blocks[0].retained, result.blocks[1].inputs),
                        (23, 23)
                    );
                } else {
                    // Any of the three processes can receive across this boundary.
                    assert_eq!(result.blocks[0].crossing_plans, N);
                }
            }
            if k == 0 {
                let ack = &renamed.blocks[1];
                assert_eq!((ack.inputs, ack.must_runs()), (23, 7));
                assert_eq!((ack.cache_hits, ack.symmetry_hits), (16, 16));
                assert_eq!(renamed.symmetry_hits(), 16);
            }
            assert_eq!(plain.outcomes.len(), terminal);
            let expected = plain.outcomes.iter().collect::<HashSet<_>>();
            for result in [&dedup, &summary, &renamed] {
                assert_eq!(result.outcomes.len(), unique);
                assert_eq!(result.outcomes.iter().collect::<HashSet<_>>(), expected);
            }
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
