use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::network::protocol::Protocol;
use crate::network::services::{EndpointSpec, Method, Request, Response, Service, ServiceError};

mod backend;
mod registration;
#[cfg(feature = "redis")]
mod redis_backend;

pub use backend::{MemoryBackend, MeshBackend, MeshOptions};
#[cfg(feature = "redis")]
pub use redis_backend::RedisBackend;
pub use registration::{Naming, RegistrationBuilder, RegistrationHandle};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Endpoint {
    #[serde(default)]
    pub protocols: Vec<Protocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registration {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub protocols: Vec<Protocol>,
    #[serde(default)]
    pub endpoints: HashMap<String, Endpoint>,
    /// Free-form labels; `GET /discover?tag=a&tag=b` returns only services with all of them.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The service's OpenAPI document, served by the mesh at `GET /services/<uuid>/openapi.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openapi: Option<Value>,
}

/// A service registry. Where the registrations are kept is up to its
/// [`MeshBackend`]; `new` keeps them in memory.
pub struct MeshService {
    backend: Arc<dyn MeshBackend>,
}

impl MeshService {
    /// In-memory, no expiry and no health check.
    pub fn new() -> Self {
        Self::with_options(MeshOptions::default())
    }

    /// In-memory, with the given expiry and health-check behaviour.
    pub fn with_options(options: MeshOptions) -> Self {
        Self::with_backend(MemoryBackend::new(options))
    }

    /// A mesh over any backend. The backend applies its own [`MeshOptions`].
    pub fn with_backend(backend: Arc<dyn MeshBackend>) -> Self {
        Self { backend }
    }

    /// Picks the backend from the URL scheme: `memory://`, or `redis://...`
    /// (needs the `redis` feature).
    pub fn connect(url: &str, options: MeshOptions) -> Result<Self, ServiceError> {
        match url.split_once("://").map(|(scheme, _)| scheme) {
            Some("memory") => Ok(Self::with_options(options)),
            #[cfg(feature = "redis")]
            Some("redis" | "rediss") => Ok(Self::with_backend(RedisBackend::connect(url, options)?)),
            #[cfg(not(feature = "redis"))]
            Some("redis" | "rediss") => Err(ServiceError::BadValue(
                "this build has no redis support (enable the `redis` feature)".into(),
            )),
            _ => Err(ServiceError::BadValue(format!(
                "unsupported mesh backend url: {url}"
            ))),
        }
    }

    pub fn register(
        &self,
        service: Arc<dyn Service>,
        url: &str,
        protocol: Protocol,
    ) -> Result<String, ServiceError> {
        self.insert(Registration::of(&service, url, protocol))
    }

    fn insert(&self, registration: Registration) -> Result<String, ServiceError> {
        let uuid = Uuid::new_v4().to_string();
        self.backend.insert(&uuid, &registration)?;
        Ok(uuid)
    }

    /// All registered services, keyed by uuid.
    pub fn registrations(&self) -> Result<HashMap<String, Registration>, ServiceError> {
        Ok(self.backend.list()?.into_iter().collect())
    }

    fn with_service<T>(
        &self,
        uuid: &str,
        f: impl FnOnce(&Registration) -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        let registration = self
            .backend
            .get(uuid)?
            .ok_or_else(|| ServiceError::UnknownAttribute(format!("service {uuid}")))?;
        f(&registration)
    }

    fn route_get(&self, attribute: &str) -> Result<Response, ServiceError> {
        let (path, query) = attribute.split_once('?').unwrap_or((attribute, ""));
        let protocol = query_protocol(query)?;
        let tags = query_tags(query);
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

        match segments.as_slice() {
            ["health"] => Ok(Response {
                value: json!({ "status": "ok" }),
            }),
            ["discover"] => self.discover(protocol, &tags),
            ["services", uuid, "endpoints"] => self.endpoint_names(uuid, protocol),
            ["services", uuid, "endpoints", name] => self.endpoint_record(uuid, name, protocol),
            ["services", uuid, "openapi.json"] => self.service_openapi(uuid),
            _ => Err(ServiceError::UnknownAttribute(attribute.to_string())),
        }
    }

    fn service_openapi(&self, uuid: &str) -> Result<Response, ServiceError> {
        self.with_service(uuid, |registration| {
            let document = registration
                .openapi
                .clone()
                .ok_or_else(|| ServiceError::UnknownAttribute(format!("openapi of service {uuid}")))?;
            Ok(Response { value: document })
        })
    }

    fn route_post(&self, attribute: &str, value: Value) -> Result<Response, ServiceError> {
        let segments: Vec<&str> = attribute.split('/').filter(|s| !s.is_empty()).collect();
        match segments.as_slice() {
            ["services"] => {
                let registration: Registration = serde_json::from_value(value)
                    .map_err(|e| ServiceError::BadValue(e.to_string()))?;
                let uuid = self.insert(registration)?;
                let mut body = json!({ "uuid": uuid });
                // Tells the caller how often it has to send a heartbeat.
                if let Some(ttl) = self.backend.ttl() {
                    body["ttl_seconds"] = json!(ttl.as_secs_f64());
                }
                Ok(Response { value: body })
            }
            ["services", uuid, "heartbeat"] => {
                if !self.backend.touch(uuid)? {
                    return Err(ServiceError::UnknownAttribute(format!("service {uuid}")));
                }
                Ok(Response {
                    value: json!({ "uuid": uuid }),
                })
            }
            _ => Err(ServiceError::WriteOnly(
                "mesh only accepts POST /services and POST /services/<uuid>/heartbeat".into(),
            )),
        }
    }

    fn route_delete(&self, attribute: &str) -> Result<Response, ServiceError> {
        let uuid = attribute
            .strip_prefix("services/")
            .filter(|uuid| !uuid.is_empty())
            .ok_or_else(|| ServiceError::UnknownAttribute(attribute.to_string()))?;
        if !self.backend.remove(uuid)? {
            return Err(ServiceError::UnknownAttribute(format!("service {uuid}")));
        }
        Ok(Response {
            value: json!({ "uuid": uuid }),
        })
    }

    fn discover(&self, protocol: Option<Protocol>, tags: &[String]) -> Result<Response, ServiceError> {
        let list: Vec<Value> = self
            .backend
            .list()?
            .into_iter()
            .filter(|(_, r)| protocol.map_or(true, |p| r.protocols.contains(&p)))
            .filter(|(_, r)| tags.iter().all(|tag| r.tags.contains(tag)))
            .map(|(uuid, r)| {
                json!({
                    "uuid": uuid,
                    "name": r.name,
                    "url": r.url,
                    "protocols": r.protocols,
                    "tags": r.tags,
                    "endpoints": r.endpoints,
                })
            })
            .collect();
        Ok(Response {
            value: Value::Array(list),
        })
    }

    fn endpoint_names(
        &self,
        uuid: &str,
        protocol: Option<Protocol>,
    ) -> Result<Response, ServiceError> {
        self.with_service(uuid, |registration| {
            let names: Vec<Value> = registration
                .endpoints
                .iter()
                .filter(|(_, e)| protocol.map_or(true, |p| e.protocols.contains(&p)))
                .map(|(name, _)| Value::String(name.clone()))
                .collect();
            Ok(Response {
                value: Value::Array(names),
            })
        })
    }

    fn endpoint_record(
        &self,
        uuid: &str,
        name: &str,
        protocol: Option<Protocol>,
    ) -> Result<Response, ServiceError> {
        self.with_service(uuid, |registration| {
            let endpoint = registration
                .endpoints
                .get(name)
                .ok_or_else(|| ServiceError::UnknownAttribute(format!("endpoint {name}")))?;
            if let Some(p) = protocol {
                if !endpoint.protocols.contains(&p) {
                    return Err(ServiceError::UnknownAttribute(format!(
                        "endpoint {name} on protocol {}",
                        p.as_str()
                    )));
                }
            }
            Ok(Response {
                value: serde_json::to_value(endpoint)
                    .map_err(|e| ServiceError::Internal(e.to_string()))?,
            })
        })
    }
}

impl Default for MeshService {
    fn default() -> Self {
        Self::new()
    }
}

impl Service for MeshService {
    fn call(&self, request: Request) -> Result<Response, ServiceError> {
        match request {
            Request::Get { attribute, args: _ } => self.route_get(&attribute),
            Request::Post { attribute, value } => self.route_post(&attribute, value),
            Request::Delete { attribute } => self.route_delete(&attribute),
            Request::Set { .. } => Err(ServiceError::WriteOnly(
                "mesh accepts POST /services, POST /services/<uuid>/heartbeat and DELETE /services/<uuid>"
                    .into(),
            )),
        }
    }

    fn name(&self) -> String {
        "mesh".into()
    }

    fn describe(&self) -> Vec<EndpointSpec> {
        let strings = json!({ "type": "array", "items": { "type": "string" } });
        let registration = json!({
            "type": "object",
            "required": ["name", "url"],
            "properties": {
                "name": { "type": "string" },
                "url": { "type": "string" },
                "protocols": strings,
                "tags": strings,
                "endpoints": { "type": "object" },
                "openapi": { "type": "object" },
            },
        });
        let registered = json!({
            "type": "object",
            "required": ["uuid"],
            "properties": { "uuid": { "type": "string" }, "ttl_seconds": { "type": "number" } },
        });
        let discover = json!({
            "type": "object",
            "properties": { "protocol": { "type": "string" }, "tag": strings },
        });
        vec![
            EndpointSpec::new("health", [Method::Get]).summary("Liveness"),
            EndpointSpec::new("discover", [Method::Get])
                .summary("The registered services; tag filters need all tags")
                .request(discover),
            EndpointSpec::new("services", [Method::Post])
                .summary("Register a service")
                .request(registration)
                .response(registered),
            EndpointSpec::new("services/<uuid>", [Method::Delete]).summary("Remove a registration"),
            EndpointSpec::new("services/<uuid>/heartbeat", [Method::Post])
                .summary("Renew a registration"),
            EndpointSpec::new("services/<uuid>/endpoints", [Method::Get])
                .summary("Endpoint names of a service"),
            EndpointSpec::new("services/<uuid>/endpoints/<name>", [Method::Get])
                .summary("One endpoint of a service"),
            EndpointSpec::new("services/<uuid>/openapi.json", [Method::Get])
                .summary("The service's OpenAPI document"),
        ]
    }
}

fn query_protocol(query: &str) -> Result<Option<Protocol>, ServiceError> {
    let mut protocol = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == "protocol" {
            protocol = Some(
                Protocol::parse(&value)
                    .ok_or_else(|| ServiceError::BadValue(format!("unknown protocol: {value}")))?,
            );
        }
    }
    Ok(protocol)
}

fn query_tags(query: &str) -> Vec<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .filter(|(key, value)| key == "tag" && !value.is_empty())
        .map(|(_, value)| value.into_owned())
        .collect()
}
