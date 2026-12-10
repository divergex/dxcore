use std::sync::Arc;

use polars::prelude::{DataFrame, PolarsError, PolarsResult};

use super::Broker;
use super::state::{Account, EPS, Entry};
use crate::core::{Instrument, Portfolio};
use crate::interface::order::{Execution, OrderRecord, OrderUpdate};
use crate::interface::{AccountInterface, MarketInterface, OrderInterface, Quote, Span};
use crate::trading::{Order, OrderId, OrderKind, OrderPrice, OrderQuantity, OrderType, Side};
use crate::{Error, Event};

#[derive(Clone)]
pub struct BrokerAccount {
    broker: Broker,
    id: String,
}

impl BrokerAccount {
    pub(super) fn new(broker: Broker, id: String) -> Self {
        Self { broker, id }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> String {
        self.with(|account| account.name.clone())
    }

    pub fn token(&self) -> String {
        self.with(|account| account.token.clone())
    }

    pub fn cash(&self) -> f64 {
        self.with(|account| account.cash)
    }

    pub fn holding(&self, symbol: &str) -> f64 {
        self.with(|account| account.holding(symbol))
    }

    pub fn cancel_order(&self, id: OrderId) -> Result<(), Error> {
        let symbol = self
            .with(|account| account.entries.get(&id).map(|entry| entry.symbol.clone()))
            .ok_or_else(|| Error::Interface(format!("unknown order {}", id.0)))?;
        self.broker.inner.session.cancel(&symbol, id)
    }

    fn with<R>(&self, f: impl FnOnce(&mut Account) -> R) -> R {
        let mut state = self.broker.inner.lock();
        let account = state
            .accounts
            .get_mut(&self.id)
            .expect("registered accounts are never removed");
        f(account)
    }

    fn check_id(&self, account_id: &str) -> Result<(), Error> {
        if account_id != self.id {
            return Err(Error::Interface(format!(
                "account {account_id} is not served by this connection"
            )));
        }
        Ok(())
    }
}

fn request_of(order: &Order) -> Result<(OrderKind, f64), Error> {
    let quantity = match order.quantity {
        OrderQuantity::Abs(quantity) if quantity.is_finite() && quantity > 0.0 => quantity,
        OrderQuantity::Abs(quantity) => {
            return Err(Error::Interface(format!("invalid quantity: {quantity}")));
        }
        OrderQuantity::Pct(_) => {
            return Err(Error::Interface(
                "percentage orders are not supported by the broker".into(),
            ));
        }
    };
    let kind = match (order.order_type, order.price) {
        (OrderType::Market, _) => OrderKind::Market,
        (OrderType::Limit, OrderPrice::Px(price)) => OrderKind::Limit(price),
        (OrderType::Limit, OrderPrice::Mkt) => {
            return Err(Error::Interface("a limit order needs a price".into()));
        }
        (OrderType::StopLoss, _) => {
            return Err(Error::Interface(
                "stop orders are not supported by the broker".into(),
            ));
        }
    };
    Ok((kind, quantity))
}

impl MarketInterface for BrokerAccount {
    fn market_history(
        &self,
        _contract: &Instrument,
        _bar_size: Span,
        _duration: Span,
    ) -> PolarsResult<DataFrame> {
        Err(PolarsError::ComputeError(
            "the broker keeps no price history".into(),
        ))
    }

    fn quote(&self, contract: &Instrument, levels: usize) -> Result<Option<Quote>, Error> {
        self.broker.quote(&contract.symbol, levels)
    }
}

impl AccountInterface for BrokerAccount {
    fn portfolio(&self, account_id: &str) -> Result<Portfolio, Error> {
        self.check_id(account_id)?;
        let inner = &self.broker.inner;
        let (cash, reserved, holdings) = self.with(|account| {
            (
                account.cash,
                account.reserved_cash,
                account.holdings.clone(),
            )
        });

        let mut portfolio = Portfolio::default();
        let mut net_liquidation = cash;
        for (symbol, quantity) in holdings {
            let mark = inner
                .session
                .snapshot(&symbol)
                .ok()
                .and_then(|data| data.last.or(data.mid()))
                .unwrap_or(0.0);
            net_liquidation += quantity * mark;
            portfolio.set_holding(inner.session.instrument(&symbol)?, quantity);
        }

        let currency = &inner.config.currency;
        for (key, value) in [
            ("CashBalance", cash),
            ("AvailableFunds", cash - reserved),
            ("NetLiquidation", net_liquidation),
        ] {
            portfolio.upsert_metric(key.into(), value.to_string(), currency.clone());
        }
        Ok(portfolio)
    }

    fn listen_async(&self, account_id: &str) -> Result<(), Error> {
        self.check_id(account_id)?;
        self.with(|account| {
            if !account.listening {
                account.listening = true;
                account.events.push(Event::Connected);
            }
        });
        Ok(())
    }

    fn events(&self, account_id: &str) -> Result<Vec<Event>, Error> {
        self.check_id(account_id)?;
        Ok(self.with(|account| std::mem::take(&mut account.events)))
    }
}

impl OrderInterface for BrokerAccount {
    fn submit_order(&self, order: Order) -> Result<OrderId, Error> {
        let (kind, quantity) = request_of(&order)?;
        let inner = &self.broker.inner;
        inner.session.instrument(&order.symbol)?;

        let reserve_price = match (order.side, kind) {
            (Side::Sell, _) => 0.0,
            (Side::Buy, OrderKind::Limit(price)) => price,
            (Side::Buy, OrderKind::Market) => {
                let ask = inner.session.snapshot(&order.symbol)?.ask.ok_or_else(|| {
                    Error::Interface(format!("no ask to price a market buy of {}", order.symbol))
                })?;
                ask * (1.0 + inner.config.market_buy_buffer)
            }
        };

        // The lock is held across the send so the pump cannot see this order's
        // events before its entry exists.
        let mut state = inner.lock();
        if let Some(reason) = &state.halted {
            return Err(Error::Connection(format!("broker halted: {reason}")));
        }
        let account = state
            .accounts
            .get_mut(&self.id)
            .expect("registered accounts are never removed");
        match order.side {
            Side::Buy => {
                let need = quantity * reserve_price;
                let available = account.available_cash();
                if need > available + EPS {
                    return Err(Error::Interface(format!(
                        "insufficient funds: need {need:.2}, available {available:.2}"
                    )));
                }
            }
            Side::Sell => {
                let available = account.available_shares(&order.symbol);
                if quantity > available + EPS {
                    return Err(Error::Interface(format!(
                        "insufficient holdings of {}: need {quantity}, available {available}",
                        order.symbol
                    )));
                }
            }
        }

        let id = inner
            .session
            .submit(&order.symbol, order.side, kind, quantity)?;
        let entry = Entry::new(id, order, quantity, reserve_price);
        account.reserve(&entry);
        account.orders.push(id);
        account.entries.insert(id, entry);
        state.owners.insert(id, self.id.clone());
        Ok(id)
    }

    fn orders(&self) -> Result<Vec<OrderRecord>, Error> {
        Ok(self.with(|account| {
            account
                .orders
                .iter()
                .filter_map(|id| account.entries.get(id))
                .map(|entry| entry.record.clone())
                .collect()
        }))
    }

    fn executions(&self) -> Result<Vec<Execution>, Error> {
        Ok(self.with(|account| account.executions.clone()))
    }

    fn on_order_update(
        &self,
        callback: Box<dyn Fn(&OrderUpdate) + Send + Sync>,
    ) -> Result<(), Error> {
        self.with(|account| account.callbacks.push(Arc::from(callback)));
        Ok(())
    }
}
