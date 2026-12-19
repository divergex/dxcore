use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pyo3::prelude::*;
use pyo3::types::PyType;

use ::dxcore::network::mesh::{Endpoint, MeshOptions, MeshService, Registration};
use ::dxcore::network::Protocol;

use super::services::{into_service, to_py_err};

#[pyclass(name = "Protocol", module = "dxcore", eq, from_py_object)]
#[derive(Clone, Copy, PartialEq)]
pub enum PyProtocol {
    Http,
    Ws,
}

impl PyProtocol {
    pub(crate) fn to_core(self) -> Protocol {
        match self {
            PyProtocol::Http => Protocol::Http,
            PyProtocol::Ws => Protocol::Ws,
        }
    }

    pub(crate) fn from_core(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Http => PyProtocol::Http,
            Protocol::Ws => PyProtocol::Ws,
        }
    }
}

#[pymethods]
impl PyProtocol {
    #[classmethod]
    fn parse(_cls: &Bound<'_, PyType>, name: &str) -> Option<PyProtocol> {
        Protocol::parse(name).map(Self::from_core)
    }

    fn __str__(&self) -> &'static str {
        self.to_core().as_str()
    }
}

#[pyclass(name = "Endpoint", module = "dxcore", from_py_object)]
#[derive(Clone)]
pub struct PyEndpoint {
    inner: Endpoint,
}

#[pymethods]
impl PyEndpoint {
    #[getter]
    fn protocols(&self) -> Vec<PyProtocol> {
        self.inner
            .protocols
            .iter()
            .map(|protocol| PyProtocol::from_core(*protocol))
            .collect()
    }

    #[getter]
    fn description(&self) -> Option<String> {
        self.inner.description.clone()
    }
}

#[pyclass(name = "Registration", module = "dxcore", from_py_object)]
#[derive(Clone)]
pub struct PyRegistration {
    pub(crate) inner: Registration,
}

#[pymethods]
impl PyRegistration {
    #[getter]
    fn name(&self) -> &str {
        &self.inner.name
    }

    #[getter]
    fn url(&self) -> &str {
        &self.inner.url
    }

    #[getter]
    fn tags(&self) -> Vec<String> {
        self.inner.tags.clone()
    }

    #[getter]
    fn protocols(&self) -> Vec<PyProtocol> {
        self.inner
            .protocols
            .iter()
            .map(|protocol| PyProtocol::from_core(*protocol))
            .collect()
    }

    #[getter]
    fn endpoints(&self) -> HashMap<String, PyEndpoint> {
        self.inner
            .endpoints
            .iter()
            .map(|(name, endpoint)| (name.clone(), PyEndpoint { inner: endpoint.clone() }))
            .collect()
    }
}

#[pyclass(name = "MeshService", module = "dxcore")]
pub struct PyMeshService {
    pub(crate) inner: Arc<MeshService>,
}

#[pymethods]
impl PyMeshService {
    /// `backend` is a url such as ``redis://127.0.0.1:6379/0`` (default: in memory).
    /// With ``health_check`` the backend drops services whose ``health`` endpoint
    /// stops answering; with ``ttl_seconds`` it drops registrations that are not
    /// renewed in time.
    #[new]
    #[pyo3(signature = (backend=None, health_check=false, ttl_seconds=None))]
    fn new(backend: Option<&str>, health_check: bool, ttl_seconds: Option<f64>) -> PyResult<Self> {
        let ttl = match ttl_seconds {
            Some(seconds) if seconds > 0.0 && seconds.is_finite() => {
                Some(Duration::from_secs_f64(seconds))
            }
            Some(_) => {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "ttl_seconds must be a positive number",
                ))
            }
            None => None,
        };
        let options = MeshOptions { health_check, ttl };
        let mesh = match backend {
            Some(url) => MeshService::connect(url, options).map_err(to_py_err)?,
            None => MeshService::with_options(options),
        };
        Ok(Self {
            inner: Arc::new(mesh),
        })
    }

    fn register(
        &self,
        service: Bound<'_, PyAny>,
        url: &str,
        protocol: PyProtocol,
    ) -> PyResult<String> {
        self.inner
            .register(into_service(&service)?, url, protocol.to_core())
            .map_err(to_py_err)
    }

    fn registrations(&self) -> PyResult<HashMap<String, PyRegistration>> {
        self.inner
            .registrations()
            .map(|registrations| {
                registrations
                    .into_iter()
                    .map(|(uuid, registration)| (uuid, PyRegistration { inner: registration }))
                    .collect()
            })
            .map_err(to_py_err)
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyProtocol>()?;
    m.add_class::<PyEndpoint>()?;
    m.add_class::<PyRegistration>()?;
    m.add_class::<PyMeshService>()?;
    Ok(())
}
