//! Coordinates and lexicographic round stamps for asynchronous processes.

use std::fmt::Debug;
use std::hash::Hash;

/// One coordinate of a round, ordered by its zero-based index.
///
/// Counters have no protocol-defined limit. A phase enum has a fixed number
/// of values in declaration order. Both can have smaller exploration bounds.
pub trait RoundDimension: Copy + Ord + Debug + Hash + Send + Sync + 'static {
    /// The number of phases, or `None` for a counter.
    const SIZE: Option<usize>;

    fn index(self) -> usize;
    fn from_index(index: usize) -> Option<Self>;
}

macro_rules! counter_dimensions {
    ($($counter:ty),+ $(,)?) => {
        $(
            impl RoundDimension for $counter {
                const SIZE: Option<usize> = None;

                fn index(self) -> usize {
                    self as usize
                }

                fn from_index(index: usize) -> Option<Self> {
                    Self::try_from(index).ok()
                }
            }
        )+
    };
}

// Every value of a counter must have a lossless usize index.
counter_dimensions!(u8, u16, usize);
#[cfg(any(target_pointer_width = "32", target_pointer_width = "64"))]
counter_dimensions!(u32);
#[cfg(target_pointer_width = "64")]
counter_dimensions!(u64);

/// A nonempty tuple of coordinates, outermost first.
///
/// The order of rounds must match lexicographic order on `indices()`.
/// `from_indices` must invert that mapping and reject incorrect arities and
/// unrepresentable coordinates. All processes begin at the all-zero tuple.
pub trait Round: Copy + Ord + Debug + Hash + Send + Sync + 'static {
    /// A selector for a coordinate of this round.
    type Dim: Copy + Debug + Eq;

    fn initial() -> Self;
    fn indices(&self) -> Vec<usize>;
    fn from_indices(indices: &[usize]) -> Option<Self>;

    /// Each coordinate's intrinsic size, in the same order as `indices()`.
    fn dimensions() -> Vec<Option<usize>>;

    /// Zero-based position of a coordinate, starting at the outermost one.
    fn dim_index(dim: Self::Dim) -> usize;
}
