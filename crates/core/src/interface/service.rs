use crate::interface::{HistoryArgs, MarketInterface, OrderInterface, QuoteArgs};
use crate::network::services::{ClassService, ServiceError};
use crate::trading::Order;

pub struct TradingService<T> {
    service: ClassService<T>,
}

impl<T> TradingService<T>
where
    T: MarketInterface + OrderInterface + Send + Sync + 'static,
{
    pub fn new(inner: T) -> Self {
        Self::named("trading", inner)
    }

    pub fn named(name: impl Into<String>, inner: T) -> Self {
        Self::filtered(name, inner, |_| true)
    }

    /// Serves only the endpoints `enabled` accepts by name (`market_history`, `quote`,
    /// `submit_order`, `orders`, `executions`), for interfaces that implement a subset.
    pub fn filtered(name: impl Into<String>, inner: T, enabled: impl Fn(&str) -> bool) -> Self {
        let mut service = ClassService::new(name, inner);
        if enabled("market_history") {
            service = service.with_get("market_history", |t: &T, args: HistoryArgs| {
                t.market_history(&args.instrument, args.bar_size, args.duration)
                    .map(crate::DataFrame::new)
                    .map_err(|e| ServiceError::Internal(e.to_string()))
            });
        }
        if enabled("quote") {
            service = service.with_get("quote", |t: &T, args: QuoteArgs| {
                t.quote(&args.instrument, args.levels)
                    .map_err(|e| ServiceError::Internal(e.to_string()))
            });
        }
        if enabled("submit_order") {
            service = service.with_post("submit_order", |t: &mut T, order: Order| {
                t.submit_order(order)
                    .map_err(|e| ServiceError::BadValue(e.to_string()))
            });
        }
        if enabled("orders") {
            service = service.with_get("orders", |t: &T, _: ()| {
                t.orders().map_err(|e| ServiceError::Internal(e.to_string()))
            });
        }
        if enabled("executions") {
            service = service.with_get("executions", |t: &T, _: ()| {
                t.executions()
                    .map_err(|e| ServiceError::Internal(e.to_string()))
            });
        }
        Self { service }
    }

    pub fn service(self) -> ClassService<T> {
        self.service
    }
}
