//! A real wait can suspend a worker before it has met all its assigned
//! crossings. Count successful receiver transitions for deadlock reporting.
//! Completed runs already satisfy the plan by construction.

use super::{Partition, PartitionStats};
use crate::coverage::ExecutionObserver;
use crate::monitor_types::EndCondition;
use crate::telemetry::Telemetry;
use crate::{Config, CoverageInfo, ExecutionId};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// Must invokes callbacks even for inconsistent graphs that it omits from
// Stats. Each engine runs a replay and its callback on the same OS thread.
// Keep a handle to its counters since Must is already borrowed in after().
struct Attempt {
    telemetry: Telemetry,
    blocked_before: u64,
    rejected: bool,
    fulfilled: usize,
}

thread_local! {
    static ATTEMPT: RefCell<Option<Attempt>> = const { RefCell::new(None) };
}

pub(in crate::ksummarization) fn mark_rejected() {
    ATTEMPT.with_borrow_mut(|current| {
        if let Some(attempt) = current {
            attempt.rejected = true;
        }
    });
}

pub(in crate::ksummarization) fn reject() -> ! {
    mark_rejected();
    crate::assume!(false);
    unreachable!("a failed assumption cannot resume")
}

pub(in crate::ksummarization) fn crossing() {
    ATTEMPT.with_borrow_mut(|current| {
        if let Some(attempt) = current {
            attempt.fulfilled += 1;
        }
    });
}

struct Observer {
    required: usize,
    pruned: Arc<AtomicUsize>,
    original: Arc<Mutex<Vec<Box<dyn ExecutionObserver + Send>>>>,
}

impl ExecutionObserver for Observer {
    fn before(&mut self, id: ExecutionId) {
        for observer in self.original.lock().unwrap().iter_mut() {
            observer.before(id);
        }
    }

    fn after(&mut self, id: ExecutionId, end: &EndCondition, info: CoverageInfo) {
        if let Some(attempt) = ATTEMPT.take() {
            if (attempt.rejected || attempt.fulfilled < self.required)
                && attempt
                    .telemetry
                    .read_counter("blocked".into())
                    .unwrap_or_default()
                    > attempt.blocked_before
            {
                self.pruned.fetch_add(1, Ordering::Relaxed);
            }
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
    let required = partition.blocks().iter().map(|b| b.len() - 1).sum();
    let (stats, pruned) = verify_runs(config, required, run);
    PartitionStats {
        partition,
        execs: stats.execs,
        block: stats.block - pruned,
        pruned,
    }
}

/// Whole partitions count a wait once, in its matching receiver assignment.
/// Single blocks keep local stalls separate from rejected completed attempts.
pub(in crate::ksummarization) fn verify_runs(
    config: &Config,
    required: usize,
    run: impl Fn() + Send + Sync + 'static,
) -> (crate::Stats, usize) {
    let mut config = config.clone();
    let pruned = Arc::new(AtomicUsize::new(0));
    // Config clones normally share their callback list. Isolate this partition's
    // observer from subsequent partitions and any direct runs using the original.
    let observer = Observer {
        required,
        pruned: pruned.clone(),
        original: config.callbacks,
    };
    config.callbacks = Arc::new(Mutex::new(vec![Box::new(observer)]));
    let stats = crate::verify(config, move || {
        let telemetry = crate::ExecutionState::with(|s| s.must.borrow().telemetry.clone());
        ATTEMPT.set(Some(Attempt {
            blocked_before: telemetry.read_counter("blocked".into()).unwrap_or_default(),
            telemetry,
            rejected: false,
            fulfilled: 0,
        }));
        run();
    });
    (stats, pruned.load(Ordering::Relaxed))
}
