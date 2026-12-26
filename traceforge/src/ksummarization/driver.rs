use super::{backend, Bounds, Context, Entry, Next, Pid, Round, Step};
use std::fmt::Debug;

/// How a process stopped. A blocked inbox remains suspended in TraceForge
/// and is counted in [`crate::Stats::block`] if the execution cannot progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Returned,
    /// The requested round was outside the exploration bounds.
    Cutoff,
}

/// State and last in-bounds round for a stopped process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome<S, R> {
    pub state: S,
    pub round: R,
    pub status: Status,
}

#[cfg(feature = "print_vals_custom")]
impl<S: Debug, R: Debug> std::fmt::Display for Outcome<S, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} @ {:?} {:?}", self.status, self.round, self.state)
    }
}

/// Runs one independent state machine per process, with no global round clock.
pub struct Driver<R: Round> {
    processes: usize,
    bounds: Bounds<R>,
}

impl<R: Round> Driver<R> {
    pub fn new(processes: usize, bounds: Bounds<R>) -> Self {
        assert!(processes > 0, "a protocol needs at least one process");
        backend::validate_bounds(&bounds);
        Self { processes, bounds }
    }

    /// Run inside [`crate::verify`] or [`crate::test`] using the configured
    /// communication model. All processes start at the initial round.
    /// Results are ordered by process ID.
    ///
    /// The initialization and step functions must be deterministic given the
    /// modeled choices, local state and received messages. Each step must
    /// finish in finite time. Only the driver changes a process's round.
    pub fn run<S, M>(
        &self,
        init: impl Fn(Pid) -> S + Send + Sync + 'static,
        step: impl Fn(&mut S, R, Entry<R, M>, &mut Context<S, R, M>) -> Step<S, R, M>
            + Send
            + Sync
            + 'static,
    ) -> Vec<Outcome<S, R>>
    where
        S: Clone + Debug + PartialEq + Send + 'static,
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        let bounds = self.bounds.clone();
        backend::launch(self.processes, move |pid, peers| {
            let mut state = init(pid);
            let mut round = R::initial();
            let mut entry = Entry::Normal;

            let status = loop {
                let mut ctx = Context::new(pid, round, peers);
                let next = match step(&mut state, round, entry, &mut ctx) {
                    Step::Tick => Next::Tick,
                    Step::Advance(dim) => Next::Advance(dim),
                    Step::Jump(target) => Next::Jump(target),
                    Step::Return => Next::Return,
                    Step::Collect(request) => {
                        let batch = backend::collect(round, request.spec);
                        if let Some(target) = batch.max_round().filter(|&t| t > round) {
                            // Only selected messages participate in catch-up. The
                            // old continuation must not tick past the destination.
                            round = target;
                            entry = Entry::CatchUp(batch);
                            continue;
                        }
                        (request.otherwise)(&mut state, batch)
                    }
                };

                let target = match next {
                    Next::Tick => bounds.tick(round),
                    Next::Advance(dim) => bounds.advance(round, dim),
                    Next::Jump(target) => {
                        assert!(target > round, "jump must strictly advance the round");
                        bounds.contains(target).then_some(target)
                    }
                    Next::Return => break Status::Returned,
                };
                let Some(target) = target else {
                    break Status::Cutoff;
                };
                round = target;
                entry = Entry::Normal;
            };

            Outcome {
                state,
                round,
                status,
            }
        })
    }
}
