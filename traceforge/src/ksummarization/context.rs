use super::{backend::Peers, Collect, Envelope, Pid, Round};
use std::fmt::Debug;
use std::marker::PhantomData;
use std::ops::Range;

/// Operations available to one process at its current full round.
/// The driver owns the stamp. Protocol code supplies just the payload.
pub struct Context<'a, S, R, M> {
    pid: Pid,
    round: R,
    peers: &'a Peers,
    protocol: PhantomData<fn(&mut S, M)>,
}

impl<'a, S, R: Round, M> Context<'a, S, R, M> {
    pub(super) fn new(pid: Pid, round: R, peers: &'a Peers) -> Self {
        Self {
            pid,
            round,
            peers,
            protocol: PhantomData,
        }
    }

    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Every other process in increasing ID order.
    pub fn peers(&self) -> impl Iterator<Item = Pid> {
        let me = self.pid;
        self.processes().filter(move |&pid| pid != me)
    }

    /// All processes, including this one, in increasing ID order.
    pub fn processes(&self) -> Range<Pid> {
        0..self.peers.len()
    }

    /// Emit one ordinary TraceForge send tagged with all round coordinates.
    pub fn send(&mut self, dst: Pid, payload: M)
    where
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        self.peers.send(
            dst,
            Envelope {
                sender: self.pid,
                round: self.round,
                payload,
            },
        );
    }

    /// Request one atomic batch with inclusive cardinality bounds.
    /// Pass `None` for no upper bound. The pure predicate receives the
    /// local round and the candidate send stamp. Older messages are always
    /// obsolete. TraceForge applies its configured ordering to matching messages.
    pub fn collect(
        &self,
        min: usize,
        max: impl Into<Option<usize>>,
        accepts: impl Fn(R, R) -> bool + Send + Sync + 'static,
    ) -> Collect<S, R, M> {
        let max = max.into();
        assert!(
            max.is_none_or(|n| min <= n),
            "collect minimum exceeds maximum"
        );
        Collect {
            min,
            max,
            accepts: Box::new(accepts),
            protocol: PhantomData,
        }
    }
}
