use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Error as WsError, Message, WebSocket};

use crate::network::services::{Feed, FeedCursor, FeedEvent, Request, Service, ServiceError};
use crate::queue::Subscriber;

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(1);
const ACCEPT_INTERVAL: Duration = Duration::from_millis(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_GRACE: Duration = Duration::from_secs(1);
const DEFAULT_MAX_CONNECTIONS: usize = 256;
const MAX_MESSAGE_BYTES: usize = 1 << 20;
const PUSH_BATCH: usize = 1024;

struct Context {
    service: Arc<dyn Service>,
    topics: BTreeMap<String, Feed>,
    poll_interval: Duration,
}

pub struct WsServer {
    listener: TcpListener,
    service: Arc<dyn Service>,
    topics: BTreeMap<String, Feed>,
    max_connections: usize,
    poll_interval: Duration,
}

impl WsServer {
    pub fn bind(addr: impl ToSocketAddrs, service: Arc<dyn Service>) -> Result<Self, ServiceError> {
        let listener =
            TcpListener::bind(addr).map_err(|error| ServiceError::Internal(error.to_string()))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let topics = service
            .feeds()
            .into_iter()
            .map(|feed| (feed.name().to_string(), feed))
            .collect();
        Ok(Self {
            listener,
            service,
            topics,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            poll_interval: DEFAULT_POLL_INTERVAL,
        })
    }

    pub fn topic<T>(mut self, name: impl Into<String>, source: Subscriber<T>) -> Self
    where
        T: Serialize + Clone + Send + 'static,
    {
        let feed = Feed::new(name, source);
        self.topics.insert(feed.name().to_string(), feed);
        self
    }

    pub fn max_connections(mut self, max: usize) -> Self {
        self.max_connections = max;
        self
    }

    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(MIN_POLL_INTERVAL);
        self
    }

    pub fn addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("a bound listener has a local address")
    }

    pub fn serve(self) -> Result<(), ServiceError> {
        self.run(Arc::new(AtomicBool::new(false)))
    }

    pub fn spawn(self) -> WsHandle {
        let addr = self.addr();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let stop = Arc::clone(&stop);
            move || self.run(stop)
        });
        WsHandle { stop, thread, addr }
    }

    fn run(self, stop: Arc<AtomicBool>) -> Result<(), ServiceError> {
        let Self {
            listener,
            service,
            topics,
            max_connections,
            poll_interval,
        } = self;
        let context = Arc::new(Context {
            service,
            topics,
            poll_interval,
        });
        let active = Arc::new(AtomicUsize::new(0));
        let mut connections: Vec<JoinHandle<()>> = Vec::new();
        let mut outcome = Ok(());

        while !stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    if active.load(Ordering::Acquire) >= max_connections {
                        continue;
                    }
                    let slot = Slot::take(&active);
                    let spawned = thread::Builder::new().name("ws-connection".into()).spawn({
                        let context = Arc::clone(&context);
                        let stop = Arc::clone(&stop);
                        move || {
                            let _slot = slot;
                            serve_connection(stream, &context, &stop);
                        }
                    });
                    if let Ok(handle) = spawned {
                        connections.push(handle);
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(ACCEPT_INTERVAL);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => {
                    outcome = Err(ServiceError::Internal(error.to_string()));
                    break;
                }
            }
            connections.retain(|handle| !handle.is_finished());
        }

        stop.store(true, Ordering::Release);
        for handle in connections {
            let _ = handle.join();
        }
        outcome
    }
}

struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(active: &Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(active))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct WsHandle {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<(), ServiceError>>,
    addr: SocketAddr,
}

impl WsHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(self) -> Result<(), ServiceError> {
        self.stop.store(true, Ordering::Release);
        self.thread
            .join()
            .map_err(|_| ServiceError::Internal("server thread panicked".into()))?
    }
}

type Socket = WebSocket<TcpStream>;
type Feeds = BTreeMap<String, Box<dyn FeedCursor>>;

fn serve_connection(stream: TcpStream, context: &Context, stop: &AtomicBool) {
    // A stream accepted from a non-blocking listener may inherit that mode.
    if stream.set_nonblocking(false).is_err()
        || stream.set_nodelay(true).is_err()
        || stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(WRITE_TIMEOUT)).is_err()
    {
        return;
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let Ok(mut socket) = tungstenite::accept_with_config(stream, Some(config)) else {
        return;
    };
    if socket
        .get_ref()
        .set_read_timeout(Some(context.poll_interval))
        .is_err()
    {
        return;
    }
    drive(&mut socket, context, stop);
}

fn drive(socket: &mut Socket, context: &Context, stop: &AtomicBool) {
    let mut feeds = Feeds::new();
    let mut timeout = context.poll_interval;
    let mut backlog = false;

    loop {
        if stop.load(Ordering::Acquire) {
            close_gracefully(socket);
            return;
        }

        let wanted = if backlog {
            MIN_POLL_INTERVAL
        } else {
            context.poll_interval
        };
        if wanted != timeout {
            if socket.get_ref().set_read_timeout(Some(wanted)).is_err() {
                return;
            }
            timeout = wanted;
        }

        match socket.read() {
            Ok(Message::Text(text)) => {
                let reply = handle(text.as_str(), context, &mut feeds);
                if socket.send(Message::text(reply.to_string())).is_err() {
                    return;
                }
            }
            Ok(Message::Binary(_)) => {
                let reply = failure(
                    Value::Null,
                    "bad_request",
                    "binary frames are not supported",
                );
                if socket.send(Message::text(reply.to_string())).is_err() {
                    return;
                }
            }
            Ok(Message::Close(_)) => {
                // The close reply is queued; send it, then drop the socket.
                let _ = socket.flush();
                return;
            }
            // Pings are answered by the library on the next read or write.
            Ok(_) => {}
            Err(WsError::Io(error)) if is_timeout(&error) => {}
            Err(_) => return,
        }

        match push(socket, &mut feeds) {
            Ok(more) => backlog = more,
            Err(()) => return,
        }
    }
}

fn push(socket: &mut Socket, feeds: &mut Feeds) -> Result<bool, ()> {
    let mut more = false;
    let mut finished = Vec::new();

    for (name, feed) in feeds.iter_mut() {
        let mut sent = 0;
        while sent < PUSH_BATCH {
            let (frame, done) = match feed.next() {
                FeedEvent::Idle => break,
                FeedEvent::Item(data) => (json!({"topic": name, "data": data}), false),
                FeedEvent::Lagged(missed) => (json!({"topic": name, "lagged": missed}), false),
                FeedEvent::Failed(message) => (
                    json!({"topic": name, "error": {"kind": "serialization", "message": message}}),
                    false,
                ),
                FeedEvent::Closed => (json!({"topic": name, "closed": true}), true),
            };
            socket
                .send(Message::text(frame.to_string()))
                .map_err(|_| ())?;
            sent += 1;
            if done {
                finished.push(name.clone());
                break;
            }
        }
        more |= sent == PUSH_BATCH;
    }

    for name in finished {
        feeds.remove(&name);
    }
    Ok(more)
}

fn close_gracefully(socket: &mut Socket) {
    if socket.close(None).is_err() {
        return;
    }
    let deadline = Instant::now() + CLOSE_GRACE;
    while Instant::now() < deadline {
        match socket.read() {
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => return,
            Err(WsError::Io(error)) if is_timeout(&error) => {}
            Err(_) => return,
            Ok(_) => {}
        }
    }
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    id: Value,
    op: String,
    attribute: Option<String>,
    topic: Option<String>,
    args: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    value: Option<Value>,
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

fn handle(text: &str, context: &Context, feeds: &mut Feeds) -> Value {
    let frame: Frame = match serde_json::from_str(text) {
        Ok(frame) => frame,
        Err(error) => {
            return failure(
                Value::Null,
                "bad_request",
                format!("invalid message: {error}"),
            );
        }
    };
    let id = frame.id.clone();

    match frame.op.as_str() {
        "get" | "set" | "post" | "delete" => call(frame, context),
        "subscribe" => {
            let Some(name) = frame.topic else {
                return failure(id, "bad_request", "topic is required");
            };
            let Some(topic) = context.topics.get(&name) else {
                return failure(id, "unknown_topic", format!("unknown topic: {name}"));
            };
            if feeds.contains_key(&name) {
                return failure(
                    id,
                    "already_subscribed",
                    format!("already subscribed to {name}"),
                );
            }
            feeds.insert(name.clone(), topic.open());
            json!({"id": id, "ok": {"topic": name}})
        }
        "unsubscribe" => {
            let Some(name) = frame.topic else {
                return failure(id, "bad_request", "topic is required");
            };
            feeds.remove(&name);
            json!({"id": id, "ok": {"topic": name}})
        }
        other => failure(id, "bad_request", format!("unknown op: {other}")),
    }
}

fn call(frame: Frame, context: &Context) -> Value {
    let Frame {
        id,
        op,
        attribute,
        args,
        value,
        ..
    } = frame;
    let Some(attribute) = attribute else {
        return failure(id, "bad_request", "attribute is required");
    };

    let request = match op.as_str() {
        "get" => Request::Get { attribute, args },
        "delete" => Request::Delete { attribute },
        _ => {
            let Some(value) = value else {
                return failure(id, "bad_request", "value is required");
            };
            if op == "set" {
                Request::Set { attribute, value }
            } else {
                Request::Post { attribute, value }
            }
        }
    };

    match context.service.call(request) {
        Ok(response) => json!({"id": id, "ok": response.value}),
        Err(error) => failure(id, kind(&error), error.to_string()),
    }
}

fn kind(error: &ServiceError) -> &'static str {
    match error {
        ServiceError::UnknownAttribute(_) => "unknown_attribute",
        ServiceError::ReadOnly(_) => "read_only",
        ServiceError::WriteOnly(_) => "write_only",
        ServiceError::BadValue(_) => "bad_value",
        ServiceError::Internal(_) => "internal",
    }
}

fn failure(id: Value, kind: &str, message: impl Into<String>) -> Value {
    json!({"id": id, "error": {"kind": kind, "message": message.into()}})
}
