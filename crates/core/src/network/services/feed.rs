use serde::Serialize;
use serde_json::Value;

use crate::queue::{Subscriber, TryRecvError};
use crate::serialization::to_value;

pub enum FeedEvent {
    Item(Value),
    Lagged(u64),
    Failed(String),
    Closed,
    Idle,
}

pub trait FeedCursor: Send {
    fn next(&mut self) -> FeedEvent;
}

pub struct Feed {
    name: String,
    open: Box<dyn Fn() -> Box<dyn FeedCursor> + Send + Sync>,
}

struct Cursor<T> {
    subscriber: Subscriber<T>,
}

impl<T: Serialize + Clone + Send + 'static> FeedCursor for Cursor<T> {
    fn next(&mut self) -> FeedEvent {
        match self.subscriber.try_recv() {
            Ok(item) => match to_value(&item) {
                Ok(value) => FeedEvent::Item(value),
                Err(error) => FeedEvent::Failed(error.to_string()),
            },
            Err(TryRecvError::Lagged(missed)) => FeedEvent::Lagged(missed),
            Err(TryRecvError::Closed) => FeedEvent::Closed,
            Err(TryRecvError::Empty) => FeedEvent::Idle,
        }
    }
}

impl Feed {
    pub fn new<T>(name: impl Into<String>, source: Subscriber<T>) -> Self
    where
        T: Serialize + Clone + Send + 'static,
    {
        Self {
            name: name.into(),
            open: Box::new(move || {
                Box::new(Cursor {
                    subscriber: source.resubscribe(),
                })
            }),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn open(&self) -> Box<dyn FeedCursor> {
        (self.open)()
    }
}
