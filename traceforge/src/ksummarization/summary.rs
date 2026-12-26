//! Reuse exact block transitions across partitions of one bounded protocol.

use super::abstraction::{Abstraction, Exit, Origin};
use super::crossing::Crossing;
use super::symmetry::{ProcessSymmetry, Relabelling, Rename};
use super::{
    Block, BlockDriver, BlockExploration, Context, Entry, Partition, ProtocolState, Round, Step,
};
#[cfg(feature = "symbolic")]
use super::{BlockFeasibility, Reception};
use crate::{Config, ExplorationMode};
use indexmap::IndexSet;
use std::collections::{hash_map::Entry as TableEntry, HashMap};
use std::fmt::Debug;
use std::hash::Hash;
use std::sync::Arc;

type StepFn<S, R, M> =
    dyn Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M> + Send + Sync;

struct Summary<S, R> {
    origin: Option<Origin>,
    exits: Vec<Exit<S, R>>,
}

// A new block has no representative to look up, regardless of how many
// inputs have already been explored at other blocks.
type SummaryTable<S, R> = HashMap<Block, HashMap<ProtocolState<S, R>, Summary<S, R>>>;

/// Explore partitions with a shared table of exact block summaries.
///
/// Keep one explorer for all passes of the same protocol. The driver fixes the
/// axis and bounds. Each key pairs a block with its entire PID-ordered input
/// state, including each process's round and status. The block requires every
/// internal boundary to be crossed and ends at a clean cut, so neither the
/// surrounding partition nor its pass number is part of the key.
///
/// As with [boundary deduplication](BlockDriver::explore_partition_dedup),
/// use this for state reachability. All information affecting future steps
/// must be in the joint state or fixed by the protocol. Message loss budgets
/// and named choices are local to each block verification. Observers see
/// only fresh verifications. Dropping the explorer releases the table.
///
/// In this three-phase protocol, `A|B|C` and `A|BC` share the first block.
/// Only `A|BC` can accept a message from C while collecting in B.
///
/// ```
/// use traceforge::ksummarization::*;
/// use traceforge::Config;
///
/// #[derive(Round, Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
/// struct Time { phase: usize }
///
/// let split = SplitExplorer::new(2, Bounds::<Time>::new([3])).split_by(TimeDim::Phase);
/// let driver = BlockDriver::new(split.axis().clone());
/// let mut summaries = SummaryExplorer::new(
///     driver, Config::default(), ProtocolState::initial(2, |_| ()),
///     |_, t, _, ctx| match (ctx.pid(), t.phase) {
///         (0, 1) => ctx.collect(0, 1, |_, _| true).otherwise(|_, _| Next::Tick),
///         (1, 2) => { ctx.send(0, ()); Step::Tick }
///         _ => Step::Tick,
///     },
/// );
/// let closed = summaries.explore_partition(&split.partitions(0).next().unwrap());
/// assert_eq!((closed.must_runs(), closed.cache_hits()), (3, 0));
/// let crossed = summaries.explore_partition(&split.partitions(1).next().unwrap());
/// assert_eq!((crossed.must_runs(), crossed.cache_hits()), (2, 1));
/// assert_eq!(crossed.outcomes.len(), 1);
/// ```
pub struct SummaryExplorer<S, R: Round, M> {
    driver: BlockDriver<R>,
    config: Config,
    initial: ProtocolState<S, R>,
    step: Arc<StepFn<S, R, M>>,
    table: SummaryTable<S, R>,
    rename: Option<Rename<S>>,
    abstraction: Option<Abstraction>,
    crossings: HashMap<Block, Vec<Crossing<R>>>,
    #[cfg(feature = "symbolic")]
    feasibility: Option<BlockFeasibility>,
}

impl<S, R, M> SummaryExplorer<S, R, M>
where
    S: Clone + Debug + Eq + Hash + Send + 'static,
    R: Round,
    M: Clone + Debug + PartialEq + Send + 'static,
{
    /// Create an empty table for a fixed protocol, configuration and initial state.
    ///
    /// # Panics
    ///
    /// Panics for estimation or iteration-limited configurations. A partial
    /// verification cannot establish a complete set of successors.
    pub fn new(
        driver: BlockDriver<R>,
        config: Config,
        initial: ProtocolState<S, R>,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        assert!(
            config.mode == ExplorationMode::Verification && config.max_iterations.is_none(),
            "summary reuse requires exhaustive verification without an iteration limit"
        );
        Self {
            driver,
            config,
            initial,
            step: Arc::new(step),
            table: HashMap::new(),
            rename: None,
            abstraction: None,
            crossings: HashMap::new(),
            #[cfg(feature = "symbolic")]
            feasibility: None,
        }
    }

    /// Share a block summary across simultaneous renamings of all processes.
    ///
    /// Exact PID-labelled keys are the default. When enabled, the first
    /// labelling encountered represents its entire class. On a hit, restore
    /// every exit to the caller's labels before boundary deduplication.
    /// Crossing plans still run on concrete inputs and only their union
    /// is shared. Searching the permutations can take factorial time, so
    /// this is intended for small process counts.
    ///
    /// # Protocol requirement
    ///
    /// Renaming PIDs must preserve the set of block transitions, including
    /// the effects of messages, choices and local assertions. The explorer
    /// cannot infer this from Rust callbacks. A distinguished coordinator,
    /// numeric PID tie-breaking or asymmetric per-process choices can
    /// violate this requirement. See [`ProcessSymmetry`] for the local
    /// state's contribution to a renaming.
    pub fn with_process_symmetry(mut self) -> Self
    where
        S: ProcessSymmetry,
    {
        assert!(
            self.is_empty() && self.rename.is_none(),
            "enable process symmetry once, before exploring partitions"
        );
        self.rename = Some(S::rename_pids);
        self
    }

    /// Reuse a block at another offset of one coordinate on the split axis.
    /// All PID-ordered local states, relative rounds and statuses still matter.
    /// Outgoing actions are evaluated at the new offset under the real bounds.
    ///
    /// # Protocol requirement
    ///
    /// Opt in only when shifting this coordinate preserves the protocol's
    /// choices, messages, state updates and reception rule. Local state is
    /// copied unchanged, so recording the absolute coordinate in a log
    /// violates this requirement. Explicit jump targets must shift by the
    /// same amount.
    /// The explorer cannot infer translation invariance from Rust callbacks.
    /// Blocks spanning a carry to an outer coordinate always use exact keys.
    pub fn with_round_abstraction(mut self, dimension: R::Dim) -> Self {
        assert!(
            self.is_empty() && self.abstraction.is_none(),
            "set round abstraction once, before exploring partitions"
        );
        self.abstraction = Some(Abstraction::new(self.driver.axis(), dimension));
        self
    }

    /// Apply a common reception rule to every collect and use its symbolic
    /// form to skip partitions with an impossible crossing. The rule is
    /// intersected with each collect's filter, so local checks can be stricter.
    /// Use the same rule as the original protocol to preserve its behavior.
    ///
    /// Only completed joint states are compared. A skipped partition produces
    /// no execution callbacks, assertions, local waits or incomplete traces.
    /// Call once on a fresh explorer, before computing any summaries.
    #[cfg(feature = "symbolic")]
    pub fn with_reception(mut self, policy: Reception<R>) -> Self {
        assert!(
            self.is_empty() && self.feasibility.is_none(),
            "set the reception policy once, before exploring partitions"
        );
        self.feasibility = Some(BlockFeasibility::new(self.driver.axis(), policy));
        // The solver stays on the explorer thread. Only the concrete predicate
        // is captured by the worker, including for state-dependent collects.
        let step = self.step;
        let accepts = policy.accepts;
        self.step = Arc::new(move |state, round, entry, ctx| {
            let action = step(state, round, entry, ctx);
            let Step::Collect(mut request) = action else {
                return action;
            };
            let filter = request.spec.accepts;
            request.spec.accepts =
                Box::new(move |local, remote| accepts(local, remote) && filter(local, remote));
            Step::Collect(request)
        });
        self
    }

    /// Total number of symbolic crossing queries across partitions.
    #[cfg(feature = "symbolic")]
    pub fn feasibility_checks(&self) -> usize {
        self.feasibility
            .as_ref()
            .map_or(0, BlockFeasibility::checks)
    }

    /// Number of stored block/input pairs, including those with no successors.
    pub fn len(&self) -> usize {
        self.table.values().map(HashMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Start at the original joint state and reuse summaries from earlier calls.
    /// Only misses contribute to execution, blocked and pruned counts.
    pub fn explore_partition(&mut self, partition: &Partition) -> BlockExploration<S, R> {
        let blocks = self.driver.blocks(partition);
        #[cfg(feature = "symbolic")]
        if let Some(analysis) = &mut self.feasibility {
            if let Some(b) = analysis.check_partition(partition) {
                return BlockExploration {
                    impossible_boundary: Some(b),
                    outcomes: Vec::new(),
                    blocks: Vec::new(),
                    execs: 0,
                    blocked: 0,
                    pruned: 0,
                };
            }
        }
        let driver = self.driver.clone();
        driver.compose(self.initial.clone(), blocks, |inputs, work| {
            if inputs.is_empty() {
                return Vec::new();
            }
            let crossings = self.crossings.entry(work.block.clone()).or_insert_with(|| {
                #[cfg(feature = "symbolic")]
                if let Some(analysis) = &mut self.feasibility {
                    return analysis
                        .crossings(&work.block)
                        .into_iter()
                        .map(|(b, latest)| Crossing::new(driver.axis(), b, latest))
                        .collect();
                }
                Crossing::internal(driver.axis(), &work.block)
            });
            let mut exits = IndexSet::new();
            for input in inputs {
                let mut block = work.block.clone();
                let mut key = input.clone();
                let origin = self
                    .abstraction
                    .and_then(|a| a.normalize(driver.axis(), &mut block, &mut key));
                let table = self.table.entry(block).or_default();
                let labels = self
                    .rename
                    .and_then(|rename| Relabelling::resolve(&mut key, table, rename));
                let summary = match table.entry(key) {
                    TableEntry::Occupied(entry) => {
                        work.cache_hits += 1;
                        work.symmetry_hits += usize::from(labels.is_some());
                        entry.into_mut()
                    }
                    TableEntry::Vacant(entry) => {
                        // Only the key is relative. Verify the concrete input,
                        // including its actual stamps and end-of-run bounds.
                        let outputs = driver.verify_inputs::<IndexSet<_>, _, _>(
                            &self.config,
                            [input.clone()],
                            work,
                            &self.step,
                            crossings,
                            origin.is_some(),
                        );
                        entry.insert(Summary {
                            origin,
                            exits: outputs,
                        })
                    }
                };
                if summary.origin == origin {
                    exits.extend(summary.exits.iter().map(|exit| match &labels {
                        Some(labels) => labels.restore(&exit.joint),
                        None => exit.joint.clone(),
                    }));
                } else {
                    work.translated_hits += 1;
                    let from = summary.origin.expect("relative entry");
                    let to = origin.expect("relative lookup");
                    // Recorded moves use the stored PID order. Translate in
                    // that order, then restore the caller's process labels.
                    let stored = labels.as_ref().map(|labels| labels.to_stored(&input));
                    let source = stored.as_ref().unwrap_or(&input);
                    exits.extend(summary.exits.iter().cloned().map(|exit| {
                        let joint = exit.translate(driver.axis().bounds(), source, from, to);
                        match &labels {
                            Some(labels) => labels.restore(&joint),
                            None => joint,
                        }
                    }));
                }
            }
            exits.into_iter().collect()
        })
    }
}
