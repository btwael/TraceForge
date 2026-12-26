use crate::ksummarization::{Axis, Bounds, Round};
use crate::symbolic::{bool_val, constant, int_val, SymExpr, SymSort};
use std::marker::PhantomData;

/// A tuple of named symbolic integers in the coordinate order of `R`.
///
/// The coordinates are unconstrained until a predicate such as
/// [`Self::in_bounds`] is asserted. Reusing a prefix denotes the same tuple.
#[derive(Clone, Debug)]
pub struct SymRound<R: Round> {
    coords: Vec<SymExpr>,
    round: PhantomData<R>,
}

impl<R: Round> SymRound<R> {
    pub fn new(prefix: &str) -> Self {
        let coords = (0..R::dimensions().len())
            .map(|i| constant(format!("{prefix}_{i}"), SymSort::Int))
            .collect();
        Self {
            coords,
            round: PhantomData,
        }
    }

    /// The zero-based coordinate, including the ordinal for a phase enum.
    pub fn coord(&self, dim: R::Dim) -> SymExpr {
        self.coords[R::dim_index(dim)].clone()
    }

    /// Every coordinate is nonnegative and below its exclusive limit.
    pub fn in_bounds(&self, bounds: &Bounds<R>) -> SymExpr {
        self.coords
            .iter()
            .zip(bounds.limits())
            .fold(bool_val(true), |ok, (x, &limit)| {
                ok.and(x.clone().ge(0)).and(x.clone().lt(integer(limit)))
            })
    }

    /// Rank of the selected prefix, as in [`Axis::position`]. Assert
    /// [`Self::in_bounds`] separately when using this expression on its own.
    pub fn position(&self, axis: &Axis<R>) -> SymExpr {
        self.rank(axis.bounds(), axis.prefix_len())
    }

    fn rank(&self, bounds: &Bounds<R>, prefix_len: usize) -> SymExpr {
        // Keep the entire mixed-radix calculation in symbolic integer arithmetic.
        self.coords[1..prefix_len]
            .iter()
            .zip(&bounds.limits()[1..prefix_len])
            .fold(self.coords[0].clone(), |rank, (x, &limit)| {
                rank * integer(limit) + x.clone()
            })
    }

    pub fn equals(&self, other: &Self) -> SymExpr {
        self.coords
            .iter()
            .zip(&other.coords)
            .fold(bool_val(true), |eq, (x, y)| {
                eq.and(x.clone().equals(y.clone()))
            })
    }

    /// Strict lexicographic order over all coordinates.
    pub fn lt(&self, other: &Self) -> SymExpr {
        self.coords
            .iter()
            .zip(&other.coords)
            .rfold(bool_val(false), |suffix_lt, (x, y)| {
                x.clone()
                    .lt(y.clone())
                    .or(x.clone().equals(y.clone()).and(suffix_lt))
            })
    }

    pub fn le(&self, other: &Self) -> SymExpr {
        other.lt(self).not()
    }

    pub fn gt(&self, other: &Self) -> SymExpr {
        other.lt(self)
    }

    pub fn ge(&self, other: &Self) -> SymExpr {
        self.lt(other).not()
    }

    /// True exactly when [`Bounds::tick`] returns `Some(next)`.
    pub fn tick_to(&self, next: &Self, bounds: &Bounds<R>) -> SymExpr {
        self.advance_prefix(next, self.coords.len(), bounds)
    }

    /// True exactly when [`Bounds::advance`] returns `Some(next)`.
    pub fn advance_to(&self, next: &Self, dim: R::Dim, bounds: &Bounds<R>) -> SymExpr {
        let i = R::dim_index(dim);
        if i >= self.coords.len() {
            return bool_val(false);
        }
        self.advance_prefix(next, i + 1, bounds)
    }

    fn advance_prefix(&self, next: &Self, len: usize, bounds: &Bounds<R>) -> SymExpr {
        // Adding one to the prefix rank handles carries. Requiring a bounded
        // successor rules out wrapping past the last outer coordinate.
        let advances = self
            .in_bounds(bounds)
            .and(next.in_bounds(bounds))
            .and(next.rank(bounds, len).equals(self.rank(bounds, len) + 1));
        next.coords[len..]
            .iter()
            .fold(advances, |ok, x| ok.and(x.clone().equals(0)))
    }
}

// A usize limit may exceed the signed literal range on 64-bit targets.
pub(super) fn integer(n: usize) -> SymExpr {
    match i64::try_from(n) {
        Ok(n) => int_val(n),
        Err(_) => int_val((n / 2) as i64) * 2 + (n % 2) as i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbolic::SymbolicSolver;

    #[derive(Round, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    struct Stamp {
        epoch: usize,
        phase: usize,
        step: usize,
    }

    fn at(r: &SymRound<Stamp>, stamp: Stamp) -> SymExpr {
        r.coord(StampDim::Epoch)
            .equals(integer(stamp.epoch))
            .and(r.coord(StampDim::Phase).equals(integer(stamp.phase)))
            .and(r.coord(StampDim::Step).equals(integer(stamp.step)))
    }

    #[test]
    fn moves_match_concrete_bounds_including_carry_reset_and_cutoff() {
        let bounds = Bounds::new([2, 3, 2]);
        let a = SymRound::<Stamp>::new("a");
        let b = SymRound::new("b");
        let solver = SymbolicSolver::new();
        for r in std::iter::successors(Some(Stamp::initial()), |&r| bounds.tick(r)) {
            let check = |relation: SymExpr, expected: Option<Stamp>| {
                let expected = expected.map_or(bool_val(false), |s| at(&b, s));
                assert!(!solver.sat_with_not(&at(&a, r).implies(relation.equals(expected))));
            };
            check(a.tick_to(&b, &bounds), bounds.tick(r));
            for dim in [StampDim::Epoch, StampDim::Phase, StampDim::Step] {
                check(a.advance_to(&b, dim, &bounds), bounds.advance(r, dim));
            }
        }
        assert!(!solver.sat_with(&a.coord(StampDim::Step).lt(0).and(a.tick_to(&b, &bounds))));
    }

    #[test]
    fn tick_handles_ranks_larger_than_a_machine_word() {
        let bounds = Bounds::new([3, usize::MAX, 1]);
        let a = SymRound::<Stamp>::new("a");
        let b = SymRound::new("b");
        let from = Stamp {
            epoch: 1,
            phase: usize::MAX - 1,
            step: 0,
        };
        let to = bounds.tick(from).unwrap();
        let movement = at(&a, from).and(at(&b, to)).and(a.tick_to(&b, &bounds));
        assert!(SymbolicSolver::new().sat_with(&movement));
    }

    #[test]
    fn order_uses_full_round_while_position_uses_axis_prefix() {
        let axis = Axis::new(Bounds::new([2, 3, 2]), StampDim::Phase);
        let a = SymRound::<Stamp>::new("a");
        let b = SymRound::new("b");
        let mut solver = SymbolicSolver::new();
        solver.assert(&a.in_bounds(axis.bounds()));
        solver.assert(&b.in_bounds(axis.bounds()));
        let full = Axis::new(axis.bounds().clone(), StampDim::Step);
        let (x, y) = (a.position(&full), b.position(&full));
        for (relation, expected) in [
            (a.lt(&b), x.clone().lt(y.clone())),
            (a.le(&b), x.clone().le(y.clone())),
            (a.gt(&b), x.clone().gt(y.clone())),
            (a.ge(&b), x.clone().ge(y.clone())),
            (a.equals(&b), x.equals(y)),
        ] {
            assert!(!solver.sat_with_not(&relation.equals(expected)));
        }
        assert!(solver.sat_with(&a.lt(&b).and(a.position(&axis).equals(b.position(&axis)))));
    }
}
