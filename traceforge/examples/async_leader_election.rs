//! Asynchronous leader election with three processes and two phases per ballot.
//!
//!     cargo run -p traceforge --example async_leader_election
//!     cargo run -p traceforge --example async_leader_election -- 1 --strict
//!     cargo run -p traceforge --example async_leader_election -- 1 --split
//!     cargo run -p traceforge --example async_leader_election -- 1 --pass 1
//!     cargo run -p traceforge --example async_leader_election -- 1 --blocks
//!     cargo run -p traceforge --example async_leader_election -- 1 --blocks --dedup
//!     cargo run -p traceforge --example async_leader_election -- 1 --compare
//!     cargo run --release -p traceforge --example async_leader_election -- 1 --summarize
//!     cargo run -p traceforge --example async_leader_election -- 1 --summarize --compare
//!     cargo run -p traceforge --example async_leader_election -- 1 --symmetry --compare
//!     cargo run -p traceforge --features symbolic --example async_leader_election -- 1 --plan
//!     cargo run -p traceforge --features symbolic --example async_leader_election -- 1 --prune --compare
//!     cargo run --release -p traceforge --features symbolic --example async_leader_election -- 2 --prune --symmetry --compare
//!
//! The optional argument bounds absolute ballots. Start with one because two
//! already have over 22 million maximal graphs. By default a listener can
//! adopt a future New or Ack. With --strict it requires exactly its own round.
//! --split runs all exact passes on the phase axis. --pass k runs only
//! partitions whose longest block contains k + 1 consecutive phases.
//! --blocks explores one block at a time. The explorer plans which processes
//! receive across required boundaries. --dedup merges equal joint exits at
//! each cut. --compare checks both modes against each other, per partition.
//! --summarize enables deduplication and shares exact block summaries across
//! partitions and passes. Add --compare to compare against deduplication alone.
//! Each process logs absolute ballot numbers, so summaries must preserve them.
//! With the symbolic feature, --plan only checks the reception rules in Z3.
//! --prune enables summaries and skips impossible partitions. With --prune,
//! --compare also runs the unpruned summary explorer as a reference.
//! --symmetry enables summary reuse under process renaming. With --symmetry,
//! --compare checks the full PID-labelled outcomes against ordinary summaries,
//! applying --prune to both explorers when requested.

use traceforge::ksummarization::*;
use traceforge::{nondet, verify, Config};

#[path = "async_leader_election/blocks.rs"]
mod blocks;

const N: usize = 3;

#[derive(RoundDimension, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Phase {
    New,
    Ack,
}

#[derive(Round, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct LeaderRound {
    ballot: usize,
    phase: Phase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct State {
    leader: Option<Pid>,
    log: Vec<(usize, Pid)>,
}

// Every process follows the same protocol and only compares PIDs for equality.
// Both the current candidate and all recorded leaders follow the PID renaming.
impl ProcessSymmetry for State {
    fn rename_pids(&mut self, permutation: &[Pid]) {
        self.leader = self.leader.map(|pid| permutation[pid]);
        for (_, leader) in &mut self.log {
            *leader = permutation[*leader];
        }
    }
}

// A New listener can catch up to any future stamp. Ack is always exact.
// The attribute generates accepts_policy() from the same concrete predicate.
#[cfg_attr(feature = "symbolic", reception)]
fn accepts<const STRICT: bool>(local: LeaderRound, remote: LeaderRound) -> bool {
    remote == local || (!STRICT && local.phase == Phase::New && remote > local)
}

fn step<const STRICT: bool>(
    state: &mut State,
    round: LeaderRound,
    entry: Entry<LeaderRound, Pid>,
    ctx: &mut Context<State, LeaderRound, Pid>,
) -> Step<State, LeaderRound, Pid> {
    // A listener can land in either phase. The proposal has already been
    // consumed and cannot be counted a second time towards an Ack quorum.
    if let Entry::CatchUp(batch) = entry {
        state.leader = Some(batch[0].payload);
        if round.phase == Phase::New {
            return Step::Tick;
        }
    }

    match round.phase {
        Phase::New => {
            if nondet() {
                let me = ctx.pid();
                state.leader = Some(me);
                // The reference protocol sends to itself as well as its peers.
                for dst in ctx.processes() {
                    ctx.send(dst, me);
                }
                Step::Tick
            } else {
                ctx.collect(0, 1, accepts::<STRICT>)
                    .otherwise(|state, batch| {
                        state.leader = batch.first().map(|message| message.payload);
                        Next::Tick
                    })
            }
        }
        Phase::Ack => {
            let Some(leader) = state.leader else {
                return Step::Advance(LeaderRoundDim::Ballot);
            };
            for dst in ctx.processes() {
                ctx.send(dst, leader);
            }

            // A timeout or disagreement is legal and leaves the log unchanged.
            ctx.collect(0, N - 1, accepts::<STRICT>)
                .otherwise(move |state, batch| {
                    if batch.len() > N / 2 && batch.iter().all(|m| m.payload == leader) {
                        state.log.push((round.ballot + 1, leader));
                    }
                    Next::Advance(LeaderRoundDim::Ballot)
                })
        }
    }
}

fn agreement<'a>(states: impl Iterator<Item = &'a State>) -> bool {
    // Every pair of log entries for the same ballot must agree on the leader.
    let mut elected = std::collections::BTreeMap::new();
    for state in states {
        for &(ballot, leader) in &state.log {
            let previous = elected.entry(ballot).or_insert(leader);
            if *previous != leader {
                return false;
            }
        }
    }
    true
}

fn check_agreement(results: &[Outcome<State, LeaderRound>]) {
    traceforge::assert(agreement(results.iter().map(|p| &p.state)));
}

#[derive(Default)]
struct Options {
    split: bool,
    pass: Option<usize>,
    blocks: bool,
    dedup: bool,
    summarize: bool,
    symmetry: bool,
    prune: bool,
    plan: bool,
    compare: bool,
}

fn election<const STRICT: bool>(ballots: usize, options: Options) {
    let by_block = options.blocks || options.dedup || options.summarize || options.compare;
    // Print per-block totals instead of restarting the progress counter
    // for each input or crossing plan.
    let config = if by_block {
        Config::builder().with_progress_report(usize::MAX).build()
    } else {
        Config::builder().build()
    };
    let bounds = Bounds::new([ballots, 2]);
    let init = |_| State::default();
    if !options.split && options.pass.is_none() && !by_block {
        let driver = Driver::new(N, bounds);
        let stats = verify(config, move || {
            check_agreement(&driver.run(init, step::<STRICT>));
        });
        println!("{} executions, {} blocked", stats.execs, stats.block);
        return;
    }

    let explorer = SplitExplorer::new(N, bounds).split_by(LeaderRoundDim::Phase);
    if by_block {
        blocks::run::<STRICT>(config, explorer, options);
        return;
    }
    let check = |_: &Partition, results: &[Outcome<State, LeaderRound>]| check_agreement(results);
    let stats = if let Some(k) = options.pass {
        explorer.verify_pass(k, config, init, step::<STRICT>, check)
    } else {
        explorer.verify(config, init, step::<STRICT>, check)
    };
    for part in stats.partitions {
        println!(
            "k={}  blocks {:?}  {} executions, {} blocked, {} pruned",
            part.partition.k(),
            part.partition.blocks(),
            part.execs,
            part.block,
            part.pruned
        );
    }
    println!(
        "{} executions, {} blocked, {} pruned",
        stats.execs, stats.block, stats.pruned
    );
}

fn main() {
    let mut ballots = 1;
    let mut strict = false;
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--strict" => strict = true,
            "--split" => options.split = true,
            "--blocks" => options.blocks = true,
            "--dedup" => options.dedup = true,
            "--summarize" => options.summarize = true,
            "--symmetry" => {
                options.summarize = true;
                options.symmetry = true;
            }
            "--abstract-rounds" => {
                eprintln!("--abstract-rounds cannot translate absolute ballot numbers in election logs. Use --summarize for exact reuse.");
                std::process::exit(2);
            }
            "--prune" | "--plan" => {
                if !cfg!(feature = "symbolic") {
                    eprintln!("{arg} requires --features symbolic before --example");
                    std::process::exit(2);
                }
                options.summarize = true;
                options.prune = true;
                options.plan |= arg == "--plan";
            }
            "--compare" => options.compare = true,
            "--pass" => {
                let k = args
                    .next()
                    .expect("expected k after --pass")
                    .parse()
                    .expect("expected a nonnegative pass number");
                options.pass = Some(k);
            }
            _ => {
                ballots = arg.parse().expect(
                    "expected ballots, --strict, --split, --pass k, --blocks, --dedup, --summarize, --symmetry, --plan, --prune or --compare",
                )
            }
        }
    }
    if strict {
        election::<true>(ballots, options);
    } else {
        election::<false>(ballots, options);
    }
}
