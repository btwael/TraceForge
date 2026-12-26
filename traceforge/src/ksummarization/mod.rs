//! Bounded asynchronous protocols with one collect per process and full round.
//!
//! Use [`Driver::run`] inside [`crate::verify`] for direct exploration.
//! [`SplitExplorer`] accepts the same initialization and step functions and
//! starts a separate verification for each [`Partition`].
//! [`BlockDriver::run_from`] executes a single block from a [`ProtocolState`].
//! [`BlockDriver::explore_from`] gathers all completed successors of that block.
//!
//! A split uses the prefix of the round through the chosen dimension. For an
//! `(epoch, view, phase)` round, splitting by view groups all phases of an
//! `(epoch, view)` pair together. [`Axis::boundaries`] gives the valid cuts.
//! Boundary `b` separates positions less than `b` from positions at least `b`.
//!
//! Only a collect on the left that selects a message stamped on the right
//! crosses the boundary. All processes contribute to one mask per execution.
//! A cut separates blocks at every uncrossed boundary. Exact pass `k` accepts
//! the partitions whose longest block contains `k + 1` positions. For example,
//! `[true, false, true]` belongs to pass 1 and `[true, true, false]` to pass 2.
//! Each partition starts at the initial round with the full protocol bounds.
//! There is no global barrier or reuse of states between runs.

mod axis;
mod backend;
mod block;
mod bounds;
mod collect;
mod context;
mod driver;
mod message;
mod program;
mod round;
mod split;

pub use axis::Axis;
pub use block::{Block, BlockDriver, BlockExploration, ProcessState, ProtocolState};
pub use bounds::Bounds;
pub use collect::{Collect, CollectRequest};
pub use context::Context;
pub use driver::{Driver, Outcome, Status};
pub use message::{Batch, Envelope};
pub use program::{Entry, Next, Step};
pub use round::{Round, RoundDimension};
pub use split::{Partition, PartitionExplorer, PartitionStats, SplitExplorer, SplitStats};
pub use traceforge_macros::{Round, RoundDimension};

/// Stable zero-based index of a process within one driver.
pub type Pid = usize;
