"""Bounded, redacted process boundary for local USB operations."""

from __future__ import annotations

import fcntl
import os
import platform
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any

from simbox.core.fs import (
    atomic_write_json,
    atomic_write_text,
    ensure_free_disk_space,
    read_bounded_regular_bytes,
)
from simbox.core.subproc import c_locale_env, run_process_group_bounded
from simbox.core.validate import strict_json_loads
from simbox.errors import FabricError, SimboxError
from simbox.fabric.ios import bridge
from simbox.fabric.ios.ipa import MAX_IPA, inspect_ipa, private_root, validate_identity

_TRUST = ("usb", "lockdown", "paired", "target", "ios")
_LAUNCH = ("developer", "tunnel", "rsd", "app_service", "stdio", "launch")


def _invoke(python: Path, work: Path, req: dict[str, Any]) -> dict[str, Any]:
    if not sys.platform.startswith("linux"):
        raise FabricError("The USB bridge requires Linux")
    if not python.is_absolute() or not shutil.which(str(python)):
        if req["action"] == "probe":
            return {"stage": "helper"}
        raise FabricError(
            "Supply --python with the absolute path of the trusted helper interpreter",
            hint=f"Install pymobiledevice3=={bridge.VERSION} in its own venv.",
        )
    atomic_write_json(work / "request.json", req, mode=0o600)
    env = c_locale_env({"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin"})
    try:
        rc, out, _, truncated, _ = run_process_group_bounded(
            [str(python), "-I", str(Path(bridge.__file__).resolve())],
            cwd=work,
            env=env,
            timeout_seconds=35 if req["action"] == "probe" else 300,
            max_stream_bytes=4096,
        )
        if rc or truncated:
            raise ValueError
        result = strict_json_loads(out)
        if not isinstance(result, dict) or result.get("stage") not in (*bridge.STAGES, "done"):
            raise ValueError
        if any(
            type(v) is not bool for k, v in result.items() if k not in ("stage", "ios", "target")
        ):
            raise ValueError
        for key, pattern in (
            ("target", "[a-f0-9]{64}"),
            ("ios", r"[0-9]{1,3}(?:\.[0-9]{1,3}){1,2}"),
        ):
            if key in result and not re.fullmatch(pattern, result[key]):
                raise ValueError
        return result
    except (SimboxError, ValueError, TypeError, OSError, RecursionError) as exc:
        if req["action"] == "probe":
            return {"stage": "bridge"}
        raise FabricError(
            "USB bridge failed or timed out. Device effects are uncertain.",
            hint="Check the phone before retrying. Never retry installation blindly.",
        ) from exc


def _probe_receipt(
    receipt: dict[str, Any], report: dict[str, Any], target: Path, pin: bool
) -> dict[str, Any]:
    """Publish only allowlisted observations. An advertisement is never execution."""
    stage = report["stage"]
    trusted = all(report.get(k) for k in _TRUST)
    if stage not in ("done", "developer", "proxy", "locked", "tunnel", "rsd", "services") or any(
        report.get(k) for k in ("attempted", "installed", "verified")
    ):
        trusted = False
    can_install = trusted and bool(report.get("proxy") and report.get("unlocked"))
    can_run = can_install and stage == "done" and all(report.get(k) for k in _LAUNCH)
    if stage == "done" and not can_run:
        stage = "bridge"
        trusted = can_install = False
    save = pin and trusted and report.get("proxy") is True
    if save:
        atomic_write_text(target, report["target"], mode=0o600)
    if trusted:
        receipt.update(provenance="physical-device", ios=report["ios"])
    capabilities = {
        key: report.get(field)
        for key, field in (
            ("usbmuxd", "usb"),
            ("pairing", "paired"),
            ("lockdown", "lockdown"),
            ("developer_mode", "developer"),
            ("unlocked", "unlocked"),
            ("installation_proxy", "proxy"),
            ("tunnel", "tunnel"),
            ("rsd", "rsd"),
            ("app_service", "app_service"),
            ("stdio", "stdio"),
        )
    }
    advertised = {
        key: ("advertised" if report[key] else "not-advertised") if key in report else "unknown"
        for key in ("launch", "screenshot", "logs", "test_manager")
    }
    if not can_run:
        receipt.update(
            error=bridge.STAGES.get(
                stage, "USB helper failed, timed out or returned invalid evidence."
            ),
            type="ProbeError",
            failure_class=stage,
        )
    return dict(
        receipt,
        ok=can_run,
        stage=stage,
        pin_saved=save,
        required_helper=bridge.VERSION,
        paired=report.get("paired"),
        install_ready=can_install,
        run_ready=can_run,
        capabilities=capabilities,
        advertised=advertised,
        installed=False,
        verified=False,
        **capabilities,
    )


def device_action(
    home: Path,
    action: str,
    *,
    python: Path | None = None,
    pin: bool = False,
    ipa: Path | None = None,
    bundle: str = "",
    digest: str = "",
    revision: str = "",
    confirm: bool = False,
    dry_run: bool = False,
    require_probe_revision: bool = False,
) -> dict[str, Any]:
    if any(type(flag) is not bool for flag in (confirm, pin, dry_run, require_probe_revision)):
        raise FabricError("Expected explicit boolean USB options")
    if action not in ("probe", "install", "manual", "run"):
        raise FabricError("Unknown USB action")
    if action == "probe" and (ipa is not None or dry_run or confirm):
        raise FabricError("Probe does not accept install options")
    if action != "probe":
        validate_identity(bundle, revision)
        if ipa is None or ipa.suffix != ".ipa" or not re.fullmatch("[0-9a-f]{64}", digest):
            raise FabricError("Provide a device .ipa and the trusted lowercase SHA-256")
        if confirm == dry_run:
            raise FabricError("Choose exactly one of --dry-run or --confirm-install")
    root = private_root(home)
    ensure_free_disk_space(root, (MAX_IPA if ipa else 0) + (16 << 20))
    with tempfile.TemporaryDirectory(dir=root) as temp:
        work = Path(temp)
        req: dict[str, Any] = {"action": action}
        receipt: dict[str, Any] = {
            "action": action,
            "host": sys.platform,
            "arch": platform.machine(),
            "provenance": "external-provider",
            "installed": False,
            "verified": False,
            "dry_run": dry_run,
        }
        if ipa is not None:
            app = inspect_ipa(
                ipa,
                work,
                bundle,
                expected=digest,
                probe_revision=revision if require_probe_revision else None,
            )
            if action == "manual" and not app.sharing:
                raise FabricError("Manual verification needs the test app's shared Documents")
            req.update(bundle=bundle, build=app.build, digest=digest, devices=app.devices)
            receipt.update(bundle=bundle, build=app.build, sha256=digest, revision=revision)
            if dry_run:
                return dict(receipt, ok=True, stage="preflight")
        target = root / "target"
        fd = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as exc:
                raise FabricError("Another USB operation is in progress") from exc
            if action != "probe":
                try:
                    req["target"] = read_bounded_regular_bytes(target, 64).decode("ascii")
                except (OSError, UnicodeError) as exc:
                    raise FabricError("Pin one phone first with physical-ios probe --pin") from exc
            report = _invoke(python or root / "venv/bin/python", work, req)
            if action == "probe":
                return _probe_receipt(receipt, report, target, pin)
            stage = report["stage"]
            if not all(report.get(k) for k in (*_TRUST, "proxy")):
                raise FabricError(bridge.STAGES.get(stage, "Incomplete USB attestation"))
            receipt.update(
                ios=report["ios"],
                helper=bridge.VERSION,
                paired=True,
                developer_mode=report.get("developer", False),
                installation_proxy=True,
                unlocked=report.get("unlocked", False),
            )
            receipt["provenance"] = "physical-device"
            if stage != "done":
                raise FabricError(
                    bridge.STAGES[stage],
                    hint="Check the phone before retrying." if report.get("attempted") else None,
                )
            verified = action != "install"
            if (
                report["target"] != req["target"]
                or not report.get("unlocked")
                or (verified and not report.get("developer"))
                or (action == "run" and not all(report.get(k) for k in _LAUNCH))
                or not report.get("installed")
                or report.get("verified", False) != verified
                or not report.get("attempted")
            ):
                raise FabricError("Incomplete installation evidence. Inspect the phone.")
            receipt.update(
                installed=True,
                verified=verified,
                evidence={"run": "app-stdio", "manual": "app-documents", "install": "version"}[
                    action
                ],
            )
            return dict(receipt, ok=True, stage=stage)
        finally:
            os.close(fd)
