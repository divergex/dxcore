import json
import urllib.error
import urllib.request
from datetime import date, timedelta
from typing import TYPE_CHECKING

import polars as pl
import pytest

import dxcore

if TYPE_CHECKING:
    from dxcore.interface import Quote

INSTRUMENT = {
    "contract_id": 1,
    "symbol": "AAPL",
    "security_type": "STK",
    "exchange": "SMART",
    "currency": "USD",
}


class Source(dxcore.TradingInterface):
    def __init__(self) -> None:
        super().__init__()
        self.seen: list[tuple[str, timedelta, timedelta]] = []

    def market_history(
        self, instrument: dxcore.Instrument, bar_size: timedelta, duration: timedelta
    ) -> pl.DataFrame:
        self.seen.append((instrument.symbol, bar_size, duration))
        return pl.DataFrame({"date": [date(2026, 1, 2)], "close": [10.5]})

    def quote(self, instrument: dxcore.Instrument, levels: int) -> "Quote | None":
        if levels > 1:
            return None
        return {"timestamp": 7, "levels": [{"bid": 1.0, "ask": 2.0}]}


def _get(url: str, body: dict[str, object] | None = None):
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(url, data=data, method="GET")
    with urllib.request.urlopen(request, timeout=5) as response:
        return json.loads(response.read())


@pytest.fixture
def served():
    source = Source()
    handle = dxcore.HttpServer("127.0.0.1:0", dxcore.TradingService(source, name="feed")).spawn()
    try:
        yield source, f"http://{handle.addr()}"
    finally:
        handle.stop()


def test_serves_only_overridden_endpoints():
    service = dxcore.TradingService(Source(), name="feed")
    assert service.name() == "feed"
    assert sorted(service.endpoints()) == ["/market_history", "/quote"]


def test_market_history_passes_instrument_and_timedeltas(served):
    source, url = served
    rows = _get(
        f"{url}/market_history",
        {"instrument": INSTRUMENT, "bar_size": "1 day", "duration": "2 weeks"},
    )
    assert rows == [{"date": "2026-01-02", "close": 10.5}]
    assert source.seen == [("AAPL", timedelta(days=1), timedelta(days=14))]


def test_calendar_spans_are_rejected(served):
    _, url = served
    with pytest.raises(urllib.error.HTTPError) as err:
        _get(
            f"{url}/market_history",
            {"instrument": INSTRUMENT, "bar_size": "1 day", "duration": "2 months"},
        )
    assert err.value.code == 500


def test_quote_returns_book_or_null(served):
    _, url = served
    assert _get(f"{url}/quote", {"instrument": INSTRUMENT, "levels": 1}) == {
        "timestamp": 7,
        "levels": [{"bid": 1.0, "ask": 2.0}],
    }
    assert _get(f"{url}/quote", {"instrument": INSTRUMENT, "levels": 2}) is None


def test_health_and_openapi_list_real_methods(served):
    _, url = served
    assert _get(f"{url}/health") == {"status": "ok"}
    paths = _get(f"{url}/openapi.json")["paths"]
    assert {path: sorted(ops) for path, ops in paths.items()} == {
        "/health": ["get"],
        "/market_history": ["get"],
        "/quote": ["get"],
    }


def test_unimplemented_endpoint_is_not_served(served):
    _, url = served
    request = urllib.request.Request(f"{url}/submit_order", data=b"{}", method="POST")
    with pytest.raises(urllib.error.HTTPError) as err:
        urllib.request.urlopen(request, timeout=5)
    assert err.value.code == 404


def test_interface_without_overrides_is_rejected():
    with pytest.raises(TypeError, match="implements none"):
        dxcore.TradingService(dxcore.TradingInterface())
