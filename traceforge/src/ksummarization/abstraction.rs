//! Translate a summary along one axis coordinate. Verification itself always
//! uses the original rounds, bounds, reception predicate and block.

use super::{Axis, Block, Bounds, Next, Pid, ProtocolState, Round, Status, Step};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy)]
pub(super) struct Abstraction {
    dim: usize,
    stride: usize,
    period: usize,
}

impl Abstraction {
    pub(super) fn new<R: Round>(axis: &Axis<R>, dimension: R::Dim) -> Self {
        let dim = R::dim_index(dimension);
        let prefix = axis.prefix_len();
        assert!(
            dim < prefix,
            "abstract dimension must be part of the split axis"
        );
        let limits = axis.bounds().limits();
        let stride = limits[dim + 1..prefix].iter().product();
        Self {
            dim,
            stride,
            period: limits[dim] * stride,
        }
    }

    /// Normalize a copy for lookup only. Leave stopped processes and processes
    /// already in a later outer coordinate alone. They do not execute here.
    pub(super) fn normalize<S, R: Round>(
        self,
        axis: &Axis<R>,
        block: &mut Block,
        input: &mut ProtocolState<S, R>,
    ) -> Option<Origin> {
        let group = block.start / self.period;
        if (block.end - 1) / self.period != group {
            // A carry resets the chosen coordinate inside this block. It
            // cannot collide with any normalized, single-group interval.
            return None;
        }
        let base = (block.start % self.period) / self.stride;
        // The entire enclosing interval has only one placement for a
        // block that already touches both ends. No exit tracking needed.
        if base == 0 && (block.end - 1) % self.period >= self.period - self.stride {
            return None;
        }
        let offset = base * self.stride;
        *block = block.start - offset..block.end - offset;
        if base != 0 {
            for p in &mut input.processes {
                if p.status.is_none() && axis.position(p.round) / self.period == group {
                    let mut indices = p.round.indices();
                    indices[self.dim] -= base;
                    p.round = R::from_indices(&indices).expect("invalid relative round");
                }
            }
        }
        Some(Origin {
            dim: self.dim,
            base,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Origin {
    dim: usize,
    base: usize,
}

// A ready round alone loses the source of a possible cutoff. A cutoff
// alone loses the destination. Retain the last instruction for each PID
// before deduplication, including distinct jumps with identical cutoffs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Action<R> {
    Tick,
    Advance(usize),
    Jump(R),
    Return,
}

type Moves<R> = Vec<Option<(R, Action<R>)>>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Exit<S, R> {
    pub(super) joint: ProtocolState<S, R>,
    moves: Option<Moves<R>>,
}

impl<S, R: Round> Exit<S, R> {
    pub(super) fn new(joint: ProtocolState<S, R>, tracker: Option<Tracker<R>>) -> Self {
        let moves = tracker.map(|t| std::mem::take(&mut *t.0.lock().unwrap()));
        Self { joint, moves }
    }

    pub(super) fn translate(
        mut self,
        bounds: &Bounds<R>,
        input: &ProtocolState<S, R>,
        from: Origin,
        to: Origin,
    ) -> ProtocolState<S, R> {
        let translate = |round: R| {
            let mut indices = round.indices();
            // Jumping into a later outer coordinate can reset this
            // coordinate below the old base. Apply the signed difference
            // directly, without constructing a negative relative stamp.
            let i = &mut indices[from.dim];
            *i = if to.base >= from.base {
                i.checked_add(to.base - from.base)?
            } else {
                i.checked_sub(from.base - to.base)?
            };
            R::from_indices(&indices)
        };
        let moves = self.moves.take().expect("missing summary exit actions");
        for (pid, movement) in moves.into_iter().enumerate() {
            let p = &mut self.joint.processes[pid];
            let Some((source, action)) = movement else {
                p.round = input.processes[pid].round;
                continue;
            };
            let source = translate(source).expect("invalid translated source round");
            let next = match action {
                Action::Tick => bounds.tick(source),
                Action::Advance(dim) => bounds.advance_index(source, dim),
                Action::Jump(target) => translate(target).filter(|&t| bounds.contains(t)),
                Action::Return => {
                    p.round = source;
                    p.status = Some(Status::Returned);
                    continue;
                }
            };
            p.round = next.unwrap_or(source);
            p.status = next.is_none().then_some(Status::Cutoff);
        }
        self.joint
    }
}

/// A selected future batch always re-enters the step function inside the
/// block. Only explicit steps and same-round continuations can exit it.
#[derive(Clone)]
pub(super) struct Tracker<R>(Arc<Mutex<Moves<R>>>);

impl<R: Round> Tracker<R> {
    pub(super) fn new(processes: usize) -> Self {
        Self(Arc::new(Mutex::new(vec![None; processes])))
    }

    pub(super) fn record<S: 'static, M: 'static>(
        &self,
        pid: Pid,
        round: R,
        step: Step<S, R, M>,
    ) -> Step<S, R, M> {
        let action = match step {
            Step::Tick => Action::Tick,
            Step::Advance(dim) => Action::Advance(R::dim_index(dim)),
            Step::Jump(target) => Action::Jump(target),
            Step::Return => Action::Return,
            Step::Collect(mut request) => {
                let tracker = self.clone();
                let otherwise = request.otherwise;
                request.otherwise = Box::new(move |state, batch| {
                    let next = otherwise(state, batch);
                    let action = match next {
                        Next::Tick => Action::Tick,
                        Next::Advance(dim) => Action::Advance(R::dim_index(dim)),
                        Next::Jump(target) => Action::Jump(target),
                        Next::Return => Action::Return,
                    };
                    tracker.0.lock().unwrap()[pid] = Some((round, action));
                    next
                });
                return Step::Collect(request);
            }
        };
        self.0.lock().unwrap()[pid] = Some((round, action));
        step
    }
}
