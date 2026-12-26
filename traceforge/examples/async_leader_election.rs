//! Asynchronous leader election with three processes and two phases per ballot.
//!
//!     cargo run -p traceforge --example async_leader_election
//!     cargo run -p traceforge --example async_leader_election -- 1 --strict
//!     cargo run -p traceforge --example async_leader_election -- 1 --split
//!     cargo run -p traceforge --example async_leader_election -- 1 --pass 1
//!
//! The optional argument bounds absolute ballots. Start with one because two
//! already have over 22 million maximal graphs. By default a listener can
//! adopt a future New or Ack. With --strict it requires exactly its own round.
//! --split runs all exact passes on the phase axis. --pass k runs only
//! partitions whose longest block contains k + 1 consecutive phases.

use traceforge::ksummarization::*;
use traceforge::{nondet, verify, BranchingStrategy, Config};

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
    #[cfg(test)]
    trace: tests::Trace,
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
        #[cfg(test)]
        state.trace.receive(&batch);
        state.leader = Some(batch[0].payload);
        if round.phase == Phase::New {
            return Step::Tick;
        }
    }

    match round.phase {
        Phase::New => {
            if nondet() {
                #[cfg(test)]
                {
                    state.trace.proposed = true;
                }
                let me = ctx.pid();
                state.leader = Some(me);
                // The reference protocol sends to itself as well as its peers.
                for dst in ctx.processes() {
                    ctx.send(dst, me);
                }
                Step::Tick
            } else {
                ctx.collect(0, 1, |local, remote| {
                    if STRICT {
                        remote == local
                    } else {
                        remote >= local
                    }
                })
                .otherwise(|state, batch| {
                    #[cfg(test)]
                    state.trace.receive(&batch);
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
            ctx.collect(0, N - 1, |local, remote| remote == local)
                .otherwise(move |state, batch| {
                    #[cfg(test)]
                    state.trace.receive(&batch);
                    if batch.len() > N / 2 && batch.iter().all(|m| m.payload == leader) {
                        state.log.push((round.ballot + 1, leader));
                    }
                    Next::Advance(LeaderRoundDim::Ballot)
                })
        }
    }
}

fn check_agreement(results: &[Outcome<State, LeaderRound>]) {
    // Every pair of log entries for the same ballot must agree on the leader.
    let mut elected = std::collections::BTreeMap::new();
    for result in results {
        for &(ballot, leader) in &result.state.log {
            let previous = elected.entry(ballot).or_insert(leader);
            traceforge::assert(*previous == leader);
        }
    }
}

enum Mode {
    Direct,
    Split,
    Pass(usize),
}

fn election<const STRICT: bool>(config: Config, ballots: usize, mode: Mode) {
    let bounds = Bounds::new([ballots, 2]);
    let init = |_| State::default();
    if matches!(mode, Mode::Direct) {
        let driver = Driver::new(N, bounds);
        let stats = verify(config, move || {
            check_agreement(&driver.run(init, step::<STRICT>));
        });
        println!("{} executions, {} blocked", stats.execs, stats.block);
        return;
    }

    let explorer = SplitExplorer::new(N, bounds).split_by(LeaderRoundDim::Phase);
    let check = |_: &Partition, results: &[Outcome<State, LeaderRound>]| check_agreement(results);
    let stats = if let Mode::Pass(k) = mode {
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
    let mut mode = Mode::Direct;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--strict" => strict = true,
            "--split" => mode = Mode::Split,
            "--pass" => {
                let k = args
                    .next()
                    .expect("expected k after --pass")
                    .parse()
                    .expect("expected a nonnegative pass number");
                mode = Mode::Pass(k);
            }
            _ => {
                ballots = arg
                    .parse()
                    .expect("expected the number of ballots, --strict, --split, or --pass k")
            }
        }
    }
    let config = Config::builder().build();
    if strict {
        election::<true>(config, ballots, mode);
    } else {
        election::<false>(config, ballots, mode);
    }
}