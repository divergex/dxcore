use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Broker, BrokerAccount};
use crate::Error;
use crate::interface::{AccountInterface, QuoteArgs, TradingService};
use crate::network::services::{ClassService, Feed, Request, Response, Service, ServiceError};
use crate::serialization::{from_value, to_value};
use crate::trading::OrderId;

fn rejected(error: Error) -> ServiceError {
    ServiceError::BadValue(error.to_string())
}

pub struct BrokerAccountService {
    service: ClassService<BrokerAccount>,
}

impl BrokerAccountService {
    pub fn new(account: BrokerAccount) -> Self {
        let service = TradingService::named("trading", account)
            .service()
            .with_post(
                "cancel_order",
                |account: &mut BrokerAccount, id: OrderId| {
                    account.cancel_order(id).map(|()| true).map_err(rejected)
                },
            )
            .with_get("portfolio", |account: &BrokerAccount, id: String| {
                account.portfolio(&id).map_err(rejected)
            })
            .with_get("listen_async", |account: &BrokerAccount, id: String| {
                account.listen_async(&id).map(|()| true).map_err(rejected)
            })
            .with_get("events", |account: &BrokerAccount, id: String| {
                account.events(&id).map_err(rejected)
            });
        Self { service }
    }

    pub fn service(self) -> ClassService<BrokerAccount> {
        self.service
    }
}

#[derive(Deserialize)]
struct Registration {
    name: String,
    cash: f64,
}

pub struct BrokerService {
    broker: Broker,
    scoped: RwLock<HashMap<String, Arc<ClassService<BrokerAccount>>>>,
}

impl BrokerService {
    pub fn new(broker: Broker) -> Self {
        Self {
            broker,
            scoped: RwLock::new(HashMap::new()),
        }
    }

    fn scoped(&self, token: &str) -> Result<Arc<ClassService<BrokerAccount>>, ServiceError> {
        let cached = self
            .scoped
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(token)
            .cloned();
        if let Some(service) = cached {
            return Ok(service);
        }
        let account = self
            .broker
            .authenticate(token)
            .ok_or_else(|| ServiceError::BadValue("invalid token".into()))?;
        let service = Arc::new(BrokerAccountService::new(account).service());
        let mut scoped = self.scoped.write().unwrap_or_else(PoisonError::into_inner);
        Ok(Arc::clone(
            scoped.entry(token.to_string()).or_insert(service),
        ))
    }

    fn public(&self, request: Request) -> Result<Response, ServiceError> {
        let bad = |error: crate::serialization::Error| ServiceError::BadValue(error.to_string());
        match request {
            Request::Post { attribute, value } if attribute == "register_account" => {
                let Registration { name, cash } = from_value(value).map_err(bad)?;
                let account = self.broker.register_account(name, cash).map_err(rejected)?;
                Ok(Response {
                    value: json!({ "account": account.id(), "token": account.token() }),
                })
            }
            Request::Get { attribute, .. } if attribute == "instruments" => Ok(Response {
                value: to_value(&self.broker.instruments()).map_err(bad)?,
            }),
            Request::Get {
                attribute, args, ..
            } if attribute == "quote" => {
                let args: QuoteArgs = from_value(args.unwrap_or(Value::Null)).map_err(bad)?;
                let quote = self
                    .broker
                    .quote(&args.instrument.symbol, args.levels)
                    .map_err(rejected)?;
                Ok(Response {
                    value: to_value(&quote).map_err(bad)?,
                })
            }
            Request::Get { attribute, .. }
            | Request::Set { attribute, .. }
            | Request::Post { attribute, .. }
            | Request::Delete { attribute } => Err(ServiceError::UnknownAttribute(attribute)),
        }
    }
}

fn attribute_of(request: &Request) -> &str {
    match request {
        Request::Get { attribute, .. }
        | Request::Set { attribute, .. }
        | Request::Post { attribute, .. }
        | Request::Delete { attribute } => attribute,
    }
}

fn retarget(request: Request, attribute: String) -> Request {
    match request {
        Request::Get { args, .. } => Request::Get { attribute, args },
        Request::Set { value, .. } => Request::Set { attribute, value },
        Request::Post { value, .. } => Request::Post { attribute, value },
        Request::Delete { .. } => Request::Delete { attribute },
    }
}

impl Service for BrokerService {
    fn call(&self, request: Request) -> Result<Response, ServiceError> {
        let scoped = attribute_of(&request)
            .strip_prefix("accounts/")
            .map(|path| {
                path.split_once('/')
                    .map(|(token, method)| (token.to_string(), method.to_string()))
            });
        match scoped {
            Some(Some((token, method))) => self.scoped(&token)?.call(retarget(request, method)),
            Some(None) => Err(ServiceError::UnknownAttribute(
                attribute_of(&request).to_string(),
            )),
            None => self.public(request),
        }
    }

    fn name(&self) -> String {
        "broker".into()
    }

    fn endpoints(&self) -> Vec<String> {
        [
            "register_account",
            "instruments",
            "quote",
            "accounts/{token}/{method}",
        ]
        .into_iter()
        .map(|endpoint| format!("/{endpoint}"))
        .collect()
    }

    fn feeds(&self) -> Vec<Feed> {
        self.broker
            .instruments()
            .into_iter()
            .filter_map(|instrument| {
                let feed = self.broker.market(&instrument.symbol).ok()?;
                Some(Feed::new(format!("market.{}", instrument.symbol), feed))
            })
            .collect()
    }
}
