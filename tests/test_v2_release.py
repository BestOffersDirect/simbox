"""Exercise the actual artifact selection and checksum steps with synthetic builds."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any

import pytest
import yaml

WORKFLOWS = Path(__file__).resolve().parents[1] / ".github/workflows"
TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin")


def jobs(workflow: str) -> dict[str, Any]:
    return yaml.safe_load((WORKFLOWS / workflow).read_text())["jobs"]


def test_native_python_and_uninstalled_source_versions_match(tmp_path: Path) -> None:
    root = WORKFLOWS.parents[1]
    cargo = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]
    project = tomllib.loads((root / "pyproject.toml").read_text())["project"]
    # Keep both editable installs and src/simbox.egg-info out of the import path.
    package = tmp_path / "simbox"
    package.mkdir()
    shutil.copyfile(root / "src/simbox/__init__.py", package / "__init__.py")
    source = subprocess.check_output(
        [sys.executable, "-E", "-S", "-c", "import simbox; print(simbox.get_version())"],
        cwd=tmp_path,
        timeout=10,
        text=True,
    )
    assert source.strip() == project["version"] == cargo["version"]


def promote(root: Path, version: str) -> int:
    steps = jobs("release.yml")["build-and-verify"]["steps"]
    step = next(s for s in steps if "diff - SHA256SUMS.txt" in s.get("run", ""))
    return subprocess.run(
        ["bash", "-ec", step["run"]],
        env={**os.environ, "GITHUB_REF_NAME": version},
        cwd=root,
        timeout=5,
        check=False,
    ).returncode


def test_python_only_maintenance_release(tmp_path: Path) -> None:
    dist = tmp_path / "dist"
    dist.mkdir()
    wheel = dist / "simbox-0.1.7-py3-none-any.whl"
    wheel.write_bytes(b"pure")
    assert promote(tmp_path, "v0.1.7") == 0
    assert wheel.name in (dist / "SHA256SUMS.txt").read_text()


@pytest.mark.parametrize(
    ("responses", "success", "requests"),
    [
        (["complete"], True, 1),
        (["404", "partial", "complete"], True, 3),
        (["503", "complete"], True, 2),
        (["429", "complete"], False, 1),
        (["partial"], False, 6),
        (["partial", "other_only"], False, 6),
        (["wrong", "complete"], False, 1),
        (["duplicate", "complete"], False, 1),
        (["invalid"], False, 1),
    ],
)
def test_pypi_verification(
    tmp_path: Path, responses: list[str], success: bool, requests: int
) -> None:
    workflow = jobs("release.yml")
    steps = workflow["publish-pypi"]["steps"]
    publisher = next(s for s in steps if "gh-action-pypi-publish" in s.get("uses", ""))
    assert publisher["with"]["skip-existing"] is True
    assert workflow["verify-install"]["needs"] == "publish-pypi"
    verify = next(s for s in steps if s.get("name") == "Verify published PyPI file digests")
    dist = tmp_path / "dist"
    dist.mkdir()
    files = []
    for name in ("simbox-0.2.1-py3-none-any.whl", "simbox-0.2.1.tar.gz"):
        (dist / name).write_bytes(name.encode())
        files.append(
            {"filename": name, "digests": {"sha256": hashlib.sha256(name.encode()).hexdigest()}}
        )
    wrong = {"filename": files[1]["filename"], "digests": {"sha256": "0" * 64}}
    for key, urls in {
        "complete": files,
        "partial": files[:1],
        "other_only": files[1:],
        "wrong": [wrong],  # The missing wheel must not hide the sdist mismatch.
        "duplicate": [*files, wrong],
    }.items():
        (tmp_path / key).write_text(json.dumps({"urls": urls}))
    (tmp_path / "invalid").write_text("{")
    # Replay snapshots without network access or real backoff. Repeat the last
    # response to exercise exhaustion even when PyPI keeps serving stale data.
    stub = """
    exec 3<queue
    sleep() { :; }
    curl() {
        echo "$@" >> requests
        read -r response <&3 || response=$LAST_RESPONSE
        if [[ $response == [0-9][0-9][0-9] ]]; then echo "$response"; return; fi
        cp "$response" published.json
        echo 200
    }
    """
    (tmp_path / "queue").write_text("\n".join(responses) + "\n")
    result = subprocess.run(
        ["bash", "-ec", stub + verify["run"]],
        env={
            "PATH": os.environ["PATH"],
            "LC_ALL": "C",
            "GITHUB_REF_NAME": "v0.2.1",
            "LAST_RESPONSE": responses[-1],
        },
        cwd=tmp_path,
        timeout=5,
        check=False,
    )
    assert (result.returncode == 0) == success
    calls = (tmp_path / "requests").read_text().splitlines()
    assert len(calls) == requests
    assert all("https://pypi.org/pypi/simbox/0.2.1/json" in call for call in calls)


@pytest.mark.parametrize("fault", ["none", "tamper", "missing", "version", "extra", "manifest"])
def test_promote_verified_nightly(tmp_path: Path, fault: str) -> None:
    nightly = tmp_path / "nightly"
    nightly.mkdir()
    dist = tmp_path / "dist"
    dist.mkdir()
    (dist / "simbox-0.2.0.tar.gz").write_bytes(b"sdist")
    (dist / "simbox-0.2.0-py3-none-any.whl").write_bytes(b"pure")
    workflow = jobs("v2-nightly.yml")
    matrix = workflow["native"]["strategy"]["matrix"]["include"]
    assert {row["target"] for row in matrix} == set(TARGETS)
    for target in TARGETS:
        (nightly / f"simbox-{target}").write_bytes(target.encode())
        (nightly / f"simbox-0.2.0-py3-none-{target}.whl").write_bytes(b"mixed")
    bundle = next(s for s in workflow["bundle"]["steps"] if "run" in s)
    subprocess.run(["bash", "-ec", bundle["run"]], cwd=nightly, timeout=5, check=True)
    binary = nightly / f"simbox-{TARGETS[0]}"
    if fault == "missing":
        binary.unlink()
    elif fault == "tamper":
        binary.write_bytes(b"changed")
    elif fault == "extra":
        (nightly / "simbox-0.2.0-extra.whl").write_bytes(b"extra")
    elif fault == "manifest":
        (nightly / "SHA256SUMS.txt").write_bytes(b"")
    tag = "v0.2.1" if fault == "version" else "v0.2.0"
    assert (promote(tmp_path, tag) == 0) == (fault == "none")
    if fault == "none":
        assert len((dist / "SHA256SUMS.txt").read_text().splitlines()) == 8
        assert (dist / binary.name).read_bytes() == binary.read_bytes()
    else:
        assert not (dist / binary.name).exists()
