use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::event::{ExchangeEvent, Liquidity, MarketData, MarketEvent, now_millis, owner};
use crate::Error;
use crate::core::Instrument;
use crate::queue::{Multi, Publisher, RecvError, Sender, Single, Subscriber};
use crate::trading::{MatcherCommand, MatcherHandle, MatcherReport, OrderId, Price};

pub(super) type Routes = RwLock<HashMap<u32, Sender<ExchangeEvent, Multi>>>;

pub(super) fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Tick {
    units: i64,
    scale: f64,
}

impl Tick {
    pub(super) fn new(size: f64) -> Result<Self, Error> {
        if !size.is_finite() || size <= 0.0 {
            return Err(Error::Interface(format!("invalid tick size: {size}")));
        }
        for decimals in 0..=9 {
            let scale = 10f64.powi(decimals);
            let units = size * scale;
            if units.round() >= 1.0 && (units - units.round()).abs() < 1e-9 {
                return Ok(Self {
                    units: units.round() as i64,
                    scale,
                });
            }
        }
        Err(Error::Interface(format!(
            "tick size {size} needs more than 9 decimals"
        )))
    }

    pub(super) fn price(&self, ticks: i64) -> f64 {
        (ticks * self.units) as f64 / self.scale
    }

    pub(super) fn ticks(&self, price: f64) -> Result<i64, Error> {
        if !price.is_finite() || price <= 0.0 {
            return Err(Error::Interface(format!("invalid price: {price}")));
        }
        let scaled = price * self.scale;
        let rounded = scaled.round();
        if (scaled - rounded).abs() > 1e-6 || rounded >= i64::MAX as f64 {
            return Err(Error::Interface(format!(
                "price {price} is not on the instrument's tick grid"
            )));
        }
        let units = rounded as i64;
        if units % self.units != 0 {
            return Err(Error::Interface(format!(
                "price {price} is not a multiple of the tick size"
            )));
        }
        Ok(units / self.units)
    }
}

pub(super) struct Venue {
    pub(super) instrument: Instrument,
    pub(super) tick: Tick,
    pub(super) orders: Sender<MatcherCommand, Multi>,
    pub(super) market: Arc<RwLock<MarketData>>,
    pub(super) feed: Subscriber<MarketEvent>,
    pub(super) _matcher: MatcherHandle,
}

pub(super) struct Router {
    pub(super) symbol: String,
    pub(super) tick: Tick,
    pub(super) reports: Subscriber<MatcherReport>,
    pub(super) routes: Arc<Routes>,
    pub(super) market: Arc<RwLock<MarketData>>,
    pub(super) tape: Publisher<MarketEvent, Single>,
}

impl Router {
    pub(super) fn run(mut self) {
        loop {
            match self.reports.recv() {
                Ok(report) => self.handle(report),
                Err(RecvError::Lagged(missed)) => self.lost(missed),
                Err(RecvError::Closed) => return,
            }
        }
    }

    fn price(&self, price: Price) -> f64 {
        self.tick.price(price.ticks())
    }

    fn handle(&self, report: MatcherReport) {
        match report {
            MatcherReport::Accepted {
                id,
                remaining,
                rested,
            } => self.send(
                id,
                ExchangeEvent::Accepted {
                    symbol: self.symbol.clone(),
                    id,
                    remaining,
                    rested,
                },
            ),
            MatcherReport::Trade(trade) => {
                let price = self.price(trade.price);
                let now = now_millis();
                {
                    let mut market = write(&self.market);
                    market.last = Some(price);
                    market.volume += trade.quantity;
                    market.trades += 1;
                    market.updated = now;
                }
                self.tape.publish(MarketEvent::Trade {
                    symbol: self.symbol.clone(),
                    price,
                    quantity: trade.quantity,
                    timestamp: now,
                });
                for (id, liquidity) in [
                    (trade.taker_order_id, Liquidity::Taker),
                    (trade.maker_order_id, Liquidity::Maker),
                ] {
                    self.send(
                        id,
                        ExchangeEvent::Fill {
                            symbol: self.symbol.clone(),
                            id,
                            price,
                            quantity: trade.quantity,
                            liquidity,
                        },
                    );
                }
            }
            MatcherReport::Cancelled { id, quantity } => self.send(
                id,
                ExchangeEvent::Cancelled {
                    symbol: self.symbol.clone(),
                    id,
                    quantity,
                },
            ),
            MatcherReport::Rejected { id, reason } => self.send(
                id,
                ExchangeEvent::Rejected {
                    symbol: self.symbol.clone(),
                    id,
                    reason,
                },
            ),
            MatcherReport::Top { bid, ask } => {
                let (bid, ask) = (bid.map(|p| self.price(p)), ask.map(|p| self.price(p)));
                let now = now_millis();
                {
                    let mut market = write(&self.market);
                    market.bid = bid;
                    market.ask = ask;
                    market.updated = now;
                }
                self.tape.publish(MarketEvent::Top {
                    symbol: self.symbol.clone(),
                    bid,
                    ask,
                    timestamp: now,
                });
            }
        }
    }

    fn send(&self, id: OrderId, event: ExchangeEvent) {
        let connection = owner(id);
        let Some(sender) = read(&self.routes).get(&connection).cloned() else {
            return;
        };
        if sender.try_send(event).is_err() {
            write(&self.routes).remove(&connection);
        }
    }

    fn lost(&self, missed: u64) {
        write(&self.market).degraded = true;
        let senders: Vec<_> = read(&self.routes)
            .iter()
            .map(|(connection, sender)| (*connection, sender.clone()))
            .collect();
        for (connection, sender) in senders {
            let event = ExchangeEvent::Lost {
                symbol: self.symbol.clone(),
                missed,
            };
            if sender.try_send(event).is_err() {
                write(&self.routes).remove(&connection);
            }
        }
    }
}
