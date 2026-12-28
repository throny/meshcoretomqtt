"""Tests for the stall watchdog."""
from __future__ import annotations

import logging
import threading
import time

import pytest

from bridge import background, runner
from tests.fakes import FakeSerialConnection, make_config, make_test_state


class Exited(Exception):
    """Stands in for os._exit, which never returns."""


def run_watchdog(monkeypatch, state, *, wakes: int = 3) -> list[int]:
    """Run the loop for a few wakeups and return the exit statuses it requested."""
    codes: list[int] = []
    sleeps: list[float] = []

    def fake_exit(code):
        codes.append(code)
        raise Exited

    def fake_sleep(seconds):
        sleeps.append(seconds)
        if len(sleeps) > wakes:
            state.should_exit = True

    monkeypatch.setattr(background.os, "_exit", fake_exit)
    monkeypatch.setattr(background, "sleep", fake_sleep)
    try:
        background.stall_watchdog_loop(state)
    except Exited:
        pass
    return codes


def make_state(timeout: int = 900):
    return make_test_state(config=make_config(general={"stall_timeout": timeout}))


@pytest.mark.parametrize("attribute, reason", [
    ("last_device_stats_time", "no device stats for"),
    ("main_loop_heartbeat", "main loop silent for"),
])
def test_trips_on_stale_progress_mark(monkeypatch, caplog, attribute, reason):
    state = make_state()
    setattr(state, attribute, time.monotonic() - 1000)

    with caplog.at_level(logging.ERROR):
        codes = run_watchdog(monkeypatch, state)

    assert codes == [background.STALL_EXIT_CODE]
    errors = [r.getMessage() for r in caplog.records if r.levelno == logging.ERROR]
    assert len(errors) == 1
    assert errors[0].startswith(f"[WATCHDOG] {reason}")


def test_does_not_trip_while_fresh(monkeypatch):
    assert run_watchdog(monkeypatch, make_state()) == []


def test_stats_poll_refreshes_the_mark():
    state = make_state()
    state.last_device_stats_time = 0.0

    class OnePoll(FakeSerialConnection):
        def get_device_stats(self):
            state.should_exit = True
            return {"uptime_secs": 1}

        def get_link_stats(self):
            return None

    state.device = OnePoll()
    state.should_exit = False
    state.device_stats_refresh_event.set()

    background.stats_logging_loop(state)

    assert state.last_device_stats_time > 0.0


class _StopAfterOneIteration:
    def __init__(self, state):
        self.state = state

    def connect_all_brokers(self):
        return True

    def reconnect_disconnected_brokers(self):
        self.state.should_exit = True

    def stop_websocket_ping_thread(self, broker_idx):
        pass


@pytest.mark.parametrize("timeout, started", [(0, False), (900, True)])
def test_runner_starts_watchdog_only_when_enabled(monkeypatch, timeout, started):
    state = make_state(timeout)
    state.mqtt_manager = _StopAfterOneIteration(state)
    state.main_loop_heartbeat = 0.0
    ran = threading.Event()
    monkeypatch.setattr(background, "stall_watchdog_loop", lambda _state: ran.set())
    monkeypatch.setattr(background, "stats_logging_loop", lambda _state: None)

    runner.run(state, transport_factory=lambda _config: FakeSerialConnection())

    assert ran.wait(1 if started else 0.1) is started
    assert state.main_loop_heartbeat > 0.0


def test_disabled_by_default():
    assert make_test_state().stall_timeout == 0
