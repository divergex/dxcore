use std::sync::Arc;

use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use dxcore::network::mesh::{MeshService, Registration};
use dxcore::network::servers::{HttpServer, ServerHandle};
use dxcore::network::services::{FunctionalService, Service};
use dxcore::network::Protocol;

struct Feed {}

#[derive(Deserialize)]
struct Quote {
    symbol: String,
    days: Option<u32>,
}

fn feed() -> Arc<dyn Service> {
    Arc::new(
        FunctionalService::new("feed", Feed {})
            .with_get("quotes", |_: &Feed, quote: Quote| {
                Ok(format!("{}:{}", quote.symbol, quote.days.unwrap_or(1)))
            })
            .with_post("orders", |_: &mut Feed, order: Value| Ok(order))
            .with_set("limit", |_: &mut Feed, limit: u32| Ok(limit))
            .with_delete("orders", |_: &mut Feed| Ok(true)),
    )
}

fn serve(service: Arc<dyn Service>) -> (String, ServerHandle) {
    let server = HttpServer::bind("127.0.0.1:0", service).unwrap();
    let base = format!("http://{}", server.addr());
    (base, server.spawn())
}

#[test]
fn a_service_serves_its_own_openapi_document() {
    let (base, handle) = serve(feed());

    let response = Client::new().get(format!("{base}/openapi.json")).send().unwrap();
    assert_eq!(response.status(), 200);
    let doc: Value = response.json().unwrap();

    assert_eq!(doc["openapi"], "3.1.0");
    assert_eq!(doc["info"]["title"], "feed");
    assert_eq!(doc["servers"][0]["url"], base);
    assert!(doc["paths"]["/quotes"]["get"].is_object());
    assert!(doc["paths"]["/quotes"].get("post").is_none(), "only registered methods are listed");
    assert!(doc["paths"]["/orders"]["post"]["requestBody"].is_object());
    assert!(doc["paths"]["/orders"]["delete"].is_object());
    assert!(doc["paths"]["/limit"]["put"].is_object());
    handle.stop().unwrap();
}

#[test]
fn docs_page_points_at_the_document() {
    let (base, handle) = serve(feed());

    let response = Client::new().get(format!("{base}/docs")).send().unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    assert!(response.text().unwrap().contains("openapi.json"));
    handle.stop().unwrap();
}

#[test]
fn get_arguments_can_come_from_the_query_string() {
    let (base, handle) = serve(feed());
    let client = Client::new();

    let from_query = client
        .get(format!("{base}/quotes?symbol=AAPL&days=5"))
        .send()
        .unwrap();
    assert_eq!(from_query.status(), 200);
    assert_eq!(from_query.json::<Value>().unwrap(), json!("AAPL:5"));

    let from_body = client
        .get(format!("{base}/quotes?symbol=IGNORED"))
        .json(&json!({"symbol": "MSFT"}))
        .send()
        .unwrap();
    assert_eq!(from_body.json::<Value>().unwrap(), json!("MSFT:1"), "a body wins over the query");

    let missing = client.get(format!("{base}/quotes")).send().unwrap();
    assert_eq!(missing.status(), 400);
    handle.stop().unwrap();
}

#[test]
fn the_mesh_keeps_a_registered_services_document() {
    let (mesh, handle) = serve(Arc::new(MeshService::new()));
    let client = Client::new();

    let registration = Registration::of(&feed(), "http://127.0.0.1:9001", Protocol::Http);
    let uuid = client
        .post(format!("{mesh}/services"))
        .json(&registration)
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap()["uuid"]
        .as_str()
        .unwrap()
        .to_string();

    let doc: Value = client
        .get(format!("{mesh}/services/{uuid}/openapi.json"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(doc["info"]["title"], "feed");
    assert_eq!(doc["servers"][0]["url"], "http://127.0.0.1:9001");
    assert!(doc["paths"]["/quotes"]["get"].is_object());

    let discovered: Vec<Value> = client.get(format!("{mesh}/discover")).send().unwrap().json().unwrap();
    assert!(discovered[0].get("openapi").is_none(), "discover stays a summary");
    handle.stop().unwrap();
}

#[test]
fn a_registration_without_a_document_has_none_to_serve() {
    let (mesh, handle) = serve(Arc::new(MeshService::new()));
    let client = Client::new();

    let uuid = client
        .post(format!("{mesh}/services"))
        .json(&json!({"name": "old", "url": "http://127.0.0.1:9", "protocols": ["http"]}))
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap()["uuid"]
        .as_str()
        .unwrap()
        .to_string();

    let response = client.get(format!("{mesh}/services/{uuid}/openapi.json")).send().unwrap();
    assert_eq!(response.status(), 404);
    handle.stop().unwrap();
}

#[test]
fn the_mesh_documents_itself() {
    let (mesh, handle) = serve(Arc::new(MeshService::new()));

    let doc: Value = Client::new().get(format!("{mesh}/openapi.json")).send().unwrap().json().unwrap();

    assert_eq!(doc["info"]["title"], "mesh");
    assert!(doc["paths"]["/services"]["post"]["requestBody"].is_object());
    assert!(doc["paths"]["/services/{uuid}"]["delete"].is_object());
    assert!(doc["paths"]["/services/{uuid}/heartbeat"]["post"].is_object());
    let parameters = doc["paths"]["/discover"]["get"]["parameters"].as_array().unwrap();
    assert!(parameters.iter().any(|p| p["name"] == "tag"));
    handle.stop().unwrap();
}
