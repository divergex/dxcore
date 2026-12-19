use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};

use ::dxcore::network::mesh::Naming;
use ::dxcore::network::servers::HttpServer;
use ::dxcore::network::ServiceManager;
use pyo3::exceptions::{PyKeyboardInterrupt, PyValueError};
use pyo3::prelude::*;

use super::services::{into_service, to_py_err};

#[pyclass(name = "ServiceManager", module = "dxcore")]
pub struct PyServiceManager {
    inner: Mutex<ServiceManager<HttpServer>>,
}

impl PyServiceManager {
    fn manager(&self) -> MutexGuard<'_, ServiceManager<HttpServer>> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[pymethods]
impl PyServiceManager {
    /// Registrations are named after the service unless ``unique_names`` is set,
    /// which appends a fresh id so several instances can share one mesh.
    #[new]
    #[pyo3(signature = (unique_names=false))]
    fn new(unique_names: bool) -> Self {
        let naming = if unique_names {
            Naming::Generated
        } else {
            Naming::with(|service| service.to_string())
        };
        Self {
            inner: Mutex::new(ServiceManager::new().with_naming(naming)),
        }
    }

    #[pyo3(signature = (name, service, tags=None))]
    fn add(&self, name: &str, service: Bound<'_, PyAny>, tags: Option<Vec<String>>) -> PyResult<()> {
        let mut manager = self.manager();
        manager.add(name, into_service(&service)?).map_err(to_py_err)?;
        match tags {
            Some(tags) => manager.tag(name, tags).map_err(to_py_err),
            None => Ok(()),
        }
    }

    fn bind(&self, name: &str, addr: &str) -> PyResult<()> {
        self.manager().bind(name, addr).map_err(to_py_err)
    }

    fn start(&self) {
        self.manager().start();
    }

    fn addr(&self, name: &str) -> Option<String> {
        self.manager().addr(name).map(|addr| addr.to_string())
    }

    /// With ``retry_for`` seconds, keeps trying once a second until the mesh accepts the
    /// registration, for a mesh that is still starting.
    #[pyo3(signature = (mesh_url, retry_for=None))]
    fn register_to_mesh(
        &self,
        py: Python<'_>,
        mesh_url: &str,
        retry_for: Option<f64>,
    ) -> PyResult<()> {
        let deadline = match retry_for {
            Some(seconds) if seconds >= 0.0 && seconds.is_finite() => {
                Some(Instant::now() + Duration::from_secs_f64(seconds))
            }
            Some(_) => return Err(PyValueError::new_err("retry_for must be a non-negative number")),
            None => None,
        };
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            match py.detach(|| self.manager().register_to_mesh(mesh_url)) {
                Ok(()) => return Ok(()),
                Err(error) if deadline.is_some_and(|deadline| Instant::now() < deadline) => {
                    if attempt == 1 || attempt % 10 == 0 {
                        eprintln!("mesh {mesh_url} did not accept the registration (attempt {attempt}): {error}");
                    }
                    py.detach(|| sleep(Duration::from_secs(1)));
                    py.check_signals()?;
                }
                Err(error) => return Err(to_py_err(error)),
            }
        }
    }

    /// Blocks until Ctrl-C or SIGTERM.
    fn wait(&self, py: Python<'_>) -> PyResult<()> {
        let signal = py.import("signal")?;
        // Only the main thread may install handlers; elsewhere only Ctrl-C ends the wait.
        let _ = signal.call_method1(
            "signal",
            (signal.getattr("SIGTERM")?, signal.getattr("default_int_handler")?),
        );
        loop {
            py.detach(|| sleep(Duration::from_millis(100)));
            match py.check_signals() {
                Ok(()) => {}
                Err(error) if error.is_instance_of::<PyKeyboardInterrupt>(py) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (*_exception))]
    fn __exit__(&self, py: Python<'_>, _exception: &Bound<'_, pyo3::types::PyTuple>) -> PyResult<bool> {
        self.stop_all(py)?;
        Ok(false)
    }

    fn stop(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        py.detach(|| self.manager().stop(name)).map_err(to_py_err)
    }

    fn stop_all(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| self.manager().stop_all()).map_err(to_py_err)
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyServiceManager>()
}
