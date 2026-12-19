use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::Client;
use serde::Deserialize;

use super::{
    HttpAccessor, Interface, InterfaceFactory, http_discover, http_heartbeat, http_register,
    http_unregister,
};
use crate::Error;
use crate::network::Protocol;
use crate::network::mesh::Registration;

/// The local side of a served mesh: registering services, keeping them alive
/// and removing them again, over whatever protocol the [`Interface`] speaks.
#[derive(Clone)]
pub struct MeshInterface {
    interface: Arc<Interface>,
}

impl MeshInterface {
    /// A client for the mesh served over HTTP at `url`; each request gives up after `timeout`.
    pub fn http(url: impl Into<String>, timeout: Duration) -> Result<Self, Error> {
        let client = Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| Error::Http(e.to_string()))?;
        let interface = InterfaceFactory::new("mesh")
            .accessor(Protocol::Http, HttpAccessor::with_client(client, url))
            .post("services", Protocol::Http, http_register)
            .post("heartbeat", Protocol::Http, http_heartbeat)
            .delete("unregister", Protocol::Http, http_unregister)
            .get("discover", Protocol::Http, http_discover)
            .build()?;
        Ok(Self::new(interface))
    }

    /// The registered services that carry every one of `tags` (all of them when empty).
    pub fn discover(&self, tags: &[String]) -> Result<Vec<Registration>, Error> {
        let args = serde_json::to_value(tags).map_err(|e| Error::Interface(e.to_string()))?;
        let value = self.interface.call("discover", args)?;
        serde_json::from_value(value).map_err(|e| Error::Interface(e.to_string()))
    }

    /// The service registered under exactly `name`.
    pub fn find(&self, name: &str) -> Result<Registration, Error> {
        let mut services = self.discover(&[])?;
        match services.iter().position(|service| service.name == name) {
            Some(index) => Ok(services.swap_remove(index)),
            None => {
                let mut known: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
                known.sort_unstable();
                Err(Error::Interface(format!(
                    "no service named {name:?} on the mesh (it knows: {})",
                    known.join(", ")
                )))
            }
        }
    }
}

/// What the mesh answered to a registration.
#[derive(Debug, Clone, PartialEq)]
pub struct Registered {
    pub uuid: String,
    /// Set when the mesh expires registrations: the registration has to be
    /// renewed with [`MeshInterface::heartbeat`] well within this time.
    pub ttl: Option<Duration>,
}

impl MeshInterface {
    pub fn new(interface: Interface) -> Self {
        Self::from_shared(Arc::new(interface))
    }

    pub fn from_shared(interface: Arc<Interface>) -> Self {
        Self { interface }
    }

    pub fn register(&self, registration: &Registration) -> Result<Registered, Error> {
        let args =
            serde_json::to_value(registration).map_err(|e| Error::Interface(e.to_string()))?;
        let value = self.interface.call("services", args)?;
        let answer: Answer =
            serde_json::from_value(value).map_err(|e| Error::Interface(e.to_string()))?;
        Ok(Registered {
            uuid: answer.uuid,
            ttl: answer.ttl_seconds.map(Duration::from_secs_f64),
        })
    }

    /// Renews a registration. Fails once the mesh no longer knows it.
    pub fn heartbeat(&self, uuid: &str) -> Result<(), Error> {
        let args = serde_json::to_value(uuid).map_err(|e| Error::Interface(e.to_string()))?;
        self.interface.call("heartbeat", args)?;
        Ok(())
    }

    pub fn unregister(&self, uuid: &str) -> Result<(), Error> {
        let args = serde_json::to_value(uuid).map_err(|e| Error::Interface(e.to_string()))?;
        self.interface.call("unregister", args)?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct Answer {
    uuid: String,
    #[serde(default)]
    ttl_seconds: Option<f64>,
}
