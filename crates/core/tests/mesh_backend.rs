use std::sync::Arc;
use std::thread;
use std::time::Duration;

use reqwest::blocking::Client;
use serde_json::{json, Value};

use dxcore::network::mesh::{MeshOptions, MeshService, Registration};
use dxcore::network::servers::{HttpServer, ServerHandle};
use dxcore::network::services::FunctionalService;

struct MarketData {}

fn market_data() -> Arc<FunctionalService<MarketData>> {
    Arc::new(
        FunctionalService::new("market-data", MarketData {})
            .with_get("quotes", |_: &MarketData, symbol: String| Ok(format!("{symbol}:42.5"))),
    )
}

fn spawn_mesh(options: MeshOptions) -> (String, ServerHandle) {
    let server = HttpServer::bind("127.0.0.1:0", Arc::new(MeshService::with_options(options))).unwrap();
    let base = format!("http://{}", server.addr());
    (base, server.spawn())
}

fn with_ttl(millis: u64) -> MeshOptions {
    MeshOptions {
        health_check: false,
        ttl: Some(Duration::from_millis(millis)),
    }
}

fn register(client: &Client, base: &str) -> Value {
    client
        .post(format!("{base}/services"))
        .json(&json!({"name": "svc", "url": "http://127.0.0.1:9", "protocols": ["http"], "endpoints": {}}))
        .send()
        .unwrap()
        .json()
        .unwrap()
}

fn discovered(client: &Client, base: &str) -> usize {
    client
        .get(format!("{base}/discover"))
        .send()
        .unwrap()
        .json::<Vec<Value>>()
        .unwrap()
        .len()
}

fn heartbeat(client: &Client, base: &str, uuid: &str) -> u16 {
    client
        .post(format!("{base}/services/{uuid}/heartbeat"))
        .json(&json!({}))
        .send()
        .unwrap()
        .status()
        .as_u16()
}

#[test]
fn registration_reports_the_ttl_only_when_there_is_one() {
    let client = Client::new();

    let (base, handle) = spawn_mesh(MeshOptions::default());
    let answer = register(&client, &base);
    assert!(answer["uuid"].is_string());
    assert!(answer.get("ttl_seconds").is_none());
    handle.stop().unwrap();

    let (base, handle) = spawn_mesh(MeshOptions {
        health_check: false,
        ttl: Some(Duration::from_secs(30)),
    });
    assert_eq!(register(&client, &base)["ttl_seconds"], json!(30.0));
    handle.stop().unwrap();
}

#[test]
fn heartbeats_keep_a_registration_past_its_ttl() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(with_ttl(400));
    let uuid = register(&client, &base)["uuid"].as_str().unwrap().to_string();

    for _ in 0..6 {
        thread::sleep(Duration::from_millis(150));
        assert_eq!(heartbeat(&client, &base, &uuid), 200);
    }
    assert_eq!(discovered(&client, &base), 1, "outlived its ttl while renewed");

    thread::sleep(Duration::from_millis(600));
    assert_eq!(discovered(&client, &base), 0);
    assert_eq!(heartbeat(&client, &base, &uuid), 404, "expired entry cannot be renewed");
    handle.stop().unwrap();
}

#[test]
fn heartbeat_for_an_unknown_service_is_not_found() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(MeshOptions::default());
    assert_eq!(heartbeat(&client, &base, "no-such-service"), 404);
    handle.stop().unwrap();
}

#[test]
fn a_registration_handle_renews_itself() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(with_ttl(600));

    let registered = Registration::builder(market_data(), "http://127.0.0.1:9001")
        .mesh(base.clone())
        .register()
        .unwrap();
    thread::sleep(Duration::from_millis(1800));
    assert_eq!(discovered(&client, &base), 1, "handle let its registration expire");

    registered.unregister().unwrap();
    assert_eq!(discovered(&client, &base), 0);
    handle.stop().unwrap();
}

#[test]
fn dropping_a_renewing_handle_unregisters() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(with_ttl(600));

    let registered = Registration::builder(market_data(), "http://127.0.0.1:9001")
        .mesh(base.clone())
        .register()
        .unwrap();
    assert_eq!(discovered(&client, &base), 1);
    drop(registered);
    assert_eq!(discovered(&client, &base), 0);
    handle.stop().unwrap();
}

#[test]
fn unsupported_backend_urls_are_rejected() {
    assert!(MeshService::connect("ftp://example", MeshOptions::default()).is_err());
    assert!(MeshService::connect("memory://", MeshOptions::default()).is_ok());
}

fn register_tagged(client: &Client, base: &str, name: &str, tags: Value) {
    let answer = client
        .post(format!("{base}/services"))
        .json(&json!({
            "name": name,
            "url": "http://127.0.0.1:9",
            "protocols": ["http"],
            "tags": tags,
            "endpoints": {"quotes": {"protocols": ["http"], "description": "last price"}},
        }))
        .send()
        .unwrap();
    assert_eq!(answer.status(), 200);
}

fn discover_names(client: &Client, base: &str, query: &str) -> Vec<String> {
    let mut names: Vec<String> = client
        .get(format!("{base}/discover{query}"))
        .send()
        .unwrap()
        .json::<Vec<Value>>()
        .unwrap()
        .iter()
        .map(|service| service["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn discover_lists_tags_and_endpoints_and_filters_by_tag() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(MeshOptions::default());
    register_tagged(&client, &base, "feed", json!(["market-data", "daily"]));
    register_tagged(&client, &base, "live", json!(["market-data"]));
    // A registration without `tags` (older clients) has none.
    register(&client, &base);

    let all: Vec<Value> = client.get(format!("{base}/discover")).send().unwrap().json().unwrap();
    let feed = all.iter().find(|s| s["name"] == "feed").unwrap();
    assert_eq!(feed["tags"], json!(["market-data", "daily"]));
    assert_eq!(feed["endpoints"]["quotes"]["description"], "last price");
    let untagged = all.iter().find(|s| s["name"] == "svc").unwrap();
    assert_eq!(untagged["tags"], json!([]));

    assert_eq!(discover_names(&client, &base, "?tag=market-data"), ["feed", "live"]);
    assert_eq!(discover_names(&client, &base, "?tag=market-data&tag=daily"), ["feed"]);
    assert!(discover_names(&client, &base, "?tag=nope").is_empty());
    handle.stop().unwrap();
}

#[test]
fn discover_decodes_percent_encoded_tags() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(MeshOptions::default());
    register_tagged(&client, &base, "db", json!(["tenant:abc"]));

    assert_eq!(discover_names(&client, &base, "?tag=tenant%3Aabc"), ["db"]);
    assert_eq!(discover_names(&client, &base, "?tag=tenant:abc"), ["db"]);
    handle.stop().unwrap();
}

#[test]
fn a_registration_handle_sends_its_tags() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(MeshOptions::default());

    let registered = Registration::builder(market_data(), "http://127.0.0.1:9001")
        .mesh(base.clone())
        .tags(["feed", "market-data"])
        .register()
        .unwrap();
    assert_eq!(discover_names(&client, &base, "?tag=feed").len(), 1);
    assert!(discover_names(&client, &base, "?tag=other").is_empty());

    registered.unregister().unwrap();
    handle.stop().unwrap();
}

#[test]
fn the_heartbeat_registers_again_when_the_mesh_forgot_the_service() {
    let client = Client::new();
    let (base, handle) = spawn_mesh(with_ttl(600));

    let registered = Registration::builder(market_data(), "http://127.0.0.1:9001")
        .mesh(base.clone())
        .register()
        .unwrap();
    let first = registered.uuid();
    client
        .delete(format!("{base}/services/{first}"))
        .send()
        .unwrap();
    assert_eq!(discovered(&client, &base), 0);

    let mut again = false;
    for _ in 0..30 {
        thread::sleep(Duration::from_millis(100));
        if discovered(&client, &base) == 1 {
            again = true;
            break;
        }
    }
    assert!(again, "the service never came back");
    assert_ne!(registered.uuid(), first);

    registered.unregister().unwrap();
    assert_eq!(discovered(&client, &base), 0);
    handle.stop().unwrap();
}
