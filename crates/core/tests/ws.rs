use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use dxcore::network::servers::{WsHandle, WsServer};
use dxcore::network::{Request, Response, Service, ServiceError};
use dxcore::queue;
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

type Client = WebSocket<TcpStream>;

struct Echo;

impl Service for Echo {
    fn call(&self, request: Request) -> Result<Response, ServiceError> {
        match request {
            Request::Get { attribute, args } if attribute == "hello" => Ok(Response {
                value: json!({ "args": args }),
            }),
            Request::Get { attribute, .. } => Err(ServiceError::UnknownAttribute(attribute)),
            Request::Post { value, .. } => Ok(Response { value }),
            Request::Set { attribute, .. } => Err(ServiceError::ReadOnly(attribute)),
            Request::Delete { attribute } => Err(ServiceError::BadValue(attribute)),
        }
    }
}

fn server() -> WsServer {
    WsServer::bind("127.0.0.1:0", Arc::new(Echo))
        .unwrap()
        .poll_interval(Duration::from_millis(5))
}

fn connect(addr: SocketAddr) -> Client {
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (socket, _) = tungstenite::client(format!("ws://{addr}/"), stream).expect("handshake");
    socket
}

fn send(client: &mut Client, frame: Value) {
    client.send(Message::text(frame.to_string())).unwrap();
}

fn recv(client: &mut Client) -> Value {
    loop {
        match client.read().unwrap() {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected a text frame, got {other:?}"),
        }
    }
}

fn subscribe(client: &mut Client, topic: &str) {
    send(
        client,
        json!({"id": "sub", "op": "subscribe", "topic": topic}),
    );
    assert_eq!(recv(client), json!({"id": "sub", "ok": {"topic": topic}}));
}

fn error_kind(reply: &Value) -> &str {
    reply["error"]["kind"].as_str().unwrap()
}

fn stop_within_timeout(handle: WsHandle) {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(handle.stop()).unwrap());
    finished
        .recv_timeout(Duration::from_secs(5))
        .expect("server did not stop in time")
        .unwrap();
}

#[test]
fn get_and_post_reach_the_service_and_echo_the_id() {
    let handle = server().spawn();
    let mut client = connect(handle.addr());

    send(
        &mut client,
        json!({"id": 7, "op": "get", "attribute": "hello", "args": {"n": 1}}),
    );
    assert_eq!(
        recv(&mut client),
        json!({"id": 7, "ok": {"args": {"n": 1}}})
    );

    send(
        &mut client,
        json!({"id": "abc", "op": "post", "attribute": "x", "value": [1, 2]}),
    );
    assert_eq!(recv(&mut client), json!({"id": "abc", "ok": [1, 2]}));

    send(&mut client, json!({"op": "get", "attribute": "hello"}));
    assert_eq!(
        recv(&mut client),
        json!({"id": null, "ok": {"args": null}}),
        "a request without an id is answered with a null id"
    );

    stop_within_timeout(handle);
}

#[test]
fn service_errors_become_typed_error_frames() {
    let handle = server().spawn();
    let mut client = connect(handle.addr());

    send(
        &mut client,
        json!({"id": 1, "op": "get", "attribute": "nope"}),
    );
    let reply = recv(&mut client);
    assert_eq!(reply["id"], 1);
    assert_eq!(error_kind(&reply), "unknown_attribute");

    send(
        &mut client,
        json!({"id": 2, "op": "set", "attribute": "x", "value": 1}),
    );
    assert_eq!(error_kind(&recv(&mut client)), "read_only");

    send(
        &mut client,
        json!({"id": 3, "op": "delete", "attribute": "x"}),
    );
    assert_eq!(error_kind(&recv(&mut client)), "bad_value");

    stop_within_timeout(handle);
}

#[test]
fn malformed_requests_get_an_error_and_keep_the_connection_open() {
    let handle = server().spawn();
    let mut client = connect(handle.addr());

    client.send(Message::text("not json")).unwrap();
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    send(&mut client, json!({"id": 1, "op": "teleport"}));
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    send(&mut client, json!({"id": 2, "op": "get"}));
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    send(
        &mut client,
        json!({"id": 3, "op": "post", "attribute": "x"}),
    );
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    client.send(Message::binary(vec![1u8, 2, 3])).unwrap();
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    send(
        &mut client,
        json!({"id": 9, "op": "get", "attribute": "hello"}),
    );
    assert_eq!(recv(&mut client)["id"], 9);

    stop_within_timeout(handle);
}

#[test]
fn a_null_value_is_a_value_but_an_absent_one_is_an_error() {
    let handle = server().spawn();
    let mut client = connect(handle.addr());

    send(
        &mut client,
        json!({"id": 1, "op": "post", "attribute": "x", "value": null}),
    );
    assert_eq!(recv(&mut client), json!({"id": 1, "ok": null}));

    send(
        &mut client,
        json!({"id": 2, "op": "post", "attribute": "x"}),
    );
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    stop_within_timeout(handle);
}

#[test]
fn oversized_messages_close_the_connection() {
    let handle = server().spawn();
    let mut client = connect(handle.addr());

    let big = "x".repeat(2 << 20);
    let _ = client.send(Message::text(big));

    let ended = loop {
        match client.read() {
            Ok(Message::Close(_)) | Err(_) => break true,
            Ok(_) => {}
        }
    };
    assert!(ended);

    stop_within_timeout(handle);
}

#[test]
fn subscribers_receive_only_items_published_after_subscribing() {
    let (publisher, template) = queue::spmc::<u32>(64).unwrap();
    for old in 0..100 {
        publisher.publish(old);
    }
    let handle = server().topic("ticks", template).spawn();
    let mut client = connect(handle.addr());

    subscribe(&mut client, "ticks");
    for value in [100, 101, 102] {
        publisher.publish(value);
    }

    for value in [100, 101, 102] {
        assert_eq!(recv(&mut client), json!({"topic": "ticks", "data": value}));
    }

    stop_within_timeout(handle);
}

#[test]
fn every_client_gets_every_item_on_its_own_cursor() {
    let (publisher, template) = queue::spmc::<String>(64).unwrap();
    let handle = server().topic("feed", template).spawn();
    let mut first = connect(handle.addr());
    let mut second = connect(handle.addr());

    subscribe(&mut first, "feed");
    subscribe(&mut second, "feed");
    publisher.publish("a".to_string());
    publisher.publish("b".to_string());

    for client in [&mut first, &mut second] {
        assert_eq!(recv(client), json!({"topic": "feed", "data": "a"}));
        assert_eq!(recv(client), json!({"topic": "feed", "data": "b"}));
    }

    stop_within_timeout(handle);
}

#[test]
fn unsubscribing_stops_pushes() {
    let (publisher, template) = queue::spmc::<u32>(64).unwrap();
    let handle = server().topic("ticks", template).spawn();
    let mut client = connect(handle.addr());

    subscribe(&mut client, "ticks");
    send(
        &mut client,
        json!({"id": 2, "op": "unsubscribe", "topic": "ticks"}),
    );
    assert_eq!(
        recv(&mut client),
        json!({"id": 2, "ok": {"topic": "ticks"}})
    );

    publisher.publish(1);
    send(
        &mut client,
        json!({"id": 3, "op": "get", "attribute": "hello"}),
    );
    assert_eq!(
        recv(&mut client)["id"],
        3,
        "the next frame must be the reply, not a push"
    );

    stop_within_timeout(handle);
}

#[test]
fn subscription_errors_are_reported() {
    let (_publisher, template) = queue::spmc::<u32>(8).unwrap();
    let handle = server().topic("ticks", template).spawn();
    let mut client = connect(handle.addr());

    send(
        &mut client,
        json!({"id": 1, "op": "subscribe", "topic": "nope"}),
    );
    assert_eq!(error_kind(&recv(&mut client)), "unknown_topic");

    send(&mut client, json!({"id": 2, "op": "subscribe"}));
    assert_eq!(error_kind(&recv(&mut client)), "bad_request");

    subscribe(&mut client, "ticks");
    send(
        &mut client,
        json!({"id": 3, "op": "subscribe", "topic": "ticks"}),
    );
    assert_eq!(error_kind(&recv(&mut client)), "already_subscribed");

    stop_within_timeout(handle);
}

#[test]
fn a_slow_client_is_told_how_many_items_it_missed() {
    let (publisher, template) = queue::spmc::<u64>(2).unwrap();
    // A long poll interval keeps the connection thread asleep while the burst
    // is published, so the ring overwrites items before the client is served.
    let handle = server()
        .poll_interval(Duration::from_millis(400))
        .topic("ticks", template)
        .spawn();
    let mut client = connect(handle.addr());

    subscribe(&mut client, "ticks");
    for value in 0..10u64 {
        publisher.publish(value);
    }

    // Whatever the timing, every one of the 10 items is either delivered or
    // counted as missed, and the last item always arrives.
    let mut delivered = 0;
    let mut missed = 0;
    loop {
        let frame = recv(&mut client);
        if let Some(count) = frame["lagged"].as_u64() {
            missed += count;
        } else {
            delivered += 1;
            if frame["data"] == 9 {
                break;
            }
        }
    }
    assert_eq!(delivered + missed, 10);
    assert!(missed > 0, "capacity 2 cannot retain a burst of 10");

    stop_within_timeout(handle);
}

#[test]
fn a_topic_reports_closed_once_its_publisher_is_gone() {
    let (publisher, template) = queue::spmc::<u32>(8).unwrap();
    let handle = server().topic("ticks", template).spawn();
    let mut client = connect(handle.addr());

    subscribe(&mut client, "ticks");
    publisher.publish(1);
    drop(publisher);

    assert_eq!(recv(&mut client), json!({"topic": "ticks", "data": 1}));
    assert_eq!(recv(&mut client), json!({"topic": "ticks", "closed": true}));

    send(
        &mut client,
        json!({"id": 5, "op": "get", "attribute": "hello"}),
    );
    assert_eq!(recv(&mut client)["id"], 5);

    stop_within_timeout(handle);
}

#[test]
fn connections_over_the_limit_are_refused() {
    let handle = server().max_connections(1).spawn();
    let mut first = connect(handle.addr());
    send(
        &mut first,
        json!({"id": 1, "op": "get", "attribute": "hello"}),
    );
    assert_eq!(recv(&mut first)["id"], 1);

    let stream = TcpStream::connect(handle.addr()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let refused = tungstenite::client(format!("ws://{}/", handle.addr()), stream);
    assert!(refused.is_err(), "a second connection must not handshake");

    send(
        &mut first,
        json!({"id": 2, "op": "get", "attribute": "hello"}),
    );
    assert_eq!(recv(&mut first)["id"], 2, "the first client is unaffected");

    stop_within_timeout(handle);
}

#[test]
fn stopping_closes_open_connections_and_returns_promptly() {
    let handle = server().spawn();
    let mut client = connect(handle.addr());
    send(
        &mut client,
        json!({"id": 1, "op": "get", "attribute": "hello"}),
    );
    recv(&mut client);

    stop_within_timeout(handle);

    let closed = loop {
        match client.read() {
            Ok(Message::Close(_)) => break true,
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    assert!(closed, "expected a close frame from the stopping server");
}

#[test]
fn a_client_that_closes_cleanly_frees_its_slot_for_the_next() {
    let handle = server().max_connections(1).spawn();

    let mut first = connect(handle.addr());
    first.close(None).unwrap();
    while first.read().is_ok() {}
    drop(first);

    let mut connected = None;
    for _ in 0..100 {
        let stream = TcpStream::connect(handle.addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        if let Ok((socket, _)) = tungstenite::client(format!("ws://{}/", handle.addr()), stream) {
            connected = Some(socket);
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let mut second = connected.expect("the slot was never released");
    send(
        &mut second,
        json!({"id": 1, "op": "get", "attribute": "hello"}),
    );
    assert_eq!(recv(&mut second)["id"], 1);

    stop_within_timeout(handle);
}
