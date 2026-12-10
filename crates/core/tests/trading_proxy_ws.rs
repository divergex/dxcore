use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use polars::prelude::*;
use serde_json::{Value, json};

use dxcore::Event;
use dxcore::core::Instrument;
use dxcore::interface::{
    AccountInterface, BacktestInterface, BacktestService, Broker, BrokerConfig, BrokerService,
    MarketInterface, OrderInterface, OrderStatus, Span, TradingProxy, WsAccessor,
};
use dxcore::network::servers::WsServer;
use dxcore::trading::{
    BaseOrderEngine, DailyView, Exchange, Order, OrderPrice, OrderQuantity, OrderType, Side,
    Signal, Strategy, SyncExecutor,
};

fn frame() -> DataFrame {
    DataFrame::new(vec![
        Column::new(
            "date".into(),
            Series::new("date".into(), &[19000i32, 19001, 19002])
                .cast(&DataType::Date)
                .unwrap(),
        ),
        Column::new("symbol".into(), &["DEMO", "DEMO", "DEMO"]),
        Column::new("close".into(), &[100.0f64, 101.0, 102.0]),
    ])
    .unwrap()
}

struct BuyOnce;

impl Strategy for BuyOnce {
    type Input = (i32, DataFrame);
    type State = ();
    type Output = Option<Signal>;

    fn on_step(
        &self,
        _step: &(i32, DataFrame),
        _history: &DataFrame,
        _state: &mut (),
    ) -> Option<Signal> {
        Some(Signal {
            symbol: Some("DEMO".into()),
            shares: 1.0,
        })
    }
}

fn instrument(symbol: &str, id: i32) -> Instrument {
    Instrument {
        contract_id: id,
        symbol: symbol.into(),
        security_type: "STK".into(),
        exchange: "SIM".into(),
        currency: "USD".into(),
    }
}

fn limit(side: Side, price: f64, quantity: f64) -> Order {
    Order {
        date: None,
        symbol: "AAPL".into(),
        side,
        quantity: OrderQuantity::Abs(quantity),
        order_type: OrderType::Limit,
        price: OrderPrice::Px(price),
    }
}

fn eventually(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "condition not met in time");
        thread::sleep(Duration::from_millis(5));
    }
}

fn serve_broker() -> (Exchange, Broker, WsServer) {
    let exchange = Exchange::new();
    exchange.register(instrument("AAPL", 1), 0.01).unwrap();
    let broker = Broker::new(&exchange, BrokerConfig::default()).unwrap();
    let server = WsServer::bind("127.0.0.1:0", Arc::new(BrokerService::new(broker.clone())))
        .unwrap()
        .poll_interval(Duration::from_millis(5));
    (exchange, broker, server)
}

#[test]
fn a_backtest_served_over_websocket_runs_a_local_strategy() {
    let view = DailyView::new("date").with_col_map(vec![("close".into(), "price".into())]);
    let backtest = BacktestInterface::new(frame(), view);
    let server = WsServer::bind(
        "127.0.0.1:0",
        Arc::new(BacktestService::new(backtest).service()),
    )
    .unwrap();
    let addr = server.addr();
    let handle = server.spawn();

    let proxy = TradingProxy::connect(format!("ws://{addr}")).unwrap();
    assert_eq!(proxy.now().unwrap(), None);

    let maker = proxy
        .submit_order(Order {
            date: None,
            symbol: "DEMO".into(),
            side: Side::Sell,
            quantity: OrderQuantity::Abs(10.0),
            order_type: OrderType::Limit,
            price: OrderPrice::Px(100.0),
        })
        .unwrap();
    assert_eq!(maker.0, 1);

    let mut executor = SyncExecutor::new(BaseOrderEngine::new(), BuyOnce);
    let orders = executor
        .run(proxy.listen::<(i32, DataFrame)>(), &proxy)
        .unwrap();

    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].symbol, "DEMO");
    assert_eq!(orders[0].quantity, OrderQuantity::Abs(1.0));

    let records = proxy.orders().unwrap();
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .any(|record| record.status == OrderStatus::Filled)
    );
    assert!(!proxy.executions().unwrap().is_empty());
    assert_eq!(proxy.now().unwrap(), Some(19002));

    let history = proxy
        .market_history(
            &instrument("DEMO", 1),
            Span::new().days(1),
            Span::new().days(1),
        )
        .unwrap();
    assert_eq!(history.height(), 1);
    assert_eq!(
        history.column("price").unwrap().f64().unwrap().get(0),
        Some(102.0)
    );

    let refused = proxy.portfolio("U123").unwrap_err();
    assert!(
        refused.to_string().contains("unknown_attribute"),
        "{refused}"
    );

    handle.stop().unwrap();
}

#[test]
fn a_broker_account_trades_through_a_token_scoped_websocket_url() {
    let (exchange, broker, server) = serve_broker();
    let addr = server.addr();
    let handle = server.spawn();

    let registrar = WsAccessor::new(format!("ws://{addr}")).unwrap();
    let registered: Value = registrar
        .post(
            "register_account",
            &json!({"name": "alice", "cash": 10_000.0}),
        )
        .unwrap();
    let token = registered["token"].as_str().unwrap().to_string();
    let account_id = registered["account"].as_str().unwrap().to_string();
    let proxy = TradingProxy::connect(format!("ws://{addr}/accounts/{token}")).unwrap();

    let bob = broker.register_account("bob", 0.0).unwrap();
    broker.grant_position(bob.id(), "AAPL", 100.0).unwrap();
    bob.submit_order(limit(Side::Sell, 150.0, 10.0)).unwrap();
    eventually(|| exchange.snapshot("AAPL").unwrap().ask == Some(150.0));

    let quote = proxy.quote(&instrument("AAPL", 1), 1).unwrap().unwrap();
    assert_eq!(quote.levels[0].ask, Some(150.0));

    let id = proxy.submit_order(limit(Side::Buy, 150.0, 4.0)).unwrap();
    eventually(|| {
        proxy
            .orders()
            .unwrap()
            .iter()
            .any(|record| record.id == id && record.status == OrderStatus::Filled)
    });
    assert_eq!(proxy.executions().unwrap().len(), 1);

    let portfolio = proxy.portfolio(&account_id).unwrap();
    assert_eq!(portfolio.metrics["CashBalance"].value, "9400");
    assert_eq!(portfolio.quantity(1), Some(4.0));

    proxy.listen_async(&account_id).unwrap();
    assert!(
        proxy
            .events(&account_id)
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::Connected))
    );

    let resting = proxy.submit_order(limit(Side::Buy, 149.0, 1.0)).unwrap();
    let scoped = WsAccessor::new(format!("ws://{addr}/accounts/{token}")).unwrap();
    assert!(scoped.post::<_, bool>("cancel_order", &resting).unwrap());
    eventually(|| {
        proxy
            .orders()
            .unwrap()
            .iter()
            .any(|record| record.id == resting && record.status == OrderStatus::Cancelled)
    });

    assert!(proxy.portfolio("BA999999").is_err());
    assert!(
        proxy
            .submit_order(limit(Side::Buy, 150.0, 1_000_000.0))
            .unwrap_err()
            .to_string()
            .contains("insufficient funds")
    );
    let stranger = TradingProxy::connect(format!("ws://{addr}/accounts/not-a-token")).unwrap();
    assert!(stranger.orders().is_err());

    handle.stop().unwrap();
}

#[test]
fn every_call_reuses_one_connection() {
    let (_exchange, _broker, server) = serve_broker();
    let server = server.max_connections(1);
    let addr = server.addr();
    let handle = server.spawn();

    let registrar = WsAccessor::new(format!("ws://{addr}")).unwrap();
    for n in 0..20 {
        let registered: Value = registrar
            .post(
                "register_account",
                &json!({"name": format!("user-{n}"), "cash": 1.0}),
            )
            .unwrap();
        assert!(registered["token"].is_string());
    }
    assert!(
        WsAccessor::new(format!("ws://{addr}")).is_err(),
        "a second connection must be refused while the first is open"
    );

    drop(registrar);
    eventually(|| WsAccessor::new(format!("ws://{addr}")).is_ok());

    handle.stop().unwrap();
}

#[test]
fn a_call_after_the_server_stops_fails_instead_of_hanging() {
    let (_exchange, _broker, server) = serve_broker();
    let addr = server.addr();
    let handle = server.spawn();
    let registrar = WsAccessor::new(format!("ws://{addr}")).unwrap();
    let registered: Value = registrar
        .post("register_account", &json!({"name": "alice", "cash": 1.0}))
        .unwrap();
    let token = registered["token"].as_str().unwrap();
    let proxy = TradingProxy::connect(format!("ws://{addr}/accounts/{token}")).unwrap();
    assert!(proxy.orders().unwrap().is_empty());

    handle.stop().unwrap();

    let started = Instant::now();
    assert!(proxy.orders().is_err());
    assert!(proxy.orders().is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn connecting_fails_early_for_unusable_urls() {
    assert!(TradingProxy::connect("ws://").is_err());
    assert!(TradingProxy::connect("ws://127.0.0.1:1").is_err());
    let tls = TradingProxy::connect("wss://localhost:1").err().unwrap();
    assert!(tls.to_string().contains("TLS"), "{tls}");
    assert!(WsAccessor::new("http://127.0.0.1:1").is_err());

    assert!(
        TradingProxy::connect("http://127.0.0.1:1").is_ok(),
        "http urls still connect lazily"
    );
}
