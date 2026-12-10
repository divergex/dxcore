use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use dxcore::core::Instrument;
use dxcore::queue::{Receiver, RecvTimeoutError, TryRecvError};
use dxcore::trading::{
    Exchange, ExchangeConfig, ExchangeEvent, Liquidity, MarketEvent, OrderKind, Side,
};

fn instrument(symbol: &str, id: i32) -> Instrument {
    Instrument {
        contract_id: id,
        symbol: symbol.into(),
        security_type: "STK".into(),
        exchange: "SIM".into(),
        currency: "USD".into(),
    }
}

fn exchange() -> Exchange {
    let exchange = Exchange::new();
    exchange.register(instrument("AAPL", 1), 0.01).unwrap();
    exchange.register(instrument("MSFT", 2), 0.01).unwrap();
    exchange
}

fn next(events: &Receiver<ExchangeEvent>) -> ExchangeEvent {
    events
        .recv_timeout(Duration::from_secs(5))
        .expect("expected an event")
}

fn eventually(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "condition not met in time");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn registration_rejects_duplicates_and_bad_ticks() {
    let exchange = exchange();

    assert!(exchange.register(instrument("AAPL", 9), 0.01).is_err());
    for tick in [0.0, -0.01, f64::NAN, f64::INFINITY] {
        assert!(exchange.register(instrument("BAD", 9), tick).is_err());
    }
    assert!(exchange.register(instrument("BAD", 9), 0.01).is_ok());
}

#[test]
fn instruments_are_listed_by_symbol() {
    let exchange = Exchange::new();
    exchange.register(instrument("MSFT", 2), 0.01).unwrap();
    exchange.register(instrument("AAPL", 1), 0.01).unwrap();

    let symbols: Vec<_> = exchange
        .instruments()
        .into_iter()
        .map(|instrument| instrument.symbol)
        .collect();
    assert_eq!(symbols, ["AAPL", "MSFT"]);
}

#[test]
fn crossing_orders_route_each_event_to_its_owner() {
    let exchange = exchange();
    let (maker, maker_events) = exchange.connect().unwrap();
    let (taker, taker_events) = exchange.connect().unwrap();

    let sell = maker
        .submit("AAPL", Side::Sell, OrderKind::Limit(150.0), 10.0)
        .unwrap();
    assert_eq!(
        next(&maker_events),
        ExchangeEvent::Accepted {
            symbol: "AAPL".into(),
            id: sell,
            remaining: 10.0,
            rested: true
        }
    );

    let buy = taker
        .submit("AAPL", Side::Buy, OrderKind::Market, 4.0)
        .unwrap();
    assert_eq!(
        next(&taker_events),
        ExchangeEvent::Accepted {
            symbol: "AAPL".into(),
            id: buy,
            remaining: 0.0,
            rested: false
        }
    );
    assert_eq!(
        next(&taker_events),
        ExchangeEvent::Fill {
            symbol: "AAPL".into(),
            id: buy,
            price: 150.0,
            quantity: 4.0,
            liquidity: Liquidity::Taker
        }
    );
    assert_eq!(
        next(&maker_events),
        ExchangeEvent::Fill {
            symbol: "AAPL".into(),
            id: sell,
            price: 150.0,
            quantity: 4.0,
            liquidity: Liquidity::Maker
        }
    );

    assert_eq!(sell.0 >> 32, u64::from(maker.id()));
    assert_eq!(buy.0 >> 32, u64::from(taker.id()));
    assert_eq!(
        maker_events.try_recv(),
        Err(TryRecvError::Empty),
        "the maker must not see the taker's events"
    );
}

#[test]
fn snapshot_follows_the_book_and_the_tape() {
    let exchange = exchange();
    let (maker, _maker_events) = exchange.connect().unwrap();
    let (taker, _taker_events) = exchange.connect().unwrap();

    maker
        .submit("AAPL", Side::Sell, OrderKind::Limit(150.0), 10.0)
        .unwrap();
    taker
        .submit("AAPL", Side::Buy, OrderKind::Market, 4.0)
        .unwrap();

    eventually(|| {
        let data = exchange.snapshot("AAPL").unwrap();
        data.last == Some(150.0)
            && data.ask == Some(150.0)
            && data.bid.is_none()
            && data.volume == 4.0
            && data.trades == 1
    });
    assert_eq!(exchange.snapshot("MSFT").unwrap().last, None);
}

#[test]
fn prices_stay_exact_on_the_tick_grid() {
    let exchange = Exchange::new();
    exchange.register(instrument("CENTS", 1), 0.01).unwrap();
    exchange.register(instrument("DIMES", 2), 0.1).unwrap();
    exchange.register(instrument("QUARTERS", 3), 0.25).unwrap();
    let (maker, _maker_events) = exchange.connect().unwrap();
    let (taker, taker_events) = exchange.connect().unwrap();

    for (symbol, price) in [("CENTS", 150.29), ("DIMES", 0.3), ("QUARTERS", 10.75)] {
        maker
            .submit(symbol, Side::Sell, OrderKind::Limit(price), 1.0)
            .unwrap();
        taker
            .submit(symbol, Side::Buy, OrderKind::Market, 1.0)
            .unwrap();
        let fill = loop {
            if let ExchangeEvent::Fill { price, .. } = next(&taker_events) {
                break price;
            }
        };
        assert_eq!(fill, price, "{symbol}");
    }
}

#[test]
fn submit_is_validated_before_anything_is_sent() {
    let exchange = exchange();
    let (session, events) = exchange.connect().unwrap();

    for price in [150.005, 0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(
            session
                .submit("AAPL", Side::Buy, OrderKind::Limit(price), 1.0)
                .is_err(),
            "price {price}"
        );
    }
    for quantity in [0.0, -1.0, f64::NAN] {
        assert!(
            session
                .submit("AAPL", Side::Buy, OrderKind::Market, quantity)
                .is_err(),
            "quantity {quantity}"
        );
    }
    assert!(
        session
            .submit("NOPE", Side::Buy, OrderKind::Market, 1.0)
            .is_err()
    );

    thread::sleep(Duration::from_millis(50));
    assert_eq!(events.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn only_the_owner_can_cancel_an_order() {
    let exchange = exchange();
    let (owner, owner_events) = exchange.connect().unwrap();
    let (other, _other_events) = exchange.connect().unwrap();

    let id = owner
        .submit("AAPL", Side::Sell, OrderKind::Limit(150.0), 10.0)
        .unwrap();
    next(&owner_events);

    assert!(other.cancel("AAPL", id).is_err());

    owner.cancel("AAPL", id).unwrap();
    assert_eq!(
        next(&owner_events),
        ExchangeEvent::Cancelled {
            symbol: "AAPL".into(),
            id,
            quantity: 10.0
        }
    );

    owner.cancel("AAPL", id).unwrap();
    assert_eq!(
        next(&owner_events),
        ExchangeEvent::Rejected {
            symbol: "AAPL".into(),
            id,
            reason: "order is not open".into()
        }
    );
}

#[test]
fn instruments_trade_independently() {
    let exchange = exchange();
    let (maker, _maker_events) = exchange.connect().unwrap();
    let (taker, taker_events) = exchange.connect().unwrap();

    maker
        .submit("AAPL", Side::Sell, OrderKind::Limit(150.0), 10.0)
        .unwrap();
    let buy = taker
        .submit("MSFT", Side::Buy, OrderKind::Market, 4.0)
        .unwrap();

    assert_eq!(
        next(&taker_events),
        ExchangeEvent::Accepted {
            symbol: "MSFT".into(),
            id: buy,
            remaining: 4.0,
            rested: false
        }
    );
    assert_eq!(exchange.snapshot("AAPL").unwrap().last, None);
}

#[test]
fn market_feed_publishes_quote_changes_and_trades_in_order() {
    let exchange = exchange();
    let mut feed = exchange.market("AAPL").unwrap();
    let (maker, _maker_events) = exchange.connect().unwrap();
    let (taker, _taker_events) = exchange.connect().unwrap();

    maker
        .submit("AAPL", Side::Sell, OrderKind::Limit(150.0), 5.0)
        .unwrap();
    taker
        .submit("AAPL", Side::Buy, OrderKind::Market, 5.0)
        .unwrap();

    let mut seen = Vec::new();
    while seen.len() < 3 {
        match feed.recv_timeout(Duration::from_secs(5)) {
            Ok(event) => seen.push(event),
            Err(error) => panic!("market feed ended early: {error}"),
        }
    }

    assert!(matches!(
        &seen[0],
        MarketEvent::Top { bid: None, ask: Some(ask), .. } if *ask == 150.0
    ));
    assert!(matches!(
        &seen[1],
        MarketEvent::Trade { price, quantity, .. } if *price == 150.0 && *quantity == 5.0
    ));
    assert!(matches!(
        &seen[2],
        MarketEvent::Top {
            bid: None,
            ask: None,
            ..
        }
    ));
}

#[test]
fn a_stalled_connection_is_dropped_without_affecting_others() {
    let exchange = Exchange::with_config(ExchangeConfig {
        event_capacity: 2,
        ..ExchangeConfig::default()
    });
    exchange.register(instrument("AAPL", 1), 0.01).unwrap();
    let (stalled, stalled_events) = exchange.connect().unwrap();
    let (healthy, healthy_events) = exchange.connect().unwrap();

    for n in 0..5 {
        stalled
            .submit(
                "AAPL",
                Side::Buy,
                OrderKind::Limit(100.0 - f64::from(n)),
                1.0,
            )
            .unwrap();
    }

    let id = healthy
        .submit("AAPL", Side::Sell, OrderKind::Limit(200.0), 1.0)
        .unwrap();
    assert!(matches!(
        next(&healthy_events),
        ExchangeEvent::Accepted { id: accepted, .. } if accepted == id
    ));

    let mut delivered = 0;
    loop {
        match stalled_events.recv_timeout(Duration::from_secs(5)) {
            Ok(_) => delivered += 1,
            Err(RecvTimeoutError::Closed) => break,
            Err(error) => panic!("expected the connection to be closed: {error}"),
        }
    }
    assert!(delivered <= 2);
}

#[test]
fn order_ids_never_collide_across_connections() {
    let exchange = exchange();
    let (first, _first_events) = exchange.connect().unwrap();
    let (second, _second_events) = exchange.connect().unwrap();

    let mut ids = HashSet::new();
    for session in [&first, &second] {
        for _ in 0..500 {
            let id = session
                .submit("AAPL", Side::Buy, OrderKind::Limit(1.0), 1.0)
                .unwrap();
            assert!(ids.insert(id), "duplicate id {id:?}");
        }
    }
}

#[test]
fn concurrent_participants_conserve_quantity() {
    const BUYERS: usize = 2;
    const SELLERS: usize = 2;
    const BUYS_EACH: usize = 25;
    const SELLS_EACH: usize = 20;

    let exchange = exchange();
    let mut receivers = Vec::new();
    let mut threads = Vec::new();
    for (count, side) in [(BUYERS, Side::Buy), (SELLERS, Side::Sell)] {
        for _ in 0..count {
            let (session, events) = exchange.connect().unwrap();
            receivers.push(events);
            let orders = if side == Side::Buy {
                BUYS_EACH
            } else {
                SELLS_EACH
            };
            threads.push(thread::spawn(move || {
                for _ in 0..orders {
                    session
                        .submit("AAPL", side, OrderKind::Limit(100.0), 1.0)
                        .unwrap();
                }
            }));
        }
    }
    for handle in threads {
        handle.join().unwrap();
    }

    let trades = (SELLERS * SELLS_EACH) as f64;
    let mut filled = 0.0;
    eventually(|| {
        for events in &receivers {
            while let Ok(event) = events.try_recv() {
                if let ExchangeEvent::Fill { quantity, .. } = event {
                    filled += quantity;
                }
            }
        }
        filled == 2.0 * trades
    });

    let data = exchange.snapshot("AAPL").unwrap();
    assert_eq!(data.volume, trades);
    assert_eq!(data.trades as usize, SELLERS * SELLS_EACH);
    assert_eq!(data.bid, Some(100.0));
    assert_eq!(data.ask, None);
}
