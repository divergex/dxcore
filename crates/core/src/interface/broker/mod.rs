mod account;
mod service;
mod state;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use uuid::Uuid;

use crate::Error;
use crate::core::Instrument;
use crate::interface::quote::{Quote, QuoteLevel};
use crate::queue::{Receiver, RecvTimeoutError, Subscriber};
use crate::trading::exchange::now_millis;
use crate::trading::{Exchange, ExchangeEvent, ExchangeSession, MarketEvent};

pub use account::BrokerAccount;
pub use service::{BrokerAccountService, BrokerService};
use state::{Account, State};

const PUMP_INTERVAL: Duration = Duration::from_millis(100);
const PUMP_BATCH: usize = 256;

#[derive(Debug, Clone)]
pub struct BrokerConfig {
    pub currency: String,
    pub market_buy_buffer: f64,
}

impl Default for BrokerConfig {
    fn default() -> Self {
        Self {
            currency: "USD".into(),
            market_buy_buffer: 0.05,
        }
    }
}

#[derive(Clone)]
pub struct Broker {
    inner: Arc<Inner>,
}

struct Inner {
    session: ExchangeSession,
    config: BrokerConfig,
    state: Mutex<State>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn apply(&self, events: &[ExchangeEvent]) {
        let now = now_millis();
        let notices: Vec<_> = {
            let mut state = self.lock();
            events
                .iter()
                .filter_map(|event| state.apply(event, now))
                .collect()
        };
        for notice in notices {
            for callback in &notice.callbacks {
                callback(&notice.update);
            }
        }
    }
}

fn pump(broker: Weak<Inner>, events: Receiver<ExchangeEvent>) {
    loop {
        match events.recv_timeout(PUMP_INTERVAL) {
            Ok(first) => {
                let Some(inner) = broker.upgrade() else {
                    return;
                };
                let mut batch = vec![first];
                batch.extend(events.drain(PUMP_BATCH));
                inner.apply(&batch);
            }
            Err(RecvTimeoutError::Timeout) => {
                if broker.strong_count() == 0 {
                    return;
                }
            }
            Err(RecvTimeoutError::Closed) => {
                if let Some(inner) = broker.upgrade() {
                    inner.lock().halt("exchange connection closed".into());
                }
                return;
            }
            Err(RecvTimeoutError::Lagged(_)) => {}
        }
    }
}

impl Broker {
    pub fn new(exchange: &Exchange, config: BrokerConfig) -> Result<Self, Error> {
        let (session, events) = exchange.connect()?;
        let inner = Arc::new(Inner {
            session,
            config,
            state: Mutex::new(State::default()),
        });
        let weak = Arc::downgrade(&inner);
        thread::Builder::new()
            .name("broker-pump".into())
            .spawn(move || pump(weak, events))
            .map_err(|error| Error::Interface(error.to_string()))?;
        Ok(Self { inner })
    }

    pub fn register_account(
        &self,
        name: impl Into<String>,
        cash: f64,
    ) -> Result<BrokerAccount, Error> {
        if !cash.is_finite() || cash < 0.0 {
            return Err(Error::Interface(format!("invalid opening cash: {cash}")));
        }
        let mut state = self.inner.lock();
        state.next_account += 1;
        let id = format!("BA{:06}", state.next_account);
        let token = Uuid::new_v4().to_string();
        state.tokens.insert(token.clone(), id.clone());
        state
            .accounts
            .insert(id.clone(), Account::new(name.into(), token, cash));
        Ok(BrokerAccount::new(self.clone(), id))
    }

    pub fn account(&self, id: &str) -> Option<BrokerAccount> {
        self.inner
            .lock()
            .accounts
            .contains_key(id)
            .then(|| BrokerAccount::new(self.clone(), id.to_string()))
    }

    pub fn authenticate(&self, token: &str) -> Option<BrokerAccount> {
        let id = self.inner.lock().tokens.get(token).cloned()?;
        Some(BrokerAccount::new(self.clone(), id))
    }

    pub fn deposit(&self, account: &str, amount: f64) -> Result<(), Error> {
        if !amount.is_finite() || amount <= 0.0 {
            return Err(Error::Interface(format!("invalid deposit: {amount}")));
        }
        let mut state = self.inner.lock();
        let account = state
            .accounts
            .get_mut(account)
            .ok_or_else(|| Error::Interface(format!("unknown account {account}")))?;
        account.cash += amount;
        Ok(())
    }

    pub fn grant_position(&self, account: &str, symbol: &str, quantity: f64) -> Result<(), Error> {
        if !quantity.is_finite() || quantity <= 0.0 {
            return Err(Error::Interface(format!("invalid quantity: {quantity}")));
        }
        self.inner.session.instrument(symbol)?;
        let mut state = self.inner.lock();
        let account = state
            .accounts
            .get_mut(account)
            .ok_or_else(|| Error::Interface(format!("unknown account {account}")))?;
        account.credit_shares(symbol, quantity);
        Ok(())
    }

    pub fn halted(&self) -> Option<String> {
        self.inner.lock().halted.clone()
    }

    pub fn instruments(&self) -> Vec<Instrument> {
        self.inner.session.instruments()
    }

    pub fn market(&self, symbol: &str) -> Result<Subscriber<MarketEvent>, Error> {
        self.inner.session.market(symbol)
    }

    pub fn quote(&self, symbol: &str, levels: usize) -> Result<Option<Quote>, Error> {
        let data = self.inner.session.snapshot(symbol)?;
        if levels != 1 || (data.bid.is_none() && data.ask.is_none()) {
            return Ok(None);
        }
        Ok(Some(Quote {
            timestamp: data.updated,
            levels: vec![QuoteLevel::new(data.bid, data.ask)],
        }))
    }
}
