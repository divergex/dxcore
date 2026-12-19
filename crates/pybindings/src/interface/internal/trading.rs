use std::time::Duration;

use ::dxcore::interface::{MarketInterface, OrderInterface, Span, TradingProxy};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use serde::Serialize;

use crate::core::PyInstrument;
use crate::dataframe::df_to_py;
use crate::interface::external::to_py_err;
use crate::network::services::value_to_py;
use crate::trading::PyOrder;

#[pyclass(name = "TradingProxy", module = "dxcore")]
pub struct PyTradingProxy {
    inner: TradingProxy,
}

fn span(duration: Duration) -> PyResult<Span> {
    let seconds = i64::try_from(duration.as_secs()).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Span::new()
        .try_days(seconds / 86_400)
        .and_then(|span| span.try_seconds(seconds % 86_400))
        .and_then(|span| span.try_nanoseconds(i64::from(duration.subsec_nanos())))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

fn to_py<T: Serialize>(py: Python<'_>, value: &T) -> PyResult<Py<PyAny>> {
    let json = serde_json::to_value(value).map_err(|e| PyValueError::new_err(e.to_string()))?;
    value_to_py(py, &json)
}

#[pymethods]
impl PyTradingProxy {
    #[new]
    fn new(url: &str) -> PyResult<Self> {
        Ok(Self {
            inner: TradingProxy::connect(url).map_err(to_py_err)?,
        })
    }

    fn market_history(
        &self,
        py: Python<'_>,
        instrument: &PyInstrument,
        bar_size: Duration,
        duration: Duration,
    ) -> PyResult<Py<PyAny>> {
        let (instrument, bar_size, duration) = (instrument.to_core(), span(bar_size)?, span(duration)?);
        let frame = py
            .detach(|| self.inner.market_history(&instrument, bar_size, duration))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        df_to_py(py, &frame)
    }

    fn quote(&self, py: Python<'_>, instrument: &PyInstrument, levels: usize) -> PyResult<Py<PyAny>> {
        let instrument = instrument.to_core();
        let quote = py
            .detach(|| self.inner.quote(&instrument, levels))
            .map_err(to_py_err)?;
        to_py(py, &quote)
    }

    fn submit_order(&self, py: Python<'_>, order: &PyOrder) -> PyResult<u64> {
        let order = order.to_core();
        let id = py.detach(|| self.inner.submit_order(order)).map_err(to_py_err)?;
        Ok(id.0)
    }

    fn orders(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let records = py.detach(|| self.inner.orders()).map_err(to_py_err)?;
        to_py(py, &records)
    }

    fn executions(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let executions = py.detach(|| self.inner.executions()).map_err(to_py_err)?;
        to_py(py, &executions)
    }

    fn now(&self, py: Python<'_>) -> PyResult<Option<i64>> {
        py.detach(|| self.inner.now()).map_err(to_py_err)
    }

    fn listen(&self) -> PyTradingSteps {
        PyTradingSteps {
            proxy: self.inner.clone(),
            finished: false,
        }
    }
}

#[pyclass(name = "TradingSteps", module = "dxcore")]
pub struct PyTradingSteps {
    proxy: TradingProxy,
    finished: bool,
}

#[pymethods]
impl PyTradingSteps {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<(i32, Py<PyAny>)>> {
        if self.finished {
            return Ok(None);
        }
        let proxy = &self.proxy;
        match py.detach(|| proxy.step::<(i32, polars::prelude::DataFrame)>()) {
            Ok(Some(step)) => {
                let (date, frame) = step.input;
                Ok(Some((date, df_to_py(py, &frame)?)))
            }
            Ok(None) => {
                self.finished = true;
                Ok(None)
            }
            Err(error) => {
                self.finished = true;
                Err(to_py_err(error))
            }
        }
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyTradingProxy>()?;
    m.add_class::<PyTradingSteps>()
}
