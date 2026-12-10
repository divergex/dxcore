use std::f64::consts::TAU;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dxcore::core::Instrument;
use dxcore::interface::{Broker, BrokerAccount, BrokerConfig, BrokerService, OrderInterface};
use dxcore::network::manager::ServiceManager;
use dxcore::network::servers::WsServer;
use dxcore::trading::{Exchange, Order, OrderId, OrderPrice, OrderQuantity, OrderType, Side};

const INSTRUMENTS: [(&str, i32, f64); 3] =
    [("AAPL", 1, 190.0), ("MSFT", 2, 410.0), ("NVDA", 3, 120.0)];
const REQUOTE_EVERY: Duration = Duration::from_millis(250);
const QUOTE_SIZE: f64 = 100.0;
const HALF_SPREAD: f64 = 0.05;
const REGISTER: &str =
    r#"{"id":1,"op":"post","attribute":"register_account","value":{"name":"me","cash":10000}}"#;
const SUBSCRIBE: &str = r#"{"id":2,"op":"subscribe","topic":"market.AAPL"}"#;
const BUY: &str = r#"{"id":3,"op":"post","attribute":"accounts/<token>/submit_order","value":{"date":null,"symbol":"AAPL","side":"Buy","quantity":{"Abs":1.0},"order_type":"Market","price":"Mkt"}}"#;
const ORDERS: &str = r#"{"id":4,"op":"get","attribute":"accounts/<token>/orders"}"#;

fn instrument(symbol: &str, contract_id: i32) -> Instrument {
    Instrument {
        contract_id,
        symbol: symbol.into(),
        security_type: "STK".into(),
        exchange: "SIM".into(),
        currency: "USD".into(),
    }
}

fn quote(symbol: &str, side: Side, price: f64) -> Order {
    Order {
        date: None,
        symbol: symbol.into(),
        side,
        quantity: OrderQuantity::Abs(QUOTE_SIZE),
        order_type: OrderType::Limit,
        price: OrderPrice::Px((price * 100.0).round() / 100.0),
    }
}

fn make_markets(maker: &BrokerAccount) {
    let started = Instant::now();
    let mut resting: Vec<OrderId> = Vec::new();
    loop {
        // Cancels reach the book before the new quotes, so the maker never trades with itself.
        for id in resting.drain(..) {
            let _ = maker.cancel_order(id);
        }
        let seconds = started.elapsed().as_secs_f64();
        for (index, (symbol, _, base)) in INSTRUMENTS.iter().enumerate() {
            let drift = (seconds / 20.0 * TAU + index as f64).sin();
            let mid = base * (1.0 + 0.01 * drift);
            for (side, price) in [
                (Side::Buy, mid - HALF_SPREAD),
                (Side::Sell, mid + HALF_SPREAD),
            ] {
                if let Ok(id) = maker.submit_order(quote(symbol, side, price)) {
                    resting.push(id);
                }
            }
        }
        thread::sleep(REQUOTE_EVERY);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:9001".into());
    let mesh = args.next();

    let exchange = Exchange::new();
    for (symbol, contract_id, _) in INSTRUMENTS {
        exchange.register(instrument(symbol, contract_id), 0.01)?;
    }
    let broker = Broker::new(&exchange, BrokerConfig::default())?;

    let maker = broker.register_account("market-maker", 50_000_000.0)?;
    for (symbol, _, _) in INSTRUMENTS {
        broker.grant_position(maker.id(), symbol, 1_000_000.0)?;
    }
    thread::spawn(move || make_markets(&maker));

    let mut manager = ServiceManager::<WsServer>::new();
    manager.add("broker", Arc::new(BrokerService::new(broker)))?;
    manager.bind("broker", &addr)?;
    manager.start();
    if let Some(mesh) = mesh {
        manager.register_to_mesh(&mesh)?;
        println!("announced to the mesh at {mesh}");
    }

    let bound = manager.addr("broker").expect("the broker is bound");
    println!("broker serving at ws://{bound}");
    println!("instruments: AAPL MSFT NVDA, quoted by a market maker");
    println!("topics:      market.AAPL market.MSFT market.NVDA");
    println!();
    println!("register:    {REGISTER}");
    println!("subscribe:   {SUBSCRIBE}");
    println!("buy 1 AAPL:  {BUY}");
    println!("orders:      {ORDERS}");

    loop {
        thread::park();
    }
}
