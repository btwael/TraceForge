use super::{round::integer, Reception, SymRound};
use crate::ksummarization::{Axis, Block, Partition, Round};
use crate::symbolic::{SymExpr, SymbolicSolver};
use std::collections::HashMap;

/// Necessary conditions for communication crossings under a fixed round
/// axis and reception rule. Queries use one incremental solver outside Must.
/// This ignores send availability and local control flow, so a feasible
/// block still needs concrete exploration.
pub struct BlockFeasibility {
    size: usize,
    solver: SymbolicSolver,
    local: SymExpr,
    remote: SymExpr,
    decisions: HashMap<Block, Option<usize>>,
    checks: usize,
}

impl BlockFeasibility {
    pub fn new<R: Round>(axis: &Axis<R>, policy: Reception<R>) -> Self {
        let local = SymRound::new("local");
        let remote = SymRound::new("remote");
        let mut solver = SymbolicSolver::new();
        solver.assert(&local.in_bounds(axis.bounds()));
        solver.assert(&remote.in_bounds(axis.bounds()));
        solver.assert(&policy.formula(&local, &remote));
        Self {
            size: axis.size(),
            solver,
            local: local.position(axis),
            remote: remote.position(axis),
            decisions: HashMap::new(),
            checks: 0,
        }
    }

    /// First internal boundary proved impossible, in absolute axis positions.
    /// Each query may use a different reception. A long jump can also satisfy
    /// several boundaries. Only UNSAT rules out a block.
    pub fn impossible_boundary(&mut self, block: Block) -> Option<usize> {
        assert!(!block.is_empty() && block.end <= self.size, "invalid block");
        if block.len() == 1 {
            return None;
        }
        if let Some(&answer) = self.decisions.get(&block) {
            return answer;
        }
        let answer = (block.start + 1..block.end)
            .find(|&b| self.impossible_crossing(block.start, b, block.end));
        self.decisions.insert(block, answer);
        answer
    }

    // A crossing requires start <= local < boundary <= remote < end.
    // This already implies the backend's full-round freshness check.
    fn impossible_crossing(&mut self, start: usize, boundary: usize, end: usize) -> bool {
        let crosses = self
            .local
            .clone()
            .ge(integer(start))
            .and(self.local.clone().lt(integer(boundary)))
            .and(self.remote.clone().ge(integer(boundary)))
            .and(self.remote.clone().lt(integer(end)));
        self.checks += 1;
        self.solver.check_with(&crosses) == z3::SatResult::Unsat
    }

    /// For a feasible block, return the boundaries that need a receiver,
    /// paired with conservative upper bounds on their source positions.
    /// Both positions are absolute and the pairs are in ascending order.
    pub(in crate::ksummarization) fn crossings(&mut self, block: &Block) -> Vec<(usize, usize)> {
        let mut crossings = Vec::new();
        let mut boundary = block.end - 1;
        while boundary > block.start {
            let mut latest = boundary - 1;
            // Only UNSAT excludes a source. Even an earlier boundary may
            // be crossed by a message from the very end of this block.
            while latest > block.start && self.impossible_crossing(latest, boundary, block.end) {
                latest -= 1;
            }
            crossings.push((boundary, latest));
            // Every crossing of this boundary also crosses latest+1 through
            // boundary. Skipping those cuts keeps the query count linear.
            boundary = latest;
        }
        crossings.reverse();
        crossings
    }

    /// Check all the blocks before starting the first one. Any impossible
    /// internal boundary rules out the entire partition.
    pub fn check_partition(&mut self, partition: &Partition) -> Option<usize> {
        assert_eq!(
            partition.mask().len(),
            self.size - 1,
            "partition and axis sizes differ"
        );
        partition
            .blocks()
            .iter()
            .find_map(|block| self.impossible_boundary(block.clone()))
    }

    /// Number of Z3 queries since construction, including receiver planning.
    /// Cached feasibility decisions and singleton blocks need no queries.
    pub fn checks(&self) -> usize {
        self.checks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ksummarization::{reception, Bounds};

    #[derive(Round, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    struct Stamp {
        phase: usize,
    }

    #[reception]
    fn selective(local: Stamp, remote: Stamp) -> bool {
        remote == local || (remote > local && (local.phase == 0 || local.phase == 2))
    }

    #[test]
    fn crossings_skip_only_cuts_implied_by_a_later_crossing() {
        let axis = Axis::new(Bounds::new([6]), StampDim::Phase);
        let mut analysis = BlockFeasibility::new(&axis, selective_policy());
        // Across cut 2 only position 0 can receive. Position 2 is a
        // possible receiver for cut 3, so we cannot require 0 -> 3.
        assert_eq!(analysis.crossings(&(0..4)), [(2, 0), (3, 2)]);
        assert_eq!(analysis.crossings(&(0..6)), [(2, 0), (5, 2)]);
        assert_eq!(analysis.crossings(&(2..6)), [(5, 2)]);
        assert!(analysis.crossings(&(2..3)).is_empty());
    }

    #[reception]
    fn from_last(local: Stamp, remote: Stamp) -> bool {
        remote > local && remote.phase == 3
    }

    #[test]
    fn earlier_cuts_can_still_receive_from_the_last_position() {
        let axis = Axis::new(Bounds::new([4]), StampDim::Phase);
        let mut analysis = BlockFeasibility::new(&axis, from_last_policy());
        assert_eq!(analysis.crossings(&(0..4)), [(1, 0), (2, 1), (3, 2)]);
    }
}
