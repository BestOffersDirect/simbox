"""No Apple SDKs, signing credentials, network or physical devices in these tests."""

from __future__ import annotations

import asyncio
import hashlib
import json
import plistlib
import stat
import struct
import sys
import zipfile
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, Mock

import pytest

from simbox.cli import main
from simbox.errors import FabricError, SubprocessError
from simbox.fabric.ios import bridge, controller, export, ipa, usb

BUNDLE = "org.example.SimboxProbe"
TEAM = "ABCD123456"
PROFILE = "aaaaaaaa-1111-2222-3333-123456789abc"
REV = "b" * 40
SERIAL = "a" * 24
PIN = bridge.fingerprint(SERIAL)
PROJECT = Path("SimboxProbe.xcodeproj")
SOURCE = [PROJECT, "SimboxProbe", BUNDLE, REV, TEAM, PROFILE]


def fake_profile(store: bool = False) -> dict[str, Any]:
    result: dict[str, Any] = {
        "UUID": PROFILE,
        "TeamIdentifier": [TEAM],
        "ExpirationDate": datetime(2099, 1, 1),
        "Entitlements": {
            "application-identifier": TEAM + "." + BUNDLE,
            "get-task-allow": not store,
            "beta-reports-active": store,
        },
    }
    if not store:
        result["ProvisionedDevices"] = [SERIAL]
    return result


def archive(
    dest: Path,
    *,
    platform: int = 2,
    signed: bool = True,
    extra: str | None = None,
    info: bytes | None = None,
) -> str:
    # Deliberately synthetic signature structure. No actual executable or certificate.
    data = struct.pack("<8I", 0xFEEDFACF, 0x100000C, 0, 2, 2, 40, 0, 0)
    data += struct.pack("<6I", 0x32, 24, platform, 0, 0, 0)
    data += struct.pack("<4I", 0x1D, 16, 72, 84)
    data += struct.pack(">7I", 0xFADE0CC0, 84, 2, 0, 28, 0x10000 if signed else 0, 72)
    data += struct.pack(">II", 0xFADE0C02, 44) + bytes(36)
    data += struct.pack(">III", 0xFADE0B01, 12, 0)
    root = "Payload/SimboxProbe.app/"
    with zipfile.ZipFile(dest, "w") as z:
        z.writestr(
            root + "Info.plist",
            info
            if info is not None
            else plistlib.dumps(
                {
                    "CFBundleIdentifier": BUNDLE,
                    "CFBundleVersion": "1",
                    "CFBundleExecutable": "Probe",
                    "CFBundlePackageType": "APPL",
                    "CFBundleSupportedPlatforms": ["iPhoneOS"],
                    "UIDeviceFamily": [1],
                    "DTPlatformName": "iphoneos",
                    "UIFileSharingEnabled": True,
                }
            ),
        )
        z.writestr(root + "Probe", data)
        z.writestr(root + "_CodeSignature/CodeResources", b"fixture")
        z.writestr(root + "embedded.mobileprovision", b"fixture")
        if extra:
            member = zipfile.ZipInfo(extra)
            if extra == "symlink":
                member.external_attr = stat.S_IFLNK << 16
            z.writestr(member, b"test")
    return hashlib.sha256(dest.read_bytes()).hexdigest()


@pytest.fixture
def tools(monkeypatch: pytest.MonkeyPatch) -> dict[str, Any]:
    profile = fake_profile()
    monkeypatch.setattr(ipa, "_verify_cms", lambda *_: None)
    monkeypatch.setattr(ipa, "_decode_profile", lambda *_: profile)
    monkeypatch.setattr(ipa.shutil, "which", lambda name, **kw: name)
    monkeypatch.setattr(usb, "ensure_free_disk_space", lambda *_: None)
    monkeypatch.setattr(export, "ensure_free_disk_space", lambda *_: None)
    monkeypatch.setattr(controller, "ensure_free_disk_space", lambda *_: None)
    return profile


@pytest.mark.parametrize(
    "case",
    [
        "simulator",
        "unsigned",
        "expired",
        "missing-profile-id",
        "ambiguous-directory",
        "wrong-team",
        "store",
        "traversal",
        "duplicate",
        "extra",
        "symlink",
        "bad-plist",
        "digest",
        "wrong-bundle",
        "junk",
    ],
)
def test_invalid_ipa(tmp_path: Path, tools: dict[str, Any], case: str) -> None:
    path = tmp_path / "a.ipa"
    extra = {
        "traversal": "../bad",
        "ambiguous-directory": "Payload/SimboxProbe.app/Probe/extra",
        "duplicate": "Payload/simboxprobe.app/INFO.plist",
        "extra": "Payload/Other.app/file",
        "symlink": "symlink",
    }.get(case)
    digest = archive(
        path,
        extra=extra,
        platform=7 if case == "simulator" else 2,
        signed=case != "unsigned",
        info=b"<plist><key>bad</key></plist>" if case == "bad-plist" else None,
    )
    if case == "missing-profile-id":
        del tools["UUID"]
    if case == "expired":
        tools["ExpirationDate"] = datetime(2001, 1, 1)
    if case == "wrong-team":
        tools["TeamIdentifier"] = ["AAAAA11111"]
    if case == "store":
        tools.clear()
        tools.update(fake_profile(True))
    if case == "junk":
        path.write_bytes(b"no")
        digest = hashlib.sha256(b"no").hexdigest()
    with pytest.raises(FabricError):
        ipa.inspect_ipa(
            path,
            tmp_path,
            "wrong.app" if case == "wrong-bundle" else BUNDLE,
            expected="0" * 64 if case == "digest" else digest,
        )
    assert not (tmp_path / "app.ipa").exists()


def test_cli_preflight(
    tmp_path: Path, tools: dict[str, Any], capsys: pytest.CaptureFixture[str]
) -> None:
    path = tmp_path / "test.ipa"
    digest = archive(path)
    args = [
        "physical-ios",
        "run",
        "--ipa",
        str(path),
        "--revision",
        REV,
        "--sha256",
        digest,
        "--bundle-id",
        BUNDLE,
        "--json",
    ]
    assert main(args) != 0
    assert json.loads(capsys.readouterr().out)["ok"] is False
    assert main([*args, "--dry-run"]) == 0
    receipt = json.loads(capsys.readouterr().out)
    assert receipt["sha256"] == digest and receipt["stage"] == "preflight"
    assert receipt["verified"] is receipt["installed"] is False
    assert main([*args, "--confirm-install"]) != 0
    assert "Pin" in json.loads(capsys.readouterr().out)["error"]


@pytest.mark.parametrize("method", ["debugging", "app-store-connect"])
def test_export_and_download(
    tmp_path: Path, tools: dict[str, Any], monkeypatch: pytest.MonkeyPatch, method: str
) -> None:
    monkeypatch.chdir(tmp_path)
    PROJECT.mkdir()
    (PROJECT / "project.pbxproj").touch()
    scheme = PROJECT / "xcshareddata/xcschemes/SimboxProbe.xcscheme"
    scheme.parent.mkdir(parents=True)
    scheme.touch()
    if method == "app-store-connect":
        tools.clear()
        tools.update(fake_profile(True))
    plan = export.export_app(tmp_path, *SOURCE, method, dry_run=True, mac="user@mac")
    assert plan["transport"] == "ssh" and not plan["exported"]
    monkeypatch.setattr(
        export,
        "probe_darwin_hardware_provenance",
        lambda: SimpleNamespace(is_genuine_apple_hardware=False),
    )
    with pytest.raises(FabricError, match="authorized"):
        export.export_app(tmp_path, *SOURCE, method, dry_run=False)
    monkeypatch.setattr(
        export,
        "probe_darwin_hardware_provenance",
        lambda: SimpleNamespace(is_genuine_apple_hardware=True),
    )
    stages = []

    def xcode(argv: list[str], stage: str, **kw: Any) -> str:
        stages.append(stage)
        assert "-allowProvisioningUpdates" not in argv
        if stage == "revision":
            return REV
        if stage == "Xcode version":
            return "Xcode 27.2\nBuild version 123"
        if stage == "archive":
            assert "generic/platform=iOS" in argv and "CODE_SIGN_STYLE=Manual" in argv
            Path(argv[argv.index("-archivePath") + 1]).mkdir()
        if stage == "export":
            options = plistlib.loads(Path(argv[-1]).read_bytes())
            assert options["method"] == method and options["destination"] == "export"
            assert options["provisioningProfiles"] == {BUNDLE: PROFILE}
            folder = Path(argv[argv.index("-exportPath") + 1])
            folder.mkdir()
            archive(folder / "Probe.ipa")
        if stage == "exported signature verification":
            assert "--strict" in argv and Path(argv[-1]).is_dir()
        return ""

    monkeypatch.setattr(export, "_command", xcode)
    mac = export.export_app(tmp_path / "mac", *SOURCE, method, dry_run=False)
    assert mac["exported"] and not mac["uploaded"] and "exported signature verification" in stages
    assert (Path(mac["artifact"]).parent / "app.xcarchive").is_dir()
    content = Path(mac["artifact"]).read_bytes()
    corrupt = False

    def stream(client: Any, cmd: str, dest: Path, **kw: Any) -> int:
        args = client.build_ssh_argv(cmd)
        assert "StrictHostKeyChecking=yes" in args and "ControlMaster=auto" not in args
        assert "GlobalKnownHostsFile=/dev/null" in args and "UpdateHostKeys=no" in args
        if cmd.startswith("cat "):
            assert mac["export_id"] in cmd
            dest.write_bytes(b"corrupt" if corrupt else content)
        else:
            # Two Xcode builds, eight Git checks, Xcode version, codesign and profile CMS.
            assert kw["timeout"] > 2 * 1800 + 10 * 60 + 10
            assert "--mac" not in cmd and REV in cmd and method in cmd
            dest.write_text(json.dumps(mac))
        return dest.stat().st_size

    monkeypatch.setattr(controller.GuestSshClient, "run_stdout_to_file", stream)

    def transfer() -> dict[str, Any]:
        return export.export_app(tmp_path / "linux", *SOURCE, method, dry_run=False, mac="user@mac")

    result = transfer()
    assert Path(result["artifact"]).read_bytes() == content
    assert result["sha256"] == mac["sha256"]
    assert PROFILE not in str(result) and TEAM not in str(result)
    with pytest.raises(FabricError, match="already exists"):
        transfer()
    assert Path(result["artifact"]).read_bytes() == content
    mac["build"] = "2"
    with pytest.raises(FabricError, match="metadata"):
        transfer()
    mac["build"] = "1"
    corrupt = True
    with pytest.raises(FabricError, match="SHA-256"):
        transfer()
    corrupt = False
    for field in ("revision", "scheme", "project", "signing_sha256", "provenance"):
        old = mac[field]
        mac[field] = "c" * 40
        with pytest.raises(FabricError, match="transfer"):
            transfer()
        mac[field] = old
    scheme.unlink()
    with pytest.raises(FabricError, match="shared scheme"):
        export.export_app(tmp_path / "mac", *SOURCE, method, dry_run=False)


@pytest.mark.parametrize(
    "invalid", ["--project", "--team", "--scheme", "--profile", "--mac", "--revision"]
)
def test_reject_export_injection(invalid: str, capsys: pytest.CaptureFixture[str]) -> None:
    opts = {
        "--project": str(PROJECT),
        "--scheme": "Probe",
        "--team": TEAM,
        "--profile": PROFILE,
        "--bundle-id": BUNDLE,
        "--revision": REV,
        "--mac": "user@mac",
        "--method": "debugging",
    }
    opts[invalid] = "x;id"
    assert (
        main(
            [
                "physical-ios",
                "export",
                "--json",
                "--dry-run",
                *(item for pair in opts.items() for item in pair),
            ]
        )
        != 0
    )
    assert json.loads(capsys.readouterr().out)["ok"] is False


class Session(SimpleNamespace):
    async def __aenter__(self) -> Session:
        return self

    async def __aexit__(self, *args: Any) -> None:
        return None


@pytest.mark.parametrize(
    ("action", "fail"),
    [
        ("run", ""),
        ("manual", ""),
        ("install", ""),
        ("probe", ""),
        ("probe", "developer"),
        ("probe", "services"),
        ("probe", "locked"),
        ("run", "usb"),
        ("run", "identity"),
        ("run", "trust"),
        ("run", "locked"),
        ("run", "services"),
        ("run", "profile"),
        ("run", "exists"),
        ("run", "lookup"),
        ("run", "readback"),
        ("run", "marker"),
        ("manual", "marker"),
        ("run", "install"),
        ("run", "replace"),
        ("run", "race"),
        ("run", "developer"),
        ("run", "launch"),
    ],
)
def test_usb_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, action: str, fail: str
) -> None:
    monkeypatch.chdir(tmp_path)
    data = b"unchanged ipa"
    Path("app.ipa").write_bytes(data)
    req = {
        "action": action,
        "bundle": BUNDLE,
        "target": PIN,
        "build": "1",
        "devices": [] if fail == "profile" else [PIN],
        "digest": hashlib.sha256(data).hexdigest(),
    }
    device = Session(serial=SERIAL, devid=1, is_usb=True)
    lock = Session(
        udid=SERIAL,
        session_id="session",
        paired=fail != "trust",
        product_type="iPhone",
        product_version="27.2.1",
    )

    async def get_value(*, key: str, **kw: Any) -> Any:
        if key == "PasswordProtected" and action == "run" and not fail:
            # The operator unlocks the device while the tunnel is being established.
            return not modules.UserspaceRsdTunnel.called
        return {
            "PasswordProtected": fail == "locked",
            "DeveloperModeStatus": fail != "developer",
            "UniqueDeviceID": SERIAL,
        }[key]

    lock.get_value = get_value
    paired = AsyncMock(return_value=lock)
    staged: dict[str, bytes] = {}
    sent = []
    calls = []

    async def lookup(query: dict[str, Any]) -> dict[str, Any]:
        calls.append("lookup")
        assert query["ClientOptions"]["BundleIDs"] == [BUNDLE]
        if fail == "lookup":
            return {"Error": "private device details", "LookupResult": {}}
        present = sent or fail == "exists" or (fail == "race" and len(calls) > 1)
        return {
            "LookupResult": {
                BUNDLE: {
                    "CFBundleVersion": "2" if fail == "readback" else "1",
                    "CFBundleIdentifier": BUNDLE,
                }
            }
            if present
            else {}
        }

    async def upload(path: str, payload: bytes) -> None:
        assert path.startswith("/PublicStaging/simbox-") and payload == data
        staged[path] = payload

    async def send(cmd: str, opts: dict[str, Any], handler: Any, path: str) -> None:
        assert cmd == "Install" and staged[path] == data
        sent.append(path)
        if fail == "install":
            raise ValueError

    async def remove(path: str, *, force: bool) -> None:
        del staged[path]

    proxy = Session(service=Session(send_recv_plist=lookup), send_package=send)
    afc = Session(exists=AsyncMock(return_value=True), set_file_contents=upload, rm_single=remove)
    docs = Session(
        exists=AsyncMock(side_effect=[False, False, True]),
        fopen=AsyncMock(return_value=2),
        fclose=AsyncMock(),
        set_file_contents=AsyncMock(),
    )

    async def answer(*args: Any) -> bytes:
        path, token = docs.set_file_contents.call_args.args
        assert path == "/Documents/SimboxChallenge"
        return (
            b"stale"
            if fail == "marker"
            else b"SIMBOX_READY " + token + b" " + BUNDLE.encode() + b" 1"
        )

    docs.fread = answer
    app = Session(
        launch_application=AsyncMock(side_effect=ValueError if fail == "launch" else None)
    )
    stream = Session(identifier="socket")

    async def read(size: int) -> bytes:
        (bundle,) = app.launch_application.call_args.args
        kw = app.launch_application.call_args.kwargs
        assert (
            bundle == BUNDLE and kw["kill_existing"] is False and kw["stdio_identifier"] == "socket"
        )
        return (
            b""
            if fail == "marker"
            else (f"SIMBOX_READY {kw['environment']['SIMBOX_CHALLENGE']} {bundle} 1\r\n").encode()
        )

    stream.read = read
    rsd = Session(
        udid=SERIAL,
        peer_info={"Services": {"app": {}, "stdio": {}}},
        get_service_features=Mock(
            return_value=set()
            if fail == "services"
            else {"com.apple.coredevice.feature.launchapplication"}
        ),
        get_service_port=Mock(return_value=1234),
    )

    def tunnel(**kw: Any) -> Session:
        assert kw["autopair"] is kw["remotepairing_fallback"] is False
        return rsd

    devices = AsyncMock(return_value=[] if fail == "usb" else [device])
    if fail == "replace":
        devices.side_effect = [[device], [device], [Session(serial="b" * 24, is_usb=True, devid=2)]]
    if fail == "identity":
        req["target"] = "0" * 64
    modules = Session(
        list_devices=devices,
        create_using_usbmux=paired,
        UserspaceRsdTunnel=Mock(side_effect=tunnel),
        AppServiceService=Mock(SERVICE_NAME="app", return_value=app),
        OpenStdioSocketService=Mock(SERVICE_NAME="stdio", return_value=stream),
        HouseArrestService=Session(create=AsyncMock(return_value=docs)),
        InstallationProxyService=Mock(return_value=proxy),
        AfcService=Mock(return_value=afc),
    )
    monkeypatch.setattr(bridge, "module", lambda _: modules)
    monkeypatch.setattr(bridge.metadata, "version", lambda _: bridge.VERSION)
    report: dict[str, Any] = {}
    if fail:
        with pytest.raises(ValueError, match=r"^$|not enough values"):
            asyncio.run(bridge.execute(req, report))
        assert report["stage"] == {"replace": "identity", "race": "exists"}.get(fail, fail)
        assert not report.get("verified")
        if fail not in ("marker", "readback", "launch", "install"):
            assert not sent
    else:
        asyncio.run(bridge.execute(req, report))
        assert report["stage"] == "done"
        assert report["unlocked"] is True
        assert bool(report.get("verified")) == (action in ("run", "manual"))
        assert bool(sent) == (action != "probe")
        if action == "probe":
            assert report["rsd"] and report["launch"]
            modules.AppServiceService.assert_not_called()
            modules.AfcService.assert_not_called()
            assert not calls
    if fail not in ("usb", "identity"):
        paired.assert_awaited_once_with(serial=SERIAL, connection_type="USB", autopair=False)
    if action not in ("probe", "run"):
        modules.UserspaceRsdTunnel.assert_not_called()
    if action != "run" or fail not in ("", "marker", "launch"):
        app.launch_application.assert_not_called()
    assert not staged and len(sent) <= 1


@pytest.mark.parametrize(
    "bad", ["", "timeout", "truncated", "malformed", "failure", "missing-launch"]
)
def test_private_pin_and_boundary(
    tmp_path: Path, tools: dict[str, Any], bad: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    def helper(argv: list[str], **kw: Any) -> tuple[int, str, str, bool, bool]:
        assert argv[1] == "-I" and set(kw["env"]) == {"PATH", "HOME", "TMPDIR", "LC_ALL"}
        work = kw["cwd"]
        req = json.loads((work / "request.json").read_bytes())
        report = dict(
            target=PIN,
            usb=True,
            lockdown=True,
            paired=True,
            ios="27.2.1",
            developer=True,
            proxy=True,
            unlocked=True,
        )
        if req["action"] == "probe":
            return 0, json.dumps(dict(report, stage="services", tunnel=True)), "", False, False
        assert req["target"] == PIN and req["devices"] == [PIN]
        if bad == "timeout":
            raise SubprocessError("private", cmd=argv)
        report.update(
            stage="done",
            attempted=True,
            installed=True,
            verified=True,
            tunnel=True,
            rsd=True,
            app_service=True,
            stdio=True,
            launch=bad != "missing-launch",
        )
        return (
            int(bad == "failure"),
            "private" if bad == "malformed" else json.dumps(report),
            "private",
            bad == "truncated",
            False,
        )

    monkeypatch.setattr(usb, "run_process_group_bounded", helper)
    monkeypatch.setattr(sys, "platform", "linux")
    receipt = usb.device_action(tmp_path, "probe", pin=True)
    assert receipt["install_ready"] and not receipt["run_ready"]
    assert PIN not in str(receipt) and SERIAL not in str(receipt)
    assert (tmp_path / "physical-ios/target").stat().st_mode & 0o777 == 0o600
    path = tmp_path / "test.ipa"
    digest = archive(path)

    def run() -> dict[str, Any]:
        return usb.device_action(
            tmp_path, "run", ipa=path, bundle=BUNDLE, digest=digest, revision=REV, confirm=True
        )

    if bad == "missing-launch":
        with pytest.raises(FabricError, match="Incomplete installation evidence"):
            run()
    elif bad:
        with pytest.raises(FabricError, match="USB bridge failed") as exc:
            run()
        assert "private" not in str(exc.value)
    else:
        result = run()
        assert result["verified"] and result["sha256"] == digest
        assert result["provenance"] == "physical-device"
        assert PIN not in str(result)
    assert [p.name for p in (tmp_path / "physical-ios").iterdir()] == ["target"]


def test_invalid_detached_signature(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(sys, "platform", "linux")
    monkeypatch.setattr(ipa.shutil, "which", lambda *a, **kw: "/usr/bin/openssl")
    command = Mock(return_value=(1, "", "private metadata", False, False))
    monkeypatch.setattr(ipa, "run_process_group_bounded", command)
    path = tmp_path / "test.ipa"
    with pytest.raises(FabricError, match="CMS signature"):
        ipa.inspect_ipa(path, tmp_path, BUNDLE, expected=archive(path))
    assert "-content" in command.call_args.args[0]
    assert not (tmp_path / "app.ipa").exists()


def test_unpinned_helper_is_rejected_before_usb(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(bridge.metadata, "version", lambda _: "0.0.0")
    backend = Mock()
    monkeypatch.setattr(bridge, "module", backend)
    with pytest.raises(ValueError, match=r"^$"):
        asyncio.run(bridge.execute({"action": "probe"}, {}))
    backend.assert_not_called()


@pytest.mark.parametrize(
    "stage", ["done", "trust", "developer", "services", "incomplete", "bridge"]
)
def test_probe_evidence(
    tmp_path: Path,
    tools: dict[str, Any],
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    stage: str,
) -> None:
    monkeypatch.setenv("SIMBOX_HOME", str(tmp_path))
    monkeypatch.setattr(sys, "platform", "linux")
    report = dict(
        stage="done" if stage == "incomplete" else stage,
        usb=True,
        lockdown=True,
        paired=stage != "trust",
        target=PIN,
        ios="27.2",
        developer=stage != "developer",
        proxy=True,
        unlocked=True,
        tunnel=True,
        rsd=True,
        app_service=True,
        stdio=True,
        launch=stage == "done",
        logs=True,
    )
    helper = Mock(return_value=(0, json.dumps(report), "private", False, False))
    monkeypatch.setattr(usb, "run_process_group_bounded", helper)
    assert main(["physical-ios", "probe", "--pin", "--json"]) == (0 if stage == "done" else 1)
    receipt = json.loads(capsys.readouterr().out)
    assert receipt["run_ready"] == receipt["ok"] == (stage == "done")
    assert receipt["pin_saved"] == (stage in ("done", "services", "developer"))
    assert (tmp_path / "physical-ios/target").exists() == receipt["pin_saved"]
    assert not receipt["installed"] and not receipt["verified"]
    assert PIN not in str(receipt) and "private" not in str(receipt)
    assert helper.call_args.kwargs["timeout_seconds"] == 35
    if stage == "done":
        assert receipt["advertised"] == {
            "logs": "advertised",
            "launch": "advertised",
            "screenshot": "unknown",
            "test_manager": "unknown",
        }
    else:
        assert receipt["failure_class"] == ("bridge" if stage == "incomplete" else stage)


def test_non_boolean_consent_is_never_authorization(tmp_path: Path) -> None:
    with pytest.raises(FabricError, match="boolean"):
        usb.device_action(tmp_path, "install", confirm="false")  # type: ignore[arg-type]
    assert not (tmp_path / "physical-ios").exists()


@pytest.mark.parametrize("mac", [None, "user@mac"])
def test_export_requires_exclusive_rename_before_build(
    tmp_path: Path, tools: dict[str, Any], monkeypatch: pytest.MonkeyPatch, mac: str | None
) -> None:
    monkeypatch.setattr(
        export,
        "probe_darwin_hardware_provenance",
        lambda: SimpleNamespace(is_genuine_apple_hardware=True),
    )
    monkeypatch.setattr(export, "_source", lambda *_: None)
    build = Mock(return_value="Xcode 27.2")
    remote = Mock()
    monkeypatch.setattr(export, "_command", build)
    monkeypatch.setattr(controller.GuestSshClient, "run_stdout_to_file", remote)
    monkeypatch.setattr("simbox.core.fs.try_rename_noreplace", lambda *_: None)
    with pytest.raises(FabricError, match="exclusive rename") as error:
        export.export_app(tmp_path, *SOURCE, "debugging", dry_run=False, mac=mac)
    assert "SIMBOX_HOME" in str(error.value.hint)
    build.assert_not_called()
    remote.assert_not_called()
