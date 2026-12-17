"""Local, manual-signing Xcode archive and export. No registration or upload."""

from __future__ import annotations

import hashlib
import os
import plistlib
import re
import secrets
import shutil
import tempfile
from pathlib import Path
from typing import Any

from simbox.core.fs import (
    atomic_write_bytes,
    atomic_write_json,
    ensure_free_disk_space,
)
from simbox.core.subproc import c_locale_env, run_process_group_bounded
from simbox.errors import FabricError, SimboxError
from simbox.fabric.darwin_host import probe_darwin_hardware_provenance
from simbox.fabric.ios.export_support import (
    BUILD_TIMEOUT,
    CHECK_TIMEOUT,
    check_export_volume,
    publish_export,
)
from simbox.fabric.ios.ipa import inspect_ipa, private_root, validate_identity


def _command(argv: list[str], stage: str, *, logs: bool = False) -> str:
    executable = shutil.which(argv[0], path="/usr/bin:/bin")
    if not executable:
        raise FabricError(f"Missing Mac tool for {stage}")
    env = c_locale_env(
        {key: os.environ[key] for key in ("HOME", "USER", "LOGNAME", "TMPDIR") if key in os.environ}
    )
    env["PATH"] = "/usr/bin:/bin:/usr/sbin:/sbin"
    try:
        rc, out, _, cut, _ = run_process_group_bounded(
            [executable, *argv[1:]],
            cwd=None,
            env=env,
            timeout_seconds=BUILD_TIMEOUT if logs else CHECK_TIMEOUT,
            max_stream_bytes=65536,
        )
    except SimboxError as exc:
        raise FabricError(f"Mac {stage} failed or timed out") from exc
    if rc or (cut and not logs):
        raise FabricError(
            f"Mac {stage} failed",
            hint="Check Xcode, local signing assets and the shared scheme on the Mac.",
        )
    return out


def _source(revision: str, project: Path, scheme: str) -> None:
    if _command(
        ["git", "rev-parse", "--verify", "HEAD"], "revision"
    ).strip() != revision or _command(
        ["git", "status", "--porcelain", "--untracked-files=normal"], "clean checkout"
    ):
        raise FabricError("Use a clean Mac checkout at the requested revision")
    for path in (
        project / "project.pbxproj",
        project / "xcshareddata" / "xcschemes" / f"{scheme}.xcscheme",
    ):
        if not path.is_file() or path.resolve() != Path.cwd() / path:
            raise FabricError("Expected a regular project and shared scheme in the checkout")
        _command(["git", "ls-files", "--error-unmatch", "--", str(path)], "tracked project")


def export_app(
    home: Path,
    project: Path,
    scheme: str,
    bundle: str,
    revision: str,
    team: str,
    profile: str,
    method: str,
    *,
    dry_run: bool,
    mac: str | None = None,
) -> dict[str, Any]:
    validate_identity(bundle, revision)
    if (
        method not in ("debugging", "app-store-connect")
        or not re.fullmatch("[A-Z0-9]{10}", team)
        or not re.fullmatch(r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", profile)
        or not re.fullmatch("[A-Za-z0-9][A-Za-z0-9_-]{0,100}", scheme)
        or project.suffix != ".xcodeproj"
        or project.is_absolute()
        or any(
            not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,150}", p) or ".." in p
            for p in project.parts
        )
    ):
        raise FabricError("Invalid project, scheme, method, team ID or provisioning UUID")
    store = method == "app-store-connect"
    signing = "Apple Distribution" if store else "Apple Development"
    options = {
        "method": method,
        "destination": "export",
        "teamID": team,
        "signingStyle": "manual",
        "signingCertificate": signing,
        "provisioningProfiles": {bundle: profile},
        "manageAppVersionAndBuildNumber": False,
        "stripSwiftSymbols": True,
    }
    result: dict[str, Any] = {
        "ok": True,
        "method": method,
        "bundle": bundle,
        "revision": revision,
        "scheme": scheme,
        "project": str(project),
        "signing_sha256": hashlib.sha256(f"{team}:{profile.lower()}".encode()).hexdigest(),
        "dry_run": dry_run,
        "uploaded": False,
        "exported": False,
        "destination": "generic/platform=iOS",
        "signing": signing,
    }
    if mac is not None:
        from simbox.fabric.ios.controller import remote_export

        return remote_export(home, mac, result, project, team, profile, dry_run=dry_run)
    if dry_run:
        return result
    if not probe_darwin_hardware_provenance().is_genuine_apple_hardware:
        raise FabricError("Export requires an authorized Apple hardware Mac with Xcode")
    root = private_root(home) / "exports"
    root.mkdir(exist_ok=True, mode=0o700)
    if root.is_symlink() or root.stat().st_mode & 0o077 or root.stat().st_uid != os.getuid():
        raise FabricError("Expected a private export directory")
    ensure_free_disk_space(root, 5 << 30)
    check_export_volume(root)
    _source(revision, project, scheme)
    version = _command(["xcodebuild", "-version"], "Xcode version")
    match = re.search(r"^Xcode ([0-9]+(?:\.[0-9]+){0,2})$", version, re.MULTILINE)
    if not match:
        raise FabricError("Unknown Xcode version")
    run = secrets.token_hex(16)
    with tempfile.TemporaryDirectory(dir=root) as temp:
        stage = Path(temp)
        archive = stage / "app.xcarchive"
        exported = stage / "ipa"
        plist = stage / "ExportOptions.plist"
        atomic_write_bytes(plist, plistlib.dumps(options), mode=0o600)
        _command(
            [
                "xcodebuild",
                "-project",
                str(project),
                "-scheme",
                scheme,
                "-configuration",
                "Release",
                "-destination",
                result["destination"],
                "-derivedDataPath",
                str(stage / "DerivedData"),
                "-archivePath",
                str(archive),
                "-disableAutomaticPackageResolution",
                "archive",
                "CODE_SIGN_STYLE=Manual",
                f"SIMBOX_SOURCE_REVISION={revision}",
                f"DEVELOPMENT_TEAM={team}",
                f"PRODUCT_BUNDLE_IDENTIFIER={bundle}",
                f"CODE_SIGN_IDENTITY={signing}",
                f"PROVISIONING_PROFILE_SPECIFIER={profile}",
            ],
            "archive",
            logs=True,
        )
        _command(
            [
                "xcodebuild",
                "-exportArchive",
                "-archivePath",
                str(archive),
                "-exportPath",
                str(exported),
                "-exportOptionsPlist",
                str(plist),
            ],
            "export",
            logs=True,
        )
        files = list(exported.glob("*.ipa"))
        if len(files) != 1:
            raise FabricError("Expected exactly one exported IPA")
        check = stage / "verify"
        check.mkdir()
        app = inspect_ipa(files[0], check, bundle, store=store, extract=True)
        if (
            app.team != team
            or not isinstance(app.profile, str)
            or app.profile.lower() != profile.lower()
        ):
            raise FabricError("Xcode selected an unexpected team or provisioning profile")
        payload = next((check / "Payload").glob("*.app"))
        requirement = (
            f'anchor apple generic and identifier "{bundle}" '
            f'and certificate leaf[subject.OU] = "{team}"'
        )
        _command(
            ["codesign", "--verify", "--strict", "--deep", f"-R={requirement}", str(payload)],
            "exported signature verification",
        )
        _source(revision, project, scheme)
        result.update(
            exported=True,
            provenance="apple-hardware",
            xcode=match[1],
            build=app.build,
            sha256=app.digest,
            export_id=run,
            artifact=str(root / run / "app.ipa"),
        )
        publish = stage / "result"
        publish.mkdir(mode=0o700)
        (check / "app.ipa").rename(publish / "app.ipa")
        archive.rename(publish / "app.xcarchive")
        atomic_write_json(
            publish / "manifest.json",
            {k: v for k, v in result.items() if k != "artifact"},
            mode=0o600,
        )
        publish_export(publish, root / run)
    return result
