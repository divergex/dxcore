use std::fmt;

use crate::Error;

mod channel;
mod log;

pub use channel::{Receiver, Sender};
pub use log::{Publisher, Subscriber};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Single;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Multi;

pub fn spsc<T>(capacity: usize) -> Result<(Sender<T, Single>, Receiver<T>), Error> {
    channel::channel(capacity)
}

pub fn mpsc<T>(capacity: usize) -> Result<(Sender<T, Multi>, Receiver<T>), Error> {
    channel::channel(capacity)
}

pub fn spmc<T>(capacity: usize) -> Result<(Publisher<T, Single>, Subscriber<T>), Error> {
    log::channel(capacity)
}

pub fn mpmc<T>(capacity: usize) -> Result<(Publisher<T, Multi>, Subscriber<T>), Error> {
    log::channel(capacity)
}

fn check_capacity(capacity: usize) -> Result<(), Error> {
    if capacity == 0 {
        return Err(Error::Interface("queue capacity must be positive".into()));
    }
    Ok(())
}

pub struct SendError<T>(pub T);

impl<T> fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SendError(..)")
    }
}

impl<T> fmt::Display for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("sending on a queue whose receiver is gone")
    }
}

impl<T> std::error::Error for SendError<T> {}

pub enum TrySendError<T> {
    Full(T),
    Closed(T),
}

impl<T> TrySendError<T> {
    pub fn into_inner(self) -> T {
        match self {
            Self::Full(value) | Self::Closed(value) => value,
        }
    }
}

impl<T> fmt::Debug for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(_) => f.write_str("Full(..)"),
            Self::Closed(_) => f.write_str("Closed(..)"),
        }
    }
}

impl<T> fmt::Display for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(_) => f.write_str("queue is full"),
            Self::Closed(_) => f.write_str("queue receiver is gone"),
        }
    }
}

impl<T> std::error::Error for TrySendError<T> {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Closed,
    Lagged(u64),
}

impl fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("queue is empty"),
            Self::Closed => f.write_str("queue is closed"),
            Self::Lagged(missed) => write!(f, "subscriber lagged and missed {missed} items"),
        }
    }
}

impl std::error::Error for TryRecvError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvError {
    Closed,
    Lagged(u64),
}

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("queue is closed"),
            Self::Lagged(missed) => write!(f, "subscriber lagged and missed {missed} items"),
        }
    }
}

impl std::error::Error for RecvError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvTimeoutError {
    Timeout,
    Closed,
    Lagged(u64),
}

impl fmt::Display for RecvTimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timed out waiting on the queue"),
            Self::Closed => f.write_str("queue is closed"),
            Self::Lagged(missed) => write!(f, "subscriber lagged and missed {missed} items"),
        }
    }
}

impl std::error::Error for RecvTimeoutError {}
