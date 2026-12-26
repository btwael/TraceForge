//! Explore each exact partition from the initial state in one verification.

pub(super) mod accounting;
mod partition;

pub use partition::Partition;

use super::{
    crossing::Plan, Axis, BlockDriver, Bounds, Context, Entry, Outcome, Pid, ProcessState, Round,
    Step,
};
use crate::Config;
use std::fmt::Debug;
use std::sync::Arc;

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
        assert!(processes > 0, "a protocol needs at least one process");
        Self { processes, bounds }
    }

    /// Keep all coordinates through `dimension` when numbering positions.
    pub fn split_by(self, dimension: R::Dim) -> PartitionExplorer<R> {
        PartitionExplorer {
            driver: BlockDriver::new(Axis::new(self.bounds, dimension)),
            processes: self.processes,
        }
    }
}

/// Explore the bounded protocol in order of increasing maximum block length.
pub struct PartitionExplorer<R: Round> {
    driver: BlockDriver<R>,
    processes: usize,
}

impl<R: Round> PartitionExplorer<R> {
    pub fn axis(&self) -> &Axis<R> {
        self.driver.axis()
    }

    /// Generate only partitions whose longest block has exactly `k + 1` positions.
    /// Panics unless `k` is in `0..axis.size()`.
    pub fn partitions(&self, k: usize) -> impl Iterator<Item = Partition> {
        partition::partitions(self.axis().size(), k)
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
        let all = (0..self.axis().size()).flat_map(|k| self.partitions(k));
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
            let part = partition.clone();
            let run = move || {
                let plan = Plan::partition(driver.axis(), &part, processes);
                let init = init.clone();
                let step = step.clone();
                let results = driver.run_planned(
                    processes,
                    move |pid| ProcessState {
                        state: init(pid),
                        round: R::initial(),
                        status: None,
                    },
                    driver.axis().size(),
                    Arc::new(plan),
                    move |state, round, entry, ctx| step(state, round, entry, ctx),
                );
                let outcomes = results
                    .into_outcomes()
                    .expect("full partition must terminate");
                check(&part, &outcomes);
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
