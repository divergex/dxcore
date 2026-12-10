use std::collections::HashMap;

use crate::Event;
use crate::interface::order::{
    Execution, OrderRecord, OrderStatus, OrderUpdate, OrderUpdateCallback,
};
use crate::trading::{ExchangeEvent, Order, OrderId, Side};

pub(super) const EPS: f64 = 1e-9;

pub(super) struct Entry {
    pub(super) record: OrderRecord,
    pub(super) symbol: String,
    pub(super) side: Side,
    pub(super) quantity: f64,
    pub(super) reserve_price: f64,
    accepted: bool,
    closed: f64,
    rejected: Option<String>,
}

impl Entry {
    pub(super) fn new(id: OrderId, order: Order, quantity: f64, reserve_price: f64) -> Self {
        Self {
            symbol: order.symbol.clone(),
            side: order.side,
            quantity,
            reserve_price,
            accepted: false,
            closed: 0.0,
            rejected: None,
            record: OrderRecord {
                id,
                order,
                status: OrderStatus::Pending,
                filled_quantity: 0.0,
            },
        }
    }

    fn remaining(&self) -> f64 {
        (self.quantity - self.record.filled_quantity - self.closed).max(0.0)
    }

    fn status(&self) -> OrderStatus {
        let filled = self.record.filled_quantity;
        if let Some(reason) = &self.rejected {
            OrderStatus::Rejected(reason.clone())
        } else if filled + EPS >= self.quantity {
            OrderStatus::Filled
        } else if self.closed > EPS && filled + self.closed + EPS >= self.quantity {
            OrderStatus::Cancelled
        } else if filled > EPS {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Pending
        }
    }

    fn refresh(&mut self) -> OrderStatus {
        let status = self.status();
        self.record.status = status.clone();
        status
    }
}

pub(super) struct Account {
    pub(super) name: String,
    pub(super) token: String,
    pub(super) cash: f64,
    pub(super) reserved_cash: f64,
    pub(super) holdings: HashMap<String, f64>,
    pub(super) reserved_shares: HashMap<String, f64>,
    pub(super) orders: Vec<OrderId>,
    pub(super) entries: HashMap<OrderId, Entry>,
    pub(super) executions: Vec<Execution>,
    pub(super) events: Vec<Event>,
    pub(super) listening: bool,
    pub(super) callbacks: Vec<OrderUpdateCallback>,
}

impl Account {
    pub(super) fn new(name: String, token: String, cash: f64) -> Self {
        Self {
            name,
            token,
            cash,
            reserved_cash: 0.0,
            holdings: HashMap::new(),
            reserved_shares: HashMap::new(),
            orders: Vec::new(),
            entries: HashMap::new(),
            executions: Vec::new(),
            events: Vec::new(),
            listening: false,
            callbacks: Vec::new(),
        }
    }

    pub(super) fn available_cash(&self) -> f64 {
        self.cash - self.reserved_cash
    }

    pub(super) fn holding(&self, symbol: &str) -> f64 {
        self.holdings.get(symbol).copied().unwrap_or(0.0)
    }

    pub(super) fn available_shares(&self, symbol: &str) -> f64 {
        self.holding(symbol) - self.reserved_shares.get(symbol).copied().unwrap_or(0.0)
    }

    pub(super) fn credit_shares(&mut self, symbol: &str, quantity: f64) {
        let held = self.holdings.entry(symbol.to_string()).or_insert(0.0);
        *held += quantity;
        if held.abs() < EPS {
            self.holdings.remove(symbol);
        }
    }

    pub(super) fn reserve(&mut self, entry: &Entry) {
        match entry.side {
            Side::Buy => self.reserved_cash += entry.quantity * entry.reserve_price,
            Side::Sell => {
                *self
                    .reserved_shares
                    .entry(entry.symbol.clone())
                    .or_insert(0.0) += entry.quantity;
            }
        }
    }

    fn release(&mut self, side: Side, symbol: &str, quantity: f64, price: f64) {
        match side {
            Side::Buy => self.reserved_cash = (self.reserved_cash - quantity * price).max(0.0),
            Side::Sell => {
                if let Some(reserved) = self.reserved_shares.get_mut(symbol) {
                    *reserved = (*reserved - quantity).max(0.0);
                }
            }
        }
    }

    pub(super) fn apply(&mut self, event: &ExchangeEvent, now: i64) -> Option<OrderUpdate> {
        match event {
            ExchangeEvent::Accepted {
                id,
                remaining,
                rested,
                ..
            } => {
                let entry = self.entries.get_mut(id)?;
                entry.accepted = true;
                if *rested || *remaining <= EPS {
                    return None;
                }
                let (side, symbol, price) = (entry.side, entry.symbol.clone(), entry.reserve_price);
                let untouched = *remaining + EPS >= entry.quantity;
                if untouched {
                    entry.rejected = Some("no liquidity".into());
                } else {
                    entry.closed += remaining;
                }
                let status = entry.refresh();
                let filled = entry.record.filled_quantity;
                self.release(side, &symbol, *remaining, price);
                untouched.then(|| OrderUpdate {
                    order_id: *id,
                    status,
                    filled_quantity: filled,
                    executions: Vec::new(),
                })
            }
            ExchangeEvent::Fill {
                id,
                price,
                quantity,
                ..
            } => {
                let entry = self.entries.get_mut(id)?;
                entry.record.filled_quantity += quantity;
                let status = entry.refresh();
                let filled = entry.record.filled_quantity;
                let (side, symbol, reserve) =
                    (entry.side, entry.symbol.clone(), entry.reserve_price);

                let execution = Execution {
                    order_id: *id,
                    timestamp: now,
                    price: *price,
                    quantity: *quantity,
                };
                self.executions.push(execution.clone());
                match side {
                    Side::Buy => {
                        self.cash -= price * quantity;
                        self.credit_shares(&symbol, *quantity);
                    }
                    Side::Sell => {
                        self.cash += price * quantity;
                        self.credit_shares(&symbol, -quantity);
                    }
                }
                self.release(side, &symbol, *quantity, reserve);
                Some(OrderUpdate {
                    order_id: *id,
                    status,
                    filled_quantity: filled,
                    executions: vec![execution],
                })
            }
            ExchangeEvent::Cancelled { id, quantity, .. } => {
                let entry = self.entries.get_mut(id)?;
                entry.closed += quantity;
                let status = entry.refresh();
                let filled = entry.record.filled_quantity;
                let (side, symbol, price) = (entry.side, entry.symbol.clone(), entry.reserve_price);
                self.release(side, &symbol, *quantity, price);
                Some(OrderUpdate {
                    order_id: *id,
                    status,
                    filled_quantity: filled,
                    executions: Vec::new(),
                })
            }
            ExchangeEvent::Rejected { id, reason, .. } => {
                let entry = self.entries.get_mut(id)?;
                // A rejection after acceptance answers a failed cancel; the
                // order itself is unaffected, and may even have filled since.
                if entry.accepted {
                    return None;
                }
                let remaining = entry.remaining();
                entry.closed += remaining;
                entry.rejected = Some(reason.clone());
                let status = entry.refresh();
                let filled = entry.record.filled_quantity;
                let (side, symbol, price) = (entry.side, entry.symbol.clone(), entry.reserve_price);
                self.release(side, &symbol, remaining, price);
                Some(OrderUpdate {
                    order_id: *id,
                    status,
                    filled_quantity: filled,
                    executions: Vec::new(),
                })
            }
            ExchangeEvent::Lost { .. } => None,
        }
    }
}

pub(super) struct Notice {
    pub(super) callbacks: Vec<OrderUpdateCallback>,
    pub(super) update: OrderUpdate,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) accounts: HashMap<String, Account>,
    pub(super) tokens: HashMap<String, String>,
    pub(super) owners: HashMap<OrderId, String>,
    pub(super) next_account: u64,
    pub(super) halted: Option<String>,
}

impl State {
    pub(super) fn halt(&mut self, reason: String) {
        if self.halted.is_some() {
            return;
        }
        for account in self.accounts.values_mut().filter(|a| a.listening) {
            account.events.push(Event::Disconnected(reason.clone()));
        }
        self.halted = Some(reason);
    }

    pub(super) fn apply(&mut self, event: &ExchangeEvent, now: i64) -> Option<Notice> {
        let id = match event {
            ExchangeEvent::Lost { symbol, missed } => {
                self.halt(format!("lost {missed} reports for {symbol}"));
                return None;
            }
            ExchangeEvent::Accepted { id, .. }
            | ExchangeEvent::Fill { id, .. }
            | ExchangeEvent::Cancelled { id, .. }
            | ExchangeEvent::Rejected { id, .. } => id,
        };
        let account = self.accounts.get_mut(self.owners.get(id)?)?;
        let update = account.apply(event, now)?;
        if account.listening {
            account.events.push(Event::UpdateTime(now.to_string()));
        }
        Some(Notice {
            callbacks: account.callbacks.clone(),
            update,
        })
    }
}
