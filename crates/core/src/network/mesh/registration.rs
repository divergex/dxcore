use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::blocking::Client;
use uuid::Uuid;

use crate::interface::internal::{
    http_register, http_unregister, HttpAccessor, InterfaceFactory, MeshInterface,
};
use crate::network::mesh::{Endpoint, Registration};
use crate::network::protocol::Protocol;
use crate::network::services::Service;
use crate::Error;

// Drop unregisters synchronously, so an unreachable mesh must not hang the
// process waiting to exit.
const MESH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub enum Naming {
    #[default]
    Generated,
    Fixed(String),
    With(Arc<dyn Fn(&str) -> String + Send + Sync>),
}

impl Naming {
    pub fn fixed(name: impl Into<String>) -> Self {
        Self::Fixed(name.into())
    }

    pub fn with(f: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
        Self::With(Arc::new(f))
    }

    pub fn resolve(&self, service: &str) -> String {
        match self {
            Self::Generated => format!("{service}/{}", Uuid::new_v4()),
            Self::Fixed(name) => name.clone(),
            Self::With(f) => f(service),
        }
    }
}

impl fmt::Debug for Naming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Generated => f.write_str("Generated"),
            Self::Fixed(name) => f.debug_tuple("Fixed").field(name).finish(),
            Self::With(_) => f.write_str("With(..)"),
        }
    }
}

impl Registration {
    /// The registration a served service announces: its name, url, protocol and
    /// the endpoints it exposes.
    pub fn of(service: &Arc<dyn Service>, url: impl Into<String>, protocol: Protocol) -> Self {
        let endpoints = service
            .endpoints()
            .into_iter()
            .map(|path| {
                let name = path.trim_start_matches('/').to_string();
                (
                    name,
                    Endpoint {
                        protocols: vec![protocol],
                        description: None,
                    },
                )
            })
            .collect();
        Self {
            name: service.name(),
            url: url.into(),
            protocols: vec![protocol],
            endpoints,
        }
    }

    /// Translates a served service into a registration and posts it to a mesh.
    pub fn builder<S>(service: Arc<S>, url: impl Into<String>) -> RegistrationBuilder
    where
        S: Service + 'static,
    {
        RegistrationBuilder::new(service, url)
    }
}

/// Builds a [`Registration`] from a served service and registers it with a mesh.
pub struct RegistrationBuilder {
    service: Arc<dyn Service>,
    url: String,
    mesh: Option<String>,
    naming: Naming,
    protocol: Protocol,
    // Resolved on first use so `build` and `register` agree on a generated name.
    name: OnceLock<String>,
}

impl RegistrationBuilder {
    pub fn new(service: Arc<dyn Service>, url: impl Into<String>) -> Self {
        Self {
            service,
            url: url.into(),
            mesh: None,
            naming: Naming::default(),
            protocol: Protocol::Http,
            name: OnceLock::new(),
        }
    }

    /// The mesh to register with.
    pub fn mesh(mut self, url: impl Into<String>) -> Self {
        self.mesh = Some(url.into());
        self
    }

    pub fn protocol(mut self, protocol: Protocol) -> Self {
        self.protocol = protocol;
        self
    }

    pub fn naming(mut self, naming: Naming) -> Self {
        self.naming = naming;
        self.name = OnceLock::new();
        self
    }

    pub fn name(self, name: impl Into<String>) -> Self {
        self.naming(Naming::fixed(name))
    }

    /// The payload as it will be sent.
    pub fn build(&self) -> Registration {
        let mut registration = Registration::of(&self.service, self.url.clone(), self.protocol);
        let name = self
            .name
            .get_or_init(|| self.naming.resolve(&registration.name));
        registration.name = name.clone();
        registration
    }

    /// Registers with the configured mesh, returning a handle that can remove
    /// the registration again.
    pub fn register(self) -> Result<RegistrationHandle, Error> {
        let mesh_url = self
            .mesh
            .clone()
            .ok_or_else(|| Error::Interface("no mesh url configured".into()))?;
        let client = Client::builder()
            .timeout(MESH_TIMEOUT)
            .build()
            .map_err(|e| Error::Http(e.to_string()))?;
        let interface = InterfaceFactory::new("mesh")
            .accessor(Protocol::Http, HttpAccessor::with_client(client, mesh_url))
            .post("services", Protocol::Http, http_register)
            .delete("unregister", Protocol::Http, http_unregister)
            .build()?;
        let mesh = MeshInterface::new(interface);
        let uuid = mesh.register(&self.build())?;
        Ok(RegistrationHandle {
            uuid,
            registered: true,
            mesh,
        })
    }
}

/// A registration the mesh accepted.
///
/// Dropping the handle removes the registration, so a host that goes away
/// without calling [`unregister`](Self::unregister) leaves no entry behind. Drop
/// reports failures on stderr, since it cannot return them.
pub struct RegistrationHandle {
    uuid: String,
    registered: bool,
    mesh: MeshInterface,
}

impl RegistrationHandle {
    pub fn uuid(&self) -> &str {
        &self.uuid
    }

    /// Removes the registration from the mesh.
    pub fn unregister(mut self) -> Result<(), Error> {
        self.registered = false;
        self.mesh.unregister(&self.uuid)
    }
}

impl Drop for RegistrationHandle {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        // Swallow the error: a mesh that is gone must not abort an unwinding
        // process through a panic in drop.
        if let Err(error) = self.mesh.unregister(&self.uuid) {
            eprintln!("failed to unregister {}: {error}", self.uuid);
        }
    }
}
