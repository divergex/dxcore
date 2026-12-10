use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::Inner;
use super::event::{MarketData, MarketEvent, owner};
use crate::Error;
use crate::core::Instrument;
use crate::queue::{Subscriber, TrySendError};
use crate::trading::{BookOrder, MatcherCommand, OrderId, Price, Side};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OrderKind {
    Market,
    Limit(f64),
}

#[derive(Clone)]
pub struct ExchangeSession {
    shared: Arc<Shared>,
}

struct Shared {
    id: u32,
    next: AtomicU32,
    exchange: Arc<Inner>,
}

impl ExchangeSession {
    pub(super) fn new(id: u32, exchange: Arc<Inner>) -> Self {
        Self {
            shared: Arc::new(Shared {
                id,
                next: AtomicU32::new(1),
                exchange,
            }),
        }
    }

    pub fn id(&self) -> u32 {
        self.shared.id
    }

    pub fn submit(
        &self,
        symbol: &str,
        side: Side,
        kind: OrderKind,
        quantity: f64,
    ) -> Result<OrderId, Error> {
        let venue = self.shared.exchange.venue(symbol)?;
        if !quantity.is_finite() || quantity <= 0.0 {
            return Err(Error::Interface(format!("invalid quantity: {quantity}")));
        }
        let price = match kind {
            OrderKind::Market => None,
            OrderKind::Limit(price) => Some(Price::new(venue.tick.ticks(price)?)),
        };

        let id = self.mint_id()?;
        let order = match price {
            Some(price) => BookOrder::limit(id, side, price, quantity),
            None => BookOrder::market(id, side, quantity),
        };
        venue
            .orders
            .try_send(MatcherCommand::Submit(order))
            .map_err(|error| send_failure(symbol, error))?;
        Ok(id)
    }

    pub fn cancel(&self, symbol: &str, id: OrderId) -> Result<(), Error> {
        if owner(id) != self.shared.id {
            return Err(Error::Interface(format!(
                "order {} does not belong to this connection",
                id.0
            )));
        }
        self.shared
            .exchange
            .venue(symbol)?
            .orders
            .try_send(MatcherCommand::Cancel(id))
            .map_err(|error| send_failure(symbol, error))
    }

    pub fn instrument(&self, symbol: &str) -> Result<Instrument, Error> {
        Ok(self.shared.exchange.venue(symbol)?.instrument.clone())
    }

    pub fn instruments(&self) -> Vec<Instrument> {
        self.shared.exchange.instruments()
    }

    pub fn snapshot(&self, symbol: &str) -> Result<MarketData, Error> {
        self.shared.exchange.snapshot(symbol)
    }

    pub fn market(&self, symbol: &str) -> Result<Subscriber<MarketEvent>, Error> {
        Ok(self.shared.exchange.venue(symbol)?.feed.resubscribe())
    }

    fn mint_id(&self) -> Result<OrderId, Error> {
        let sequence = self.shared.next.fetch_add(1, Ordering::Relaxed);
        if sequence == u32::MAX {
            return Err(Error::Interface(
                "this connection has used up its order ids".into(),
            ));
        }
        Ok(OrderId(
            (u64::from(self.shared.id) << 32) | u64::from(sequence),
        ))
    }
}

fn send_failure<T>(symbol: &str, error: TrySendError<T>) -> Error {
    match error {
        TrySendError::Full(_) => Error::Interface(format!("{symbol} order queue is full")),
        TrySendError::Closed(_) => Error::Connection(format!("{symbol} venue is closed")),
    }
}
