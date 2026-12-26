//! Exact passes over partitions of consecutive axis positions.

use std::ops::Range;

/// One partition of the axis at every uncrossed boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Partition {
    k: usize,
    mask: Vec<bool>,
    blocks: Vec<Range<usize>>,
}

impl Partition {
    /// Zero-based pass number, one less than the longest block's length.
    pub fn k(&self) -> usize {
        self.k
    }

    /// Bit `b - 1` is true exactly when boundary `b` must be crossed.
    pub fn mask(&self) -> &[bool] {
        &self.mask
    }

    /// Consecutive, nonempty half-open intervals in axis order.
    pub fn blocks(&self) -> &[Range<usize>] {
        &self.blocks
    }
}

/// Generate compositions of `size` with maximum part exactly `k + 1`.
/// Trying shorter blocks first gives lexicographic mask order (cuts first).
pub(super) fn partitions(size: usize, k: usize) -> impl Iterator<Item = Partition> {
    assert!(
        k < size,
        "partition pass must be smaller than the axis size"
    );
    let width = k + 1;
    let mut blocks: Vec<Range<usize>> = Vec::new();
    let mut full_blocks = 0usize;

    std::iter::from_fn(move || {
        // The current prefix doubles as the search stack. On resumption the
        // axis is full, so we first backtrack to the next longer choice.
        let mut tried = 0;
        loop {
            let start = blocks.last().map_or(0, |block| block.end);
            let remaining = size - start;
            if tried >= remaining.min(width) {
                let previous = blocks.pop()?;
                tried = previous.len();
                full_blocks -= usize::from(tried == width);
                continue;
            }

            let mut length = tried + 1;
            // Until the first full block, reserve enough room for one in
            // the suffix. When that fails, only a full block fits here.
            if full_blocks == 0 && remaining - length < width {
                length = width;
            }
            full_blocks += usize::from(length == width);
            let end = start + length;
            blocks.push(start..end);
            tried = 0;
            if end == size {
                let mut mask = vec![true; size - 1];
                for block in blocks.iter().skip(1) {
                    mask[block.start - 1] = false;
                }
                return Some(Partition {
                    k,
                    mask,
                    blocks: blocks.clone(),
                });
            }
        }
    })
    .fuse()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn separated_crossings_have_smaller_width_than_adjacent_crossings() {
        let pairs: Vec<_> = partitions(4, 1).collect();
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs[3].mask(), [true, false, true]);
        assert_eq!(pairs[3].blocks(), [0..2, 2..4]);

        let triples: Vec<_> = partitions(4, 2).collect();
        assert_eq!(triples.len(), 2);
        assert_eq!(triples[0].mask(), [false, true, true]);
        assert_eq!(triples[1].mask(), [true, true, false]);
    }

    #[test]
    fn every_mask_occurs_once_in_its_exact_pass() {
        for size in 1..=10 {
            let mut seen = HashSet::new();
            for k in 0..size {
                for partition in partitions(size, k) {
                    assert_eq!(partition.k(), k);
                    assert_eq!(partition.mask().len(), size - 1);
                    assert!(seen.insert(partition.mask().to_vec()));

                    let mut start = 0;
                    let mut width = 0;
                    for block in partition.blocks() {
                        assert_eq!(block.start, start);
                        assert!(!block.is_empty());
                        width = width.max(block.len());
                        start = block.end;
                    }
                    assert_eq!(start, size);
                    assert_eq!(width, k + 1);
                    for b in 1..size {
                        let cut = partition.blocks().iter().any(|block| block.start == b);
                        assert_eq!(partition.mask()[b - 1], !cut);
                    }
                }
            }
            assert_eq!(seen.len(), 2usize.pow((size - 1) as u32));
        }
    }

    #[test]
    fn extreme_passes_scale_beyond_a_machine_word() {
        let size = 100_000;
        let mut singles = partitions(size, 0);
        assert_eq!(singles.next().unwrap().blocks().len(), size);
        assert_eq!(singles.next(), None);
        assert_eq!(singles.next(), None);

        let mut whole = partitions(size, size - 1);
        let only = whole.next().unwrap();
        assert_eq!(only.blocks().len(), 1);
        assert_eq!(only.blocks()[0], 0..size);
        assert_eq!(whole.next(), None);
    }

    #[test]
    #[should_panic(expected = "partition pass must be smaller")]
    fn rejects_out_of_range_pass() {
        let _ = partitions(3, 3);
    }
}
