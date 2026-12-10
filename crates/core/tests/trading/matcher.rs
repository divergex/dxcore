use std::thread;

use dxcore::queue::{self, Multi, Sender, Subscriber, TryRecvError};
use dxcore::trading::{
    BookOrder, Matcher, MatcherCommand, MatcherReport, OrderId, Price, Side, Trade,
};

fn limit(id: u64, side: Side, ticks: i64, quantity: f64) -> MatcherCommand {
    MatcherCommand::Submit(BookOrder::limit(
        OrderId(id),
        side,
        Price::new(ticks),
        quantity,
    ))
}

fn manual() -> (
    Matcher,
    Sender<MatcherCommand, Multi>,
    Subscriber<MatcherReport>,
) {
    let (orders, command_rx) = queue::mpsc(64).unwrap();
    let (report_tx, reports) = queue::spmc(64).unwrap();
    let matcher = Matcher::new(1, command_rx, report_tx).unwrap();
    (matcher, orders, reports)
}

fn price(ticks: i64) -> Option<Price> {
    Some(Price::new(ticks))
}

#[test]
fn crossing_order_reports_accept_trade_and_top_in_order() {
    let (mut matcher, orders, mut reports) = manual();
    orders.send(limit(1, Side::Buy, 100, 10.0)).unwrap();
    orders.send(limit(2, Side::Sell, 100, 4.0)).unwrap();

    assert_eq!(matcher.poll(10), 2);

    assert_eq!(
        reports.drain(100),
        vec![
            MatcherReport::Accepted {
                id: OrderId(1),
                remaining: 10.0,
                rested: true
            },
            MatcherReport::Top {
                bid: price(100),
                ask: None
            },
            MatcherReport::Accepted {
                id: OrderId(2),
                remaining: 0.0,
                rested: false
            },
            MatcherReport::Trade(Trade {
                taker_order_id: OrderId(2),
                maker_order_id: OrderId(1),
                price: Price::new(100),
                quantity: 4.0
            }),
            // The best bid did not move (6.0 still rests at 100), so no `Top`.
        ]
    );
    assert_eq!(matcher.book().open_orders(), 1);
}

#[test]
fn top_is_published_only_when_it_changes() {
    let (mut matcher, orders, mut reports) = manual();
    orders.send(limit(1, Side::Buy, 100, 1.0)).unwrap();
    orders.send(limit(2, Side::Buy, 99, 1.0)).unwrap();
    orders.send(limit(3, Side::Buy, 101, 1.0)).unwrap();
    matcher.poll(10);

    let tops: Vec<_> = reports
        .drain(100)
        .into_iter()
        .filter_map(|report| match report {
            MatcherReport::Top { bid, ask } => Some((bid, ask)),
            _ => None,
        })
        .collect();
    assert_eq!(tops, vec![(price(100), None), (price(101), None)]);
}

#[test]
fn cancel_reports_remaining_quantity_and_rejects_unknown_ids() {
    let (mut matcher, orders, mut reports) = manual();
    orders.send(limit(1, Side::Sell, 105, 7.0)).unwrap();
    orders.send(MatcherCommand::Cancel(OrderId(1))).unwrap();
    orders.send(MatcherCommand::Cancel(OrderId(1))).unwrap();
    matcher.poll(10);

    let all = reports.drain(100);
    assert!(all.contains(&MatcherReport::Cancelled {
        id: OrderId(1),
        quantity: 7.0
    }));
    assert!(all.contains(&MatcherReport::Rejected {
        id: OrderId(1),
        reason: "order is not open".into()
    }));
    assert_eq!(
        all.last(),
        Some(&MatcherReport::Rejected {
            id: OrderId(1),
            reason: "order is not open".into()
        }),
        "a rejected cancel must not publish a stale Top after it"
    );
    assert!(matcher.book().is_empty());
}

#[test]
fn invalid_and_duplicate_orders_are_rejected_without_touching_the_book() {
    let (mut matcher, orders, mut reports) = manual();
    orders.send(limit(1, Side::Buy, 100, 1.0)).unwrap();
    orders.send(limit(1, Side::Buy, 100, 1.0)).unwrap();
    orders.send(limit(2, Side::Buy, 100, 0.0)).unwrap();
    matcher.poll(10);

    let rejected: Vec<_> = reports
        .drain(100)
        .into_iter()
        .filter_map(|report| match report {
            MatcherReport::Rejected { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(rejected, vec![OrderId(1), OrderId(2)]);
    assert_eq!(matcher.book().open_orders(), 1);
}

#[test]
fn every_reader_sees_every_report_independently() {
    let (mut matcher, orders, mut first) = manual();
    let mut second = first.clone();
    orders.send(limit(1, Side::Buy, 100, 1.0)).unwrap();
    matcher.poll(10);

    let a = first.drain(100);
    let b = second.drain(100);
    assert!(!a.is_empty());
    assert_eq!(a, b);
    assert_eq!(first.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn poll_applies_at_most_max_commands() {
    let (mut matcher, orders, _reports) = manual();
    for id in 0..5 {
        orders
            .send(limit(id, Side::Buy, 100 - id as i64, 1.0))
            .unwrap();
    }

    assert_eq!(matcher.poll(2), 2);
    assert_eq!(matcher.book().open_orders(), 2);
    assert_eq!(matcher.poll(10), 3);
    assert_eq!(matcher.poll(10), 0);
}

#[test]
fn spawned_matcher_conserves_quantity_across_writers_and_readers() {
    const WRITERS: u64 = 4;
    const BUYS_PER_WRITER: u64 = 25;
    const SELLS_PER_WRITER: u64 = 20;

    // Command capacity far below the order count: writers hit back-pressure.
    // Report capacity holds every report, so no reader can lag.
    let handle = Matcher::spawn(1, 8, 8192).unwrap();
    let mut readers = [handle.subscribe(), handle.subscribe()];

    let writers: Vec<_> = (0..WRITERS)
        .map(|writer| {
            let orders = handle.sender();
            thread::spawn(move || {
                let base = writer * 10_000;
                for n in 0..BUYS_PER_WRITER {
                    orders.send(limit(base + n, Side::Buy, 100, 1.0)).unwrap();
                }
                for n in 0..SELLS_PER_WRITER {
                    orders
                        .send(limit(base + 1_000 + n, Side::Sell, 100, 1.0))
                        .unwrap();
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let book = handle.join().unwrap();

    // All orders are limits at one price, so arrival order cannot change how
    // much trades: min(buys, sells), leaving the surplus resting.
    let buys = (WRITERS * BUYS_PER_WRITER) as f64;
    let sells = (WRITERS * SELLS_PER_WRITER) as f64;
    assert_eq!(book.open_orders(), (buys - sells) as usize);
    assert_eq!(book.best_bid(), price(100));
    assert_eq!(book.best_ask(), None);

    let traded: Vec<f64> = readers
        .iter_mut()
        .map(|reader| {
            reader
                .drain(usize::MAX)
                .into_iter()
                .filter_map(|report| match report {
                    MatcherReport::Trade(trade) => Some(trade.quantity),
                    _ => None,
                })
                .sum()
        })
        .collect();
    assert_eq!(traded, vec![sells, sells]);
}
