use std::time::Duration;

use ::dxcore::interface::internal::MeshInterface;
use pyo3::prelude::*;

use crate::interface::external::to_py_err;
use crate::network::mesh::PyRegistration;

const TIMEOUT: Duration = Duration::from_secs(10);

#[pyclass(name = "MeshClient", module = "dxcore")]
pub struct PyMeshClient {
    inner: MeshInterface,
}

#[pymethods]
impl PyMeshClient {
    #[new]
    fn new(url: &str) -> PyResult<Self> {
        Ok(Self {
            inner: MeshInterface::http(url, TIMEOUT).map_err(to_py_err)?,
        })
    }

    #[pyo3(signature = (tags=None))]
    fn discover(&self, py: Python<'_>, tags: Option<Vec<String>>) -> PyResult<Vec<PyRegistration>> {
        let tags = tags.unwrap_or_default();
        let found = py.detach(|| self.inner.discover(&tags)).map_err(to_py_err)?;
        Ok(found.into_iter().map(|inner| PyRegistration { inner }).collect())
    }

    fn find(&self, py: Python<'_>, name: &str) -> PyResult<PyRegistration> {
        let inner = py.detach(|| self.inner.find(name)).map_err(to_py_err)?;
        Ok(PyRegistration { inner })
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyMeshClient>()
}
