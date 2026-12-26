//! Split one exact block by the least PID that receives across one boundary.
//! Rounds increase strictly, so each process crosses that boundary at most
//! once. The receiver is unique even if several processes cross concurrently.

use super::{split::accounting, Axis, Block, Entry, Next, Pid, ProtocolState, Round, Step};
use std::sync::Mutex;

#[derive(Clone, Copy)]
pub(super) struct Pivot<R> {
    /// Last full round at which a collect can still cross the boundary.
    last: R,
    /// First round on the right of the boundary.
    right: R,
}

impl<R: Round> Pivot<R> {
    pub(super) fn new(axis: &Axis<R>, boundary: usize, latest_source: usize) -> Self {
        debug_assert!(latest_source < boundary);
        // A position can contain several full rounds. Keep the entire suffix.
        let mut indices = axis.threshold(latest_source + 1).indices();
        let limits = axis.bounds().limits();
        let i = indices.iter().rposition(|&n| n != 0).unwrap();
        indices[i] -= 1;
        for j in i + 1..indices.len() {
            indices[j] = limits[j] - 1;
        }
        Self {
            last: R::from_indices(&indices).unwrap(),
            right: axis.threshold(boundary),
        }
    }

    pub(super) fn plans<S>(
        self,
        axis: &Axis<R>,
        block: &Block,
        input: &ProtocolState<S, R>,
    ) -> Vec<Plan<R>> {
        // At a clean cut there are no pending sends. A process cannot
        // supply itself with a message from a future round.
        let active = input
            .processes
            .iter()
            .enumerate()
            .filter(|(_, p)| p.status.is_none() && axis.position(p.round) < block.end);
        if active.clone().take(2).count() < 2 {
            return Vec::new();
        }
        active
            .filter(|(_, p)| p.round <= self.last)
            .map(|(owner, _)| Plan { owner, pivot: self })
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Plan<R> {
    owner: Pid,
    pivot: Pivot<R>,
}

#[derive(Clone, Copy, PartialEq)]
enum Arrival {
    Pending,
    Local,
    Reception,
}

/// A new tracker for each Must replay. Only a worker's own entry history
/// affects its choices. Other workers must be free to send messages that
/// allow Must to revisit an earlier inbox, even after a local rejection.
pub(super) struct Replay<R> {
    plan: Plan<R>,
    first_arrival: Mutex<Vec<Arrival>>,
}

impl<R: Round> Replay<R> {
    pub(super) fn new(plan: Plan<R>) -> Self {
        Self {
            plan,
            first_arrival: Mutex::new(vec![Arrival::Pending; plan.owner + 1]),
        }
    }

    pub(super) fn allows_entry<M>(&self, pid: Pid, r: R, entry: &Entry<R, M>) -> bool {
        let Plan { owner, pivot } = self.plan;
        if pid > owner || r <= pivot.last {
            return true;
        }
        if r < pivot.right {
            // The chosen receiver has passed every possible source round.
            return pid != owner;
        }
        // Only the first entry on the right can cross. A normal entry
        // (including starting on the right or a local jump) never witnesses
        // a reception. CatchUp lands at the maximum stamp of the actual
        // batch, preserving FIFO predecessors, mixed batches and inbox bounds.
        let mut arrivals = self.first_arrival.lock().unwrap();
        if arrivals[pid] == Arrival::Pending {
            arrivals[pid] = match entry {
                Entry::Normal => Arrival::Local,
                Entry::CatchUp(_) => Arrival::Reception,
            };
        }
        (arrivals[pid] == Arrival::Reception) == (pid == owner)
    }

    pub(super) fn restrict<S, M>(
        &self,
        pid: Pid,
        r: R,
        mut action: Step<S, R, M>,
    ) -> Step<S, R, M> {
        if pid == self.plan.owner && r == self.plan.pivot.last {
            // Ordinary continuations must leave this round. Stop before
            // evaluating any choices in a continuation that cannot succeed.
            if let Step::Collect(request) = &mut action {
                request.otherwise = Box::new(|_, _| Next::Return);
            }
        }
        action
    }

    pub(super) fn finish(&self) {
        // A return, cutoff or local jump past the entire block may leave the
        // owner's arrival pending. Only reject after run_from has checked
        // consistency, so Must's discarded candidates never count as prunes.
        let first = self
            .first_arrival
            .lock()
            .unwrap()
            .iter()
            .position(|&a| a == Arrival::Reception);
        if first != Some(self.plan.owner) {
            accounting::reject();
        }
    }
}
