use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use ::dxcore::core::Instrument;
use ::dxcore::interface::{
    Execution, MarketInterface, OrderId, OrderInterface, OrderRecord, Quote, Span, StepSnapshot,
    TradingService,
};
use ::dxcore::network::services::{Service, ServiceError};
use ::dxcore::trading::Order;
use ::dxcore::Error;
use jiff::SpanRelativeTo;
use polars::prelude::{DataFrame, PolarsError, PolarsResult};
use pyo3::exceptions::{PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use serde::de::DeserializeOwned;

use crate::core::PyInstrument;
use crate::dataframe::df_from_py;
use crate::network::services::{value_from_py, value_to_py};

const ENDPOINTS: [&str; 7] = [
    "market_history",
    "quote",
    "submit_order",
    "orders",
    "executions",
    "step",
    "now",
];

#[pyclass(name = "TradingInterface", module = "dxcore", subclass)]
pub struct PyTradingInterface;

#[pymethods]
impl PyTradingInterface {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn market_history(
        &self,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("market_history"))
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn quote(&self, _args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("quote"))
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn submit_order(
        &self,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("submit_order"))
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn orders(&self, _args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("orders"))
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn executions(
        &self,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("executions"))
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn step(&self, _args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("step"))
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn now(&self, _args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        Err(PyNotImplementedError::new_err("now"))
    }
}

struct PyTrading {
    obj: Py<PyAny>,
}

fn failure(py: Python<'_>, method: &str, err: PyErr) -> Error {
    if err.is_instance_of::<PyNotImplementedError>(py) {
        Error::Interface(format!("`{method}` is not implemented by this interface"))
    } else {
        Error::Interface(err.to_string())
    }
}

fn timedelta(span: Span) -> PyResult<Duration> {
    let signed = span
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|e| PyValueError::new_err(format!("span {span} has calendar units: {e}")))?;
    Duration::try_from(signed).map_err(|_| PyValueError::new_err(format!("span {span} is negative")))
}

impl PyTrading {
    fn json<R: DeserializeOwned>(
        &self,
        method: &str,
        args: impl for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyTuple>>,
    ) -> Result<R, Error> {
        Python::attach(|py| {
            let fail = |err| failure(py, method, err);
            let args = args(py).map_err(fail)?;
            let out = self.obj.bind(py).call_method1(method, args).map_err(fail)?;
            let value = value_from_py(&out).map_err(fail)?;
            serde_json::from_value(value).map_err(|e| {
                Error::Interface(format!("`{method}` returned an unexpected value: {e}"))
            })
        })
    }
}

impl PyTrading {
    fn step(&self) -> Result<Option<StepSnapshot>, Error> {
        Python::attach(|py| {
            let fail = |err| failure(py, "step", err);
            let out = self.obj.bind(py).call_method0("step").map_err(fail)?;
            if out.is_none() {
                return Ok(None);
            }
            let (timestamp, frame): (Option<i64>, Bound<'_, PyAny>) = out.extract().map_err(fail)?;
            let frame = df_from_py(&frame).map_err(fail)?;
            Ok(Some(StepSnapshot {
                timestamp,
                frame: ::dxcore::DataFrame::new(frame),
            }))
        })
    }

    fn now(&self) -> Result<Option<i64>, Error> {
        self.json("now", |py| Ok(().into_pyobject(py)?))
    }
}

impl MarketInterface for PyTrading {
    fn market_history(
        &self,
        contract: &Instrument,
        bar_size: Span,
        duration: Span,
    ) -> PolarsResult<DataFrame> {
        Python::attach(|py| {
            let args = (
                PyInstrument::from_core(contract.clone()),
                timedelta(bar_size)?,
                timedelta(duration)?,
            );
            let out = self.obj.bind(py).call_method1("market_history", args)?;
            df_from_py(&out)
        })
        .map_err(|e: PyErr| PolarsError::ComputeError(e.to_string().into()))
    }

    fn quote(&self, contract: &Instrument, levels: usize) -> Result<Option<Quote>, Error> {
        self.json("quote", |py| {
            (PyInstrument::from_core(contract.clone()), levels).into_pyobject(py)
        })
    }
}

impl OrderInterface for PyTrading {
    fn submit_order(&self, order: Order) -> Result<OrderId, Error> {
        let value = serde_json::to_value(&order).map_err(|e| Error::Interface(e.to_string()))?;
        self.json("submit_order", |py| (value_to_py(py, &value)?,).into_pyobject(py))
    }

    fn orders(&self) -> Result<Vec<OrderRecord>, Error> {
        self.json("orders", |py| Ok(().into_pyobject(py)?))
    }

    fn executions(&self) -> Result<Vec<Execution>, Error> {
        self.json("executions", |py| Ok(().into_pyobject(py)?))
    }
}

#[pyclass(name = "TradingService", module = "dxcore")]
pub struct PyTradingService {
    pub(crate) inner: Arc<dyn Service>,
}

#[pymethods]
impl PyTradingService {
    #[new]
    #[pyo3(signature = (interface, name = "trading"))]
    fn new(py: Python<'_>, interface: Bound<'_, PyAny>, name: &str) -> PyResult<Self> {
        let base = py.get_type::<PyTradingInterface>();
        let class = interface.get_type();
        let enabled: HashSet<&str> = ENDPOINTS
            .into_iter()
            .filter(|method| match (class.getattr(*method), base.getattr(*method)) {
                (Ok(own), Ok(inherited)) => !own.is(&inherited),
                (Ok(_), Err(_)) => true,
                _ => false,
            })
            .collect();
        if enabled.is_empty() {
            return Err(PyTypeError::new_err(format!(
                "{} implements none of {}",
                class.name()?,
                ENDPOINTS.join(", ")
            )));
        }
        let adapter = PyTrading {
            obj: interface.unbind(),
        };
        let mut service = TradingService::filtered(name, adapter, |method| enabled.contains(method)).service();
        if enabled.contains("step") {
            service = service.with_set("step", |t: &mut PyTrading, _: ()| {
                t.step().map_err(|e| ServiceError::Internal(e.to_string()))
            });
        }
        if enabled.contains("now") {
            service = service.with_get("now", |t: &PyTrading, _: ()| {
                t.now().map_err(|e| ServiceError::Internal(e.to_string()))
            });
        }
        Ok(Self {
            inner: Arc::new(service),
        })
    }

    fn name(&self) -> String {
        self.inner.name()
    }

    fn endpoints(&self) -> Vec<String> {
        self.inner.endpoints()
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyTradingInterface>()?;
    m.add_class::<PyTradingService>()
}
