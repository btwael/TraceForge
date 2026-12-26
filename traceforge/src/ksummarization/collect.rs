use super::{Batch, Next, Round, Step};

/// A deferred inbox request. Attach the same-round continuation with
/// [`otherwise`](Self::otherwise) and return the resulting step.
#[must_use = "call .otherwise(...) and return the resulting step"]
pub struct Collect<S, R, M> {
    pub(super) protocol: std::marker::PhantomData<fn(&mut S, M)>,
    pub(super) min: usize,
    pub(super) max: Option<usize>,
    pub(super) accepts: Box<dyn Fn(R, R) -> bool + Send + Sync>,
}

type Continuation<S, R, M> = Box<dyn FnOnce(&mut S, Batch<R, M>) -> Next<R>>;

/// The driver executes the collection before deciding whether to resume here.
pub struct CollectRequest<S, R: Round, M> {
    pub(super) spec: Collect<S, R, M>,
    pub(super) otherwise: Continuation<S, R, M>,
}

impl<S, R: Round, M> Collect<S, R, M> {
    /// Called only when the batch contains no future message, including
    /// an empty batch if the minimum is zero. A blocked collect waits.
    pub fn otherwise(
        self,
        f: impl FnOnce(&mut S, Batch<R, M>) -> Next<R> + 'static,
    ) -> Step<S, R, M> {
        Step::Collect(CollectRequest {
            spec: self,
            otherwise: Box::new(f),
        })
    }
}
