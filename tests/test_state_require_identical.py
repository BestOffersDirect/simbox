from __future__ import annotations

import json
from pathlib import Path

import pytest

from simbox.cli import main as cli_main
from simbox.fabric.simstate import create_simstate


def test_state_diff_require_identical(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    baseline, copy, changed = (
        tmp_path / f"{name}.simstate" for name in ("base", "copy", "changed")
    )
    for path, value in ((baseline, 1), (copy, 1), (changed, True)):
        create_simstate(
            path, name=path.stem, bundle_id="com.example.demo", defaults={"pending": value}
        )

    args = ["state", "diff", str(baseline)]
    assert cli_main([*args, str(copy), "--require-identical", "--json"]) == 0
    match = json.loads(capsys.readouterr().out)
    assert match["ok"] and match["diff"]["identical"]

    assert cli_main([*args, str(changed), "--json"]) == 0
    normal = json.loads(capsys.readouterr().out)
    assert normal["ok"] and not normal["diff"]["identical"]
    assert cli_main([*args, str(changed), "--require-identical", "--json"]) == 1
    failure = json.loads(capsys.readouterr().out)
    assert not failure["ok"] and failure["type"] == "StateMismatch" and failure["error"]
    assert failure["diff"] == normal["diff"]
    assert failure["diff"]["defaults_changed"] == ["pending"]
    assert cli_main([*args, str(changed), "--require-identical"]) == 1
    assert "1 defaults" in capsys.readouterr().out

    changed.write_bytes(b"invalid archive")
    assert cli_main([*args, str(changed), "--require-identical", "--json"]) == 1
    invalid = json.loads(capsys.readouterr().out)
    assert invalid["type"] == "FabricError" and "diff" not in invalid
