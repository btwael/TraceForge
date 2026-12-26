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

use super::crossing::{Candidates, Crossing, Plan};
use super::{backend, split::accounting, Axis, Context, Entry, Next, Pid, Round, Status, Step};
use crate::ConsType;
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
    /// message. The launcher chooses a receiver for each internal boundary.
    /// Workers that cannot satisfy their assigned crossings stop locally.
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
        let crossings = Crossing::internal(&self.axis, &block);
        let Some(candidates) = Candidates::new(&crossings, &self.axis, &block, &initial) else {
            accounting::reject();
        };
        let plan = candidates.choose();
        self.run_input(initial, block.end, Arc::new(plan), step)
    }

    fn run_input<S, M>(
        &self,
        initial: ProtocolState<S, R>,
        end: usize,
        plan: Arc<Plan<R>>,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> ProtocolState<S, R>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let count = initial.processes.len();
        // Transfer each state to exactly one worker without requiring S: Sync.
        let inputs = Mutex::new(initial.processes.into_iter().map(Some).collect::<Vec<_>>());
        self.run_planned(
            count,
            move |pid| inputs.lock().unwrap()[pid].take().unwrap(),
            end,
            plan,
            step,
        )
    }

    // Whole partitions start all processes together and enforce cuts on
    // reception. Isolated blocks stop before executing the first round past end.
    pub(super) fn run_planned<S, M>(
        &self,
        count: usize,
        init: impl Fn(Pid) -> ProcessState<S, R> + Send + Sync + 'static,
        end: usize,
        plan: Arc<Plan<R>>,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> ProtocolState<S, R>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let bounds = self.axis.bounds().clone();
        let upper = (end < self.axis.size()).then(|| self.axis.threshold(end));
        let (defer, filter_cuts) = crate::ExecutionState::with(|s| {
            let must = s.must.borrow();
            // Per-thread named choices are assigned by first use. Preserve
            // that order even in a worker that cannot satisfy its plan.
            let defer = !must.config.predetermined_choices.is_empty();
            (
                defer,
                !defer && matches!(must.config.cons_type, ConsType::Bag | ConsType::FIFO),
            )
        });
        let processes = backend::launch(count, move |pid, peers| {
            let mut process = init(pid);
            let mut entry = Entry::Normal;
            let mut rejected = false;
            let mut enforce = |allowed: bool| {
                if !allowed {
                    if !defer {
                        accounting::reject();
                    }
                    // This worker might suspend before reaching its return.
                    accounting::mark_rejected();
                    rejected = true;
                }
            };
            while process.status.is_none() && upper.is_none_or(|limit| process.round < limit) {
                let r = process.round;
                let mut ctx = Context::new(pid, r, peers);
                let next = match step(&mut process.state, r, entry, &mut ctx) {
                    Step::Tick => Next::Tick,
                    Step::Advance(dim) => Next::Advance(dim),
                    Step::Jump(target) => Next::Jump(target),
                    Step::Return => Next::Return,
                    Step::Collect(mut request) => {
                        // Only trim an optional inbox when the cut removes a
                        // suffix of each channel. Preserve mandatory waits.
                        if filter_cuts && request.spec.min == 0 {
                            if let Some(cut) = plan.receive_limit(pid, r) {
                                let accepts = request.spec.accepts;
                                request.spec.accepts = Box::new(move |local, remote| {
                                    remote < cut && accepts(local, remote)
                                });
                            }
                        }
                        let batch = backend::collect(r, request.spec);
                        if let Some(target) = batch.max_round().filter(|&t| t > r) {
                            enforce(plan.allows_receive(pid, r, target));
                            process.round = target;
                            entry = Entry::CatchUp(batch);
                            continue;
                        }
                        // Every ordinary continuation leaves the current round.
                        if !defer && plan.required_now(pid, r) {
                            accounting::reject();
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
                        None
                    }
                };
                enforce(plan.allows_local(pid, r, target));
                let Some(target) = target else {
                    process.status.get_or_insert(Status::Cutoff);
                    break;
                };
                process.round = target;
                entry = Entry::Normal;
            }
            if rejected {
                accounting::reject();
            }
            process
        });
        // Models such as Mailbox may discard an inconsistent candidate.
        // Never publish one as a reachable checkpoint.
        if !crate::ExecutionState::with(|s| s.must.borrow().is_consistent()) {
            crate::assume!(false);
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
