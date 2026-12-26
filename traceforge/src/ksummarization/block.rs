//! Execution from a joint state at a clean cut.
//!
//! Every send made here has a stamp inside the block. The driver consumes a
//! catch-up batch at its destination before leaving the block, and all later
//! collects require stamps at least as large as their own rounds. Consequently
//! no message from this block can be selected after a completed cut.

mod explore;
mod state;

pub use explore::{BlockExploration, BlockStats};
pub use state::{ProcessState, ProtocolState};

use super::{backend, split::accounting, Axis, Context, Entry, Next, Round, Status, Step};
use std::fmt::Debug;
use std::ops::Range;
use std::sync::{Arc, Mutex};

/// A nonempty half-open interval of positions on the selected axis.
pub type Block = Range<usize>;

/// Executes a single exact block under the original global bounds.
///
/// This two-position example saves each joint state after position zero,
/// then explores position one from it. Both blocks have width one, so
/// neither requires an internal crossing.
///
/// ```
/// use traceforge::ksummarization::*;
/// use traceforge::Config;
///
/// #[derive(Round, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
/// struct Time { phase: usize }
///
/// fn step(s: &mut usize, _: Time, _: Entry<Time, ()>, _: &mut Context<usize, Time, ()>)
///     -> Step<usize, Time, ()>
/// {
///     *s += 1;
///     Step::Tick
/// }
///
/// let driver = BlockDriver::new(Axis::new(Bounds::new([2]), TimeDim::Phase));
/// let initial = ProtocolState::initial(2, |pid| pid);
/// let config = Config::builder().build();
/// let first = driver.explore_from(config.clone(), initial, 0..1, step);
/// assert_eq!(first.outcomes.len(), 1);
/// for checkpoint in first.outcomes {
///     assert_eq!(checkpoint.processes[0].round.phase, 1);
///     let second = driver.explore_from(config.clone(), checkpoint, 1..2, step);
///     let final_state = second.outcomes.into_iter().next().unwrap();
///     let results = final_state.into_outcomes().unwrap();
///     assert_eq!((results[0].state, results[1].state), (2, 3));
/// }
/// ```
#[derive(Clone)]
pub struct BlockDriver<R: Round> {
    axis: Arc<Axis<R>>,
}

impl<R: Round> BlockDriver<R> {
    pub fn new(axis: Axis<R>) -> Self {
        backend::validate_bounds(axis.bounds());
        Self {
            axis: Arc::new(axis),
        }
    }

    pub fn axis(&self) -> &Axis<R> {
        &self.axis
    }

    /// Run one execution inside [`crate::verify`]. The input must be a clean
    /// checkpoint at the start of `block`. A process that jumped over the
    /// block or has already stopped is carried through unchanged.
    ///
    /// The output contains each process's actual next round, even if a jump
    /// skipped several positions. Only global bounds produce [`Status::Cutoff`].
    /// Every internal boundary must be crossed by at least one selected
    /// message. Missing crossings fail an assumption and yield no successor.
    ///
    /// # Panics
    ///
    /// Panics for empty or out-of-range blocks, an empty process set,
    /// invalid rounds, or a ready process behind the starting cut.
    pub fn run_from<S, M>(
        &self,
        initial: ProtocolState<S, R>,
        block: Block,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> ProtocolState<S, R>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        self.validate(&initial, &block);
        let count = initial.processes.len();
        // Transfer each state to exactly one worker without requiring S: Sync.
        let inputs = Mutex::new(initial.processes.into_iter().map(Some).collect::<Vec<_>>());
        let crossed = Arc::new(Mutex::new(vec![false; block.len() - 1]));
        let hits = crossed.clone();
        let axis = self.axis.clone();
        let upper = (block.end < axis.size()).then(|| axis.threshold(block.end));

        let processes = backend::launch(count, move |pid, peers| {
            let bounds = axis.bounds();
            let mut process = inputs.lock().unwrap()[pid].take().unwrap();
            let mut entry = Entry::Normal;
            while process.status.is_none() && upper.is_none_or(|limit| process.round < limit) {
                let r = process.round;
                let mut ctx = Context::new(pid, r, peers);
                let next = match step(&mut process.state, r, entry, &mut ctx) {
                    Step::Tick => Next::Tick,
                    Step::Advance(dim) => Next::Advance(dim),
                    Step::Jump(target) => Next::Jump(target),
                    Step::Return => Next::Return,
                    Step::Collect(request) => {
                        let batch = backend::collect(r, request.spec);
                        if let Some(target) = batch.max_round().filter(|&t| t > r) {
                            // The largest selected stamp covers the union of
                            // the crossing intervals of all messages in the batch.
                            let from = axis.position(r) - block.start;
                            let to = axis.position(target) - block.start;
                            hits.lock().unwrap()[from..to].fill(true);
                            process.round = target;
                            entry = Entry::CatchUp(batch);
                            continue;
                        }
                        (request.otherwise)(&mut process.state, batch)
                    }
                };
                let target = match next {
                    Next::Tick => bounds.tick(r),
                    Next::Advance(dim) => bounds.advance(r, dim),
                    Next::Jump(t) => {
                        assert!(t > r, "jump must strictly advance the round");
                        bounds.contains(t).then_some(t)
                    }
                    Next::Return => {
                        process.status = Some(Status::Returned);
                        break;
                    }
                };
                let Some(target) = target else {
                    process.status = Some(Status::Cutoff);
                    break;
                };
                process.round = target;
                entry = Entry::Normal;
            }
            process
        });
        // All protocol events are now fixed. Models such as Mailbox can
        // discard a candidate at this point. It must neither escape as a
        // checkpoint nor be charged as a partition rejection.
        if !crate::ExecutionState::with(|s| s.must.borrow().is_consistent()) {
            crate::assume!(false);
        }
        if crossed.lock().unwrap().contains(&false) {
            accounting::reject();
        }
        ProtocolState { processes }
    }

    fn validate<S>(&self, state: &ProtocolState<S, R>, block: &Block) {
        assert!(
            !block.is_empty() && block.end <= self.axis.size(),
            "invalid block"
        );
        assert!(
            !state.processes.is_empty(),
            "a protocol needs at least one process"
        );
        for process in &state.processes {
            let position = self.axis.position(process.round);
            assert!(
                process.status.is_some() || position >= block.start,
                "a ready process is behind the starting cut"
            );
        }
    }
}
