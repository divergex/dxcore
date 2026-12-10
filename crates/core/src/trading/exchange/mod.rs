mod event;
mod session;
mod venue;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use crate::Error;
use crate::core::Instrument;
use crate::queue::{self, Receiver, Subscriber};
use crate::trading::Matcher;

pub use event::{ExchangeEvent, Liquidity, MarketData, MarketEvent};
pub(crate) use event::now_millis;
pub use session::{ExchangeSession, OrderKind};
use venue::{Router, Routes, Tick, Venue, read, write};

#[derive(Debug, Clone)]
pub struct ExchangeConfig {
    pub order_capacity: usize,
    pub report_capacity: usize,
    pub event_capacity: usize,
    pub market_capacity: usize,
}

impl Default for ExchangeConfig {
    fn default() -> Self {
        Self {
            order_capacity: 4096,
            report_capacity: 1 << 16,
            event_capacity: 1 << 14,
            market_capacity: 4096,
        }
    }
}

#[derive(Clone)]
pub struct Exchange {
    inner: Arc<Inner>,
}

struct Inner {
    venues: RwLock<HashMap<String, Arc<Venue>>>,
    routes: Arc<Routes>,
    next_connection: AtomicU32,
    config: ExchangeConfig,
}

impl Inner {
    fn venue(&self, symbol: &str) -> Result<Arc<Venue>, Error> {
        read(&self.venues)
            .get(symbol)
            .cloned()
            .ok_or_else(|| Error::Interface(format!("unknown instrument: {symbol}")))
    }

    fn instruments(&self) -> Vec<Instrument> {
        let mut instruments: Vec<_> = read(&self.venues)
            .values()
            .map(|venue| venue.instrument.clone())
            .collect();
        instruments.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        instruments
    }

    fn snapshot(&self, symbol: &str) -> Result<MarketData, Error> {
        let data = read(&self.venue(symbol)?.market).clone();
        if data.degraded {
            return Err(Error::Interface(format!(
                "market data for {symbol} is degraded"
            )));
        }
        Ok(data)
    }
}

impl Default for Exchange {
    fn default() -> Self {
        Self::new()
    }
}

impl Exchange {
    pub fn new() -> Self {
        Self::with_config(ExchangeConfig::default())
    }

    pub fn with_config(config: ExchangeConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                venues: RwLock::new(HashMap::new()),
                routes: Arc::new(RwLock::new(HashMap::new())),
                next_connection: AtomicU32::new(1),
                config,
            }),
        }
    }

    pub fn register(&self, instrument: Instrument, tick_size: f64) -> Result<(), Error> {
        let tick = Tick::new(tick_size)?;
        let config = &self.inner.config;
        let symbol = instrument.symbol.clone();

        let mut venues = write(&self.inner.venues);
        if venues.contains_key(&symbol) {
            return Err(Error::Interface(format!("{symbol} is already registered")));
        }

        let matcher = Matcher::spawn(1, config.order_capacity, config.report_capacity)?;
        let (tape, feed) = queue::spmc(config.market_capacity)?;
        let market = Arc::new(RwLock::new(MarketData::default()));
        let router = Router {
            symbol: symbol.clone(),
            tick,
            reports: matcher.subscribe(),
            routes: Arc::clone(&self.inner.routes),
            market: Arc::clone(&market),
            tape,
        };
        thread::Builder::new()
            .name(format!("router-{symbol}"))
            .spawn(move || router.run())
            .map_err(|error| Error::Interface(error.to_string()))?;

        venues.insert(
            symbol,
            Arc::new(Venue {
                orders: matcher.sender(),
                instrument,
                tick,
                market,
                feed,
                _matcher: matcher,
            }),
        );
        Ok(())
    }

    pub fn connect(&self) -> Result<(ExchangeSession, Receiver<ExchangeEvent>), Error> {
        let id = self.inner.next_connection.fetch_add(1, Ordering::Relaxed);
        if id == u32::MAX {
            return Err(Error::Interface("too many connections".into()));
        }
        let (events, receiver) = queue::mpsc(self.inner.config.event_capacity)?;
        write(&self.inner.routes).insert(id, events);
        Ok((ExchangeSession::new(id, Arc::clone(&self.inner)), receiver))
    }

    pub fn instruments(&self) -> Vec<Instrument> {
        self.inner.instruments()
    }

    pub fn snapshot(&self, symbol: &str) -> Result<MarketData, Error> {
        self.inner.snapshot(symbol)
    }

    pub fn market(&self, symbol: &str) -> Result<Subscriber<MarketEvent>, Error> {
        Ok(self.inner.venue(symbol)?.feed.resubscribe())
    }
}
