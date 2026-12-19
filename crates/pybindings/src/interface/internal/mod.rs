mod factory;
mod mesh;
mod strategy;
mod trading;

use pyo3::prelude::*;

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    factory::register(m)?;
    mesh::register(m)?;
    strategy::register(m)?;
    trading::register(m)
}
