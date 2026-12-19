pub mod factory;
pub mod http;
pub mod mesh;
pub mod registry;
pub mod strategy;
pub mod trading;
pub mod ws;

pub use factory::{Interface, InterfaceFactory};
pub use http::{
    HttpAccessor, http_discover, http_events, http_executions, http_heartbeat, http_listen_async,
    http_market_history, http_now, http_on_step, http_orders, http_portfolio, http_quote,
    http_register, http_step, http_submit_order, http_unregister,
};
pub use mesh::{MeshInterface, Registered};
pub use registry::{MethodKind, MethodSpec, Registry, ServiceSpec, registry_guard};
pub use strategy::{StepArgs, StrategyInterface};
pub use trading::{HistoryArgs, StepInput, TradingProxy, TradingSteps};
pub use ws::{
    WsAccessor, ws_events, ws_executions, ws_listen_async, ws_market_history, ws_now, ws_orders,
    ws_portfolio, ws_quote, ws_step, ws_submit_order,
};
