
use std::net::ToSocketAddrs;
use std::sync::Arc;

use tiny_http::{Header, Method, Response, Server, StatusCode};

use crate::network::services::{
    openapi, EndpointSpec, Method as SpecMethod, Request, Response as ServiceResponse, Service, ServiceError,
};

pub struct HttpServer {
    server: Arc<Server>,
    service: Arc<dyn Service>,
}

impl HttpServer {
    /// Bind a server to `addr` serving `service`.
    pub fn bind(
        addr: impl ToSocketAddrs,
        service: Arc<dyn Service>,
    ) -> Result<Self, ServiceError> {
        let server = Server::http(addr).map_err(|e| ServiceError::Internal(e.to_string()))?;
        Ok(Self {
            server: Arc::new(server),
            service,
        })
    }

    pub fn addr(&self) -> std::net::SocketAddr {
        self.server
            .server_addr()
            .to_ip()
            .expect("http server always binds an IP socket")
    }

    /// Serve incoming requests on the current thread until
    /// [`ServerHandle::stop`] unblocks the listener.
    pub fn serve(self) -> Result<(), ServiceError> {
        for mut request in self.server.incoming_requests() {
            let response = dispatch(self.service.as_ref(), &mut request);
            request
                .respond(response)
                .map_err(|e| ServiceError::Internal(e.to_string()))?;
        }
        Ok(())
    }

    /// Serve on a background thread. The returned handle can stop the server.
    pub fn spawn(self) -> ServerHandle {
        let server = Arc::clone(&self.server);
        let service = Arc::clone(&self.service);
        let handle = std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let response = dispatch(service.as_ref(), &mut request);
                request
                    .respond(response)
                    .map_err(|e| ServiceError::Internal(e.to_string()))?;
            }
            Ok(())
        });
        ServerHandle {
            handle,
            server: self.server,
        }
    }
}

pub struct ServerHandle {
    handle: std::thread::JoinHandle<Result<(), ServiceError>>,
    server: Arc<Server>,
}

impl ServerHandle {
    pub fn stop(self) -> Result<(), ServiceError> {
        self.server.unblock();
        self.handle
            .join()
            .map_err(|_| ServiceError::Internal("server thread panicked".into()))?
    }

    pub fn addr(&self) -> std::net::SocketAddr {
        self.server
            .server_addr()
            .to_ip()
            .expect("http server always binds an IP socket")
    }
}

fn dispatch(
    service: &dyn Service,
    request: &mut tiny_http::Request,
) -> Response<std::io::Cursor<Vec<u8>>> {
    let attribute = request.url().trim_start_matches('/').to_string();
    let (path, query) = match attribute.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (attribute.clone(), String::new()),
    };

    if matches!(request.method(), Method::Get) {
        match path.as_str() {
            "openapi.json" => {
                let server = server_url(request);
                let mut endpoints = service.describe();
                if !endpoints.iter().any(|spec| spec.name == "health") {
                    endpoints.push(EndpointSpec::new("health", [SpecMethod::Get]).summary("Liveness"));
                }
                return json_response(openapi::document(&service.name(), server.as_deref(), &endpoints));
            }
            "docs" => return docs_page(),
            _ => {}
        }
    }

    let liveness = matches!(request.method(), Method::Get) && path == "health";
    let service_request = match request.method() {
        Method::Get => match parse_optional_json_body(request) {
            Ok(args) => Request::Get {
                attribute,
                args: args.or_else(|| query_args(&query)),
            },
            Err(response) => return response,
        },
        Method::Put => match parse_json_body(request) {
            Ok(value) => Request::Set { attribute, value },
            Err(response) => return response,
        },
        Method::Post => match parse_json_body(request) {
            Ok(value) => Request::Post { attribute, value },
            Err(response) => return response,
        },
        Method::Delete => Request::Delete { attribute },
        _ => return json_error(StatusCode(405), "method not allowed".into()),
    };

    match service.call(service_request) {
        Ok(ServiceResponse { value }) => json_response(value),
        Err(ServiceError::UnknownAttribute(_)) if liveness => json_response(serde_json::json!({ "status": "ok" })),
        Err(err) => json_error(status_for(&err), err.to_string()),
    }
}

/// `Host` of the request as a URL, so the OpenAPI document points back at this server.
fn server_url(request: &tiny_http::Request) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Host"))
        .map(|header| format!("http://{}", header.value))
}

/// A GET's arguments from its query string: numbers and booleans are parsed, anything
/// else stays a string, and a repeated key becomes an array.
fn query_args(query: &str) -> Option<serde_json::Value> {
    let mut arguments = serde_json::Map::new();
    for (key, raw) in url::form_urlencoded::parse(query.as_bytes()) {
        let value = match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(parsed @ (serde_json::Value::Number(_) | serde_json::Value::Bool(_))) => parsed,
            _ => serde_json::Value::String(raw.into_owned()),
        };
        match arguments.remove(key.as_ref()) {
            None => {
                arguments.insert(key.into_owned(), value);
            }
            Some(serde_json::Value::Array(mut values)) => {
                values.push(value);
                arguments.insert(key.into_owned(), serde_json::Value::Array(values));
            }
            Some(first) => {
                arguments.insert(key.into_owned(), serde_json::Value::Array(vec![first, value]));
            }
        }
    }
    (!arguments.is_empty()).then_some(serde_json::Value::Object(arguments))
}

/// Swagger UI for `/openapi.json`. The page loads its assets from a CDN, so the browser needs internet access.
const DOCS_PAGE: &str = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>API docs</title>
<link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5/swagger-ui.css">
</head>
<body>
<div id="ui"></div>
<script src="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5/swagger-ui-bundle.js"></script>
<script>SwaggerUIBundle({ url: "openapi.json", dom_id: "#ui" });</script>
</body>
</html>
"##;

fn docs_page() -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(DOCS_PAGE)
        .with_status_code(StatusCode(200))
        .with_header(Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap())
}

/// Parse the request body as JSON, or `None` when the client sent no body.
fn parse_optional_json_body(
    request: &mut tiny_http::Request,
) -> Result<Option<serde_json::Value>, Response<std::io::Cursor<Vec<u8>>>> {
    let mut body = Vec::new();
    request
        .as_reader()
        .read_to_end(&mut body)
        .map_err(|e| json_error(StatusCode(400), e.to_string()))?;
    if body.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| json_error(StatusCode(400), format!("invalid JSON body: {e}")))
}

fn parse_json_body(
    request: &mut tiny_http::Request,
) -> Result<serde_json::Value, Response<std::io::Cursor<Vec<u8>>>> {
    let mut body = Vec::new();
    request
        .as_reader()
        .read_to_end(&mut body)
        .map_err(|e| json_error(StatusCode(400), e.to_string()))?;
    serde_json::from_slice(&body)
        .map_err(|e| json_error(StatusCode(400), format!("invalid JSON body: {e}")))
}

fn status_for(err: &ServiceError) -> StatusCode {
    match err {
        ServiceError::UnknownAttribute(_) => StatusCode(404),
        ServiceError::ReadOnly(_) | ServiceError::WriteOnly(_) => StatusCode(405),
        ServiceError::BadValue(_) => StatusCode(400),
        ServiceError::Internal(_) => StatusCode(500),
    }
}

fn json_response(data: serde_json::Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(data.to_string())
        .with_status_code(StatusCode(200))
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}

fn json_error(status: StatusCode, message: String) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(serde_json::json!({ "error": message }).to_string())
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}
