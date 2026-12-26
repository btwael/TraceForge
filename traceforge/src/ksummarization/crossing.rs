//! Each required boundary belongs to the lowest PID that receives across it.
//! Rounds increase strictly, so a process can pass a given boundary only once.
//! Enforce that transition locally, without consulting other workers' progress.

use super::{split::accounting, Axis, Block, Partition, Pid, ProtocolState, Round};
use crate::Nondet;

#[derive(Clone, Copy)]
pub(super) struct Crossing<R> {
    /// Last full round where a collect can still cross this boundary.
    last: R,
    /// First round on the right of the boundary.
    right: R,
}

impl<R: Round> Crossing<R> {
    pub(super) fn new(axis: &Axis<R>, boundary: usize, latest_source: usize) -> Self {
        debug_assert!(latest_source < boundary);
        // Keep the entire suffix when splitting on a prefix of the stamp.
        let mut indices = axis.threshold(latest_source + 1).indices();
        let i = indices.iter().rposition(|&n| n != 0).unwrap();
        indices[i] -= 1;
        for (index, limit) in indices.iter_mut().zip(axis.bounds().limits()).skip(i + 1) {
            *index = limit - 1;
        }
        Self {
            last: R::from_indices(&indices).unwrap(),
            right: axis.threshold(boundary),
        }
    }

    pub(super) fn internal(axis: &Axis<R>, block: &Block) -> Vec<Self> {
        (block.start + 1..block.end)
            .map(|b| Self::new(axis, b, b - 1))
            .collect()
    }
}

/// Eligible receivers for a fixed block input. No messages are pending at
/// the cut, so a future reception also needs another active process.
pub(super) struct Candidates<R> {
    choices: Vec<(Crossing<R>, Vec<Pid>)>,
}

impl<R: Round> Candidates<R> {
    pub(super) fn new<S>(
        crossings: &[Crossing<R>],
        axis: &Axis<R>,
        block: &Block,
        input: &ProtocolState<S, R>,
    ) -> Option<Self> {
        let active = input
            .processes
            .iter()
            .enumerate()
            .filter(|(_, p)| p.status.is_none() && axis.position(p.round) < block.end);
        if !crossings.is_empty() && active.clone().take(2).count() < 2 {
            return None;
        }
        let mut choices = Vec::with_capacity(crossings.len());
        for crossing in crossings {
            let eligible: Vec<_> = active
                .clone()
                .filter(|(_, p)| p.round <= crossing.last)
                .map(|(pid, _)| pid)
                .collect();
            if eligible.is_empty() {
                return None;
            }
            choices.push((*crossing, eligible));
        }
        Some(Self { choices })
    }

    fn plan(&self, mut index: impl FnMut(usize, usize) -> usize) -> Plan<R> {
        let assignments = self
            .choices
            .iter()
            .enumerate()
            .map(|(i, (crossing, pids))| (*crossing, pids[index(i, pids.len())]))
            .collect();
        Plan {
            assignments,
            cuts: Vec::new(),
        }
    }

    /// Inside an existing verification the launcher chooses the plan before
    /// spawning any workers. The choices are replayable by Must.
    pub(super) fn choose(&self) -> Plan<R> {
        self.plan(|_, count| choose(count))
    }

    /// An explorer can instead verify one assignment at a time. Generate the
    /// product lazily, including one empty assignment for a singleton block.
    pub(super) fn plans(&self) -> impl Iterator<Item = Plan<R>> + '_ {
        let mut indices = vec![0; self.choices.len()];
        let mut done = false;
        std::iter::from_fn(move || {
            if done {
                return None;
            }
            let plan = self.plan(|i, _| indices[i]);
            done = true;
            for (index, (_, pids)) in indices.iter_mut().zip(&self.choices).rev() {
                *index += 1;
                if *index < pids.len() {
                    done = false;
                    break;
                }
                *index = 0;
            }
            Some(plan)
        })
    }
}

fn choose(count: usize) -> Pid {
    if count == 1 {
        0
    } else {
        (0..count).nondet()
    }
}

/// Immutable for a replay. Cuts are needed only when several blocks run
/// concurrently in a full-program verification.
pub(super) struct Plan<R> {
    assignments: Vec<(Crossing<R>, Pid)>,
    cuts: Vec<R>,
}

impl<R: Round> Plan<R> {
    pub(super) fn partition(axis: &Axis<R>, part: &Partition, processes: usize) -> Self {
        let assignments = part
            .blocks()
            .iter()
            .flat_map(|b| Crossing::internal(axis, b))
            .map(|crossing| (crossing, choose(processes)))
            .collect();
        let cuts = part
            .blocks()
            .iter()
            .skip(1)
            .map(|b| axis.threshold(b.start))
            .collect();
        Self { assignments, cuts }
    }

    fn next_cut(&self, round: R) -> Option<R> {
        self.cuts
            .get(self.cuts.partition_point(|&cut| cut <= round))
            .copied()
    }

    /// For an optional FIFO or bag inbox, all stamps beyond this limit
    /// belong to another partition or a plan with a lower receiver PID.
    pub(super) fn receive_limit(&self, pid: Pid, round: R) -> Option<R> {
        let forbidden = self
            .assignments
            .iter()
            .find_map(|(c, owner)| (pid < *owner && round < c.right).then_some(c.right));
        self.next_cut(round).into_iter().chain(forbidden).min()
    }

    pub(super) fn required_now(&self, pid: Pid, round: R) -> bool {
        self.assignments
            .iter()
            .any(|(c, owner)| *owner == pid && c.last == round)
    }

    /// Local moves cannot satisfy an outstanding reception. A return or
    /// cutoff leaves the process with no further opportunities to receive.
    pub(super) fn allows_local(&self, pid: Pid, from: R, to: Option<R>) -> bool {
        self.assignments.iter().all(|(c, owner)| {
            *owner != pid || from >= c.right || to.is_some_and(|next| next <= c.last)
        })
    }

    /// The largest selected stamp covers the union of a batch's intervals.
    /// A lower PID crossing the same boundary belongs to a different plan.
    pub(super) fn allows_receive(&self, pid: Pid, from: R, to: R) -> bool {
        if self.next_cut(from).is_some_and(|cut| to >= cut) {
            return false;
        }
        for &(c, owner) in &self.assignments {
            if from >= c.right || to <= c.last {
                continue;
            }
            if to >= c.right {
                if pid < owner {
                    return false;
                }
                if pid == owner {
                    accounting::crossing();
                }
            } else if pid == owner {
                // A shorter catch-up passed the last possible source.
                return false;
            }
        }
        true
    }
}
