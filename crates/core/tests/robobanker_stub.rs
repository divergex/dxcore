use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use dxcore::core::Instrument;
use dxcore::interface::MarketInterface;
use dxcore::interface::external::robobanker::RobobankerInterface;
use jiff::ToSpan;
use jiff::civil::Date;
use polars::prelude::*;
use tiny_http::{Header, Response, Server};

const ASSET: &str = "2d9c566c-b424-4b2e-a147-771920f10a15";

const HISTORY: &str = r#"{
    "asset": {"uuid": "2d9c566c-b424-4b2e-a147-771920f10a15"},
    "filters": {"price_type": ["closeprice_dminus1"]},
    "history": {
        "openprice": [
            {"value": 99.5, "is_yield": false, "time": "2026-12-08 00:00:00", "price_date": 20261208}
        ],
        "highprice": [],
        "lowprice": [],
        "closeprice_dminus1": [
            {"value": 100.0, "is_yield": false, "time": "2026-12-09 00:00:00", "price_date": 20261209},
            {"value": 100.57, "is_yield": false, "time": "2026-12-08 00:00:00", "price_date": 20261208},
            {"value": null, "is_yield": false, "time": "2026-12-07 00:00:00", "price_date": 20261207}
        ],
        "adjustprice": [],
        "volume": []
    }
}"#;

const EPOCH_DAY_2026_12_08: i32 = 20795;
const EPOCH_DAY_2026_12_09: i32 = 20796;

type Seen = Vec<(String, Option<String>)>;

struct Stub {
    base: String,
    server: Arc<Server>,
    requests: Arc<Mutex<Seen>>,
    thread: Option<JoinHandle<()>>,
}

impl Stub {
    fn answering(status: u16, body: &'static str) -> Self {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://{}/pms", server.server_addr().to_ip().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let thread = thread::spawn({
            let server = Arc::clone(&server);
            let requests = Arc::clone(&requests);
            move || {
                for request in server.incoming_requests() {
                    let authorization = request
                        .headers()
                        .iter()
                        .find(|header| header.field.equiv("Authorization"))
                        .map(|header| header.value.to_string());
                    requests
                        .lock()
                        .unwrap()
                        .push((request.url().to_string(), authorization));
                    let json = Header::from_bytes("Content-Type", "application/json").unwrap();
                    let response = Response::from_string(body)
                        .with_status_code(status)
                        .with_header(json);
                    let _ = request.respond(response);
                }
            }
        });
        Self {
            base,
            server,
            requests,
            thread: Some(thread),
        }
    }

    fn interface(&self) -> RobobankerInterface {
        RobobankerInterface::new(&self.base, "test-jwt").unwrap()
    }

    fn requests(&self) -> Seen {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

fn history(body: &'static str) -> Result<DataFrame, dxcore::Error> {
    let stub = Stub::answering(200, body);
    stub.interface()
        .price_history(ASSET, date("2026-12-01"), date("2026-12-10"))
}

fn floats(frame: &DataFrame, column: &str) -> Vec<Option<f64>> {
    frame
        .column(column)
        .unwrap()
        .f64()
        .unwrap()
        .iter()
        .collect()
}

fn instrument(symbol: &str) -> Instrument {
    Instrument {
        contract_id: 0,
        symbol: symbol.into(),
        security_type: "STK".into(),
        exchange: "SMART".into(),
        currency: "USD".into(),
    }
}

#[test]
fn frame_has_the_daily_view_columns() {
    let frame = history(HISTORY).unwrap();

    assert_eq!(
        frame.get_column_names_str(),
        ["date", "open", "high", "low", "close", "adjclose", "volume"]
    );
    assert_eq!(frame.column("date").unwrap().dtype(), &DataType::Date);
}

#[test]
fn frame_is_oldest_first_and_joins_price_types_by_date() {
    let frame = history(HISTORY).unwrap();

    let dates: Vec<Option<i32>> = frame
        .column("date")
        .unwrap()
        .date()
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(
        dates,
        [Some(EPOCH_DAY_2026_12_08), Some(EPOCH_DAY_2026_12_09)]
    );
    assert_eq!(floats(&frame, "close"), [Some(100.57), Some(100.0)]);
    assert_eq!(floats(&frame, "open"), [Some(99.5), None]);
}

#[test]
fn null_values_do_not_create_rows() {
    assert_eq!(history(HISTORY).unwrap().height(), 2);
}

#[test]
fn an_empty_history_is_an_empty_frame() {
    let frame = history(r#"{"history": {}}"#).unwrap();

    assert_eq!(frame.height(), 0);
    assert_eq!(frame.width(), 7);
}

#[test]
fn a_day_with_several_points_keeps_the_latest() {
    let frame = history(
        r#"{"history": {"closeprice_dminus1": [
            {"value": 2.0, "price_date": 20261209},
            {"value": 1.0, "price_date": 20261209}
        ]}}"#,
    )
    .unwrap();

    assert_eq!(floats(&frame, "close"), [Some(2.0)]);
}

#[test]
fn rejects_malformed_payloads() {
    assert!(history("not json").is_err());
    assert!(history(r#"{"errors": {}}"#).is_err());
    assert!(
        history(r#"{"history": {"openprice": [{"value": 1.0, "price_date": 20261340}]}}"#).is_err()
    );
    assert!(history(r#"{"history": {"openprice": [{"value": 1.0, "price_date": 0}]}}"#).is_err());
}

#[test]
fn epoch_days_match_the_calendar() {
    let frame = history(
        r#"{"history": {"openprice": [
            {"value": 1.0, "price_date": 19700101},
            {"value": 2.0, "price_date": 20240102}
        ]}}"#,
    )
    .unwrap();

    let dates: Vec<Option<i32>> = frame
        .column("date")
        .unwrap()
        .date()
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(dates, [Some(0), Some(19_724)]);
}

#[test]
fn requests_carry_the_token_and_compact_dates() {
    let stub = Stub::answering(200, r#"{"history": {}}"#);

    stub.interface()
        .price_history(ASSET, date("2026-03-07"), date("2026-12-31"))
        .unwrap();

    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    let (url, authorization) = &requests[0];
    assert!(
        url.starts_with(&format!("/pms/asset/{ASSET}/price-history?")),
        "{url}"
    );
    assert!(url.contains("min_date=20260307"), "{url}");
    assert!(url.contains("max_date=20261231"), "{url}");
    assert_eq!(authorization.as_deref(), Some("Bearer test-jwt"));
}

#[test]
fn asset_lookup_needs_exactly_one_match() {
    let one = Stub::answering(200, r#"{"assets": [{"uuid": "abc", "name": "AAPL"}]}"#);
    assert_eq!(one.interface().asset_uuid("AAPL").unwrap(), "abc");

    let many = Stub::answering(200, r#"{"assets": [{"uuid": "a"}, {"uuid": "b"}]}"#);
    let error = many.interface().asset_uuid("AAPL").unwrap_err();
    assert!(error.to_string().contains("several"), "{error}");

    let none = Stub::answering(200, r#"{"assets": []}"#);
    let error = none.interface().asset_uuid("AAPL").unwrap_err();
    assert!(error.to_string().contains("with_asset"), "{error}");
}

#[test]
fn a_looked_up_asset_is_remembered() {
    let stub = Stub::answering(200, r#"{"assets": [{"uuid": "abc"}]}"#);
    let interface = stub.interface();

    assert_eq!(interface.asset_uuid("AAPL").unwrap(), "abc");
    assert_eq!(interface.asset_uuid("AAPL").unwrap(), "abc");

    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].0.contains("asset_name=AAPL"),
        "{}",
        requests[0].0
    );
}

#[test]
fn api_errors_are_reported_as_the_server_sent_them() {
    let rejected = Stub::answering(
        401,
        r#"{"errors":{"jwt":["request unauthorized, please check your jwt"]}}"#,
    );
    let error = rejected
        .interface()
        .price_history(ASSET, date("2026-12-01"), date("2026-12-10"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("401"), "{error}");
    assert!(error.contains("request unauthorized"), "{error}");

    let gateway = Stub::answering(502, "<html>bad gateway</html>");
    let error = gateway
        .interface()
        .price_history(ASSET, date("2026-12-01"), date("2026-12-10"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("<html>bad gateway</html>"), "{error}");
}

#[test]
fn bound_assets_skip_the_lookup() {
    let stub = Stub::answering(500, "{}");
    let interface = stub.interface().with_asset("AAPL", ASSET);

    assert_eq!(interface.asset_uuid("AAPL").unwrap(), ASSET);
    assert!(stub.requests().is_empty());
    assert!(interface.asset_uuid("MSFT").is_err());
}

#[test]
fn market_history_looks_up_the_asset_then_fetches_its_window() {
    let stub = Stub::answering(200, r#"{"assets": [{"uuid": "abc"}], "history": {}}"#);

    let frame = stub
        .interface()
        .market_history(&instrument("AAPL"), 1.days(), 10.days())
        .unwrap();

    assert_eq!(frame.height(), 0);
    let urls: Vec<_> = stub.requests().into_iter().map(|(url, _)| url).collect();
    assert_eq!(urls.len(), 2);
    assert!(urls[0].starts_with("/pms/assets?"), "{}", urls[0]);
    assert!(
        urls[1].starts_with("/pms/asset/abc/price-history?"),
        "{}",
        urls[1]
    );
}

#[test]
fn only_daily_bars_are_supported() {
    let stub = Stub::answering(500, "{}");

    let error = stub
        .interface()
        .market_history(&instrument("AAPL"), 1.hours(), 10.days())
        .unwrap_err();

    assert!(error.to_string().contains("only daily bars"), "{error}");
    assert!(stub.requests().is_empty());
}
