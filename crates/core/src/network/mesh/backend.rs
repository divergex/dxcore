use std::collections::HashMap;
use std::sync::{Arc, RwLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;

use crate::network::mesh::Registration;
use crate::network::protocol::Protocol;
use crate::network::services::ServiceError;

const DEFAULT_SWEEP_INTERVAL: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// A service is dropped after this many failed health probes in a row.
const UNHEALTHY_AFTER: u32 = 3;

/// How a mesh keeps its registry clean. Both are off by default, so a
/// registration stays until it is removed or the backend is cleared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MeshOptions {
    /// Probe each service's `health` endpoint in the background and drop the
    /// ones that stop answering. A passing probe also renews the service's TTL.
    pub health_check: bool,
    /// Drop a registration that has not been renewed (by a heartbeat, a passing
    /// health probe or a new registration) within this long. `None` never expires.
    pub ttl: Option<Duration>,
}

/// Where a mesh keeps its registrations.
///
/// A backend owns expiry: it applies `MeshOptions::ttl` and, when
/// `MeshOptions::health_check` is set, runs the health sweep. Expired entries must
/// not be returned by `get` or `list`.
pub trait MeshBackend: Send + Sync {
    fn insert(&self, uuid: &str, registration: &Registration) -> Result<(), ServiceError>;

    /// Whether an entry was removed.
    fn remove(&self, uuid: &str) -> Result<bool, ServiceError>;

    fn get(&self, uuid: &str) -> Result<Option<Registration>, ServiceError>;

    fn list(&self) -> Result<Vec<(String, Registration)>, ServiceError>;

    /// Renews the entry's TTL. `false` when it does not exist (any more).
    fn touch(&self, uuid: &str) -> Result<bool, ServiceError>;

    fn ttl(&self) -> Option<Duration>;
}

pub(crate) fn internal(message: impl ToString) -> ServiceError {
    ServiceError::Internal(message.to_string())
}

struct Entry {
    registration: Registration,
    expires_at: Option<Instant>,
}

impl Entry {
    fn live(&self, now: Instant) -> bool {
        self.expires_at.is_none_or(|at| at > now)
    }
}

/// The default backend: registrations live in this process and are lost with it.
pub struct MemoryBackend {
    entries: RwLock<HashMap<String, Entry>>,
    ttl: Option<Duration>,
}

impl MemoryBackend {
    pub fn new(options: MeshOptions) -> Arc<Self> {
        let backend = Arc::new(Self {
            entries: RwLock::new(HashMap::new()),
            ttl: options.ttl,
        });
        if options.health_check {
            spawn_health_sweeper(&backend);
        }
        backend
    }

    fn deadline(&self) -> Option<Instant> {
        self.ttl.map(|ttl| Instant::now() + ttl)
    }
}

impl MeshBackend for MemoryBackend {
    fn insert(&self, uuid: &str, registration: &Registration) -> Result<(), ServiceError> {
        let mut entries = self.entries.write().map_err(|_| internal("mesh lock poisoned"))?;
        let now = Instant::now();
        // Expired entries are only skipped on read; sweep them here so they cannot pile up.
        entries.retain(|_, entry| entry.live(now));
        entries.insert(
            uuid.to_string(),
            Entry {
                registration: registration.clone(),
                expires_at: self.deadline(),
            },
        );
        Ok(())
    }

    fn remove(&self, uuid: &str) -> Result<bool, ServiceError> {
        let mut entries = self.entries.write().map_err(|_| internal("mesh lock poisoned"))?;
        Ok(entries
            .remove(uuid)
            .is_some_and(|entry| entry.live(Instant::now())))
    }

    fn get(&self, uuid: &str) -> Result<Option<Registration>, ServiceError> {
        let entries = self.entries.read().map_err(|_| internal("mesh lock poisoned"))?;
        let now = Instant::now();
        Ok(entries
            .get(uuid)
            .filter(|entry| entry.live(now))
            .map(|entry| entry.registration.clone()))
    }

    fn list(&self) -> Result<Vec<(String, Registration)>, ServiceError> {
        let entries = self.entries.read().map_err(|_| internal("mesh lock poisoned"))?;
        let now = Instant::now();
        Ok(entries
            .iter()
            .filter(|(_, entry)| entry.live(now))
            .map(|(uuid, entry)| (uuid.clone(), entry.registration.clone()))
            .collect())
    }

    fn touch(&self, uuid: &str) -> Result<bool, ServiceError> {
        let mut entries = self.entries.write().map_err(|_| internal("mesh lock poisoned"))?;
        let deadline = self.deadline();
        match entries.get_mut(uuid) {
            Some(entry) if entry.live(Instant::now()) => {
                entry.expires_at = deadline;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn ttl(&self) -> Option<Duration> {
        self.ttl
    }
}

/// How often a backend with a health sweep probes its services: a few times per
/// TTL, so a live service is renewed well before it would expire.
pub(crate) fn sweep_interval(ttl: Option<Duration>) -> Duration {
    ttl.map_or(DEFAULT_SWEEP_INTERVAL, |ttl| {
        (ttl / 3).clamp(Duration::from_millis(100), DEFAULT_SWEEP_INTERVAL)
    })
}

/// The URL of a service's `health` endpoint, when it advertises one over HTTP.
fn health_url(registration: &Registration) -> Option<String> {
    let advertised = registration
        .endpoints
        .get("health")
        .is_some_and(|endpoint| endpoint.protocols.contains(&Protocol::Http));
    (advertised && registration.protocols.contains(&Protocol::Http))
        .then(|| format!("{}/health", registration.url.trim_end_matches('/')))
}

fn probe(client: &Client, url: &str) -> bool {
    client
        .get(url)
        .send()
        .is_ok_and(|response| response.status().is_success())
}

/// Runs `backend`'s health sweep on a background thread until the backend is dropped.
///
/// Services without an HTTP `health` endpoint are left to the TTL.
pub(crate) fn spawn_health_sweeper<B: MeshBackend + 'static>(backend: &Arc<B>) {
    spawn_sweeper_every(backend, sweep_interval(backend.ttl()));
}

fn spawn_sweeper_every<B: MeshBackend + 'static>(backend: &Arc<B>, interval: Duration) {
    let weak: Weak<B> = Arc::downgrade(backend);
    let Ok(client) = Client::builder().timeout(PROBE_TIMEOUT).build() else {
        eprintln!("mesh health check disabled: cannot build an http client");
        return;
    };
    thread::spawn(move || {
        let mut failures: HashMap<String, u32> = HashMap::new();
        loop {
            thread::sleep(interval);
            let Some(backend) = weak.upgrade() else { return };
            let services = match backend.list() {
                Ok(services) => services,
                Err(error) => {
                    eprintln!("mesh health sweep failed: {error}");
                    continue;
                }
            };
            failures.retain(|uuid, _| services.iter().any(|(id, _)| id == uuid));
            for (uuid, registration) in services {
                let Some(url) = health_url(&registration) else { continue };
                let outcome = if probe(&client, &url) {
                    failures.remove(&uuid);
                    backend.touch(&uuid).map(|_| ())
                } else {
                    let count = failures.entry(uuid.clone()).or_default();
                    *count += 1;
                    if *count >= UNHEALTHY_AFTER {
                        failures.remove(&uuid);
                        backend.remove(&uuid).map(|_| ())
                    } else {
                        Ok(())
                    }
                };
                if let Err(error) = outcome {
                    eprintln!("mesh health sweep failed for {uuid}: {error}");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::mesh::{Endpoint, MeshService};
    use crate::network::servers::{HttpServer, ServerHandle};

    fn registration(url: &str, with_health: bool) -> Registration {
        let endpoints = if with_health {
            HashMap::from([(
                "health".to_string(),
                Endpoint {
                    protocols: vec![Protocol::Http],
                    description: None,
                },
            )])
        } else {
            HashMap::new()
        };
        Registration {
            name: "svc".into(),
            url: url.into(),
            protocols: vec![Protocol::Http],
            endpoints,
            tags: Vec::new(),
            openapi: None,
        }
    }

    /// A live service answering `GET /health`; the mesh itself does.
    fn healthy_server() -> (String, ServerHandle) {
        let server = HttpServer::bind("127.0.0.1:0", Arc::new(MeshService::new())).unwrap();
        let url = format!("http://{}", server.addr());
        (url, server.spawn())
    }

    fn ttl(millis: u64) -> MeshOptions {
        MeshOptions {
            health_check: false,
            ttl: Some(Duration::from_millis(millis)),
        }
    }

    fn wait_until(limit: Duration, condition: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        condition()
    }

    #[test]
    fn entries_expire_when_not_renewed() {
        let backend = MemoryBackend::new(ttl(150));
        backend.insert("a", &registration("http://x", false)).unwrap();
        assert!(backend.get("a").unwrap().is_some());

        thread::sleep(Duration::from_millis(250));
        assert!(backend.get("a").unwrap().is_none());
        assert!(backend.list().unwrap().is_empty());
        assert!(!backend.touch("a").unwrap());
        assert!(!backend.remove("a").unwrap());
    }

    #[test]
    fn touching_renews_the_ttl() {
        let backend = MemoryBackend::new(ttl(300));
        backend.insert("a", &registration("http://x", false)).unwrap();
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(120));
            assert!(backend.touch("a").unwrap());
        }
        assert!(backend.get("a").unwrap().is_some(), "renewed past its original ttl");

        thread::sleep(Duration::from_millis(450));
        assert!(backend.get("a").unwrap().is_none());
    }

    #[test]
    fn without_a_ttl_entries_stay() {
        let backend = MemoryBackend::new(MeshOptions::default());
        backend.insert("a", &registration("http://x", false)).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(backend.get("a").unwrap().is_some());
        assert!(backend.touch("a").unwrap());
    }

    #[test]
    fn a_service_that_stops_answering_is_removed() {
        let backend = MemoryBackend::new(MeshOptions::default());
        let (url, server) = healthy_server();
        backend.insert("a", &registration(&url, true)).unwrap();
        spawn_sweeper_every(&backend, Duration::from_millis(30));

        thread::sleep(Duration::from_millis(300));
        assert!(backend.get("a").unwrap().is_some(), "healthy service was dropped");

        server.stop().unwrap();
        assert!(wait_until(Duration::from_secs(5), || backend.get("a").unwrap().is_none()));
    }

    #[test]
    fn passing_probes_renew_the_ttl() {
        let backend = MemoryBackend::new(ttl(400));
        let (url, server) = healthy_server();
        backend.insert("a", &registration(&url, true)).unwrap();
        spawn_sweeper_every(&backend, Duration::from_millis(50));

        thread::sleep(Duration::from_millis(1200));
        assert!(backend.get("a").unwrap().is_some(), "expired despite passing probes");
        server.stop().unwrap();
    }

    #[test]
    fn services_without_a_health_endpoint_are_left_alone() {
        let backend = MemoryBackend::new(MeshOptions::default());
        // Nothing listens here, so a probe would fail if one were sent.
        backend.insert("a", &registration("http://127.0.0.1:1", false)).unwrap();
        spawn_sweeper_every(&backend, Duration::from_millis(30));

        thread::sleep(Duration::from_millis(400));
        assert!(backend.get("a").unwrap().is_some());
    }
}
