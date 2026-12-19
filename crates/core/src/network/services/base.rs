use super::feed::Feed;
use super::spec::{EndpointSpec, Method};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Get {
        attribute: String,
        args: Option<Value>,
    },
    Set {
        attribute: String,
        value: Value,
    },
    Post {
        attribute: String,
        value: Value,
    },
    Delete {
        attribute: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServiceError {
    UnknownAttribute(String),
    ReadOnly(String),
    WriteOnly(String),
    BadValue(String),
    Internal(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceError::UnknownAttribute(name) => write!(f, "unknown attribute: {name}"),
            ServiceError::ReadOnly(name) => write!(f, "attribute is read-only: {name}"),
            ServiceError::WriteOnly(name) => write!(f, "attribute is write-only: {name}"),
            ServiceError::BadValue(msg) => write!(f, "bad value: {msg}"),
            ServiceError::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

impl std::error::Error for ServiceError {}

pub trait Service: Send + Sync {
    fn call(&self, request: Request) -> Result<Response, ServiceError>;

    fn name(&self) -> String {
        "service".into()
    }

    fn endpoints(&self) -> Vec<String> {
        Vec::new()
    }

    /// What each endpoint accepts and returns; it feeds `GET /openapi.json`. The
    /// default lists the names from `endpoints` as GET and POST, without schemas.
    fn describe(&self) -> Vec<EndpointSpec> {
        self.endpoints()
            .iter()
            .map(|name| EndpointSpec::new(name, [Method::Get, Method::Post]))
            .collect()
    }

    fn feeds(&self) -> Vec<Feed> {
        Vec::new()
    }
}

pub(crate) type Getter<T> =
    Arc<dyn Fn(&T, Option<Value>) -> Result<Value, ServiceError> + Send + Sync>;

pub(crate) type Setter<T> = Arc<dyn Fn(&mut T, Value) -> Result<Value, ServiceError> + Send + Sync>;

pub(crate) type Deleter<T> = Arc<dyn Fn(&mut T) -> Result<Value, ServiceError> + Send + Sync>;

pub(crate) struct Entry<T> {
    pub(crate) get: Option<Getter<T>>,
    pub(crate) set: Option<Setter<T>>,
    pub(crate) post: Option<Setter<T>>,
    pub(crate) delete: Option<Deleter<T>>,
}

impl<T> Entry<T> {
    pub(crate) fn empty() -> Self {
        Self {
            get: None,
            set: None,
            post: None,
            delete: None,
        }
    }
}

pub(crate) fn call_entry<T: Send + Sync + 'static>(
    entries: &HashMap<String, Entry<T>>,
    instance: &RwLock<T>,
    request: Request,
) -> Result<Response, ServiceError> {
    match request {
        Request::Get { attribute, args } => {
            // `name?key=value` carries the arguments; services that read the query parse it themselves.
            let name = attribute.split('?').next().unwrap_or_default();
            let entry = entries
                .get(name)
                .ok_or_else(|| ServiceError::UnknownAttribute(attribute.clone()))?;
            let getter = entry
                .get
                .as_ref()
                .ok_or_else(|| ServiceError::ReadOnly(attribute))?;
            let instance = instance
                .read()
                .map_err(|_| ServiceError::Internal("instance lock poisoned".into()))?;
            Ok(Response {
                value: getter(&instance, args)?,
            })
        }
        Request::Set { attribute, value } => {
            let entry = entries
                .get(&attribute)
                .ok_or_else(|| ServiceError::UnknownAttribute(attribute.clone()))?;
            let setter = entry
                .set
                .as_ref()
                .ok_or_else(|| ServiceError::WriteOnly(attribute))?;
            let mut instance = instance
                .write()
                .map_err(|_| ServiceError::Internal("instance lock poisoned".into()))?;
            Ok(Response {
                value: setter(&mut instance, value)?,
            })
        }
        Request::Post { attribute, value } => {
            let entry = entries
                .get(&attribute)
                .ok_or_else(|| ServiceError::UnknownAttribute(attribute.clone()))?;
            let poster = entry
                .post
                .as_ref()
                .ok_or_else(|| ServiceError::WriteOnly(attribute))?;
            let mut instance = instance
                .write()
                .map_err(|_| ServiceError::Internal("instance lock poisoned".into()))?;
            Ok(Response {
                value: poster(&mut instance, value)?,
            })
        }
        Request::Delete { attribute } => {
            let entry = entries
                .get(&attribute)
                .ok_or_else(|| ServiceError::UnknownAttribute(attribute.clone()))?;
            let deleter = entry
                .delete
                .as_ref()
                .ok_or_else(|| ServiceError::WriteOnly(attribute))?;
            let mut instance = instance
                .write()
                .map_err(|_| ServiceError::Internal("instance lock poisoned".into()))?;
            Ok(Response {
                value: deleter(&mut instance)?,
            })
        }
    }
}

pub(crate) fn describe_entries<T>(entries: &HashMap<String, Entry<T>>) -> Vec<EndpointSpec> {
    let mut specs: Vec<EndpointSpec> = entries
        .iter()
        .map(|(name, entry)| {
            let methods = [
                (entry.get.is_some(), Method::Get),
                (entry.set.is_some(), Method::Put),
                (entry.post.is_some(), Method::Post),
                (entry.delete.is_some(), Method::Delete),
            ]
            .into_iter()
            .filter_map(|(present, method)| present.then_some(method));
            EndpointSpec::new(name, methods)
        })
        .collect();
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    specs
}
