use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use dxcore::Event;
use dxcore::core::Instrument;
use dxcore::interface::{
    AccountInterface, Broker, BrokerConfig, BrokerService, HttpAccessor, MarketInterface,
    OrderInterface, OrderStatus, TradingProxy,
};
use dxcore::network::manager::ServiceManager;
use dxcore::network::mesh::MeshService;
use dxcore::network::servers::{HttpServer, WsHandle, WsServer};
use dxcore::trading::{Exchange, Order, OrderPrice, OrderQuantity, OrderType, Side};
use reqwest::blocking::Client as HttpClient;
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

fn instrument(symbol: &str, id: i32) -> Instrument {
    Instrument {
        contract_id: id,
        symbol: symbol.into(),
        security_type: "STK".into(),
        exchange: "SIM".into(),
        currency: "USD".into(),
    }
}

fn setup() -> (Exchange, Broker) {
    let exchange = Exchange::new();
    exchange.register(instrument("AAPL", 1), 0.01).unwrap();
    exchange.register(instrument("MSFT", 2), 0.01).unwrap();
    let broker = Broker::new(&exchange, BrokerConfig::default()).unwrap();
    (exchange, broker)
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

fn metric(portfolio: &dxcore::core::Portfolio, key: &str) -> f64 {
    portfolio.metrics[key].value.parse().unwrap()
}

#[test]
fn a_remote_proxy_trades_through_the_served_broker() {
    let (exchange, broker) = setup();
    let server =
        HttpServer::bind("127.0.0.1:0", Arc::new(BrokerService::new(broker.clone()))).unwrap();
    let base = format!("http://{}", server.addr());
    let handle = server.spawn();

    let accessor = HttpAccessor::new(&base);
    let registered: Value = accessor
        .post(
            "register_account",
            &json!({"name": "alice", "cash": 10_000.0}),
        )
        .unwrap();
    let token = registered["token"].as_str().unwrap().to_string();
    let account_id = registered["account"].as_str().unwrap().to_string();
    let proxy = TradingProxy::connect(format!("{base}/accounts/{token}")).unwrap();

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
    let executions = proxy.executions().unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!((executions[0].price, executions[0].quantity), (150.0, 4.0));

    let portfolio = proxy.portfolio(&account_id).unwrap();
    assert_eq!(metric(&portfolio, "CashBalance"), 9_400.0);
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
    let cancelled: bool = accessor
        .post(&format!("accounts/{token}/cancel_order"), &resting)
        .unwrap();
    assert!(cancelled);
    eventually(|| {
        proxy
            .orders()
            .unwrap()
            .iter()
            .any(|record| record.id == resting && record.status == OrderStatus::Cancelled)
    });

    assert!(proxy.portfolio("BA999999").is_err());
    let stranger = TradingProxy::connect(format!("{base}/accounts/not-a-token")).unwrap();
    assert!(stranger.orders().is_err());
    assert!(
        proxy
            .submit_order(limit(Side::Buy, 150.0, 1_000_000.0))
            .is_err()
    );

    handle.stop().unwrap();
}

type Client = WebSocket<TcpStream>;

struct Rpc {
    socket: Client,
    pushes: Vec<Value>,
    next_id: u64,
}

impl Rpc {
    fn connect(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (socket, _) = tungstenite::client(format!("ws://{addr}/"), stream).expect("handshake");
        Self {
            socket,
            pushes: Vec::new(),
            next_id: 0,
        }
    }

    fn read_frame(&mut self) -> Value {
        loop {
            match self.socket.read().unwrap() {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected a text frame, got {other:?}"),
            }
        }
    }

    fn call(&mut self, op: &str, attribute: &str, payload: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let key = if op == "get" { "args" } else { "value" };
        let mut frame = json!({"id": id, "op": op, "attribute": attribute});
        frame[key] = payload;
        self.socket.send(Message::text(frame.to_string())).unwrap();
        loop {
            let reply = self.read_frame();
            if reply.get("topic").is_some() {
                self.pushes.push(reply);
                continue;
            }
            assert_eq!(reply["id"], id, "reply to another request: {reply}");
            return reply;
        }
    }

    fn ok(&mut self, op: &str, attribute: &str, payload: Value) -> Value {
        let reply = self.call(op, attribute, payload);
        assert!(reply.get("error").is_none(), "{attribute}: {reply}");
        reply["ok"].clone()
    }

    fn error_kind(&mut self, op: &str, attribute: &str, payload: Value) -> String {
        let reply = self.call(op, attribute, payload);
        reply["error"]["kind"]
            .as_str()
            .unwrap_or_else(|| panic!("{attribute} did not fail: {reply}"))
            .to_string()
    }

    fn subscribe(&mut self, topic: &str) {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({"id": id, "op": "subscribe", "topic": topic});
        self.socket.send(Message::text(frame.to_string())).unwrap();
        let reply = self.read_frame();
        assert_eq!(reply, json!({"id": id, "ok": {"topic": topic}}));
    }

    fn push_matching(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        loop {
            if let Some(position) = self.pushes.iter().position(&matches) {
                return self.pushes.remove(position);
            }
            let frame = self.read_frame();
            assert!(frame.get("topic").is_some(), "unexpected reply: {frame}");
            self.pushes.push(frame);
        }
    }
}

fn stop_within_timeout(handle: WsHandle) {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(handle.stop()).unwrap());
    finished
        .recv_timeout(Duration::from_secs(5))
        .expect("server did not stop in time")
        .unwrap();
}

fn register(client: &mut Rpc, name: &str, cash: f64) -> (String, String) {
    let registered = client.ok(
        "post",
        "register_account",
        json!({"name": name, "cash": cash}),
    );
    (
        registered["account"].as_str().unwrap().to_string(),
        registered["token"].as_str().unwrap().to_string(),
    )
}

fn order_status(client: &mut Rpc, token: &str, index: usize) -> Value {
    client.ok("get", &format!("accounts/{token}/orders"), Value::Null)[index]["status"].clone()
}

fn cash_of(client: &mut Rpc, token: &str, account: &str) -> f64 {
    let portfolio = client.ok(
        "get",
        &format!("accounts/{token}/portfolio"),
        json!(account),
    );
    portfolio["metrics"]["CashBalance"]["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn a_broker_served_over_websocket_trades_and_streams_the_tape() {
    let (_exchange, broker) = setup();
    let service = BrokerService::new(broker.clone());
    let server = WsServer::bind("127.0.0.1:0", Arc::new(service))
        .unwrap()
        .poll_interval(Duration::from_millis(5));
    let handle = server.spawn();

    let mut alice = Rpc::connect(handle.addr());
    let mut bob = Rpc::connect(handle.addr());
    let (alice_id, alice_token) = register(&mut alice, "alice", 10_000.0);
    let (bob_id, bob_token) = register(&mut bob, "bob", 0.0);
    assert_ne!(alice_token, bob_token);
    broker.grant_position(&bob_id, "AAPL", 100.0).unwrap();

    alice.subscribe("market.AAPL");
    bob.subscribe("market.AAPL");

    let instruments = alice.ok("get", "instruments", Value::Null);
    let symbols: Vec<_> = instruments
        .as_array()
        .unwrap()
        .iter()
        .map(|instrument| instrument["symbol"].as_str().unwrap())
        .collect();
    assert_eq!(symbols, ["AAPL", "MSFT"]);

    let sell = serde_json::to_value(limit(Side::Sell, 150.0, 10.0)).unwrap();
    bob.ok("post", &format!("accounts/{bob_token}/submit_order"), sell);
    let top = alice.push_matching(|push| push["data"]["type"] == "top");
    assert_eq!(top["topic"], "market.AAPL");
    assert_eq!(top["data"]["ask"], 150.0);
    assert!(top["data"]["bid"].is_null());

    let quote = alice.ok(
        "get",
        "quote",
        json!({"instrument": instrument("AAPL", 1), "levels": 1}),
    );
    assert_eq!(quote["levels"][0]["ask"], 150.0);

    let buy = serde_json::to_value(limit(Side::Buy, 150.0, 4.0)).unwrap();
    alice.ok("post", &format!("accounts/{alice_token}/submit_order"), buy);

    for client in [&mut alice, &mut bob] {
        let trade = client.push_matching(|push| push["data"]["type"] == "trade");
        assert_eq!(trade["data"]["symbol"], "AAPL");
        assert_eq!(trade["data"]["price"], 150.0);
        assert_eq!(trade["data"]["quantity"], 4.0);
    }

    eventually(|| order_status(&mut alice, &alice_token, 0) == "Filled");
    eventually(|| cash_of(&mut bob, &bob_token, &bob_id) == 600.0);
    assert_eq!(order_status(&mut bob, &bob_token, 0), "PartiallyFilled");
    assert_eq!(cash_of(&mut alice, &alice_token, &alice_id), 9_400.0);

    let portfolio = alice.ok(
        "get",
        &format!("accounts/{alice_token}/portfolio"),
        json!(alice_id),
    );
    assert_eq!(portfolio["holdings"]["1"][1], 4.0);
    assert_eq!(broker.account(&alice_id).unwrap().holding("AAPL"), 4.0);
    assert_eq!(broker.account(&bob_id).unwrap().holding("AAPL"), 96.0);

    let executions = alice.ok(
        "get",
        &format!("accounts/{alice_token}/executions"),
        Value::Null,
    );
    assert_eq!(executions.as_array().unwrap().len(), 1);
    assert_eq!(executions[0]["price"], 150.0);

    let too_big = serde_json::to_value(limit(Side::Buy, 150.0, 1_000_000.0)).unwrap();
    let reply = alice.call(
        "post",
        &format!("accounts/{alice_token}/submit_order"),
        too_big,
    );
    assert_eq!(reply["error"]["kind"], "bad_value");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("insufficient funds")
    );

    assert_eq!(
        alice.error_kind("get", "accounts/not-a-token/orders", Value::Null),
        "bad_value"
    );
    assert_eq!(
        alice.error_kind(
            "get",
            &format!("accounts/{alice_token}/portfolio"),
            json!(bob_id)
        ),
        "bad_value",
        "a token only opens its own account"
    );
    assert_eq!(
        alice.error_kind("get", &format!("accounts/{alice_token}/nope"), Value::Null),
        "unknown_attribute"
    );
    assert_eq!(
        alice.error_kind("get", "accounts/no-method", Value::Null),
        "unknown_attribute"
    );
    assert_eq!(
        alice.error_kind("get", "register_account", Value::Null),
        "unknown_attribute"
    );

    stop_within_timeout(handle);
}

#[test]
fn a_manager_hosts_the_broker_over_websocket_and_announces_it_to_a_mesh() {
    let (_exchange, broker) = setup();
    let mesh = HttpServer::bind("127.0.0.1:0", Arc::new(MeshService::new())).unwrap();
    let mesh_base = format!("http://{}", mesh.addr());
    let _mesh = mesh.spawn();

    let mut manager = ServiceManager::<WsServer>::new();
    manager
        .add("broker", Arc::new(BrokerService::new(broker)))
        .unwrap();
    manager.bind("broker", "127.0.0.1:0").unwrap();
    manager.start();
    let addr = manager.addr("broker").unwrap();
    manager.register_to_mesh(&mesh_base).unwrap();

    let http = HttpClient::new();
    let discover = |query: &str| -> Vec<Value> {
        http.get(format!("{mesh_base}/discover{query}"))
            .send()
            .unwrap()
            .json::<Value>()
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    };
    let entries = discover("");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["url"], json!(format!("ws://{addr}")));
    assert_eq!(entries[0]["protocols"], json!(["ws"]));
    assert_eq!(discover("?protocol=ws").len(), 1);
    assert!(discover("?protocol=http").is_empty());

    let mut client = Rpc::connect(addr);
    let (_, token) = register(&mut client, "alice", 1_000.0);
    client.subscribe("market.AAPL");
    client.subscribe("market.MSFT");
    assert_eq!(
        client.ok("get", &format!("accounts/{token}/orders"), Value::Null),
        json!([])
    );

    manager.stop_all().unwrap();
    assert!(discover("").is_empty());
}
