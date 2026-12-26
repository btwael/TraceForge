//! Explore exact block partitions with the original asynchronous driver.

pub(super) mod accounting;
mod partition;

pub use partition::Partition;

use super::{Axis, Bounds, Context, Driver, Entry, Outcome, Pid, Round, Step};
use crate::{Config, ConsType};
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

/// Counts for one independent TraceForge run.
#[derive(Clone, Debug)]
pub struct PartitionStats {
    pub partition: Partition,
    pub execs: usize,
    pub block: usize,
    pub pruned: usize,
}

/// The disjoint union of the selected partitions. TraceForge's raw blocked
/// counts include false split assumptions. Here `block` counts only protocol
/// blocks and `pruned` counts attempts rejected by the partition.
#[derive(Clone, Debug, Default)]
pub struct SplitStats {
    pub execs: usize,
    pub block: usize,
    pub pruned: usize,
    pub partitions: Vec<PartitionStats>,
}

/// Configure a split without changing the protocol or its direct driver.
///
/// Here P0 waits at phase zero while P1 sends at phase one. The timeout
/// belongs to pass zero and the catch-up belongs to pass one.
///
/// ```
/// use traceforge::ksummarization::*;
/// use traceforge::Config;
///
/// #[derive(Round, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
/// struct Time { phase: usize }
///
/// let split = SplitExplorer::new(2, Bounds::<Time>::new([2])).split_by(TimeDim::Phase);
/// let stats = split.verify(
///     Config::builder().build(), |_| (),
///     |_, round, _, ctx| match (ctx.pid(), round.phase) {
///         (0, 0) => ctx.collect(0, 1, |_, _| true).otherwise(|_, _| Next::Return),
///         (1, 0) => Step::Tick,
///         (1, 1) => { ctx.send(0, ()); Step::Return }
///         _ => Step::Return,
///     },
///     |part, results| assert_eq!(part.mask(), [results[0].round.phase == 1]),
/// );
/// assert_eq!((stats.execs, stats.block), (2, 0));
/// ```
pub struct SplitExplorer<R: Round> {
    processes: usize,
    bounds: Bounds<R>,
}

impl<R: Round> SplitExplorer<R> {
    pub fn new(processes: usize, bounds: Bounds<R>) -> Self {
        Self { processes, bounds }
    }

    /// Keep all coordinates through `dimension` when numbering positions.
    pub fn split_by(self, dimension: R::Dim) -> PartitionExplorer<R> {
        PartitionExplorer {
            driver: Arc::new(Driver::new(self.processes, self.bounds.clone())),
            processes: self.processes,
            axis: Arc::new(Axis::new(self.bounds, dimension)),
        }
    }
}

/// Explore the bounded protocol in order of increasing maximum block length.
pub struct PartitionExplorer<R: Round> {
    driver: Arc<Driver<R>>,
    processes: usize,
    axis: Arc<Axis<R>>,
}

impl<R: Round> PartitionExplorer<R> {
    pub fn axis(&self) -> &Axis<R> {
        &self.axis
    }

    /// Generate only partitions whose longest block has exactly `k + 1` positions.
    /// Panics unless `k` is in `0..axis.size()`.
    pub fn partitions(&self, k: usize) -> impl Iterator<Item = Partition> {
        partition::partitions(self.axis.size(), k)
    }

    /// Run every exact pass. Each partition starts a fresh TraceForge verification
    /// under the original bounds, so an axis of size N takes 2^(N-1) runs.
    /// The check sees only complete executions matching the current partition.
    /// Iteration limits and raw execution observers apply per verification.
    pub fn verify<S, M>(
        &self,
        config: Config,
        init: impl Fn(Pid) -> S + Send + Sync + 'static,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
        check: impl Fn(&Partition, &[Outcome<S, R>]) + Send + Sync + 'static,
    ) -> SplitStats
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let all = (0..self.axis.size()).flat_map(|k| self.partitions(k));
        self.verify_partitions(all, config, init, step, check)
    }

    /// Run just exact pass `k`. Earlier passes are excluded.
    /// Panics unless `k` is in `0..axis.size()`.
    pub fn verify_pass<S, M>(
        &self,
        k: usize,
        config: Config,
        init: impl Fn(Pid) -> S + Send + Sync + 'static,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
        check: impl Fn(&Partition, &[Outcome<S, R>]) + Send + Sync + 'static,
    ) -> SplitStats
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        self.verify_partitions(self.partitions(k), config, init, step, check)
    }

    fn verify_partitions<S, M>(
        &self,
        partitions: impl Iterator<Item = Partition>,
        config: Config,
        init: impl Fn(Pid) -> S + Send + Sync + 'static,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
        check: impl Fn(&Partition, &[Outcome<S, R>]) + Send + Sync + 'static,
    ) -> SplitStats
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let init = Arc::new(init);
        let step = Arc::new(step);
        let check = Arc::new(check);
        let processes = self.processes;
        let mut stats = SplitStats::default();
        for partition in partitions {
            let driver = self.driver.clone();
            let init = init.clone();
            let step = step.clone();
            let check = check.clone();
            let policy = Arc::new(Policy::new(
                self.axis.clone(),
                partition.clone(),
                config.cons_type,
            ));
            let run = move || {
                let init = init.clone();
                let step = step.clone();
                let tracker = Arc::new(Mutex::new(CrossingTracker::new(
                    processes,
                    policy.axis.size(),
                )));
                let shared = tracker.clone();
                let worker = policy.clone();
                let results = driver.run(
                    move |pid| init(pid),
                    move |state, round, entry, ctx| {
                        if matches!(entry, Entry::CatchUp(_)) {
                            // Driver re-enters at the greatest stamp of the selected
                            // batch. Its interval contains every other selected edge.
                            let change = shared.lock().unwrap().receive(ctx.pid(), round, &worker);
                            // No lock may be held across a modeled operation.
                            match change {
                                Change::Forbidden => accounting::reject(),
                                Change::Complete => accounting::complete(),
                                Change::Pending => {}
                            }
                        }
                        let action = step(state, round, entry, ctx);
                        if matches!(action, Step::Collect(_)) {
                            shared.lock().unwrap().source[ctx.pid()] = round;
                        }
                        worker.restrict(round, action)
                    },
                );
                let matches = tracker.lock().unwrap().observed == policy.partition.mask();
                if !matches {
                    accounting::reject();
                }
                check(&policy.partition, &results);
            };
            let counts = accounting::verify(&config, partition, run);
            stats.execs += counts.execs;
            stats.block += counts.block;
            stats.pruned += counts.pruned;
            stats.partitions.push(counts);
        }
        stats
    }
}

/// The cut immediately after the local block suffices to exclude every
/// forbidden future stamp. Internal boundaries leave the inbox unchanged.
struct Policy<R: Round> {
    axis: Arc<Axis<R>>,
    partition: Partition,
    cuts: Vec<R>,
}

impl<R: Round> Policy<R> {
    fn new(axis: Arc<Axis<R>>, partition: Partition, model: ConsType) -> Self {
        // With FIFO a sender's stamps are monotone, so this removes a suffix
        // without skipping any matching predecessor. Other ordered models may
        // constrain messages from different senders, so validate after selection.
        let cuts = if matches!(model, ConsType::Bag | ConsType::FIFO) {
            partition
                .blocks()
                .iter()
                .skip(1)
                .map(|b| axis.threshold(b.start))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            axis,
            partition,
            cuts,
        }
    }

    fn restrict<S, M>(&self, round: R, action: Step<S, R, M>) -> Step<S, R, M> {
        let Step::Collect(mut request) = action else {
            return action;
        };
        // Reducing the choices of a mandatory inbox could invent a deadlock.
        // Leave those inboxes intact and reject forbidden batches on catch-up.
        if request.spec.min == 0 {
            let next = self.cuts.partition_point(|&cut| cut <= round);
            if let Some(&cut) = self.cuts.get(next) {
                let accepts = request.spec.accepts;
                request.spec.accepts =
                    Box::new(move |local, remote| remote < cut && accepts(local, remote));
            }
        }
        Step::Collect(request)
    }
}

/// Private to one replay. Process identity only recovers the round at which
/// its collect started. All processes contribute to the same crossing mask.
struct CrossingTracker<R> {
    source: Vec<R>,
    observed: Vec<bool>,
}

enum Change {
    Forbidden,
    Complete,
    Pending,
}

impl<R: Round> CrossingTracker<R> {
    fn new(processes: usize, size: usize) -> Self {
        Self {
            source: vec![R::initial(); processes],
            observed: vec![false; size - 1],
        }
    }

    fn receive(&mut self, pid: Pid, target: R, policy: &Policy<R>) -> Change {
        // Positions i -> j cross boundaries i+1 through j, at bits i..j.
        let bits = policy.axis.position(self.source[pid])..policy.axis.position(target);
        let required = policy.partition.mask();
        if required[bits.clone()].contains(&false) {
            return Change::Forbidden;
        }
        let hits = &mut self.observed[bits];
        if hits.contains(&false) {
            hits.fill(true);
            if self.observed == required {
                return Change::Complete;
            }
        }
        Change::Pending
    }
}
