"""Bounded preflight of unchanged, single-target Xcode device exports.

Only codesign on the exporting Mac and the device evaluate Apple code trust.
"""

from __future__ import annotations

import hashlib
import io
import plistlib
import re
import shutil
import stat
import struct
import sys
import unicodedata
import zipfile
import zlib
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from xml.parsers.expat import ExpatError

from simbox.core.fs import atomic_write_bytes, read_bounded_regular_bytes
from simbox.core.subproc import c_locale_env, run_process_group_bounded
from simbox.core.validate import has_control_chars
from simbox.errors import FabricError

MAX_IPA = 256 << 20
MAX_EXPANDED = 1 << 30


@dataclass(frozen=True)
class DeviceApp:
    bundle: str
    build: str
    digest: str
    team: str
    profile: str
    sharing: bool
    devices: tuple[str, ...] = field(repr=False)


def validate_identity(bundle: str, revision: str) -> None:
    if (
        len(bundle) > 255
        or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*(?:\.[A-Za-z0-9-]+)+", bundle)
        or bundle.lower().startswith("com.apple.")
    ):
        raise FabricError("Expected a non-system reverse DNS bundle ID")
    if not re.fullmatch(r"[a-f0-9]{40}(?:[a-f0-9]{24})?", revision):
        raise FabricError("Expected a full lowercase Git revision")


def _check(condition: object, message: str) -> None:
    if not condition:
        raise FabricError(message)


def _plist(raw: bytes) -> dict[str, Any]:
    try:
        result = plistlib.loads(raw)
    except (
        plistlib.InvalidFileException,
        ValueError,
        TypeError,
        AttributeError,
        IndexError,
        LookupError,
        ExpatError,
        OverflowError,
        RecursionError,
        struct.error,
    ) as exc:
        raise FabricError("Malformed IPA property list") from exc
    if not isinstance(result, dict):
        raise FabricError("Expected a property list dictionary")
    return result


def _payload(archive: zipfile.ZipFile) -> str:
    entries = archive.infolist()
    _check(
        len(entries) <= 20000 and sum(i.file_size for i in entries) <= MAX_EXPANDED,
        "Oversized IPA contents",
    )
    names: set[str] = set()
    roots: set[str] = set()
    for item in entries:
        name = item.filename.removesuffix("/")
        parts = name.split("/")
        key = unicodedata.normalize("NFC", name).casefold()
        mode = stat.S_IFMT(item.external_attr >> 16)
        _check(
            item.orig_filename == item.filename
            and len(name) <= 1024
            and not has_control_chars(name)
            and "\\" not in name
            and not {"", ".", ".."}.intersection(parts)
            and key not in names
            and not item.flag_bits & 1
            and mode in (0, stat.S_IFDIR if item.is_dir() else stat.S_IFREG)
            and item.compress_type in (zipfile.ZIP_DEFLATED, zipfile.ZIP_STORED),
            "Unsafe or ambiguous IPA member",
        )
        names.add(key)
        if parts[0].casefold() == "payload":
            _check(parts[0] == "Payload", "Ambiguous Payload directory")
            if len(parts) > 1:
                roots.add(parts[1])
                _check(
                    not any(p.lower().endswith((".app", ".appex")) for p in parts[2:]),
                    "Nested apps and extensions are unsupported",
                )
    _check(len(roots) == 1, "Expected one Payload application")
    root = roots.pop()
    _check(root.endswith(".app") and len(root) > 4, "Expected an app under Payload")
    return f"Payload/{root}/"


def _macho(data: bytes) -> None:
    # Thin arm64 MH_EXECUTE, LC_BUILD_VERSION (iOS=2, simulator=7), LC_CODE_SIGNATURE.
    magic, cpu, _, kind, count, size = struct.unpack_from("<6I", data)
    _check(
        (magic, cpu, kind) == (0xFEEDFACF, 0x100000C, 2)
        and count <= 4096
        and size <= len(data) - 32,
        "Expected a thin arm64 executable",
    )
    pos = 32
    platform = False
    signed = False
    for _ in range(count):
        cmd, length = struct.unpack_from("<II", data, pos)
        _check(length >= 8 and pos + length <= 32 + size, "Invalid Mach-O load command")
        if cmd == 0x32:
            _check(
                not platform and length >= 24 and struct.unpack_from("<I", data, pos + 8)[0] == 2,
                "Expected an iOS device platform",
            )
            platform = True
        if cmd == 0x1D:
            offset, n = struct.unpack_from("<II", data, pos + 8)
            _check(
                length == 16 and offset >= 32 + size and offset + n <= len(data) and not signed,
                "Invalid signature range",
            )
            magic, total, slots = struct.unpack_from(">III", data, offset)
            _check(
                magic == 0xFADE0CC0 and 12 + 8 * slots <= total <= n and slots <= 128,
                "Invalid code signature",
            )
            for i in range(slots):
                slot, start = struct.unpack_from(">II", data, offset + 12 + 8 * i)
                if slot == 0x10000:
                    tag, span = struct.unpack_from(">II", data, offset + start)
                    signed = tag == 0xFADE0B01 and span > 8 and start + span <= total
        pos += length
    _check(pos == 32 + size and signed and platform, "Missing iOS platform or CMS code signature")


def _decode_profile(raw: bytes, work: Path) -> dict[str, Any]:
    source = work / "profile.cms"
    decoded = work / "profile.plist"
    atomic_write_bytes(source, raw, mode=0o600)
    if sys.platform == "darwin":
        cmd = ["security", "cms", "-D", "-i", str(source), "-o", str(decoded)]
    else:
        # Verify CMS content integrity. The profile's own certs are not a trust anchor.
        cmd = [
            "openssl",
            "cms",
            "-verify",
            "-binary",
            "-noverify",
            "-inform",
            "DER",
            "-in",
            str(source),
            "-out",
            str(decoded),
        ]
    tool = shutil.which(cmd[0])
    if not tool:
        raise FabricError(f"Install {cmd[0]} to decode the provisioning profile")
    code, *_ = run_process_group_bounded(
        [tool, *cmd[1:]],
        cwd=work,
        env=c_locale_env({"PATH": "/usr/bin:/bin"}),
        timeout_seconds=10,
        max_stream_bytes=1024,
    )
    _check(code == 0, "Cannot decode the signed provisioning profile")
    return _plist(read_bounded_regular_bytes(decoded, 4 << 20))


def _profile(profile: dict[str, Any], bundle: str, store: bool) -> tuple[str, tuple[str, ...]]:
    expires = profile.get("ExpirationDate")
    _check(
        isinstance(expires, datetime) and expires.replace(tzinfo=UTC) > datetime.now(UTC),
        "Missing or expired provisioning profile",
    )
    teams = profile["TeamIdentifier"]
    ent = profile["Entitlements"]
    _check(
        isinstance(teams, list)
        and len(teams) == 1
        and isinstance(teams[0], str)
        and re.fullmatch("[A-Z0-9]{10}", teams[0])
        and isinstance(ent, dict)
        and ent.get("application-identifier") == f"{teams[0]}.{bundle}"
        and ent.get("get-task-allow") is (not store)
        and not profile.get("ProvisionsAllDevices"),
        "Profile does not match bundle or export method",
    )
    devices = profile.get("ProvisionedDevices", [])
    _check(
        isinstance(devices, list)
        and all(isinstance(v, str) and re.fullmatch(r"[0-9a-fA-F-]{24,40}", v) for v in devices)
        and (
            ("ProvisionedDevices" not in profile and ent.get("beta-reports-active") is True)
            if store
            else bool(devices)
        ),
        "Expected an eligible provisioning profile",
    )
    return teams[0], tuple(hashlib.sha256(d.encode()).hexdigest() for d in devices)


def inspect_ipa(
    path: Path,
    work: Path,
    bundle: str,
    *,
    expected: str | None = None,
    store: bool = False,
    extract: bool = False,
) -> DeviceApp:
    """Stage the exact bytes whose digest was checked. Only unpack on the exporting Mac."""
    try:
        data = read_bounded_regular_bytes(path, MAX_IPA)
        digest = hashlib.sha256(data).hexdigest()
        _check(expected is None or digest == expected, "IPA SHA-256 mismatch")
        # Bound central-directory allocation before ZipFile eagerly creates ZipInfo objects.
        end = data.rfind(b"PK\x05\x06", max(0, len(data) - 65557))
        _check(
            end >= 0
            and end + 22 == len(data)
            and data[end - 20 : end - 16] != b"PK\x06\x07"
            and data.startswith(b"PK\x03\x04")
            and struct.unpack_from("<I", data, end + 12)[0] <= 4 << 20,
            "Expected a bounded, comment-free IPA",
        )
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            root = _payload(archive)

            def read(name: str, limit: int = 4 << 20) -> bytes:
                entry = archive.getinfo(root + name)
                _check(0 < entry.file_size <= limit, "Missing or oversized app component")
                return archive.read(entry)

            info = _plist(read("Info.plist"))
            exe = info["CFBundleExecutable"]
            build = info["CFBundleVersion"]
            _check(
                info.get("CFBundleIdentifier") == bundle
                and info.get("CFBundlePackageType") == "APPL"
                and info.get("CFBundleSupportedPlatforms") == ["iPhoneOS"]
                and info.get("DTPlatformName") == "iphoneos"
                and 1 in info.get("UIDeviceFamily", [])
                and isinstance(exe, str)
                and exe not in ("", ".", "..")
                and "/" not in exe
                and isinstance(build, str)
                and re.fullmatch(r"[0-9]{1,12}(?:\.[0-9]{1,6}){0,2}", build),
                "Wrong bundle, build or iPhone platform",
            )
            _macho(read(exe, 128 << 20))
            read("_CodeSignature/CodeResources", 16 << 20)
            profile = _decode_profile(read("embedded.mobileprovision"), work)
            team, devices = _profile(profile, bundle, store)
            _check(archive.testzip() is None, "Corrupt IPA")
            if extract:
                for item in archive.infolist():
                    if item.filename.startswith(root):
                        dest = Path(archive.extract(item, work))
                        if not item.is_dir() and item.external_attr >> 16 & 0o111:
                            dest.chmod(0o700)
            atomic_write_bytes(work / "app.ipa", data, mode=0o600)
            return DeviceApp(
                bundle,
                build,
                digest,
                team,
                profile.get("UUID", ""),
                info.get("UIFileSharingEnabled") is True,
                devices,
            )
    except (
        OSError,
        ValueError,
        TypeError,
        KeyError,
        IndexError,
        RuntimeError,
        EOFError,
        zipfile.BadZipFile,
        struct.error,
        zlib.error,
        OverflowError,
    ) as exc:
        raise FabricError("Unreadable or malformed device IPA (maximum 256 MiB)") from exc
