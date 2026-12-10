use std::marker::PhantomData;
use std::sync::mpsc;
use std::time::Duration;

use super::{
    Multi, RecvError, RecvTimeoutError, SendError, TryRecvError, TrySendError, check_capacity,
};
use crate::Error;

pub(super) fn channel<T, P>(capacity: usize) -> Result<(Sender<T, P>, Receiver<T>), Error> {
    check_capacity(capacity)?;
    let (sender, receiver) = mpsc::sync_channel(capacity);
    Ok((Sender::new(sender), Receiver { inner: receiver }))
}

pub struct Sender<T, P = Multi> {
    inner: mpsc::SyncSender<T>,
    producers: PhantomData<fn() -> P>,
}

impl<T, P> Sender<T, P> {
    fn new(inner: mpsc::SyncSender<T>) -> Self {
        Self {
            inner,
            producers: PhantomData,
        }
    }

    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        self.inner.send(value).map_err(|error| SendError(error.0))
    }

    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        self.inner.try_send(value).map_err(|error| match error {
            mpsc::TrySendError::Full(value) => TrySendError::Full(value),
            mpsc::TrySendError::Disconnected(value) => TrySendError::Closed(value),
        })
    }
}

impl<T> Clone for Sender<T, Multi> {
    fn clone(&self) -> Self {
        Self::new(self.inner.clone())
    }
}

pub struct Receiver<T> {
    inner: mpsc::Receiver<T>,
}

impl<T> Receiver<T> {
    pub fn recv(&self) -> Result<T, RecvError> {
        self.inner.recv().map_err(|_| RecvError::Closed)
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        self.inner.try_recv().map_err(|error| match error {
            mpsc::TryRecvError::Empty => TryRecvError::Empty,
            mpsc::TryRecvError::Disconnected => TryRecvError::Closed,
        })
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        self.inner
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => RecvTimeoutError::Timeout,
                mpsc::RecvTimeoutError::Disconnected => RecvTimeoutError::Closed,
            })
    }

    pub fn drain(&self, max: usize) -> Vec<T> {
        self.inner.try_iter().take(max).collect()
    }
}
