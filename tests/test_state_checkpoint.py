from __future__ import annotations

import hashlib
import json
import plistlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

import pytest

from simbox.cli import main
from simbox.errors import FabricError
from simbox.fabric import state_fork
from simbox.fabric.simstate import (
    SimstateEnvironment,
    SimstateFixture,
    SyntheticKeychainItem,
    create_simstate,
    diff_simstates,
    extract_simstate,
    load_simstate,
)
from simbox.fabric.state_fork import checkpoint_simstate, fork_simstate
from simbox.paths import SimboxPaths


def test_checkpoint_roundtrip(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv("SIMBOX_HOME", str(tmp_path))
    parent = tmp_path / "seed.simstate"
    seed = create_simstate(
        parent,
        name="seed",
        bundle_id="com.example.demo",
        files_map={"Documents/value": b"old"},
        defaults={"blob": b"data"},
        permissions={"camera": "grant"},
        notes="test",
        source_device="demo",
        synthetic_keychain=(SyntheticKeychainItem("test", "user", "invented"),),
        environment=SimstateEnvironment(timezone="UTC"),
    )
    digest = hashlib.sha256(parent.read_bytes()).hexdigest()
    fork = fork_simstate(SimboxPaths(home=tmp_path), parent, name="child", parent_sha256=digest)
    dest = tmp_path / "result.simstate"
    args = [
        "state",
        "checkpoint",
        "child",
        str(dest),
        "--parent",
        str(parent),
        "--parent-sha256",
        digest,
        "--json",
    ]
    value = fork.workspace / "files/Documents/value"
    value.write_bytes(b"new")
    assert main(args) == 0
    output = capsys.readouterr().out
    assert "invented" not in output
    warning = json.loads(output)["warnings"][0]
    assert all(key in warning for key in ("v0.1.5", "v0.1.6", "parent_state_id", "parent_sha256"))
    child = load_simstate(dest)
    assert json.loads(output)["state_id"] == child.state_id != seed.state_id
    assert (child.parent_state_id, child.parent_sha256) == (seed.state_id, digest)
    assert child.defaults == seed.defaults and child.permissions == seed.permissions
    assert (
        child.synthetic_keychain == seed.synthetic_keychain
        and child.environment == seed.environment
    )
    assert child.notes == seed.notes and child.source_device == seed.source_device
    assert diff_simstates(parent, dest).modified_files == ("files/Documents/value",)
    extract_simstate(dest, tmp_path / "restored")
    assert (tmp_path / "restored/files/Documents/value").read_bytes() == b"new"
    assert dest.stat().st_mode & 0o777 == 0o400
    saved = dest.read_bytes()
    value.write_bytes(b"later")
    assert main(args) == 1
    assert not json.loads(capsys.readouterr().out)["ok"]
    assert dest.read_bytes() == saved and hashlib.sha256(parent.read_bytes()).hexdigest() == digest


@pytest.mark.parametrize("fault", ["digest", "fork.json", "state.json", "files", "inside", "none"])
def test_checkpoint_integrity(tmp_path: Path, fault: str) -> None:
    paths = SimboxPaths(home=tmp_path)
    parent = tmp_path / "parent"
    create_simstate(parent, name="seed", bundle_id="com.example.demo")
    digest = hashlib.sha256(parent.read_bytes()).hexdigest()
    workspace = fork_simstate(paths, parent, name="child", parent_sha256=digest).workspace
    dest = tmp_path / "out"
    if fault == "digest":
        digest = "0" * 64
    elif fault == "files":
        (workspace / "files").symlink_to(tmp_path)
    elif fault == "inside":
        dest = workspace / "out"
    elif fault != "none":
        (workspace / fault).write_text("{}")
    if fault == "none":
        checkpoint_simstate(paths, dest, name="child", parent=parent, parent_sha256=digest)
        assert diff_simstates(parent, dest).identical
    else:
        with pytest.raises(FabricError):
            checkpoint_simstate(paths, dest, name="child", parent=parent, parent_sha256=digest)
        assert not dest.exists()
    assert not list(tmp_path.glob(".checkpoint-*"))


@pytest.mark.parametrize(
    "entry",
    [
        "environment.json",
        "stray",
        "files/unsupported",
        "files/Documents/keychain.db",
        "files/Library/Preferences/com.example.demo.plist",
    ],
)
def test_checkpoint_rejects_ignored_edits(tmp_path: Path, entry: str) -> None:
    paths = SimboxPaths(home=tmp_path)
    parent = tmp_path / "parent"
    create_simstate(
        parent,
        name="seed",
        bundle_id="com.example.demo",
        defaults={"count": 2},
        redact=False,
        environment=SimstateEnvironment(timezone="UTC"),
    )
    digest = hashlib.sha256(parent.read_bytes()).hexdigest()
    workspace = fork_simstate(paths, parent, name="child", parent_sha256=digest).workspace
    edited = workspace / entry
    edited.parent.mkdir(parents=True, exist_ok=True)
    edited.write_bytes(b"edited")
    dest = tmp_path / "out"
    with pytest.raises(FabricError):
        checkpoint_simstate(paths, dest, name="child", parent=parent, parent_sha256=digest)
    assert not dest.exists() and edited.read_bytes() == b"edited"


@pytest.mark.parametrize("filename", ["com.example.demo.plist", "COM.example.Demo.PLIST"])
def test_checkpoint_rejects_edits_hidden_by_redaction(tmp_path: Path, filename: str) -> None:
    paths = SimboxPaths(home=tmp_path)
    parent = tmp_path / "parent"
    member = f"Library/Preferences/{filename}"
    create_simstate(
        parent,
        name="seed",
        bundle_id="com.example.demo",
        defaults={"count": 2},
        files_map={member: plistlib.dumps({"auth_token": "synthetic-seed"})},
    )
    digest = hashlib.sha256(parent.read_bytes()).hexdigest()
    workspace = fork_simstate(paths, parent, name="child", parent_sha256=digest).workspace
    prefs = workspace / "files" / member
    assert plistlib.loads(prefs.read_bytes()) == {"auth_token": "[REDACTED]"}
    unedited = tmp_path / "unedited"
    checkpoint_simstate(paths, unedited, name="child", parent=parent, parent_sha256=digest)
    assert diff_simstates(parent, unedited).identical

    edit = plistlib.dumps({"auth_token": "synthetic-edit"})
    prefs.write_bytes(edit)
    dest = tmp_path / "out"
    with pytest.raises(FabricError, match="overridden by parent defaults") as error:
        checkpoint_simstate(paths, dest, name="child", parent=parent, parent_sha256=digest)
    assert "synthetic-edit" not in str(error.value)
    assert not dest.exists() and not list(tmp_path.glob(".checkpoint-*"))
    assert prefs.read_bytes() == edit
    assert hashlib.sha256(parent.read_bytes()).hexdigest() == digest


def test_checkpoint_interruption_and_race(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    paths = SimboxPaths(home=tmp_path)
    parent = tmp_path / "parent"
    create_simstate(
        parent,
        name="seed",
        bundle_id="com.example.demo",
        files_map={"Documents/value": b"original"},
    )
    digest = hashlib.sha256(parent.read_bytes()).hexdigest()
    dest = tmp_path / "out"
    for name in ("one", "two"):
        fork = fork_simstate(paths, parent, name=name, parent_sha256=digest)
        (fork.workspace / "files/Documents/value").write_text(name)

    def publish(name: str) -> bool:
        try:
            checkpoint_simstate(paths, dest, name=name, parent=parent, parent_sha256=digest)
        except FabricError as error:
            if "already exists" not in str(error):
                raise
            return False
        return True

    def interrupt(src: Path, dst: Path) -> bool:
        assert dst == dest and load_simstate(src).parent_sha256 == digest
        raise KeyboardInterrupt

    with monkeypatch.context() as patch:
        patch.setattr(state_fork, "try_rename_noreplace", interrupt)
        with pytest.raises(KeyboardInterrupt):
            publish("one")
    assert not dest.exists() and not list(tmp_path.glob(".checkpoint-*"))
    barrier = Barrier(2)
    rename = state_fork.try_rename_noreplace

    def race(src: Path, dst: Path) -> bool | None:
        barrier.wait(timeout=10)
        return rename(src, dst)

    monkeypatch.setattr(state_fork, "try_rename_noreplace", race)
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(publish, ("one", "two")))
    assert sum(results) == 1
    extract_simstate(dest, tmp_path / "restored")
    assert (tmp_path / "restored/files/Documents/value").read_text() == (
        "one" if results[0] else "two"
    )
    assert hashlib.sha256(parent.read_bytes()).hexdigest() == digest


@pytest.mark.parametrize(
    "lineage",
    [
        {"parent_sha256": None},
        {"parent_state_id": None, "parent_sha256": None},
        {"parent_state_id": "seed"},
        {"parent_sha256": "a" * 64},
        {"parent_state_id": "seed", "parent_sha256": "invalid"},
    ],
)
def test_invalid_lineage(tmp_path: Path, lineage: dict[str, str | None]) -> None:
    seed = create_simstate(tmp_path / "seed", name="seed", bundle_id="com.example.demo")
    manifest = seed.to_dict()
    assert "parent_state_id" not in manifest and "parent_sha256" not in manifest
    with pytest.raises(FabricError):
        SimstateFixture.from_dict({**manifest, **lineage})


@pytest.mark.parametrize("json_mode", [True, False])
def test_checkpoint_warning_before_write(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    json_mode: bool,
) -> None:
    monkeypatch.setenv("SIMBOX_HOME", str(tmp_path))
    dest = tmp_path / "child"
    args = [
        "state",
        "checkpoint",
        "missing",
        str(dest),
        "--parent",
        "seed",
        "--parent-sha256",
        "a" * 64,
    ]
    if json_mode:
        args.append("--json")
    assert main(args) == 1
    output = capsys.readouterr()
    assert all(text in output.err for text in ("v0.1.5", "v0.1.6", "Keep the original"))
    assert not dest.exists()
    if json_mode:
        assert json.loads(output.out)["type"] == "FabricError"
