"""Config files may hold broker credentials and must not be world-readable."""
import os
import stat

from installer import system


def test_set_permissions_restricts_config_to_root_and_service_group(tmp_path, monkeypatch):
    config_dir = tmp_path / "etc"
    config_d = config_dir / "config.d"
    config_d.mkdir(parents=True)
    base = config_dir / "config.toml"
    override = config_d / "99-user.toml"
    base.write_text("")
    override.write_text("")
    monkeypatch.setattr(system, "chown_recursive", lambda *a, **k: None)

    system.set_permissions(str(tmp_path / "opt"), str(config_dir), "svc")

    mode = lambda p: stat.S_IMODE(os.stat(p).st_mode)
    assert mode(config_dir) == 0o750
    assert mode(config_d) == 0o750
    assert mode(base) == 0o640
    assert mode(override) == 0o640
