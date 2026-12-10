use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tungstenite::{Error as WsError, Message, WebSocket};

use super::trading::HistoryArgs;
use crate::Error;
use crate::interface::QuoteArgs;
use crate::trading::Order;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_PORT: u16 = 80;

pub struct WsAccessor {
    url: String,
    authority: String,
    prefix: String,
    timeout: Duration,
    connection: Mutex<Connection>,
}

struct Connection {
    socket: Option<WebSocket<TcpStream>>,
    next_id: u64,
}

impl WsAccessor {
    pub fn new(url: impl Into<String>) -> Result<Self, Error> {
        Self::with_timeout(url, DEFAULT_TIMEOUT)
    }

    pub fn with_timeout(url: impl Into<String>, timeout: Duration) -> Result<Self, Error> {
        let url = url.into().trim_end_matches('/').to_string();
        let rest = url
            .strip_prefix("ws://")
            .ok_or_else(|| Error::Interface(format!("{url} is not a ws:// url")))?;
        let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if authority.is_empty() {
            return Err(Error::Interface(format!("{url} has no host")));
        }
        let has_port = authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
        let authority = if has_port {
            authority.to_string()
        } else {
            format!("{authority}:{DEFAULT_PORT}")
        };

        let accessor = Self {
            prefix: prefix.to_string(),
            authority,
            timeout,
            connection: Mutex::new(Connection {
                socket: None,
                next_id: 0,
            }),
            url,
        };
        accessor.lock().ensure(&accessor.authority, timeout)?;
        Ok(accessor)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn get<T, R>(&self, method: &str, args: &T) -> Result<R, Error>
    where
        T: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        self.request("get", method, Some(to_json(args)?))
    }

    pub fn set<T, R>(&self, method: &str, args: &T) -> Result<R, Error>
    where
        T: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        self.request("set", method, Some(to_json(args)?))
    }

    pub fn post<T, R>(&self, method: &str, args: &T) -> Result<R, Error>
    where
        T: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        self.request("post", method, Some(to_json(args)?))
    }

    pub fn delete<R>(&self, method: &str) -> Result<R, Error>
    where
        R: DeserializeOwned,
    {
        self.request("delete", method, None)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn request<R: DeserializeOwned>(
        &self,
        op: &str,
        method: &str,
        payload: Option<Value>,
    ) -> Result<R, Error> {
        let mut connection = self.lock();
        connection.next_id += 1;
        let id = connection.next_id;

        let method = method.trim_start_matches('/');
        let attribute = if self.prefix.is_empty() {
            method.to_string()
        } else {
            format!("{}/{method}", self.prefix)
        };
        let mut frame = json!({"id": id, "op": op, "attribute": attribute});
        if let Some(payload) = payload {
            frame[if op == "get" { "args" } else { "value" }] = payload;
        }

        let mut reply = connection.exchange(&self.authority, self.timeout, id, &frame)?;
        if let Some(error) = reply.get("error") {
            return Err(Error::Interface(format!(
                "{}: {}",
                error["kind"].as_str().unwrap_or("error"),
                error["message"].as_str().unwrap_or_default()
            )));
        }
        let ok = reply.get_mut("ok").map(Value::take).unwrap_or(Value::Null);
        serde_json::from_value(ok).map_err(|e| Error::Interface(format!("{method}: {e}")))
    }
}

impl Connection {
    fn ensure(
        &mut self,
        authority: &str,
        timeout: Duration,
    ) -> Result<&mut WebSocket<TcpStream>, Error> {
        if self.socket.is_none() {
            self.socket = Some(open(authority, timeout)?);
        }
        Ok(self.socket.as_mut().expect("connected above"))
    }

    fn exchange(
        &mut self,
        authority: &str,
        timeout: Duration,
        id: u64,
        frame: &Value,
    ) -> Result<Value, Error> {
        let socket = self.ensure(authority, timeout)?;
        let reply = round_trip(socket, id, frame);
        // After a transport failure the stream's state is unknown, so the next call reconnects.
        if reply.is_err() {
            self.socket = None;
        }
        reply
    }
}

fn open(authority: &str, timeout: Duration) -> Result<WebSocket<TcpStream>, Error> {
    let address = authority
        .to_socket_addrs()
        .map_err(|e| Error::Connection(format!("{authority}: {e}")))?
        .next()
        .ok_or_else(|| Error::Connection(format!("{authority} did not resolve")))?;
    let stream = TcpStream::connect_timeout(&address, timeout)
        .map_err(|e| Error::Connection(format!("{authority}: {e}")))?;
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .and_then(|()| stream.set_nodelay(true))
        .map_err(|e| Error::Connection(format!("{authority}: {e}")))?;
    let (socket, _) = tungstenite::client(format!("ws://{authority}/"), stream)
        .map_err(|e| Error::Connection(format!("handshake with {authority} failed: {e}")))?;
    Ok(socket)
}

fn round_trip(socket: &mut WebSocket<TcpStream>, id: u64, frame: &Value) -> Result<Value, Error> {
    socket
        .send(Message::text(frame.to_string()))
        .map_err(transport)?;
    loop {
        match socket.read().map_err(transport)? {
            Message::Text(text) => {
                let reply: Value = serde_json::from_str(text.as_str())
                    .map_err(|e| Error::Interface(format!("malformed reply: {e}")))?;
                if reply.get("topic").is_some() {
                    continue;
                }
                if reply["id"] == id {
                    return Ok(reply);
                }
                return Err(Error::Interface(format!(
                    "reply to request {} while waiting for {id}",
                    reply["id"]
                )));
            }
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => {
                return Err(Error::Connection("the server closed the connection".into()));
            }
            _ => return Err(Error::Interface("unexpected frame from the server".into())),
        }
    }
}

fn transport(error: WsError) -> Error {
    match error {
        WsError::Io(io)
            if matches!(
                io.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Error::Connection("timed out waiting for the server".into())
        }
        other => Error::Connection(other.to_string()),
    }
}

fn to_json<T: Serialize + ?Sized>(value: &T) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|e| Error::Interface(e.to_string()))
}

pub fn ws_market_history(accessor: &WsAccessor, args: HistoryArgs) -> Result<Value, Error> {
    accessor.get("market_history", &args)
}

pub fn ws_portfolio(accessor: &WsAccessor, account_id: String) -> Result<Value, Error> {
    accessor.get("portfolio", &account_id)
}

pub fn ws_listen_async(accessor: &WsAccessor, account_id: String) -> Result<Value, Error> {
    accessor.get("listen_async", &account_id)
}

pub fn ws_events(accessor: &WsAccessor, account_id: String) -> Result<Value, Error> {
    accessor.get("events", &account_id)
}

pub fn ws_quote(accessor: &WsAccessor, args: QuoteArgs) -> Result<Value, Error> {
    accessor.get("quote", &args)
}

pub fn ws_submit_order(accessor: &WsAccessor, order: Order) -> Result<Value, Error> {
    accessor.post("submit_order", &order)
}

pub fn ws_orders(accessor: &WsAccessor, _: ()) -> Result<Value, Error> {
    accessor.get("orders", &())
}

pub fn ws_executions(accessor: &WsAccessor, _: ()) -> Result<Value, Error> {
    accessor.get("executions", &())
}

pub fn ws_now(accessor: &WsAccessor, _: ()) -> Result<Value, Error> {
    accessor.get("now", &())
}

pub fn ws_step(accessor: &WsAccessor, _: ()) -> Result<Value, Error> {
    accessor.set("step", &())
}
