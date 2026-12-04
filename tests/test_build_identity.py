"""Modified builds identify themselves at broker-facing boundaries."""
from auth_token import decode_token_payload
from bridge import MeshCoreBridge
from bridge.auth_provider import MeshCoreAuthProvider
from bridge.mqtt_publish import build_status_message
from mctomqtt import __version__
from tests.test_auth_token import TestAuthToken as _AuthFixture


def test_build_marker_reaches_status_and_token_without_changing_node_identity():
    config = {
        "general": {"iata": "SEA"},
        "broker": [{"name": "test", "enabled": True,
                    "auth": {"method": "token", "audience": "broker.example",
                             "owner": "owner", "email": "user@example.com"}}],
    }
    bridge = MeshCoreBridge(config, version=__version__)
    state = bridge.state
    state.repeater_name = "TestNode"
    state.repeater_pub_key = _AuthFixture.public_key
    state.repeater_priv_key = _AuthFixture.private_key
    state.auth = MeshCoreAuthProvider()

    status = build_status_message(state, "online")
    username, token = state.mqtt_manager._generate_auth_credentials(0)
    claims = decode_token_payload(token)

    assert status["client_version"].startswith("meshcoretomqtt/1.3.0.0-preview+ble")
    assert claims["client"] == status["client_version"]
    assert status["origin"] == "TestNode"
    assert status["origin_id"] == _AuthFixture.public_key
    assert username == f"v1_{_AuthFixture.public_key.upper()}"
    assert claims["aud"] == "broker.example"
    assert claims["publicKey"] == _AuthFixture.public_key.upper()
