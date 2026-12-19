use std::sync::Arc;
use std::time::Duration;

use redis::{Client, Commands, Connection};

use crate::network::mesh::backend::{internal, spawn_health_sweeper, MeshBackend, MeshOptions};
use crate::network::mesh::Registration;
use crate::network::services::ServiceError;

const KEY_PREFIX: &str = "dxcore:mesh:service:";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Keeps registrations in Redis, one key per service, so they outlive the mesh
/// process and can be shared by several meshes.
///
/// The TTL is the key's expiry, so Redis does the expiring itself. The health
/// sweep runs in each mesh process that enables it.
pub struct RedisBackend {
    client: Client,
    ttl: Option<Duration>,
}

impl RedisBackend {
    /// `url` is a Redis URL such as `redis://127.0.0.1:6379/0`. Fails if the
    /// server cannot be reached.
    pub fn connect(url: &str, options: MeshOptions) -> Result<Arc<Self>, ServiceError> {
        let client = Client::open(url).map_err(internal)?;
        let backend = Arc::new(Self {
            client,
            ttl: options.ttl,
        });
        drop(backend.connection()?);
        if options.health_check {
            spawn_health_sweeper(&backend);
        }
        Ok(backend)
    }

    fn connection(&self) -> Result<Connection, ServiceError> {
        self.client
            .get_connection_with_timeout(CONNECT_TIMEOUT)
            .map_err(internal)
    }

    fn key(uuid: &str) -> String {
        format!("{KEY_PREFIX}{uuid}")
    }

    fn ttl_millis(&self) -> Option<u64> {
        self.ttl.map(|ttl| (ttl.as_millis() as u64).max(1))
    }
}

fn decode(raw: &str) -> Result<Registration, ServiceError> {
    serde_json::from_str(raw).map_err(internal)
}

impl MeshBackend for RedisBackend {
    fn insert(&self, uuid: &str, registration: &Registration) -> Result<(), ServiceError> {
        let mut connection = self.connection()?;
        let payload = serde_json::to_string(registration).map_err(internal)?;
        let mut command = redis::cmd("SET");
        command.arg(Self::key(uuid)).arg(payload);
        if let Some(millis) = self.ttl_millis() {
            command.arg("PX").arg(millis);
        }
        command
            .query::<()>(&mut connection)
            .map_err(internal)
    }

    fn remove(&self, uuid: &str) -> Result<bool, ServiceError> {
        let removed: i64 = self
            .connection()?
            .del(Self::key(uuid))
            .map_err(internal)?;
        Ok(removed > 0)
    }

    fn get(&self, uuid: &str) -> Result<Option<Registration>, ServiceError> {
        let raw: Option<String> = self
            .connection()?
            .get(Self::key(uuid))
            .map_err(internal)?;
        raw.as_deref().map(decode).transpose()
    }

    fn list(&self) -> Result<Vec<(String, Registration)>, ServiceError> {
        let mut connection = self.connection()?;
        let keys = connection
            .scan_match::<_, String>(format!("{KEY_PREFIX}*"))
            .map_err(internal)?
            .collect::<Result<Vec<String>, _>>()
            .map_err(internal)?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let values: Vec<Option<String>> = connection.mget(&keys).map_err(internal)?;
        let mut services = Vec::with_capacity(keys.len());
        // A key can expire between SCAN and MGET; its value is then missing.
        for (key, raw) in keys.iter().zip(values) {
            if let (Some(uuid), Some(raw)) = (key.strip_prefix(KEY_PREFIX), raw) {
                services.push((uuid.to_string(), decode(&raw)?));
            }
        }
        Ok(services)
    }

    fn touch(&self, uuid: &str) -> Result<bool, ServiceError> {
        let mut connection = self.connection()?;
        let key = Self::key(uuid);
        let found: i64 = match self.ttl_millis() {
            Some(millis) => redis::cmd("PEXPIRE")
                .arg(&key)
                .arg(millis)
                .query(&mut connection),
            None => redis::cmd("EXISTS").arg(&key).query(&mut connection),
        }
        .map_err(internal)?;
        Ok(found > 0)
    }

    fn ttl(&self) -> Option<Duration> {
        self.ttl
    }
}
