pub mod external;
pub(crate) mod internal;
pub(crate) mod service;

use pyo3::prelude::*;

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    external::register(m)?;
    internal::register(m)?;
    service::register(m)
}
