#![cfg(feature = "redis")]

use std::collections::HashMap;
use std::thread;
use std::time::Duration;

use dxcore::network::mesh::{MeshBackend, MeshOptions, MeshService, RedisBackend, Registration};
use dxcore::network::Protocol;

fn redis_url() -> Option<String> {
    let url = std::env::var("DXCORE_TEST_REDIS_URL").ok();
    if url.is_none() {
        eprintln!("DXCORE_TEST_REDIS_URL is not set; skipping");
    }
    url
}

fn registration(name: &str) -> Registration {
    Registration {
        name: name.into(),
        url: "http://127.0.0.1:9".into(),
        protocols: vec![Protocol::Http],
        endpoints: HashMap::new(),
        tags: Vec::new(),
        openapi: None,
    }
}

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4())
}

#[test]
fn registrations_outlive_the_mesh_that_made_them() {
    let Some(url) = redis_url() else { return };
    let name = unique("persisted");

    let first = RedisBackend::connect(&url, MeshOptions::default()).unwrap();
    first.insert("persisted-uuid", &registration(&name)).unwrap();
    drop(first);

    let second = RedisBackend::connect(&url, MeshOptions::default()).unwrap();
    let found = second.get("persisted-uuid").unwrap().expect("registration survived");
    assert_eq!(found.name, name);
    assert!(second.list().unwrap().iter().any(|(uuid, _)| uuid == "persisted-uuid"));

    assert!(second.remove("persisted-uuid").unwrap());
    assert!(second.get("persisted-uuid").unwrap().is_none());
    assert!(!second.remove("persisted-uuid").unwrap());
}

#[test]
fn the_ttl_is_the_redis_key_expiry() {
    let Some(url) = redis_url() else { return };
    let backend = RedisBackend::connect(
        &url,
        MeshOptions {
            health_check: false,
            ttl: Some(Duration::from_millis(300)),
        },
    )
    .unwrap();
    let uuid = unique("ttl");
    backend.insert(&uuid, &registration("ttl")).unwrap();

    for _ in 0..4 {
        thread::sleep(Duration::from_millis(120));
        assert!(backend.touch(&uuid).unwrap());
    }
    assert!(backend.get(&uuid).unwrap().is_some(), "renewed past its ttl");

    thread::sleep(Duration::from_millis(450));
    assert!(backend.get(&uuid).unwrap().is_none());
    assert!(!backend.touch(&uuid).unwrap());
}

#[test]
fn two_meshes_share_one_registry() {
    let Some(url) = redis_url() else { return };
    let writer = MeshService::connect(&url, MeshOptions::default()).unwrap();
    let reader = MeshService::connect(&url, MeshOptions::default()).unwrap();

    let uuid = writer
        .register(
            std::sync::Arc::new(dxcore::network::services::FunctionalService::new("shared", ())),
            "http://127.0.0.1:9",
            Protocol::Http,
        )
        .unwrap();
    assert!(reader.registrations().unwrap().contains_key(&uuid));

    let backend = RedisBackend::connect(&url, MeshOptions::default()).unwrap();
    backend.remove(&uuid).unwrap();
}

#[test]
fn connecting_to_an_unreachable_server_fails() {
    assert!(RedisBackend::connect("redis://127.0.0.1:1/0", MeshOptions::default()).is_err());
}
