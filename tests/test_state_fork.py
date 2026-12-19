from __future__ import annotations

import hashlib
import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

import pytest

from simbox.cli import main
from simbox.errors import FabricError
from simbox.fabric import state_fork
from simbox.fabric.simstate import create_simstate
from simbox.fabric.state_fork import fork_simstate
from simbox.paths import SimboxPaths


@pytest.fixture
def parent(tmp_path: Path) -> tuple[Path, str]:
    archive = tmp_path / "seed.simstate"
    create_simstate(
        archive,
        name="seed",
        bundle_id="com.example.demo",
        files_map={"Documents/value": b"original"},
    )
    return archive, hashlib.sha256(archive.read_bytes()).hexdigest()


def test_cli_isolation(
    parent: tuple[Path, str],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    archive, digest = parent
    monkeypatch.setenv("SIMBOX_HOME", str(tmp_path))
    args = ["state", "fork", str(archive), "--json", "--parent-sha256", digest, "--name"]
    root = tmp_path / "state-forks"
    for name in ("a", "b"):
        assert main([*args, name]) == 0
        result = json.loads(capsys.readouterr().out)
        assert result.pop("ok") is True
        assert result == json.loads((root / name / "fork.json").read_text())
        assert result["workspace"] == str(root / name)
        assert result["parent_sha256"] == digest
        assert result["restore_method"] == "simstate-extract"
    (root / "a/files/Documents/value").write_bytes(b"changed")
    assert (root / "b/files/Documents/value").read_bytes() == b"original"
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == digest
    archive.write_bytes(b"tampered")
    assert main([*args, "c"]) != 0
    error = json.loads(capsys.readouterr().out)
    assert error["ok"] is False and "SHA-256 mismatch" in error["error"]
    assert sorted(p.name for p in root.iterdir()) == ["a", "b"]


def test_concurrent_publication(
    parent: tuple[Path, str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    archive, digest = parent
    barrier = Barrier(2)
    rename = state_fork.try_rename_noreplace

    def race(src: Path, dst: Path) -> bool | None:
        barrier.wait(timeout=10)
        return rename(src, dst)

    monkeypatch.setattr(state_fork, "try_rename_noreplace", race)
    with ThreadPoolExecutor(max_workers=2) as pool:
        attempts = [
            pool.submit(
                fork_simstate,
                SimboxPaths(home=tmp_path),
                archive,
                name="same",
                parent_sha256=digest,
            )
            for _ in range(2)
        ]
    errors = [f.exception() for f in attempts if f.exception()]
    assert len(errors) == 1 and isinstance(errors[0], FabricError)
    assert "already exists" in str(errors[0])
    root = tmp_path / "state-forks"
    assert list(root.iterdir()) == [root / "same"]
    assert (root / "same/files/Documents/value").read_bytes() == b"original"


@pytest.mark.parametrize("corrupt", [True, False])
def test_cleanup(
    parent: tuple[Path, str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch, corrupt: bool
) -> None:
    archive, digest = parent
    if corrupt:
        archive.write_bytes(b"invalid")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    else:
        monkeypatch.setattr(state_fork, "try_rename_noreplace", lambda *_: None)
    with pytest.raises(FabricError):
        fork_simstate(SimboxPaths(home=tmp_path), archive, name="failed", parent_sha256=digest)
    assert not list((tmp_path / "state-forks").iterdir())


def test_source_replacement_after_digest_check(
    parent: tuple[Path, str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    archive, digest = parent
    original = state_fork.ensure_free_disk_space

    def replace_source(root: Path, size: int) -> None:
        original(root, size)
        archive.write_bytes(b"replacement")

    monkeypatch.setattr(state_fork, "ensure_free_disk_space", replace_source)
    result = fork_simstate(SimboxPaths(home=tmp_path), archive, name="child", parent_sha256=digest)
    assert (result.workspace / "files/Documents/value").read_bytes() == b"original"


def test_reject_unsafe_destinations(parent: tuple[Path, str], tmp_path: Path) -> None:
    archive, digest = parent
    paths = SimboxPaths(home=tmp_path)
    with pytest.raises(FabricError, match="Unsafe fork name"):
        fork_simstate(paths, archive, name="../escape", parent_sha256=digest)
    outside = tmp_path / "outside"
    outside.mkdir()
    (tmp_path / "state-forks").symlink_to(outside)
    with pytest.raises(FabricError, match="symlink"):
        fork_simstate(paths, archive, name="child", parent_sha256=digest)
    assert not list(outside.iterdir())
