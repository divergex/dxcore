//! Walks through the matching rules of `OrderBook`. Quoted in the guide at
//! `docs/exchange.mdx`; keep the `ANCHOR` markers in sync with it.

use dxcore::trading::{BookOrder, OrderBook, OrderId, Price, Side};

fn main() {
    // ANCHOR: setup
    let mut book = OrderBook::new(1).unwrap();

    // Prices are integer ticks. With a 0.01 tick, 10_100 means 101.00.
    let ask = |id, ticks, qty| BookOrder::limit(OrderId(id), Side::Sell, Price::new(ticks), qty);
    book.submit(ask(1, 10_100, 5.0)).unwrap();
    book.submit(ask(2, 10_100, 3.0)).unwrap();
    book.submit(ask(3, 10_200, 4.0)).unwrap();
    book.submit(BookOrder::limit(OrderId(4), Side::Buy, Price::new(10_000), 6.0))
        .unwrap();

    assert_eq!(book.best_bid(), Some(Price::new(10_000)));
    assert_eq!(book.best_ask(), Some(Price::new(10_100)));
    // ANCHOR_END: setup

    // ANCHOR: depth
    let asks = book.depth(Side::Sell);
    assert_eq!(asks.len(), 2);
    assert_eq!(asks[0].price, Price::new(10_100));
    assert_eq!(asks[0].quantity, 8.0); // orders 1 and 2 share the level
    assert_eq!(asks[0].orders, 2);
    // ANCHOR_END: depth

    // ANCHOR: crossing
    // A buy limit at 10_100 crosses the asks at 10_100 and stops there:
    // the 10_200 level is above its limit.
    let fill = book
        .submit(BookOrder::limit(OrderId(5), Side::Buy, Price::new(10_100), 10.0))
        .unwrap();

    assert_eq!(fill.trades.len(), 2);
    assert_eq!(fill.trades[0].maker_order_id, OrderId(1)); // first in, first out
    assert_eq!(fill.trades[0].quantity, 5.0);
    assert_eq!(fill.trades[1].maker_order_id, OrderId(2));
    assert_eq!(fill.trades[1].quantity, 3.0);
    assert_eq!(fill.remaining, 2.0);
    assert!(fill.rested); // the unfilled 2.0 now sits on the bid side

    assert_eq!(book.best_bid(), Some(Price::new(10_100)));
    assert_eq!(book.best_ask(), Some(Price::new(10_200)));
    // ANCHOR_END: crossing

    // ANCHOR: cancel
    let cancelled = book.cancel(OrderId(5)).unwrap();
    assert_eq!(cancelled.quantity, 2.0); // what was still open
    assert!(book.order(OrderId(5)).is_none());
    assert!(book.cancel(OrderId(5)).is_none()); // already gone
    // ANCHOR_END: cancel

    // ANCHOR: market
    // Only order 4 is left on the bid side: 6.0 at 10_000.
    let fill = book
        .submit(BookOrder::market(OrderId(6), Side::Sell, 10.0))
        .unwrap();

    assert_eq!(fill.trades.len(), 1);
    assert_eq!(fill.trades[0].price, Price::new(10_000));
    assert_eq!(fill.remaining, 4.0);
    assert!(!fill.rested); // a market order never rests
    assert_eq!(book.best_bid(), None);
    // ANCHOR_END: market

    println!("open orders: {}", book.open_orders());
}
