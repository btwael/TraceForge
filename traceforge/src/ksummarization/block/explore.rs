use super::{accounting, Block, BlockDriver, Context, Entry, ProtocolState, Round, Step};
use crate::ksummarization::Partition;
use crate::Config;
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

/// The exits of one block or a sequence of blocks, without deduplication.
#[derive(Clone, Debug)]
pub struct BlockExploration<S, R> {
    /// One PID-ordered joint state per completed execution. Order is unspecified.
    pub outcomes: Vec<ProtocolState<S, R>>,
    /// Locally blocked attempts, including protocol assumptions. A wait in an
    /// isolated block need not be a deadlock of the full protocol.
    pub blocked: usize,
    /// Attempts rejected because an internal boundary was never crossed.
    pub pruned: usize,
}

impl<R: Round> BlockDriver<R> {
    /// Explore one block outside the model checker. Each replay starts from a
    /// fresh copy of the input. Equal exits remain separate so their multiplicity
    /// is preserved when a later block is explored.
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
        self.validate(&initial, &block);
        let driver = self.clone();
        let initial = Mutex::new(initial);
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let exits = outcomes.clone();
        let step = Arc::new(step);
        let (stats, pruned) = accounting::verify_runs(&config, false, move || {
            let input = initial.lock().unwrap().clone();
            let step = step.clone();
            let exit = driver.run_from(input, block.clone(), move |s, r, entry, ctx| {
                step(s, r, entry, ctx)
            });
            exits.lock().unwrap().push(exit);
        });
        let outcomes = std::mem::take(&mut *outcomes.lock().unwrap());
        debug_assert_eq!(stats.execs, outcomes.len());
        BlockExploration {
            outcomes,
            blocked: stats.block - pruned,
            pruned,
        }
    }

    /// Compose an entire partition without caching. Each predecessor execution
    /// starts its own verification of the next block. Iteration limits, message
    /// loss budgets and named choice histories are local to those verifications.
    /// Use the full-program explorer to classify global deadlocks.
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
        assert_eq!(
            partition.mask().len(),
            self.axis.size() - 1,
            "partition and axis sizes differ"
        );
        let step = Arc::new(step);
        let mut outcomes = vec![initial];
        let mut blocked = 0;
        let mut pruned = 0;
        for block in partition.blocks() {
            let mut next = Vec::new();
            for state in outcomes {
                let step = step.clone();
                let result = self.explore_from(
                    config.clone(),
                    state,
                    block.clone(),
                    move |s, r, entry, ctx| step(s, r, entry, ctx),
                );
                next.extend(result.outcomes);
                blocked += result.blocked;
                pruned += result.pruned;
            }
            outcomes = next;
        }
        BlockExploration {
            outcomes,
            blocked,
            pruned,
        }
    }
}
