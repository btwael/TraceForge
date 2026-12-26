//! Positions at which a bounded execution may be split into blocks.

use super::{Bounds, Round};
use std::ops::Range;

/// Group rounds by their coordinates through a selected dimension, inclusive.
///
/// For example, with limits `[3, 2, 5]`, selecting the middle dimension gives
/// six positions. All five rounds with the same first two coordinates share
/// one position. Selecting the last dimension gives all thirty positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Axis<R: Round> {
    bounds: Bounds<R>,
    last: usize,
    size: usize,
}

impl<R: Round> Axis<R> {
    /// # Panics
    ///
    /// Panics if the selected dimension is invalid or the number of positions
    /// cannot be represented by `usize`.
    pub fn new(bounds: Bounds<R>, dimension: R::Dim) -> Self {
        let last = R::dim_index(dimension);
        assert!(last < bounds.limits().len(), "invalid axis dimension");
        let size = bounds.limits()[..=last]
            .iter()
            .copied()
            .try_fold(1usize, usize::checked_mul)
            .expect("round axis size exceeds usize");
        Self { bounds, last, size }
    }

    pub fn bounds(&self) -> &Bounds<R> {
        &self.bounds
    }

    /// Number of distinct positions, including position zero.
    pub fn size(&self) -> usize {
        self.size
    }

    #[cfg(feature = "symbolic")]
    pub(super) fn prefix_len(&self) -> usize {
        self.last + 1
    }

    /// The zero-based lexicographic rank of the selected prefix.
    ///
    /// # Panics
    ///
    /// Panics if any coordinate of `round` is outside the bounds, including
    /// coordinates after the selected dimension.
    pub fn position(&self, round: R) -> usize {
        let indices = round.indices();
        assert!(
            self.bounds.contains_indices(&indices),
            "round outside axis bounds"
        );
        // The size check in new() bounds every intermediate product and sum.
        indices[..=self.last]
            .iter()
            .zip(self.bounds.limits())
            .fold(0, |pos, (&index, &limit)| pos * limit + index)
    }

    /// Interior boundaries. Boundary `b` lies just before position `b`.
    pub fn boundaries(&self) -> Range<usize> {
        1..self.size
    }

    /// First full round on the right of an interior boundary.
    pub(super) fn threshold(&self, boundary: usize) -> R {
        assert!(
            self.boundaries().contains(&boundary),
            "invalid axis boundary"
        );
        let limits = self.bounds.limits();
        let mut indices = vec![0; limits.len()];
        let mut position = boundary;
        for i in (0..=self.last).rev() {
            indices[i] = position % limits[i];
            position /= limits[i];
        }
        R::from_indices(&indices).expect("axis threshold must be a representable round")
    }

    /// Whether a collect at `local` takes a message from across boundary `b`.
    pub fn crosses(&self, local: R, remote: R, b: usize) -> bool {
        let local = self.position(local);
        let remote = self.position(remote);
        local < b && b <= remote
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ksummarization::RoundDimension;

    #[derive(RoundDimension, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    enum Phase {
        New,
        Ack,
        Commit,
    }

    #[derive(Round, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    struct Stamp {
        ballot: usize,
        phase: Phase,
        step: usize,
    }

    #[test]
    fn positions_use_the_bounded_prefix() {
        let bounds = Bounds::<Stamp>::new([3, 2, 5]);
        let ballots = Axis::new(bounds.clone(), StampDim::Ballot);
        let phases = Axis::new(bounds.clone(), StampDim::Phase);
        let steps = Axis::new(bounds.clone(), StampDim::Step);
        assert_eq!(phases.bounds(), &bounds);
        assert_eq!((ballots.size(), phases.size(), steps.size()), (3, 6, 30));
        assert_eq!(phases.boundaries(), 1..6);
        for (i, r) in std::iter::successors(Some(Stamp::initial()), |&r| bounds.tick(r)).enumerate()
        {
            assert_eq!(ballots.position(r), i / 10);
            assert_eq!(phases.position(r), i / 5);
            assert_eq!(steps.position(r), i);
        }
    }

    #[test]
    fn thresholds_start_the_next_group_of_rounds() {
        let bounds = Bounds::<Stamp>::new([3, 2, 5]);
        for dim in [StampDim::Ballot, StampDim::Phase, StampDim::Step] {
            let axis = Axis::new(bounds.clone(), dim);
            for b in axis.boundaries() {
                let threshold = axis.threshold(b);
                assert_eq!(axis.position(threshold), b);
                for r in std::iter::successors(Some(Stamp::initial()), |&r| bounds.tick(r)) {
                    assert_eq!(r < threshold, axis.position(r) < b);
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "invalid axis boundary")]
    fn rejects_the_left_endpoint() {
        Axis::new(Bounds::<Stamp>::new([3, 2, 5]), StampDim::Ballot).threshold(0);
    }

    #[test]
    #[should_panic(expected = "invalid axis boundary")]
    fn rejects_the_right_endpoint() {
        let axis = Axis::new(Bounds::<Stamp>::new([3, 2, 5]), StampDim::Ballot);
        axis.threshold(axis.size());
    }

    #[test]
    fn a_reception_crosses_only_intervening_boundaries() {
        let axis = Axis::new(Bounds::<Stamp>::new([3, 2, 5]), StampDim::Phase);
        let local = Stamp::from_indices(&[0, 1, 4]).unwrap();
        let remote = Stamp::from_indices(&[2, 0, 0]).unwrap();
        let crossed: Vec<_> = axis
            .boundaries()
            .filter(|&b| axis.crosses(local, remote, b))
            .collect();
        assert_eq!(crossed, [2, 3, 4]);
        assert!(!axis.crosses(remote, local, 3));
        assert!(!axis.crosses(local, local, 1));
        assert!(!axis.crosses(local, remote, 0));
        assert!(!axis.crosses(local, remote, axis.size()));
    }

    #[test]
    fn singleton_axis_ignores_the_suffix_size() {
        let axis = Axis::new(Bounds::<Stamp>::new([1, 3, usize::MAX]), StampDim::Ballot);
        assert_eq!(axis.size(), 1);
        assert!(axis.boundaries().is_empty());
        assert_eq!(axis.position(Stamp::from_indices(&[0, 2, 5]).unwrap()), 0);
    }

    #[test]
    #[should_panic(expected = "round outside axis bounds")]
    fn rejects_an_out_of_bounds_suffix() {
        let axis = Axis::new(Bounds::<Stamp>::new([3, 2, 5]), StampDim::Ballot);
        axis.position(Stamp::from_indices(&[0, 2, 0]).unwrap());
    }

    #[test]
    #[should_panic(expected = "round axis size exceeds usize")]
    fn rejects_prefix_size_overflow() {
        Axis::new(Bounds::<Stamp>::new([usize::MAX, 2, 1]), StampDim::Phase);
    }
}
