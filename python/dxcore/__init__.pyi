"""Type stubs for the `dxcore` package.

Hand-written; keep in sync with `crates/pybindings/src`. The compiled
extension module carries no type information, so type checkers resolve
the package namespace through these files.
"""

from .core import (
    AccountMetric as AccountMetric,
    Instrument as Instrument,
    InstrumentStore as InstrumentStore,
    Portfolio as Portfolio,
)
from .interface import (
    Contract as Contract,
    FmpBalanceSheet as FmpBalanceSheet,
    FmpClient as FmpClient,
    FmpIncomeStatement as FmpIncomeStatement,
    FmpProfile as FmpProfile,
    GuardianArticle as GuardianArticle,
    GuardianArticleBody as GuardianArticleBody,
    GuardianBlock as GuardianBlock,
    GuardianClient as GuardianClient,
    HttpAccessor as HttpAccessor,
    IbkrInterface as IbkrInterface,
    Interface as Interface,
    InterfaceFactory as InterfaceFactory,
    MeshClient as MeshClient,
    ServiceSpec as ServiceSpec,
    StrategyInterface as StrategyInterface,
    TradingInterface as TradingInterface,
    TradingProxy as TradingProxy,
    TradingSteps as TradingSteps,
    TradingService as TradingService,
    XbrlClient as XbrlClient,
    XbrlFiling as XbrlFiling,
)
from .network import (
    Endpoint as Endpoint,
    FunctionalService as FunctionalService,
    HttpServer as HttpServer,
    MeshService as MeshService,
    Protocol as Protocol,
    Registration as Registration,
    ServerHandle as ServerHandle,
    ServiceError as ServiceError,
    ServiceManager as ServiceManager,
)
from .trading import (
    AsyncExecutor as AsyncExecutor,
    BaseOrderEngine as BaseOrderEngine,
    DailyView as DailyView,
    Executor as Executor,
    Order as Order,
    OrderData as OrderData,
    OrderPrice as OrderPrice,
    OrderQuantity as OrderQuantity,
    OrderType as OrderType,
    RunIterator as RunIterator,
    Side as Side,
    Signal as Signal,
)
