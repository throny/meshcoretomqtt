"""A production-shaped CoC config (legacy [ble] table, 11 brokers) loads and starts."""
from pathlib import Path

import pytest

from bridge import MeshCoreBridge, runner
from config_loader import load_config, log_config_sources, resolve_transport

SAMPLE = Path(__file__).parent / "data" / "observer-host.sample.toml"


@pytest.fixture
def config():
    return load_config([str(SAMPLE)])


def test_sample_loads_with_legacy_ble_table_ignored(config, caplog):
    assert resolve_transport(config) == "coc"
    assert config["general"]["sync_time"] is True
    assert len(config["broker"]) == 11
    assert "ble" in config  # tolerated, never consulted
    with caplog.at_level("INFO"):
        log_config_sources(config)
    assert "Transport: coc" in caplog.text


def test_bridge_wires_every_broker_and_selects_coc(config):
    bridge = MeshCoreBridge(config, version="0.0.0")
    assert bridge.state.sync_time_at_start is True
    sentinel = object()
    seen = []

    def coc_factory(cfg):
        seen.append(cfg["coc"]["address"])
        return sentinel

    result = runner.connect_transport(
        config, serial_factory=lambda _: pytest.fail("serial must not be used"),
        coc_factory=coc_factory)
    assert result is sentinel and seen == ["02:00:00:00:00:01"]
