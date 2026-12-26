//! Compare block exploration with and without cross-partition summary reuse.
//! Both modes deduplicate joint states at every block boundary.
//!
//!     cargo run -p traceforge --example three_phase
//!
//! A replica loads a local base (A), receives an update (B), then has a
//! chance to refresh from a snapshot (C). A full update received early
//! yields the same input to C as an on-time update. An early delta skips
//! loading the base and leaves the replica empty, a new input to C.

use std::collections::HashSet;
use traceforge::ksummarization::*;
use traceforge::{nondet, Config, ConsType};

#[derive(RoundDimension, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Phase {
    Load,
    Update,
    Refresh,
}

#[derive(Round, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Time {
    phase: Phase,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum State {
    Empty,
    Base,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Update {
    Full,
    Delta,
}

fn init(pid: Pid) -> State {
    if pid == 0 {
        State::Current
    } else {
        State::Empty
    }
}

fn apply(state: &mut State, update: Update) {
    if update == Update::Full || *state != State::Empty {
        *state = State::Current;
    }
}

fn step(
    state: &mut State,
    round: Time,
    entry: Entry<Time, Update>,
    ctx: &mut Context<State, Time, Update>,
) -> Step<State, Time, Update> {
    if ctx.pid() == 0 {
        match round.phase {
            Phase::Load => {}
            Phase::Update if nondet() => ctx.send(1, Update::Delta),
            Phase::Update | Phase::Refresh => ctx.send(1, Update::Full),
        }
        return Step::Tick;
    }

    if let Entry::CatchUp(batch) = entry {
        apply(state, batch[0].payload);
        return Step::Tick;
    }
    ctx.collect(0, 1, |local, remote| remote >= local)
        .otherwise(move |state, batch| {
            if round.phase == Phase::Load {
                *state = State::Base;
            } else if let Some(message) = batch.first() {
                apply(state, message.payload);
            }
            Next::Tick
        })
}

fn totals(mode: &str, blocks: &[BlockStats]) {
    println!(
        "Reuse {mode:<3}   {} Must runs, {} completed block executions, {} blocked, {} pruned",
        blocks.iter().map(BlockStats::must_runs).sum::<usize>(),
        blocks.iter().map(|b| b.execs).sum::<usize>(),
        blocks.iter().map(|b| b.blocked).sum::<usize>(),
        blocks.iter().map(|b| b.pruned).sum::<usize>()
    );
}

fn config() -> Config {
    // Let the refresh arrive before the update so every partition is reachable.
    Config::builder()
        .with_cons_type(ConsType::Bag)
        .with_progress_report(usize::MAX)
        .build()
}

fn phases() -> PartitionExplorer<Time> {
    SplitExplorer::new(2, Bounds::new([3])).split_by(TimeDim::Phase)
}

fn compare() -> Vec<BlockStats> {
    let explorer = phases();
    let driver = BlockDriver::new(explorer.axis().clone());
    let config = config();
    let initial = ProtocolState::initial(2, init);
    let mut summaries = SummaryExplorer::new(driver.clone(), config.clone(), initial.clone(), step);
    let mut baseline = Vec::new();
    let mut cached = Vec::new();
    let mut finals = HashSet::new();

    println!("A = Load, B = Update, C = Refresh. Unordered channels. Both modes deduplicate joint states.");
    println!(
        "Paired counts show reuse off/on. A cache miss can require several receiver assignments."
    );
    println!("k  Partition  Block  Inputs  Hits    Runs  Completed  Blocked  Pruned  Exits");
    for k in 0..explorer.axis().size() {
        for part in explorer.partitions(k) {
            let label = part
                .blocks()
                .iter()
                .map(|b| &"ABC"[b.clone()])
                .collect::<Vec<_>>()
                .join("|");
            let off = driver.explore_partition_dedup(config.clone(), initial.clone(), &part, step);
            let on = summaries.explore_partition(&part);
            assert_eq!(
                off.outcomes.iter().collect::<HashSet<_>>(),
                on.outcomes.iter().collect::<HashSet<_>>(),
                "different joint final states for {label}"
            );
            for (a, b) in off.blocks.iter().zip(&on.blocks) {
                assert_eq!((a.inputs, a.retained), (b.inputs, b.retained));
                let block = &"ABC"[b.block.clone()];
                let pair = |x, y| format!("{x}/{y}");
                println!(
                    "{k}  {label:<9}  {block:<5}  {:>6}  {:>4}  {:>6}  {:>9}  {:>7}  {:>6}  {:>5}",
                    b.inputs,
                    b.cache_hits,
                    b.must_runs(),
                    pair(a.execs, b.execs),
                    pair(a.blocked, b.blocked),
                    pair(a.pruned, b.pruned),
                    b.retained
                );
            }
            finals.extend(on.outcomes);
            baseline.extend(off.blocks);
            cached.extend(on.blocks);
        }
    }
    totals("off", &baseline);
    totals("on", &cached);
    println!(
        "{} hits, {} stored summaries. Same joint final states in every partition ({} distinct overall).",
        cached.iter().map(|b| b.cache_hits).sum::<usize>(), summaries.len(), finals.len()
    );
    cached
}

fn main() {
    compare();
}

#[test]
fn shared_prefix_and_converging_histories_reuse_summaries() {
    let hits: Vec<_> = compare()
        .into_iter()
        .filter(|b| b.cache_hits > 0)
        .map(|b| (b.block, b.inputs, b.cache_hits))
        .collect();
    assert_eq!(hits, [(0..1, 1, 1), (2..3, 2, 1)]);
}

#[test]
fn summaries_match_full_program_executions_in_each_partition() {
    use std::sync::{Arc, Mutex};

    let explorer = phases();
    let reference = Arc::new(Mutex::new(HashSet::new()));
    let record = reference.clone();
    // Run each partition from start to finish with the original driver.
    explorer.verify(config(), init, step, move |part, outcomes| {
        let processes = outcomes
            .iter()
            .map(|p| ProcessState {
                state: p.state.clone(),
                round: p.round,
                status: Some(p.status),
            })
            .collect();
        record
            .lock()
            .unwrap()
            .insert((part.mask().to_vec(), ProtocolState { processes }));
    });

    let mut summaries = SummaryExplorer::new(
        BlockDriver::new(explorer.axis().clone()),
        config(),
        ProtocolState::initial(2, init),
        step,
    );
    let mut actual = HashSet::new();
    for k in 0..explorer.axis().size() {
        for part in explorer.partitions(k) {
            let result = summaries.explore_partition(&part);
            assert!(!result.outcomes.is_empty());
            for joint in result.outcomes {
                actual.insert((part.mask().to_vec(), joint));
            }
        }
    }
    assert_eq!(actual, *reference.lock().unwrap());
}
