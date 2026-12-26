//! Symbolic reception rules used before starting a concrete verification.

mod feasibility;
mod round;

pub use feasibility::BlockFeasibility;
pub use round::SymRound;

use super::Round;
use crate::symbolic::SymExpr;

/// One protocol-wide reception rule, in concrete and symbolic form.
///
/// Use [`#[reception]`](crate::ksummarization::reception) to generate both
/// forms from the same pure Rust predicate. A collect may additionally
/// restrict this rule based on local state.
///
/// ```
/// use traceforge::ksummarization::*;
///
/// #[derive(Round, Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
/// struct Time { phase: usize }
///
/// #[reception]
/// fn accepts(local: Time, remote: Time) -> bool {
///     remote == local || (local.phase == 0 && remote > local)
/// }
///
/// // The ordinary function is still usable in ctx.collect(..., accepts).
/// let axis = Axis::new(Bounds::new([3]), TimeDim::Phase);
/// let mut analysis = BlockFeasibility::new(&axis, accepts_policy());
/// assert_eq!(analysis.impossible_boundary(1..3), Some(2));
/// // A message from phase 2 to phase 0 can cross both boundaries.
/// assert_eq!(analysis.impossible_boundary(0..3), None);
/// ```
#[derive(Clone, Copy)]
pub struct Reception<R: Round> {
    pub(super) accepts: fn(R, R) -> bool,
    formula: fn(&SymRound<R>, &SymRound<R>) -> SymExpr,
}

impl<R: Round> Reception<R> {
    /// Implementation detail of the attribute macro. The formula must allow
    /// every pair accepted by the concrete function for pruning to be sound.
    #[doc(hidden)]
    pub fn new(
        accepts: fn(R, R) -> bool,
        formula: fn(&SymRound<R>, &SymRound<R>) -> SymExpr,
    ) -> Self {
        Self { accepts, formula }
    }

    pub fn accepts(&self, local: R, remote: R) -> bool {
        (self.accepts)(local, remote)
    }

    pub fn formula(&self, local: &SymRound<R>, remote: &SymRound<R>) -> SymExpr {
        (self.formula)(local, remote)
    }
}
