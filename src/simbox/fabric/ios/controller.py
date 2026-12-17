"""Linux controller for a pre-authorized, pinned Mac with a reviewed source checkout."""

from __future__ import annotations

import hashlib
import re
import shlex
import shutil
import tempfile
from pathlib import Path
from typing import Any

from simbox.core.fs import (
    atomic_write_json,
    ensure_free_disk_space,
    fsync_dir,
    read_bounded_regular_bytes,
)
from simbox.core.validate import strict_json_loads
from simbox.errors import FabricError, SshError
from simbox.fabric.ios.ipa import MAX_IPA
from simbox.ssh import GuestSshClient, SshConfig


def remote_export(
    home: Path,
    mac: str,
    plan: dict[str, Any],
    project: Path,
    team: str,
    profile: str,
    *,
    dry_run: bool,
) -> dict[str, Any]:
    user, _, host = mac.partition("@")
    config = SshConfig(
        host=host,
        user=user,
        port=22,
        multiplex=False,
        require_known_host=True,
        known_hosts_file=Path.home() / ".ssh" / "known_hosts",
    )
    if dry_run:
        return dict(plan, transport="ssh", checkout="~/simbox-source")
    if not shutil.which("ssh"):
        raise FabricError("Install OpenSSH to drive the Mac")
    client = GuestSshClient(config)
    args = shlex.join(
        [
            "physical-ios",
            "export",
            "--project",
            str(project),
            "--scheme",
            plan["scheme"],
            "--bundle-id",
            plan["bundle"],
            "--revision",
            plan["revision"],
            "--method",
            plan["method"],
            "--team",
            team,
            "--profile",
            profile,
            "--json",
        ]
    )
    command = (
        'cd "$HOME/simbox-source" && SIMBOX_HOME="$HOME/.local/share/simbox" '
        'exec "$HOME/.local/bin/simbox" ' + args
    )
    root = (home / "physical-ios").absolute()
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    ensure_free_disk_space(root, MAX_IPA + (16 << 20))
    with tempfile.TemporaryDirectory(dir=root) as temp:
        stage = Path(temp)
        response = stage / "response"
        try:
            client.run_stdout_to_file(command, response, max_bytes=8192, timeout=3900)
            receipt = strict_json_loads(response.read_text(encoding="utf8"))
            if (
                not isinstance(receipt, dict)
                or receipt.get("ok") is not True
                or receipt.get("exported") is not True
                or receipt.get("uploaded") is not False
                or receipt.get("dry_run") is not False
                or any(
                    receipt.get(k) != plan[k]
                    for k in ("revision", "method", "bundle", "scheme", "signing")
                )
                or not re.fullmatch("[a-f0-9]{32}", receipt["export_id"])
                or not re.fullmatch("[a-f0-9]{64}", receipt["sha256"])
                or not re.fullmatch(r"[0-9]{1,12}(?:\.[0-9]{1,6}){0,2}", receipt["build"])
                or not re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,2}", receipt["xcode"])
            ):
                raise ValueError
            run = receipt["export_id"]
            result = stage / "result"
            result.mkdir(mode=0o700)
            ipa = result / "app.ipa"
            client.run_stdout_to_file(
                f'cat "$HOME/.local/share/simbox/physical-ios/exports/{run}/app.ipa"',
                ipa,
                max_bytes=MAX_IPA,
                timeout=300,
            )
        except (SshError, KeyError, ValueError, TypeError) as exc:
            raise FabricError(
                "Mac export or transfer failed. Check the Mac before retrying.",
                hint="Check the SSH host key, checkout, signing setup and local Mac export.",
            ) from exc
        if (
            hashlib.sha256(read_bounded_regular_bytes(ipa, MAX_IPA)).hexdigest()
            != receipt["sha256"]
        ):
            raise FabricError("Transferred IPA digest mismatch")
        manifest = dict(
            plan,
            dry_run=False,
            exported=True,
            export_id=run,
            sha256=receipt["sha256"],
            xcode=receipt["xcode"],
            build=receipt["build"],
            transport="ssh",
        )
        atomic_write_json(result / "manifest.json", manifest, mode=0o600)
        dest = root / run
        result.rename(dest)
        fsync_dir(root)
    return dict(manifest, artifact=str(dest / "app.ipa"))
