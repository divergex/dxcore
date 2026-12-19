import json
import signal
import subprocess
import sys
import time
import urllib.request
from datetime import date

import polars as pl
import pytest

import dxcore


class Source(dxcore.TradingInterface):
    def market_history(
        self, instrument: dxcore.Instrument, bar_size: object, duration: object
    ) -> pl.DataFrame:
        return pl.DataFrame({"date": [date(2026, 1, 2)], "close": [1.0]})


def _discover(mesh_url: str, query: str = "") -> list[dict[str, object]]:
    with urllib.request.urlopen(f"{mesh_url}/discover{query}", timeout=5) as response:
        return json.loads(response.read())


@pytest.fixture
def mesh_url():
    handle = dxcore.HttpServer("127.0.0.1:0", dxcore.MeshService()).spawn()
    try:
        yield f"http://{handle.addr()}"
    finally:
        handle.stop()


def test_manager_serves_registers_tags_and_unregisters(mesh_url: str):
    manager = dxcore.ServiceManager()
    manager.add("feed", dxcore.TradingService(Source(), name="feed"), tags=["market-data"])
    manager.bind("feed", "127.0.0.1:0")
    manager.start()
    address = manager.addr("feed")
    assert address is not None

    manager.register_to_mesh(mesh_url)
    (entry,) = _discover(mesh_url, "?tag=market-data")
    assert entry["name"] == "feed"
    assert entry["url"] == f"http://{address}"
    assert _discover(mesh_url, "?tag=other") == []

    manager.stop_all()
    assert _discover(mesh_url) == []


def test_unique_names_make_registrations_distinct(mesh_url: str):
    manager = dxcore.ServiceManager(unique_names=True)
    manager.add("feed", dxcore.TradingService(Source(), name="feed"))
    manager.bind("feed", "127.0.0.1:0")
    manager.start()
    manager.register_to_mesh(mesh_url)
    (entry,) = _discover(mesh_url)
    assert str(entry["name"]).startswith("feed/")
    manager.stop_all()


def test_registering_without_a_mesh_raises():
    manager = dxcore.ServiceManager()
    manager.add("feed", dxcore.TradingService(Source(), name="feed"))
    manager.bind("feed", "127.0.0.1:0")
    manager.start()
    try:
        with pytest.raises(dxcore.ServiceError):
            manager.register_to_mesh("http://127.0.0.1:9")
    finally:
        manager.stop_all()


def test_adding_the_same_name_twice_raises():
    manager = dxcore.ServiceManager()
    manager.add("feed", dxcore.TradingService(Source(), name="feed"))
    with pytest.raises(dxcore.ServiceError):
        manager.add("feed", dxcore.TradingService(Source(), name="feed"))


def test_registration_retries_until_the_mesh_is_up():
    manager = dxcore.ServiceManager()
    manager.add("feed", dxcore.TradingService(Source(), name="feed"))
    manager.bind("feed", "127.0.0.1:0")
    manager.start()
    started = time.monotonic()
    try:
        with pytest.raises(dxcore.ServiceError):
            manager.register_to_mesh("http://127.0.0.1:9", retry_for=1.5)
        assert time.monotonic() - started >= 1.5
        with pytest.raises(ValueError):
            manager.register_to_mesh("http://127.0.0.1:9", retry_for=-1)
    finally:
        manager.stop_all()


SERVE = """
import sys
import dxcore

class Source(dxcore.TradingInterface):
    def market_history(self, instrument, bar_size, duration):
        raise NotImplementedError

with dxcore.ServiceManager() as manager:
    manager.add("feed", dxcore.TradingService(Source(), name="feed"))
    manager.bind("feed", "127.0.0.1:0")
    manager.start()
    manager.register_to_mesh(sys.argv[1], retry_for=5)
    print("ready", flush=True)
    manager.wait()
print("left", flush=True)
"""


@pytest.mark.parametrize("stop", [signal.SIGTERM, signal.SIGINT])
def test_wait_returns_on_sigterm_and_sigint_and_unregisters(mesh_url: str, stop: signal.Signals):
    process = subprocess.Popen(
        [sys.executable, "-c", SERVE, mesh_url], stdout=subprocess.PIPE, text=True
    )
    try:
        assert process.stdout is not None
        assert process.stdout.readline().strip() == "ready"
        assert len(_discover(mesh_url)) == 1
        time.sleep(0.5)  # wait() installs its SIGTERM handler right after "ready"
        process.send_signal(stop)
        assert process.stdout.readline().strip() == "left"
        assert process.wait(timeout=10) == 0
        assert _discover(mesh_url) == []
    finally:
        if process.poll() is None:
            process.kill()
