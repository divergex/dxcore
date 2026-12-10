use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dxcore::Event;
use dxcore::core::{Instrument, Portfolio};
use dxcore::interface::{
    AccountInterface, Broker, BrokerAccount, BrokerConfig, MarketInterface, OrderInterface,
    OrderStatus, OrderUpdate, Span, TradingInterface,
};
use dxcore::trading::{Exchange, Order, OrderId, OrderPrice, OrderQuantity, OrderType, Side};

fn aapl() -> Instrument {
    Instrument {
        contract_id: 1,
        symbol: "AAPL".into(),
        security_type: "STK".into(),
        exchange: "SIM".into(),
        currency: "USD".into(),
    }
}

fn setup() -> (Exchange, Broker) {
    let exchange = Exchange::new();
    exchange.register(aapl(), 0.01).unwrap();
    let broker = Broker::new(&exchange, BrokerConfig::default()).unwrap();
    (exchange, broker)
}

fn order(side: Side, order_type: OrderType, price: OrderPrice, quantity: f64) -> Order {
    Order {
        date: None,
        symbol: "AAPL".into(),
        side,
        quantity: OrderQuantity::Abs(quantity),
        order_type,
        price,
    }
}

fn limit(side: Side, price: f64, quantity: f64) -> Order {
    order(side, OrderType::Limit, OrderPrice::Px(price), quantity)
}

fn market(side: Side, quantity: f64) -> Order {
    order(side, OrderType::Market, OrderPrice::Mkt, quantity)
}

fn eventually(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "condition not met in time");
        thread::sleep(Duration::from_millis(2));
    }
}

fn status(account: &BrokerAccount, id: OrderId) -> OrderStatus {
    account
        .orders()
        .unwrap()
        .into_iter()
        .find(|record| record.id == id)
        .expect("order is recorded")
        .status
}

fn metric(portfolio: &Portfolio, key: &str) -> f64 {
    portfolio.metrics[key].value.parse().unwrap()
}

fn available(account: &BrokerAccount) -> f64 {
    metric(&account.portfolio(account.id()).unwrap(), "AvailableFunds")
}

fn seller(broker: &Broker, shares: f64) -> BrokerAccount {
    let account = broker.register_account("bob", 0.0).unwrap();
    broker.grant_position(account.id(), "AAPL", shares).unwrap();
    account
}

fn rest_ask(exchange: &Exchange, bob: &BrokerAccount, price: f64, quantity: f64) -> OrderId {
    let id = bob
        .submit_order(limit(Side::Sell, price, quantity))
        .unwrap();
    eventually(|| exchange.snapshot("AAPL").unwrap().ask == Some(price));
    id
}

#[test]
fn a_broker_account_is_a_trading_interface() {
    fn requires_trading_interface<T: TradingInterface>(_: &T) {}

    let (_exchange, broker) = setup();
    requires_trading_interface(&broker.register_account("alice", 0.0).unwrap());
}

#[test]
fn new_accounts_hold_only_their_opening_cash() {
    let (_exchange, broker) = setup();
    let alice = broker.register_account("alice", 10_000.0).unwrap();

    let portfolio = alice.portfolio(alice.id()).unwrap();
    assert_eq!(metric(&portfolio, "CashBalance"), 10_000.0);
    assert_eq!(metric(&portfolio, "AvailableFunds"), 10_000.0);
    assert_eq!(metric(&portfolio, "NetLiquidation"), 10_000.0);
    assert_eq!(portfolio.holding_count(), 0);
    assert!(alice.portfolio("BA999999").is_err());
    assert!(broker.register_account("bad", -1.0).is_err());
    assert!(broker.register_account("bad", f64::NAN).is_err());
}

#[test]
fn a_trade_moves_cash_and_holdings_between_accounts() {
    let (exchange, broker) = setup();
    let alice = broker.register_account("alice", 10_000.0).unwrap();
    let bob = seller(&broker, 100.0);

    let sell = rest_ask(&exchange, &bob, 150.0, 10.0);
    let buy = alice.submit_order(limit(Side::Buy, 150.0, 4.0)).unwrap();

    eventually(|| status(&alice, buy) == OrderStatus::Filled);
    eventually(|| bob.cash() == 600.0);

    assert_eq!(alice.cash(), 9_400.0);
    assert_eq!(alice.holding("AAPL"), 4.0);
    assert_eq!(bob.holding("AAPL"), 96.0);
    assert_eq!(status(&bob, sell), OrderStatus::PartiallyFilled);

    let executions = alice.executions().unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].order_id, buy);
    assert_eq!((executions[0].price, executions[0].quantity), (150.0, 4.0));
    assert_eq!(bob.executions().unwrap().len(), 1);

    let portfolio = alice.portfolio(alice.id()).unwrap();
    assert_eq!(portfolio.quantity(1), Some(4.0));
    assert_eq!(metric(&portfolio, "AvailableFunds"), 9_400.0);
    assert_eq!(metric(&portfolio, "NetLiquidation"), 10_000.0);
}

#[test]
fn resting_buys_reserve_cash_until_cancelled() {
    let (_exchange, broker) = setup();
    let alice = broker.register_account("alice", 1_000.0).unwrap();

    let first = alice.submit_order(limit(Side::Buy, 150.0, 5.0)).unwrap();
    assert_eq!(available(&alice), 250.0);

    let refused = alice
        .submit_order(limit(Side::Buy, 150.0, 2.0))
        .unwrap_err();
    assert!(
        refused.to_string().contains("insufficient funds"),
        "{refused}"
    );
    assert_eq!(alice.orders().unwrap().len(), 1);

    alice.cancel_order(first).unwrap();
    eventually(|| status(&alice, first) == OrderStatus::Cancelled);
    assert_eq!(available(&alice), 1_000.0);
}

#[test]
fn resting_sells_reserve_shares() {
    let (_exchange, broker) = setup();
    let bob = seller(&broker, 100.0);

    bob.submit_order(limit(Side::Sell, 150.0, 60.0)).unwrap();
    let refused = bob
        .submit_order(limit(Side::Sell, 151.0, 50.0))
        .unwrap_err();
    assert!(
        refused.to_string().contains("insufficient holdings"),
        "{refused}"
    );
    bob.submit_order(limit(Side::Sell, 151.0, 40.0)).unwrap();
}

#[test]
fn a_market_buy_needs_an_ask_and_is_priced_with_a_buffer() {
    let (exchange, broker) = setup();
    let bob = seller(&broker, 100.0);
    let alice = broker.register_account("alice", 620.0).unwrap();

    let no_ask = alice.submit_order(market(Side::Buy, 4.0)).unwrap_err();
    assert!(no_ask.to_string().contains("no ask"), "{no_ask}");

    rest_ask(&exchange, &bob, 150.0, 10.0);
    // 4 @ 150 is 600, but the 5% buffer asks for 630.
    let refused = alice.submit_order(market(Side::Buy, 4.0)).unwrap_err();
    assert!(
        refused.to_string().contains("insufficient funds"),
        "{refused}"
    );
    assert_eq!(alice.cash(), 620.0);
}

#[test]
fn a_market_orders_unfilled_remainder_is_cancelled() {
    let (exchange, broker) = setup();
    let bob = seller(&broker, 100.0);
    let alice = broker.register_account("alice", 100_000.0).unwrap();
    rest_ask(&exchange, &bob, 150.0, 3.0);

    let buy = alice.submit_order(market(Side::Buy, 10.0)).unwrap();

    eventually(|| status(&alice, buy) == OrderStatus::Cancelled);
    let record = &alice.orders().unwrap()[0];
    assert_eq!(record.filled_quantity, 3.0);
    assert_eq!(alice.cash(), 100_000.0 - 450.0);
    assert_eq!(alice.holding("AAPL"), 3.0);
    assert_eq!(available(&alice), alice.cash());
}

#[test]
fn a_market_order_without_liquidity_is_rejected_and_releases_its_shares() {
    let (_exchange, broker) = setup();
    let bob = seller(&broker, 100.0);

    let sell = bob.submit_order(market(Side::Sell, 100.0)).unwrap();

    eventually(|| status(&bob, sell) == OrderStatus::Rejected("no liquidity".into()));
    bob.submit_order(limit(Side::Sell, 150.0, 100.0)).unwrap();
}

#[test]
fn unsupported_and_malformed_orders_are_refused_without_side_effects() {
    let (_exchange, broker) = setup();
    let alice = broker.register_account("alice", 1_000.0).unwrap();

    let mut percent = limit(Side::Buy, 10.0, 1.0);
    percent.quantity = OrderQuantity::Pct(0.5);
    let mut unknown = limit(Side::Buy, 10.0, 1.0);
    unknown.symbol = "NOPE".into();
    let refused = [
        percent,
        order(Side::Buy, OrderType::StopLoss, OrderPrice::Px(10.0), 1.0),
        order(Side::Buy, OrderType::Limit, OrderPrice::Mkt, 1.0),
        limit(Side::Buy, 10.0, 0.0),
        limit(Side::Buy, 10.0, f64::NAN),
        limit(Side::Buy, 10.005, 1.0),
        unknown,
    ];

    for order in refused {
        assert!(alice.submit_order(order.clone()).is_err(), "{order:?}");
    }
    assert!(alice.orders().unwrap().is_empty());
    assert_eq!(available(&alice), 1_000.0);
}

#[test]
fn order_updates_reach_registered_callbacks() {
    let (exchange, broker) = setup();
    let bob = seller(&broker, 100.0);
    let alice = broker.register_account("alice", 10_000.0).unwrap();
    let updates = Arc::new(Mutex::new(Vec::<OrderUpdate>::new()));
    let sink = Arc::clone(&updates);
    alice
        .on_order_update(Box::new(move |update| {
            sink.lock().unwrap().push(update.clone())
        }))
        .unwrap();
    rest_ask(&exchange, &bob, 150.0, 10.0);

    let buy = alice.submit_order(limit(Side::Buy, 150.0, 4.0)).unwrap();

    eventually(|| !updates.lock().unwrap().is_empty());
    let update = updates.lock().unwrap()[0].clone();
    assert_eq!(update.order_id, buy);
    assert_eq!(update.status, OrderStatus::Filled);
    assert_eq!(update.executions.len(), 1);
    assert_eq!(update.executions[0].price, 150.0);
}

#[test]
fn listening_accounts_collect_events() {
    let (exchange, broker) = setup();
    let bob = seller(&broker, 100.0);
    let alice = broker.register_account("alice", 10_000.0).unwrap();

    assert!(alice.events(alice.id()).unwrap().is_empty());
    alice.listen_async(alice.id()).unwrap();
    assert!(matches!(
        alice.events(alice.id()).unwrap().as_slice(),
        [Event::Connected]
    ));

    rest_ask(&exchange, &bob, 150.0, 10.0);
    alice.submit_order(limit(Side::Buy, 150.0, 4.0)).unwrap();

    let mut seen = Vec::new();
    eventually(|| {
        seen.extend(alice.events(alice.id()).unwrap());
        seen.iter()
            .any(|event| matches!(event, Event::UpdateTime(_)))
    });
}

#[test]
fn accounts_cannot_see_or_touch_each_others_orders() {
    let (_exchange, broker) = setup();
    let alice = broker.register_account("alice", 10_000.0).unwrap();
    let bob = seller(&broker, 100.0);

    let sell = bob.submit_order(limit(Side::Sell, 150.0, 10.0)).unwrap();

    assert!(alice.orders().unwrap().is_empty());
    assert!(alice.executions().unwrap().is_empty());
    assert!(alice.cancel_order(sell).is_err());
    assert!(alice.portfolio(bob.id()).is_err());
    assert!(alice.listen_async(bob.id()).is_err());
    assert!(alice.events(bob.id()).is_err());
}

#[test]
fn accounts_are_found_by_id_and_by_token() {
    let (_exchange, broker) = setup();
    let alice = broker.register_account("alice", 0.0).unwrap();

    assert_eq!(broker.account(alice.id()).unwrap().id(), alice.id());
    assert_eq!(
        broker.authenticate(&alice.token()).unwrap().id(),
        alice.id()
    );
    assert!(broker.account("BA999999").is_none());
    assert!(broker.authenticate("not-a-token").is_none());
    assert_ne!(
        broker.register_account("alice", 0.0).unwrap().token(),
        alice.token()
    );
}

#[test]
fn quotes_come_from_the_book() {
    let (exchange, broker) = setup();
    let bob = seller(&broker, 100.0);
    let alice = broker.register_account("alice", 10_000.0).unwrap();

    assert_eq!(alice.quote(&aapl(), 1).unwrap(), None);

    rest_ask(&exchange, &bob, 150.0, 10.0);
    alice.submit_order(limit(Side::Buy, 149.0, 5.0)).unwrap();
    eventually(|| exchange.snapshot("AAPL").unwrap().bid == Some(149.0));

    let quote = alice.quote(&aapl(), 1).unwrap().unwrap();
    assert_eq!(
        (quote.levels[0].bid, quote.levels[0].ask),
        (Some(149.0), Some(150.0))
    );
    assert_eq!(alice.quote(&aapl(), 2).unwrap(), None);

    let mut unknown = aapl();
    unknown.symbol = "NOPE".into();
    assert!(alice.quote(&unknown, 1).is_err());
}

#[test]
fn the_broker_keeps_no_price_history() {
    let (_exchange, broker) = setup();
    let alice = broker.register_account("alice", 0.0).unwrap();

    assert!(
        alice
            .market_history(&aapl(), Span::new().days(1), Span::new().days(1))
            .is_err()
    );
}
