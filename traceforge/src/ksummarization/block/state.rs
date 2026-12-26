use super::super::{Outcome, Pid, Round, Status};
use std::fmt::Debug;
use std::hash::{Hash, Hasher};

/// A process at a step boundary. While ready, `round` is the next round to
/// execute. For a stopped process it is the last in-bounds round.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessState<S, R> {
    pub state: S,
    pub round: R,
    /// `None` while ready, or the permanent reason this process stopped.
    pub status: Option<Status>,
}

impl<S: Hash, R: Hash> Hash for ProcessState<S, R> {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.state.hash(hasher);
        self.round.hash(hasher);
        // Status is a fieldless enum. Keep all three cases distinct, including ready.
        self.status.map(|s| std::mem::discriminant(&s)).hash(hasher);
    }
}

#[cfg(feature = "print_vals_custom")]
impl<S: Debug, R: Debug> std::fmt::Display for ProcessState<S, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} @ {:?} {:?}", self.status, self.round, self.state)
    }
}

/// Joint state at a completed block boundary, indexed by stable protocol PID.
///
/// Each ready process is poised to enter its next step normally. A checkpoint
/// does not represent a suspended inbox or an arbitrary point within a step.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProtocolState<S, R> {
    pub processes: Vec<ProcessState<S, R>>,
}

impl<S, R: Round> ProtocolState<S, R> {
    /// Build a concrete starting state. Use deterministic initialization when
    /// constructing this outside the model checker.
    pub fn initial(processes: usize, mut init: impl FnMut(Pid) -> S) -> Self {
        assert!(processes > 0, "a protocol needs at least one process");
        let processes = (0..processes)
            .map(|pid| ProcessState {
                state: init(pid),
                round: R::initial(),
                status: None,
            })
            .collect();
        Self { processes }
    }

    /// Convert a terminal checkpoint into the same PID-ordered results as
    /// [`crate::ksummarization::Driver::run`]. Returns `None` if anyone is ready.
    pub fn into_outcomes(self) -> Option<Vec<Outcome<S, R>>> {
        self.processes
            .into_iter()
            .map(|p| {
                Some(Outcome {
                    state: p.state,
                    round: p.round,
                    status: p.status?,
                })
            })
            .collect()
    }
}
