//! Share a summary among inputs that differ only by a permutation of PIDs.

use super::{Pid, ProtocolState, Round};
use std::collections::HashMap;
use std::hash::Hash;

/// Rename the process identifiers stored in one process's local state.
///
/// `permutation[old_pid]` is the new PID. Rename every reference, including
/// those in histories and collections. Reindex any tables indexed by PID.
/// Leave ordinary numbers such as ballot counters unchanged. The explorer
/// separately moves each process's state, round and status to its new slot.
///
/// Implementing this trait has no effect until
/// [`SummaryExplorer::with_process_symmetry`](super::SummaryExplorer::with_process_symmetry)
/// is enabled. The protocol must respect every permutation of process IDs.
///
/// ```
/// use traceforge::ksummarization::{Pid, ProcessSymmetry};
///
/// struct State { leader: Option<Pid>, ballot: usize }
///
/// impl ProcessSymmetry for State {
///     fn rename_pids(&mut self, permutation: &[Pid]) {
///         self.leader = self.leader.map(|pid| permutation[pid]);
///     }
/// }
/// ```
pub trait ProcessSymmetry {
    fn rename_pids(&mut self, permutation: &[Pid]);
}

pub(super) type Rename<S> = fn(&mut S, &[Pid]);

/// The first input discovered in an orbit is its representative. Keep
/// both directions because the same permutation must apply to every exit.
pub(super) struct Relabelling<S> {
    to_stored: Vec<Pid>,
    from_stored: Vec<Pid>,
    rename: Rename<S>,
}

impl<S: Clone + Eq + Hash> Relabelling<S> {
    /// Resolve a key to an existing representative, leaving a miss in its
    /// original labelling. Exact repeats need no permutation search.
    pub(super) fn resolve<R: Round, T>(
        key: &mut ProtocolState<S, R>,
        table: &HashMap<ProtocolState<S, R>, T>,
        rename: Rename<S>,
    ) -> Option<Self> {
        if table.is_empty() || table.contains_key(key) {
            return None;
        }
        let n = key.processes.len();
        let mut labels = Self {
            to_stored: (0..n).collect(),
            from_stored: vec![0; n],
            rename,
        };
        while next_permutation(&mut labels.to_stored) {
            for (old, &new) in labels.to_stored.iter().enumerate() {
                labels.from_stored[new] = old;
            }
            let candidate = labels.to_stored(key);
            if table.contains_key(&candidate) {
                *key = candidate;
                return Some(labels);
            }
        }
        None
    }

    pub(super) fn to_stored<R: Round>(&self, input: &ProtocolState<S, R>) -> ProtocolState<S, R> {
        self.apply(input, &self.to_stored, &self.from_stored)
    }

    pub(super) fn restore<R: Round>(&self, exit: &ProtocolState<S, R>) -> ProtocolState<S, R> {
        self.apply(exit, &self.from_stored, &self.to_stored)
    }

    fn apply<R: Round>(
        &self,
        joint: &ProtocolState<S, R>,
        forward: &[Pid],
        inverse: &[Pid],
    ) -> ProtocolState<S, R> {
        let processes = inverse
            .iter()
            .map(|&old| {
                let mut process = joint.processes[old].clone();
                (self.rename)(&mut process.state, forward);
                process
            })
            .collect();
        ProtocolState { processes }
    }
}

// Generate permutations in lexicographic order without storing n! maps.
fn next_permutation(pids: &mut [Pid]) -> bool {
    let Some(i) = pids.windows(2).rposition(|pair| pair[0] < pair[1]) else {
        return false;
    };
    let j = pids.iter().rposition(|&pid| pid > pids[i]).unwrap();
    pids.swap(i, j);
    pids[i + 1..].reverse();
    true
}
