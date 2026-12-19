import datetime
from collections.abc import Iterator

import polars as pl
import pytest

import dxcore

AAPL = dxcore.Instrument(0, "AAPL", "STK", "SMART", "USD")


class Feed(dxcore.TradingInterface):
    def __init__(self) -> None:
        super().__init__()
        self.seen: list[tuple[str, datetime.timedelta, datetime.timedelta]] = []

    def market_history(self, instrument, bar_size, duration):
        self.seen.append((instrument.symbol, bar_size, duration))
        return pl.DataFrame(
            {"date": [datetime.date(2026, 1, 2), datetime.date(2026, 1, 5)], "close": [10.5, 11.0]}
        )

    def quote(self, instrument, levels):
        if levels > 1:
            return None
        return {"timestamp": 7, "levels": [{"bid": 10.0, "ask": 11.0}]}


class Broker(dxcore.TradingInterface):
    def __init__(self) -> None:
        super().__init__()
        self.received: list[dict] = []

    def submit_order(self, order):
        self.received.append(order)
        return len(self.received)

    def orders(self):
        return [
            {"id": index + 1, "order": order, "status": "Filled", "filled_quantity": 5.0}
            for index, order in enumerate(self.received)
        ]

    def executions(self):
        return [
            {"order_id": index + 1, "timestamp": 7, "price": 11.0, "quantity": 5.0}
            for index, _ in enumerate(self.received)
        ]


class Target:
    def on_step(self, date, step, history, state):
        if state.get("sent"):
            return None
        state["sent"] = True
        return dxcore.Signal(shares=5.0)


def _orders() -> list[dxcore.Order]:
    frame = pl.DataFrame(
        {
            "date": [datetime.date(2026, 1, 2), datetime.date(2026, 1, 5)],
            "close": [10.0, 11.0],
        }
    )
    view = dxcore.DailyView("date", [("close", "price")])
    return dxcore.Executor(dxcore.BaseOrderEngine("AAPL"), Target()).run(frame, view)


@pytest.fixture
def mesh_url() -> Iterator[str]:
    handle = dxcore.HttpServer("127.0.0.1:0", dxcore.MeshService()).spawn()
    try:
        yield f"http://{handle.addr()}"
    finally:
        handle.stop()


@pytest.fixture
def served(mesh_url: str) -> Iterator[tuple[Feed, Broker]]:
    feed, broker = Feed(), Broker()
    with dxcore.ServiceManager() as manager:
        manager.add("feed", dxcore.TradingService(feed, name="feed"), tags=["feed", "market-data"])
        manager.add("broker", dxcore.TradingService(broker, name="broker"), tags=["broker"])
        for name in ("feed", "broker"):
            manager.bind(name, "127.0.0.1:0")
        manager.start()
        manager.register_to_mesh(mesh_url)
        yield feed, broker


def test_discover_filters_by_tag_and_find_by_name(mesh_url: str, served: tuple[Feed, Broker]) -> None:
    mesh = dxcore.MeshClient(mesh_url)

    assert sorted(service.name for service in mesh.discover()) == ["broker", "feed"]
    assert [service.name for service in mesh.discover(["market-data"])] == ["feed"]
    assert mesh.discover(["feed", "broker"]) == []
    found = mesh.find("feed")
    assert found.url.startswith("http://127.0.0.1:") and found.tags == ["feed", "market-data"]


def test_find_names_what_the_mesh_does_know(mesh_url: str, served: tuple[Feed, Broker]) -> None:
    with pytest.raises(RuntimeError, match=r'no service named "nope".*broker, feed'):
        dxcore.MeshClient(mesh_url).find("nope")


def test_the_mesh_client_reports_an_unreachable_mesh() -> None:
    with pytest.raises(RuntimeError):
        dxcore.MeshClient("http://127.0.0.1:9").discover()


def test_the_proxy_reads_history_and_quotes_through_the_mesh(mesh_url: str, served: tuple[Feed, Broker]) -> None:
    feed, _ = served
    proxy = dxcore.TradingProxy(dxcore.MeshClient(mesh_url).find("feed").url)

    bars = proxy.market_history(AAPL, datetime.timedelta(days=1), datetime.timedelta(days=30, hours=12))

    assert bars.schema["date"] == pl.Date
    assert bars["close"].to_list() == [10.5, 11.0]
    assert feed.seen == [("AAPL", datetime.timedelta(days=1), datetime.timedelta(days=30, hours=12))]
    assert proxy.quote(AAPL, 1) == {"timestamp": 7, "levels": [{"bid": 10.0, "ask": 11.0}]}
    assert proxy.quote(AAPL, 2) is None


def test_the_proxy_sends_executor_orders_to_a_broker(mesh_url: str, served: tuple[Feed, Broker]) -> None:
    _, broker = served
    proxy = dxcore.TradingProxy(dxcore.MeshClient(mesh_url).find("broker").url)
    (order,) = _orders()

    assert proxy.submit_order(order) == 1

    (received,) = broker.received
    assert (received["symbol"], received["side"], received["quantity"]) == ("AAPL", "Buy", {"Abs": 5.0})
    (record,) = proxy.orders()
    assert (record["id"], record["status"], record["filled_quantity"]) == (1, "Filled", 5.0)
    assert proxy.executions() == [{"order_id": 1, "timestamp": 7, "price": 11.0, "quantity": 5.0}]


def test_an_endpoint_the_service_does_not_serve_is_an_error(mesh_url: str, served: tuple[Feed, Broker]) -> None:
    proxy = dxcore.TradingProxy(dxcore.MeshClient(mesh_url).find("feed").url)
    (order,) = _orders()

    with pytest.raises(RuntimeError, match="404"):
        proxy.submit_order(order)


class Ticker(dxcore.TradingInterface):
    def __init__(self, closes: list[float]) -> None:
        super().__init__()
        self.closes = closes
        self.next = 0

    def step(self):
        if self.next == len(self.closes):
            return None
        day = 20_000 + self.next
        frame = pl.DataFrame(
            {"date": [datetime.date(1970, 1, 1) + datetime.timedelta(days=day)], "close": [self.closes[self.next]]}
        )
        self.next += 1
        return day, frame

    def now(self):
        return 20_000 + self.next - 1 if self.next else None


@pytest.fixture
def ticker() -> Iterator[tuple[Ticker, dxcore.TradingProxy]]:
    ticker = Ticker([10.0, 11.0, 9.0])
    with dxcore.ServiceManager() as manager:
        manager.add("ticker", dxcore.TradingService(ticker, name="ticker"))
        manager.bind("ticker", "127.0.0.1:0")
        manager.start()
        yield ticker, dxcore.TradingProxy(f"http://{manager.addr('ticker')}")


def test_listen_yields_each_step_of_a_feed_until_it_ends(ticker: tuple[Ticker, dxcore.TradingProxy]) -> None:
    _, proxy = ticker
    assert proxy.now() is None

    steps = list(proxy.listen())

    assert [(day, frame["close"].to_list()) for day, frame in steps] == [
        (20_000, [10.0]),
        (20_001, [11.0]),
        (20_002, [9.0]),
    ]
    assert steps[0][1].schema["date"] == pl.Date
    assert proxy.now() == 20_002


def test_a_strategy_can_run_on_a_listened_stream(ticker: tuple[Ticker, dxcore.TradingProxy]) -> None:
    _, proxy = ticker

    class Follow:
        def on_step(self, date, step, history, state):
            return dxcore.Signal(shares=5.0) if step["close"][0] > 10.5 else None

    executor = dxcore.AsyncExecutor(dxcore.BaseOrderEngine("AAPL"), Follow())
    orders = list(executor.run(proxy.listen(), dxcore.DailyView("date", [("close", "price")])))

    assert [order.date for order in orders] == [20_001]


def test_listen_on_a_feed_without_step_is_an_error(mesh_url: str, served: tuple[Feed, Broker]) -> None:
    proxy = dxcore.TradingProxy(dxcore.MeshClient(mesh_url).find("feed").url)

    with pytest.raises(RuntimeError):
        next(iter(proxy.listen()))
