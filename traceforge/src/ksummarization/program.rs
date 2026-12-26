use super::{Batch, CollectRequest, Round};

/// Why the driver is entering a new full round.
#[derive(Debug)]
pub enum Entry<R, M> {
    /// Initial entry or a protocol-requested change of round.
    Normal,
    /// The preceding collect consumed this batch at a strictly earlier round.
    /// The destination is still free to collect once.
    CatchUp(Batch<R, M>),
}

/// Return one action after performing the local computation and sends.
#[must_use]
pub enum Step<S, R: Round, M> {
    /// Advance the innermost dimension, carrying if necessary.
    Tick,
    /// Advance this dimension and reset its inner dimensions.
    Advance(R::Dim),
    /// Request a strictly later full round.
    Jump(R),
    /// Produced by [`super::Collect::otherwise`].
    Collect(CollectRequest<S, R, M>),
    /// Finish this process with its current state.
    Return,
}

/// A same-round continuation must leave the round or terminate.
/// There is deliberately no second collect here.
#[must_use]
pub enum Next<R: Round> {
    Tick,
    Advance(R::Dim),
    Jump(R),
    Return,
}
