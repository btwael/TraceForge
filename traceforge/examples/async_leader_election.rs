//! Asynchronous leader election with three processes and two phases per ballot.
//!
//!     cargo run -p traceforge --example async_leader_election
//!     cargo run -p traceforge --example async_leader_election -- 1 --strict
//!
//! The optional argument bounds absolute ballots. Start with one because two
//! already have over 22 million maximal graphs. By default a listener can
//! adopt a future New or Ack. With --strict it requires exactly its own round.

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

#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    leader: Option<Pid>,
    log: Vec<(usize, Pid)>,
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
                ctx.collect(0, 1, |local, remote| {
                    if STRICT {
                        remote == local
                    } else {
                        remote >= local
                    }
                })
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
            ctx.collect(0, N - 1, |local, remote| remote == local)
                .otherwise(move |state, batch| {
                    if batch.len() > N / 2 && batch.iter().all(|m| m.payload == leader) {
                        state.log.push((round.ballot + 1, leader));
                    }
                    Next::Advance(LeaderRoundDim::Ballot)
                })
        }
    }
}

fn election<const STRICT: bool>(ballots: usize) -> Vec<Outcome<State, LeaderRound>> {
    let driver = Driver::new(N, Bounds::new([ballots, 2]));
    let results = driver.run(|_| State::default(), step::<STRICT>);

    // Every pair of log entries for the same ballot must agree on the leader.
    let mut elected = std::collections::BTreeMap::new();
    for result in &results {
        for &(ballot, leader) in &result.state.log {
            let previous = elected.entry(ballot).or_insert(leader);
            traceforge::assert(*previous == leader);
        }
    }
    results
}

fn main() {
    let mut ballots = 1;
    let mut strict = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--strict" => strict = true,
            _ => {
                ballots = arg
                    .parse()
                    .expect("expected the number of ballots or --strict")
            }
        }
    }
    let stats = verify(
        Config::builder()
            .with_partitioned_parallelization(true)
            .with_partitioned_num_threads(6)
            .with_partitioned_branching(BranchingStrategy::RevisitQueueRayon)
            .with_iterations_until_split(5000)
            .build(),
        move || {
            if strict {
                election::<true>(ballots);
            } else {
                election::<false>(ballots);
            }
        },
    );
    println!("{} executions, {} blocked", stats.execs, stats.block);
}
