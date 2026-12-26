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

    /// Return a boundary and a conservative upper bound on its source
    /// position. Prefer a crossing that necessarily covers the most cuts,
    /// breaking ties in favor of the earliest boundary. Called only after
    /// checking that the block has no impossible internal boundaries.
    pub(in crate::ksummarization) fn witness_pivot(&mut self, block: &Block) -> (usize, usize) {
        let mut best = block.start + 1;
        let mut width = 1;
        for b in block.start + 2..block.end {
            // A crossing from [b-width, b) would prevent a strict improvement.
            // Each UNSAT grows the guaranteed width, so the total number of
            // extra queries is linear. Unknown never excludes a source.
            while b - width > block.start && self.impossible_crossing(b - width, b, block.end) {
                best = b;
                width += 1;
            }
        }
        (best, best - width)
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

    /// Number of Z3 queries since construction. Cached blocks and singleton
    /// blocks cost no further queries.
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
    fn witness_pivot_uses_the_widest_guaranteed_crossing_and_breaks_ties_early() {
        let axis = Axis::new(Bounds::new([6]), StampDim::Phase);
        let mut analysis = BlockFeasibility::new(&axis, selective_policy());
        // Across cut 2 only position 0 can receive. Position 2 is a
        // possible receiver for cut 3, so we cannot require 0 -> 3.
        assert_eq!(analysis.witness_pivot(&(0..4)), (2, 0));
        assert_eq!(analysis.witness_pivot(&(0..5)), (2, 0));
        assert_eq!(analysis.witness_pivot(&(0..6)), (5, 2));
        assert_eq!(analysis.witness_pivot(&(2..6)), (5, 2));
    }
}
