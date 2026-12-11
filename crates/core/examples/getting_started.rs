//! The first backtest of the "Getting started" guide
//! (`docs/getting-started.mdx`); keep the `ANCHOR` markers in sync.

// ANCHOR: imports
use dxcore::DataFrame;
use dxcore::trading::{
    BaseOrderEngine, OrderQuantity, Side, Signal, Strategy, SyncExecutor, TickView,
};
use polars::prelude::{Column, DataFrame as Frame};
// ANCHOR_END: imports

// ANCHOR: strategy
/// Buys 10 shares on the first step, then holds.
struct BuyOnce;

impl Strategy for BuyOnce {
    type Input = Frame;
    type State = bool;
    type Output = Option<Signal>;

    fn on_step(&self, _step: &Frame, _history: &Frame, state: &mut bool) -> Option<Signal> {
        if *state {
            return None;
        }
        *state = true;
        Some(Signal { symbol: None, shares: 10.0 })
    }
}
// ANCHOR_END: strategy

fn main() {
    // ANCHOR: run
    let prices = DataFrame::new(
        Frame::new(vec![Column::new("close".into(), &[149.0f64, 150.0, 151.0])]).unwrap(),
    );

    let engine = BaseOrderEngine::new().with_symbol("AAPL");
    let mut executor = SyncExecutor::new(engine, BuyOnce);
    let orders = executor.run_static(&prices, TickView::new("ts")).unwrap();

    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].symbol, "AAPL");
    assert_eq!(orders[0].side, Side::Buy);
    assert_eq!(orders[0].quantity, OrderQuantity::Abs(10.0));
    // ANCHOR_END: run

    println!("{orders:#?}");
}
