//! Finite exploration bounds for the coordinates of a round.

use super::round::Round;
use std::marker::PhantomData;

/// One positive, exclusive upper limit per coordinate of `R`.
///
/// The limits describe the rounds available to each process independently.
/// A tick or advance that would leave the outermost limit returns `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bounds<R: Round> {
    limits: Vec<usize>,
    round: PhantomData<R>,
}

impl<R: Round> Bounds<R> {
    /// Set limits in outermost-to-innermost order.
    ///
    /// # Panics
    ///
    /// Panics for missing or extra limits, a zero limit, or a limit allowing
    /// a coordinate outside its enum or integer type.
    pub fn new(limits: impl Into<Vec<usize>>) -> Self {
        let limits = limits.into();
        let dimensions = R::dimensions();
        assert!(
            !dimensions.is_empty(),
            "a round needs at least one coordinate"
        );
        assert_eq!(
            limits.len(),
            dimensions.len(),
            "expected one bound per round coordinate"
        );
        for (i, (&limit, size)) in limits.iter().zip(dimensions).enumerate() {
            assert!(limit > 0, "round bound {i} must be positive");
            if let Some(size) = size {
                assert!(limit <= size, "round bound {i} exceeds its dimension size");
            }
        }
        // A counter may use a narrower integer type than usize.
        let last: Vec<_> = limits.iter().map(|limit| limit - 1).collect();
        assert!(
            R::from_indices(&last).is_some(),
            "round bounds exceed the representable coordinates"
        );
        Self {
            limits,
            round: PhantomData,
        }
    }

    pub fn limits(&self) -> &[usize] {
        &self.limits
    }

    /// Test every coordinate independently, including for explicit jumps.
    pub fn contains(&self, round: R) -> bool {
        self.contains_indices(&round.indices())
    }

    pub(super) fn contains_indices(&self, indices: &[usize]) -> bool {
        indices.len() == self.limits.len()
            && indices.iter().zip(&self.limits).all(|(i, limit)| i < limit)
    }

    /// Move to the next in-bounds round in lexicographic order.
    pub fn tick(&self, round: R) -> Option<R> {
        self.advance_index(round, self.limits.len() - 1)
    }

    /// Increment `dim`, carrying left across full coordinates and resetting
    /// all coordinates to the right of the one that increased.
    pub fn advance(&self, round: R, dim: R::Dim) -> Option<R> {
        self.advance_index(round, R::dim_index(dim))
    }

    pub(super) fn advance_index(&self, round: R, dim: usize) -> Option<R> {
        let mut indices = round.indices();
        if dim >= indices.len() || !self.contains_indices(&indices) {
            return None;
        }
        let i = (0..=dim).rev().find(|&i| indices[i] + 1 < self.limits[i])?;
        indices[i] += 1;
        indices[i + 1..].fill(0);
        R::from_indices(&indices)
    }
}
