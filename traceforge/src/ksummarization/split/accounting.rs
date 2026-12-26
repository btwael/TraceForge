//! A deadlock can bypass the final mask comparison. Record when the last
//! required bit first becomes true and when a forbidden crossing rejects a
//! run. Only blocks with an exact mask belong to this partition.

use super::{Partition, PartitionStats};
use crate::coverage::ExecutionObserver;
use crate::monitor_types::EndCondition;
use crate::{Config, CoverageInfo, ExecutionId};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const REJECTED: &str = "traceforge::ksummarization::rejected";
const COMPLETE: &str = "traceforge::ksummarization::mask_complete";

pub(in crate::ksummarization) fn reject() -> ! {
    crate::cover!(REJECTED);
    crate::assume!(false);
    unreachable!("a failed assumption cannot resume")
}

pub(super) fn complete() {
    crate::cover!(COMPLETE);
}

struct Observer {
    needs_crossings: bool,
    pruned: Arc<AtomicUsize>,
    original: Arc<Mutex<Vec<Box<dyn ExecutionObserver + Send>>>>,
}

impl ExecutionObserver for Observer {
    fn before(&mut self, id: ExecutionId) {
        for observer in self.original.lock().unwrap().iter_mut() {
            observer.before(id);
        }
    }

    fn after(&mut self, id: ExecutionId, end: &EndCondition, mut info: CoverageInfo) {
        let rejected = info.coverage.remove(REJECTED).is_some();
        let complete = info.coverage.remove(COMPLETE).is_some();
        if rejected || (self.needs_crossings && !complete) {
            self.pruned.fetch_add(1, Ordering::Relaxed);
        }
        for observer in self.original.lock().unwrap().iter_mut() {
            observer.after(id, end, info.clone());
        }
    }

    fn at_end_of_exploration(&mut self) {
        for observer in self.original.lock().unwrap().iter_mut() {
            observer.at_end_of_exploration();
        }
    }
}

pub(super) fn verify(
    config: &Config,
    partition: Partition,
    run: impl Fn() + Send + Sync + 'static,
) -> PartitionStats {
    let (stats, pruned) = verify_runs(config, partition.k() > 0, run);
    PartitionStats {
        partition,
        execs: stats.execs,
        block: stats.block - pruned,
        pruned,
    }
}

/// Whole partitions classify incomplete deadlocks by their crossing mask.
/// Single blocks keep local stalls separate from rejected completed attempts.
pub(in crate::ksummarization) fn verify_runs(
    config: &Config,
    require_complete_mask: bool,
    run: impl Fn() + Send + Sync + 'static,
) -> (crate::Stats, usize) {
    let mut config = config.clone();
    let pruned = Arc::new(AtomicUsize::new(0));
    // Config clones normally share their callback list. Isolate this partition's
    // observer from subsequent partitions and any direct runs using the original.
    let observer = Observer {
        needs_crossings: require_complete_mask,
        pruned: pruned.clone(),
        original: config.callbacks,
    };
    config.callbacks = Arc::new(Mutex::new(vec![Box::new(observer)]));
    let stats = crate::verify(config, run);
    (stats, pruned.load(Ordering::Relaxed))
}
