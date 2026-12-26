use super::{accounting, Block, BlockDriver, Context, Entry, ProtocolState, Round, Step};
use crate::ksummarization::{
    abstraction::{Exit, Tracker},
    crossing::{Candidates, Crossing, Plan},
    Partition,
};
use crate::Config;
use indexmap::IndexSet;
use std::fmt::Debug;
use std::hash::Hash;
use std::sync::{Arc, Mutex};

/// Work done by Must over all inputs to one block of a partition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockStats {
    pub block: Block,
    /// Number of joint states supplied, including cache hits.
    pub inputs: usize,
    /// Inputs answered from a previously computed block summary.
    pub cache_hits: usize,
    /// Cache hits served by a summary stored under a different PID labelling.
    pub symmetry_hits: usize,
    /// Cache hits served by a summary discovered at another round offset.
    pub translated_hits: usize,
    /// Actual calls to Must. One uncached input may require zero or more plans.
    pub verifications: usize,
    /// Verifications of an explicit assignment of crossing receivers.
    pub crossing_plans: usize,
    /// Completed block executions before merging equal states.
    pub execs: usize,
    /// States passed to the next block or returned at the final cut.
    pub retained: usize,
    pub blocked: usize,
    pub pruned: usize,
}

impl BlockStats {
    /// Number of fresh verifications, each of which can explore many executions.
    pub fn must_runs(&self) -> usize {
        self.verifications
    }
}

/// The exits and actual exploration work for one block or partition.
#[derive(Clone, Debug)]
pub struct BlockExploration<S, R> {
    /// If symbolic analysis ruled out the partition, the absolute boundary
    /// that cannot be crossed. No blocks were run or counted as pruned.
    pub impossible_boundary: Option<usize>,
    /// PID-ordered joint states at the final cut. Order is unspecified.
    pub outcomes: Vec<ProtocolState<S, R>>,
    /// Total completed Must executions, including intermediate blocks.
    pub execs: usize,
    /// Locally blocked attempts, including protocol assumptions. A wait in an
    /// isolated block need not be a deadlock of the full protocol.
    pub blocked: usize,
    /// Attempts rejected because a worker could no longer satisfy the plan.
    pub pruned: usize,
    /// Per-block counts in execution order.
    pub blocks: Vec<BlockStats>,
}

impl<S, R> BlockExploration<S, R> {
    /// Fresh verifications across all blocks in this result.
    pub fn must_runs(&self) -> usize {
        self.blocks.iter().map(BlockStats::must_runs).sum()
    }

    /// Previously computed summaries used across all blocks in this result.
    pub fn cache_hits(&self) -> usize {
        self.blocks.iter().map(|b| b.cache_hits).sum()
    }

    /// Subset of cache hits requiring PID renaming, including any hits
    /// that also required round translation.
    pub fn symmetry_hits(&self) -> usize {
        self.blocks.iter().map(|b| b.symmetry_hits).sum()
    }
}

enum ReceiverSelection<R> {
    Fixed(Arc<Plan<R>>),
    WithinMust(Candidates<R>),
}

impl<R: Round> BlockDriver<R> {
    /// Explore one block outside the model checker. Each replay starts from a
    /// fresh copy of the input. Equal exits remain separate.
    pub fn explore_from<S, M>(
        &self,
        config: Config,
        initial: ProtocolState<S, R>,
        block: Block,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> BlockExploration<S, R>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let step = Arc::new(step);
        self.compose(initial, &[block], |inputs, work| {
            let crossings = Crossing::internal(&self.axis, &work.block);
            self.verify_inputs::<Vec<_>, _, _>(&config, inputs, work, &step, &crossings, false)
                .into_iter()
                .map(|exit| exit.joint)
                .collect()
        })
    }

    /// Compose an entire partition without merging equal states. Each predecessor
    /// execution starts its own verification of the next block. Iteration limits,
    /// message loss budgets and named choice histories are local to those
    /// verifications. Use the full-program explorer to classify global deadlocks.
    pub fn explore_partition<S, M>(
        &self,
        config: Config,
        initial: ProtocolState<S, R>,
        partition: &Partition,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> BlockExploration<S, R>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let step = Arc::new(step);
        self.compose(initial, self.blocks(partition), |inputs, work| {
            let crossings = Crossing::internal(&self.axis, &work.block);
            self.verify_inputs::<Vec<_>, _, _>(&config, inputs, work, &step, &crossings, false)
                .into_iter()
                .map(|exit| exit.joint)
                .collect()
        })
    }

    /// Like [`Self::explore_partition`], merging equal joint states at each
    /// block exit. Each retained state starts one verification of the next
    /// block. Final states are unique within this partition.
    ///
    /// Equality includes every PID's state, full round and termination status.
    /// Use this for reachability when those fields determine future behavior.
    /// Path multiplicities are discarded. No states are reused across cuts,
    /// partitions or passes.
    pub fn explore_partition_dedup<S, M>(
        &self,
        config: Config,
        initial: ProtocolState<S, R>,
        partition: &Partition,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> BlockExploration<S, R>
    where
        S: Clone + Debug + Eq + Hash + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let step = Arc::new(step);
        self.compose(initial, self.blocks(partition), |inputs, work| {
            let crossings = Crossing::internal(&self.axis, &work.block);
            self.verify_inputs::<IndexSet<_>, _, _>(&config, inputs, work, &step, &crossings, false)
                .into_iter()
                .map(|exit| exit.joint)
                .collect()
        })
    }

    pub(in crate::ksummarization) fn blocks<'a>(&self, partition: &'a Partition) -> &'a [Block] {
        assert_eq!(
            partition.mask().len(),
            self.axis.size() - 1,
            "partition and axis sizes differ"
        );
        partition.blocks()
    }

    pub(in crate::ksummarization) fn compose<S>(
        &self,
        initial: ProtocolState<S, R>,
        blocks: &[Block],
        mut expand: impl FnMut(Vec<ProtocolState<S, R>>, &mut BlockStats) -> Vec<ProtocolState<S, R>>,
    ) -> BlockExploration<S, R> {
        self.validate(&initial, &blocks[0]);
        let mut outcomes = vec![initial];
        let mut counts = Vec::with_capacity(blocks.len());

        for block in blocks {
            let mut work = BlockStats {
                block: block.clone(),
                inputs: outcomes.len(),
                ..BlockStats::default()
            };
            outcomes = expand(outcomes, &mut work);
            work.retained = outcomes.len();
            counts.push(work);
        }
        BlockExploration {
            impossible_boundary: None,
            outcomes,
            execs: counts.iter().map(|b| b.execs).sum(),
            blocked: counts.iter().map(|b| b.blocked).sum(),
            pruned: counts.iter().map(|b| b.pruned).sum(),
            blocks: counts,
        }
    }

    // Collect on completion to avoid buffering duplicate executions. Ordinary
    // exploration shares one collector across a cut. A summary uses one per key.
    pub(in crate::ksummarization) fn verify_inputs<Exits, S, M>(
        &self,
        config: &Config,
        inputs: impl IntoIterator<Item = ProtocolState<S, R>>,
        work: &mut BlockStats,
        step: &Arc<
            impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
                + Send
                + Sync
                + 'static
                + ?Sized,
        >,
        crossings: &[Crossing<R>],
        track_moves: bool,
    ) -> Vec<Exit<S, R>>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
        Exits: Default + Extend<Exit<S, R>> + IntoIterator<Item = Exit<S, R>> + Send + 'static,
    {
        let exits = Arc::new(Mutex::new(Exits::default()));
        let block = work.block.clone();
        let mut verify = |input: &ProtocolState<S, R>, selection: ReceiverSelection<R>| {
            work.verifications += 1;
            work.crossing_plans += usize::from(
                matches!(selection, ReceiverSelection::Fixed(_)) && !crossings.is_empty(),
            );
            let initial = Mutex::new(input.clone());
            let driver = self.clone();
            let step = step.clone();
            let block = block.clone();
            let output = exits.clone();
            let (stats, pruned) = accounting::verify_runs(config, 0, move || {
                let state = initial.lock().unwrap().clone();
                let step = step.clone();
                let moves = track_moves.then(|| Tracker::new(state.processes.len()));
                let recorder = moves.clone();
                let run = move |s: &mut S, r: R, entry: Entry<R, M>, ctx: &mut Context<S, R, M>| {
                    let action = step(s, r, entry, ctx);
                    match &recorder {
                        Some(recorder) => recorder.record(ctx.pid(), r, action),
                        None => action,
                    }
                };
                let plan = match &selection {
                    ReceiverSelection::Fixed(plan) => plan.clone(),
                    ReceiverSelection::WithinMust(candidates) => Arc::new(candidates.choose()),
                };
                let exit = driver.run_input(state, block.end, plan, run);
                output
                    .lock()
                    .unwrap()
                    .extend(std::iter::once(Exit::new(exit, moves)));
            });
            work.execs += stats.execs;
            work.blocked += stats.block - pruned;
            work.pruned += pruned;
        };
        for input in inputs {
            let Some(candidates) = Candidates::new(crossings, &self.axis, &block, &input) else {
                continue;
            };
            if !crossings.is_empty() && !config.predetermined_choices.is_empty() {
                // Keep one Must verification so first-use thread indices of
                // named choices remain frozen across all receiver assignments.
                verify(&input, ReceiverSelection::WithinMust(candidates));
            } else {
                for plan in candidates.plans() {
                    verify(&input, ReceiverSelection::Fixed(Arc::new(plan)));
                }
            }
        }
        let retained = std::mem::take(&mut *exits.lock().unwrap());
        retained.into_iter().collect()
    }
}
