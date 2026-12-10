use serde::{Deserialize, Serialize};

use crate::trading::OrderId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Liquidity {
    Maker,
    Taker,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExchangeEvent {
    Accepted {
        symbol: String,
        id: OrderId,
        remaining: f64,
        rested: bool,
    },
    Fill {
        symbol: String,
        id: OrderId,
        price: f64,
        quantity: f64,
        liquidity: Liquidity,
    },
    Cancelled {
        symbol: String,
        id: OrderId,
        quantity: f64,
    },
    Rejected {
        symbol: String,
        id: OrderId,
        reason: String,
    },
    Lost {
        symbol: String,
        missed: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MarketEvent {
    Trade {
        symbol: String,
        price: f64,
        quantity: f64,
        timestamp: i64,
    },
    Top {
        symbol: String,
        bid: Option<f64>,
        ask: Option<f64>,
        timestamp: i64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MarketData {
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub last: Option<f64>,
    pub volume: f64,
    pub trades: u64,
    pub updated: i64,
    pub degraded: bool,
}

impl MarketData {
    pub fn mid(&self) -> Option<f64> {
        match (self.bid, self.ask) {
            (Some(bid), Some(ask)) => Some((bid + ask) / 2.0),
            _ => None,
        }
    }
}

pub(super) fn owner(id: OrderId) -> u32 {
    (id.0 >> 32) as u32
}

pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}
