use std::marker::PhantomData;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{Multi, RecvError, RecvTimeoutError, TryRecvError, check_capacity};
use crate::Error;

struct State<T> {
    slots: Vec<Option<T>>,
    next: u64,
    publishers: usize,
}

impl<T> State<T> {
    fn capacity(&self) -> u64 {
        self.slots.len() as u64
    }

    fn oldest(&self) -> u64 {
        self.next.saturating_sub(self.capacity())
    }
}

struct Shared<T> {
    state: Mutex<State<T>>,
    wake: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        // No code path panics between mutations of `State`, so a poisoned lock
        // still guards consistent data.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) fn channel<T, P>(capacity: usize) -> Result<(Publisher<T, P>, Subscriber<T>), Error> {
    check_capacity(capacity)?;
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            slots: std::iter::repeat_with(|| None).take(capacity).collect(),
            next: 0,
            publishers: 1,
        }),
        wake: Condvar::new(),
    });
    let subscriber = Subscriber {
        shared: Arc::clone(&shared),
        cursor: 0,
    };
    let publisher = Publisher {
        shared,
        producers: PhantomData,
    };
    Ok((publisher, subscriber))
}

pub struct Publisher<T, P = Multi> {
    shared: Arc<Shared<T>>,
    producers: PhantomData<fn() -> P>,
}

impl<T, P> Publisher<T, P> {
    pub fn publish(&self, value: T) -> u64 {
        let mut state = self.shared.lock();
        let slot = (state.next % state.capacity()) as usize;
        let sequence = state.next;
        let evicted = state.slots[slot].replace(value);
        state.next += 1;
        drop(state);
        // A slow `Drop` must not stall readers.
        drop(evicted);
        self.shared.wake.notify_all();
        sequence
    }

    pub fn subscribe(&self) -> Subscriber<T> {
        let cursor = self.shared.lock().next;
        Subscriber {
            shared: Arc::clone(&self.shared),
            cursor,
        }
    }

    pub fn subscribe_from_oldest(&self) -> Subscriber<T> {
        let cursor = self.shared.lock().oldest();
        Subscriber {
            shared: Arc::clone(&self.shared),
            cursor,
        }
    }
}

impl<T> Clone for Publisher<T, Multi> {
    fn clone(&self) -> Self {
        self.shared.lock().publishers += 1;
        Self {
            shared: Arc::clone(&self.shared),
            producers: PhantomData,
        }
    }
}

impl<T, P> Drop for Publisher<T, P> {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.publishers -= 1;
        let closed = state.publishers == 0;
        drop(state);
        if closed {
            self.shared.wake.notify_all();
        }
    }
}

pub struct Subscriber<T> {
    shared: Arc<Shared<T>>,
    cursor: u64,
}

impl<T> Clone for Subscriber<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            cursor: self.cursor,
        }
    }
}

impl<T> Subscriber<T> {
    pub fn resubscribe(&self) -> Subscriber<T> {
        let cursor = self.shared.lock().next;
        Subscriber {
            shared: Arc::clone(&self.shared),
            cursor,
        }
    }
}

fn missed<T>(cursor: u64, state: &State<T>) -> u64 {
    state.oldest().saturating_sub(cursor)
}

fn take<T: Clone>(cursor: &mut u64, state: &State<T>) -> Result<T, TryRecvError> {
    if *cursor >= state.next {
        return Err(if state.publishers == 0 {
            TryRecvError::Closed
        } else {
            TryRecvError::Empty
        });
    }
    let slot = (*cursor % state.capacity()) as usize;
    let value = state.slots[slot]
        .clone()
        .expect("slots between oldest and next hold a value");
    *cursor += 1;
    Ok(value)
}

fn poll<T: Clone>(cursor: &mut u64, state: &State<T>) -> Result<T, TryRecvError> {
    let skipped = missed(*cursor, state);
    if skipped > 0 {
        *cursor += skipped;
        return Err(TryRecvError::Lagged(skipped));
    }
    take(cursor, state)
}

impl<T: Clone> Subscriber<T> {
    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        let state = self.shared.lock();
        poll(&mut self.cursor, &state)
    }

    pub fn recv(&mut self) -> Result<T, RecvError> {
        loop {
            match self.wait(None) {
                Ok(value) => return Ok(value),
                Err(TryRecvError::Closed) => return Err(RecvError::Closed),
                Err(TryRecvError::Lagged(missed)) => return Err(RecvError::Lagged(missed)),
                // Without a deadline only a spurious wake-up lands here.
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        let deadline = Instant::now().checked_add(timeout);
        match self.wait(deadline) {
            Ok(value) => Ok(value),
            Err(TryRecvError::Empty) => Err(RecvTimeoutError::Timeout),
            Err(TryRecvError::Closed) => Err(RecvTimeoutError::Closed),
            Err(TryRecvError::Lagged(missed)) => Err(RecvTimeoutError::Lagged(missed)),
        }
    }

    pub fn drain(&mut self, max: usize) -> Vec<T> {
        let state = self.shared.lock();
        let mut items = Vec::new();
        while items.len() < max && missed(self.cursor, &state) == 0 {
            match take(&mut self.cursor, &state) {
                Ok(value) => items.push(value),
                Err(_) => break,
            }
        }
        items
    }

    fn wait(&mut self, deadline: Option<Instant>) -> Result<T, TryRecvError> {
        let mut state = self.shared.lock();
        loop {
            match poll(&mut self.cursor, &state) {
                Err(TryRecvError::Empty) => {}
                other => return other,
            }
            state = match deadline {
                None => self
                    .shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let Some(left) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|left| !left.is_zero())
                    else {
                        return Err(TryRecvError::Empty);
                    };
                    self.shared
                        .wake
                        .wait_timeout(state, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
    }
}
