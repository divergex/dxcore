use std::fmt;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use uuid::Uuid;

use crate::interface::internal::MeshInterface;
use crate::network::mesh::{Endpoint, Registration};
use crate::network::protocol::Protocol;
use crate::network::services::openapi;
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
        let url = url.into();
        let specs = service.describe();
        let endpoints = specs
            .iter()
            .map(|spec| {
                (
                    spec.name.clone(),
                    Endpoint {
                        protocols: vec![protocol],
                        description: spec.summary.clone(),
                    },
                )
            })
            .collect();
        Self {
            name: service.name(),
            openapi: Some(openapi::document(&service.name(), Some(&url), &specs)),
            url,
            protocols: vec![protocol],
            endpoints,
            tags: Vec::new(),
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
    tags: Vec<String>,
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
            tags: Vec::new(),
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

    /// Labels for filtering the service in `GET /discover?tag=...`.
    pub fn tags<T: Into<String>>(mut self, tags: impl IntoIterator<Item = T>) -> Self {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    /// The payload as it will be sent.
    pub fn build(&self) -> Registration {
        let mut registration = Registration::of(&self.service, self.url.clone(), self.protocol);
        let name = self
            .name
            .get_or_init(|| self.naming.resolve(&registration.name));
        registration.name = name.clone();
        registration.tags = self.tags.clone();
        registration
    }

    /// Registers with the configured mesh, returning a handle that can remove
    /// the registration again.
    pub fn register(self) -> Result<RegistrationHandle, Error> {
        let mesh_url = self
            .mesh
            .clone()
            .ok_or_else(|| Error::Interface("no mesh url configured".into()))?;
        let mesh = MeshInterface::http(mesh_url, MESH_TIMEOUT)?;
        let registration = self.build();
        let registered = mesh.register(&registration)?;
        let uuid = Arc::new(Mutex::new(registered.uuid));
        // A mesh with a TTL drops registrations that are not renewed.
        let heartbeat = registered
            .ttl
            .map(|ttl| Heartbeat::start(mesh.clone(), registration, Arc::clone(&uuid), ttl));
        Ok(RegistrationHandle {
            uuid,
            registered: true,
            mesh,
            heartbeat,
        })
    }
}

/// Renews a registration on a background thread until dropped, registering
/// again when the mesh no longer knows it (for instance after a restart).
struct Heartbeat {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    fn start(
        mesh: MeshInterface,
        registration: Registration,
        uuid: Arc<Mutex<String>>,
        ttl: Duration,
    ) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let interval = (ttl / 3).max(Duration::from_millis(100));
        let thread = thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(interval) {
                let current = uuid.lock().unwrap_or_else(|p| p.into_inner()).clone();
                match mesh.heartbeat(&current) {
                    Ok(()) => {}
                    Err(Error::Http(message)) if message.starts_with("404") => {
                        match mesh.register(&registration) {
                            Ok(registered) => {
                                eprintln!(
                                    "registration {current} was lost; registered again as {}",
                                    registered.uuid
                                );
                                *uuid.lock().unwrap_or_else(|p| p.into_inner()) = registered.uuid;
                            }
                            Err(error) => eprintln!("registering {current} again failed: {error}"),
                        }
                    }
                    Err(error) => eprintln!("heartbeat for {current} failed: {error}"),
                }
            }
        });
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        // Dropping the sender wakes the thread, which then exits.
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A registration the mesh accepted.
///
/// Dropping the handle removes the registration, so a host that goes away
/// without calling [`unregister`](Self::unregister) leaves no entry behind. Drop
/// reports failures on stderr, since it cannot return them.
///
/// When the mesh expires registrations (a TTL), the handle keeps the
/// registration alive with heartbeats for as long as it exists.
pub struct RegistrationHandle {
    uuid: Arc<Mutex<String>>,
    registered: bool,
    mesh: MeshInterface,
    heartbeat: Option<Heartbeat>,
}

impl RegistrationHandle {
    /// The mesh's id for this registration; changes if the heartbeat had to register again.
    pub fn uuid(&self) -> String {
        self.uuid.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Removes the registration from the mesh.
    pub fn unregister(mut self) -> Result<(), Error> {
        self.registered = false;
        self.heartbeat = None;
        self.mesh.unregister(&self.uuid())
    }
}

impl Drop for RegistrationHandle {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        // Stop renewing first, so no heartbeat races the removal.
        self.heartbeat = None;
        // Swallow the error: a mesh that is gone must not abort an unwinding
        // process through a panic in drop.
        let uuid = self.uuid();
        if let Err(error) = self.mesh.unregister(&uuid) {
            eprintln!("failed to unregister {uuid}: {error}");
        }
    }
}
