//! The only mapping between protocol IDs/stamps and Must threads/vector tags.

use super::{Batch, Bounds, Collect, Envelope, Pid, Round};
use crate::msg::Message;
use crate::thread::{self, ThreadId};
use std::fmt::Debug;
use std::sync::Arc;

pub(super) fn validate_bounds<R: Round>(bounds: &Bounds<R>) {
    assert!(
        bounds
            .limits()
            .iter()
            .all(|&limit| u32::try_from(limit - 1).is_ok()),
        "each round coordinate must fit a TraceForge u32 tag"
    );
}

fn tag<R: Round>(round: R) -> Vec<u32> {
    round
        .indices()
        .into_iter()
        .map(|index| u32::try_from(index).expect("round exceeds tag range"))
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Peers(Arc<[ThreadId]>);

#[cfg(feature = "print_vals_custom")]
impl std::fmt::Display for Peers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Peers {:?}", self.0)
    }
}

impl Peers {
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn send<R: Round, M>(&self, dst: Pid, message: Envelope<R, M>)
    where
        M: Clone + Debug + PartialEq + Send + 'static,
    {
        crate::send_vec_tagged_msg(self.0[dst], tag(message.round), message);
    }
}

pub(super) fn launch<T: Message + 'static>(
    count: usize,
    process: impl Fn(Pid, &Peers) -> T + Send + Sync + 'static,
) -> Vec<T> {
    // Use normal spawn scheduling points so saved counterexamples can replay
    // each creation. Only the launcher sends untagged startup messages.
    let launcher = thread::current().id();
    let process = Arc::new(process);
    let mut handles = Vec::with_capacity(count);
    for pid in 0..count {
        let process = process.clone();
        let worker = thread::Builder::new()
            .name(format!("P{pid}"))
            .spawn(move || {
                let peers = crate::recv_tagged_msg_block(move |sender, tag| {
                    sender == launcher && tag.is_none()
                });
                process(pid, &peers)
            })
            .unwrap();
        handles.push(worker);
    }
    let peers = Peers(handles.iter().map(|h| h.thread().id()).collect());
    for &id in peers.0.iter() {
        crate::send_msg(id, peers.clone());
    }
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

pub(super) fn collect<S, R: Round, M: 'static>(round: R, spec: Collect<S, R, M>) -> Batch<R, M> {
    let values = crate::inbox_with_vec_tag_and_bounds(
        move |_, stamp| {
            let Some(stamp) = stamp else { return false };
            let indices: Vec<_> = stamp.into_iter().map(|i| i as usize).collect();
            R::from_indices(&indices)
                .is_some_and(|remote| remote >= round && (spec.accepts)(round, remote))
        },
        spec.min,
        spec.max,
    );
    Batch::new(
        values
            .into_iter()
            .flatten()
            .map(crate::expect_msg)
            .collect(),
    )
}
