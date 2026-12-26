use super::Pid;
use std::ops::Deref;

/// An occurrence of a message as stamped by [`super::Context::send`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope<R, M> {
    pub sender: Pid,
    pub round: R,
    pub payload: M,
}

#[cfg(feature = "print_vals_custom")]
impl<R: std::fmt::Debug, M: std::fmt::Debug> std::fmt::Display for Envelope<R, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "P{} @ {:?} {:?}", self.sender, self.round, self.payload)
    }
}

/// All messages consumed by one atomic collect. Messages are grouped by
/// increasing sender ID and listed in send order within each sender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch<R, M>(Vec<Envelope<R, M>>);

impl<R, M> Batch<R, M> {
    pub(super) fn new(mut messages: Vec<Envelope<R, M>>) -> Self {
        messages.sort_by_key(|message| message.sender);
        Self(messages)
    }

    /// The greatest stamp in the selected batch, or none for a timeout.
    pub fn max_round(&self) -> Option<R>
    where
        R: Copy + Ord,
    {
        self.iter().map(|message| message.round).max()
    }

    pub fn from_sender(&self, sender: Pid) -> impl Iterator<Item = &Envelope<R, M>> {
        self.iter().filter(move |message| message.sender == sender)
    }
}

impl<R, M> Deref for Batch<R, M> {
    type Target = [Envelope<R, M>];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<R, M> IntoIterator for Batch<R, M> {
    type Item = Envelope<R, M>;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
