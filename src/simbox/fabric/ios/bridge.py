"""Isolated Python entry point for an operator-installed pymobiledevice3.

Executed by absolute path with -I in a private working directory. No Simbox
installation required there. All other stdout/stderr is discarded by the parent.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import re
import secrets
import sys
from contextlib import AsyncExitStack, suppress
from importlib import import_module, metadata
from pathlib import Path
from typing import Any

VERSION = "11.77.5"

STAGES = {
    "helper": "Install the pinned pymobiledevice3 release in the helper environment.",
    "usb": "Connect exactly one iPhone over USB and check local usbmuxd access.",
    "lockdown": "Cannot open a USB Lockdown session.",
    "rsd": "The USB tunnel did not supply valid Remote Service Discovery metadata.",
    "trust": "An existing trusted USB session is required. No pairing attempted.",
    "identity": "The USB target changed or is not the pinned iPhone.",
    "profile": "The pinned phone is absent from this profile or the IPA digest changed.",
    "developer": "A prepared iPhone in Developer Mode is required.",
    "proxy": "Installation Proxy is unavailable. Check trust and unlock the phone.",
    "locked": "Keep the phone unlocked. Lock state must be readable.",
    "tunnel": "Unable to establish the USB CoreDevice tunnel and RSD connection.",
    "services": "AppService or its output socket is unavailable. Use install or manual mode.",
    "lookup": "Targeted installation lookup failed.",
    "exists": "Bundle already present. Refusing to replace or launch it.",
    "upload": "Could not stage the IPA over USB.",
    "install": "Installation failed or is uncertain. Inspect the phone before retrying.",
    "readback": "Could not confirm the installed bundle and build. The app may remain installed.",
    "launch": "CoreDevice launch failed. The new app remains installed.",
    "manual": "The test app's shared Documents challenge failed. The new app remains installed.",
    "marker": "No matching app readiness marker. The new app remains installed.",
    "cleanup": "Session cleanup failed. Check the phone before retrying.",
}


def module(name: str) -> Any:
    return import_module("pymobiledevice3." + name)


def fingerprint(value: str) -> str:
    return hashlib.sha256(value.encode("ascii")).hexdigest()


async def usb() -> Any:
    (device,) = [d for d in await module("usbmux").list_devices() if d.is_usb]
    if not re.fullmatch("[0-9a-fA-F-]{24,40}", device.serial):
        raise ValueError
    return device


async def lookup(proxy: Any, bundle: str) -> dict[str, Any]:
    # Inspect the envelope too: missing, partial or failed lookup is never absence.
    reply = await proxy.service.send_recv_plist(
        {
            "Command": "Lookup",
            "ClientOptions": {
                "BundleIDs": [bundle],
                "ApplicationType": "Any",
                "ShowPlaceholders": True,
                "ReturnAttributes": ["CFBundleIdentifier", "CFBundleVersion", "IsPlaceholder"],
            },
        }
    )
    rows = reply["LookupResult"]
    if (
        "Error" in reply
        or reply.get("Status", "Complete") != "Complete"
        or not isinstance(rows, dict)
        or set(rows) - {bundle}
    ):
        raise ValueError
    return rows


async def check_target(lock: Any, device: Any, report: dict[str, Any]) -> None:
    report["stage"] = "identity"
    current = await usb()
    if (
        device.devid != current.devid
        or device.serial != current.serial
        or not lock.paired
        or await lock.get_value(key="UniqueDeviceID") != device.serial
    ):
        raise ValueError
    report["stage"] = "locked"
    report["unlocked"] = await lock.get_value(key="PasswordProtected") is False
    if not report["unlocked"]:
        raise ValueError


async def install(lock: Any, device: Any, req: dict[str, Any], report: dict[str, Any]) -> None:
    bundle = req["bundle"]
    report["stage"] = "profile"
    data = Path("app.ipa").read_bytes()
    if report["target"] not in req["devices"] or hashlib.sha256(data).hexdigest() != req["digest"]:
        raise ValueError
    installer = module("services.installation_proxy").InstallationProxyService
    report["stage"] = "lookup"
    async with installer(lock) as proxy:
        if await lookup(proxy, bundle):
            report["stage"] = "exists"
            raise ValueError
    report["stage"] = "upload"
    path = f"/PublicStaging/simbox-{secrets.token_hex(16)}.ipa"
    async with module("services.afc").AfcService(lock) as afc:
        if not await afc.exists("/PublicStaging"):
            await afc.makedirs("/PublicStaging")
        try:
            await afc.set_file_contents(path, data)
            await check_target(lock, device, report)
            report["stage"] = "lookup"
            async with installer(lock) as proxy:
                if await lookup(proxy, bundle):
                    report["stage"] = "exists"
                    raise ValueError
            report["stage"] = "install"
            report["attempted"] = True
            async with installer(lock) as proxy:
                await proxy.send_package("Install", {}, None, path)
        finally:
            await afc.rm_single(path, force=True)
    report["stage"] = "readback"
    async with installer(lock) as proxy:
        row = (await lookup(proxy, bundle))[bundle]
        if (
            row.get("CFBundleIdentifier") != bundle
            or row.get("CFBundleVersion") != req["build"]
            or row.get("IsPlaceholder", False) is not False
        ):
            raise ValueError
    report["installed"] = True


async def marker(stream: Any, expected: bytes) -> None:
    remaining = 65536
    partial = b""
    while remaining > 0:
        chunk = await stream.read(min(remaining, 4096))
        if not chunk:
            break
        remaining -= len(chunk)
        *lines, partial = (partial + chunk).split(b"\n")
        if any(line.removesuffix(b"\r") == expected for line in lines):
            return
    raise ValueError


async def manual(
    lock: Any, bundle: str, challenge: str, expected: bytes, report: dict[str, Any]
) -> None:
    report["stage"] = "manual"
    service = module("services.house_arrest").HouseArrestService
    async with await service.create(lock, bundle, documents_only=True) as docs:
        request = "/Documents/SimboxChallenge"
        answer = "/Documents/SimboxReady"
        if await docs.exists(request) or await docs.exists(answer):
            raise ValueError
        await docs.set_file_contents(request, challenge.encode())
        report["stage"] = "marker"
        async with asyncio.timeout(90):
            while not await docs.exists(answer):
                await asyncio.sleep(0.5)
            handle = await docs.fopen(answer, "r")
            try:
                if await docs.fread(handle, len(expected) + 1) != expected:
                    raise ValueError
            finally:
                await docs.fclose(handle)


async def services(
    stack: AsyncExitStack,
    lock: Any,
    report: dict[str, Any],
    *,
    require_launch: bool,
) -> tuple[Any | None, Any | None]:
    report["stage"] = "tunnel"
    tunnel = module("remote.userspace_tunnel")

    async def provider() -> Any:
        # Reuse the USB-only Lockdown session. The default factory can also select Wi-Fi.
        proxy = await module("remote.tunnel_service").CoreDeviceTunnelProxy.create(lock)
        return tunnel.TunnelProvider(proxy)

    rsd = await stack.enter_async_context(
        tunnel.UserspaceRsdTunnel(
            serial=lock.udid,
            autopair=False,
            remotepairing_fallback=False,
            provider_factory=provider,
        )
    )
    report["tunnel"] = True
    report["stage"] = "rsd"
    if rsd.udid != lock.udid:
        report["stage"] = "identity"
        raise ValueError
    names = rsd.peer_info["Services"]
    if not isinstance(names, dict):
        raise ValueError
    report["rsd"] = True
    report["stage"] = "services"
    app = module("remote.core_device.app_service").AppServiceService
    stdio = module("remote.core_device.open_stdio_socket").OpenStdioSocketService
    report["logs"] = "com.apple.syslog_relay.shim.remote" in names
    report["test_manager"] = "com.apple.dt.testmanagerd.remote" in names
    report["screenshot"] = "com.apple.mobile.screenshotr.shim.remote" in names
    report["app_service"] = app.SERVICE_NAME in names
    report["stdio"] = stdio.SERVICE_NAME in names
    if not report["app_service"] or not report["stdio"]:
        raise ValueError
    feature = "com.apple.coredevice.feature.launchapplication"
    report["launch"] = feature in rsd.get_service_features(app.SERVICE_NAME)
    if not report["launch"]:
        raise ValueError
    for service in (app, stdio):
        if not 1 <= rsd.get_service_port(service.SERVICE_NAME) <= 65535:
            raise ValueError
    if not require_launch:
        return None, None
    return await stack.enter_async_context(app(rsd)), await stack.enter_async_context(stdio(rsd))


async def execute(req: dict[str, Any], report: dict[str, Any]) -> None:
    action = req["action"]
    if metadata.version("pymobiledevice3") != VERSION or action not in (
        "probe",
        "install",
        "manual",
        "run",
    ):
        raise ValueError
    report["stage"] = "usb"
    device = await usb()
    report["stage"] = "identity"
    target = fingerprint(device.serial)
    if action != "probe" and req["target"] != target:
        raise ValueError
    report["usb"] = True
    report["stage"] = "lockdown"
    async with AsyncExitStack() as stack:
        lock = await stack.enter_async_context(
            await module("lockdown").create_using_usbmux(
                serial=device.serial, autopair=False, connection_type="USB"
            )
        )
        report.update(lockdown=True, paired=bool(lock.paired and lock.session_id), stage="trust")
        if not report["paired"] or lock.udid != device.serial:
            raise ValueError
        report["stage"] = "identity"
        if not lock.product_type.startswith("iPhone") or not re.fullmatch(
            r"[0-9]{1,3}(?:\.[0-9]{1,3}){1,2}", lock.product_version
        ):
            raise ValueError
        report.update(target=target, ios=lock.product_version, paired=True)
        report["stage"] = "developer"
        report["developer"] = (
            await lock.get_value(domain="com.apple.security.mac.amfi", key="DeveloperModeStatus")
            is True
        )
        if action in ("run", "manual") and not report["developer"]:
            raise ValueError
        report["stage"] = "proxy"
        async with module("services.installation_proxy").InstallationProxyService(lock):
            report["proxy"] = True
        report["stage"] = "locked"
        report["unlocked"] = await lock.get_value(key="PasswordProtected") is False
        if action == "probe":
            if not report["unlocked"]:
                raise ValueError
            if not report["developer"]:
                report["stage"] = "developer"
                raise ValueError
            await services(stack, lock, report, require_launch=False)
        if action == "run":
            launch_app, output = await services(stack, lock, report, require_launch=True)
            if launch_app is None or output is None:
                raise ValueError
            app, stream = launch_app, output
        if action != "probe":
            await check_target(lock, device, report)
            await install(lock, device, req, report)
            if action in ("manual", "run"):
                await check_target(lock, device, report)
                challenge = secrets.token_hex(24)
                expected = f"SIMBOX_READY {challenge} {req['bundle']} {req['build']}".encode()
                if action == "manual":
                    await manual(lock, req["bundle"], challenge, expected, report)
                else:
                    report["stage"] = "launch"
                    await app.launch_application(
                        req["bundle"],
                        kill_existing=False,
                        environment={"SIMBOX_CHALLENGE": challenge},
                        stdio_identifier=stream.identifier,
                    )
                    report["stage"] = "marker"
                    async with asyncio.timeout(30):
                        await marker(stream, expected)
                report["verified"] = True
        report["stage"] = "cleanup"
    report["stage"] = "done"


def main() -> None:
    logging.disable(logging.CRITICAL)
    report: dict[str, Any] = {"stage": "helper"}
    # Device exceptions and logs can contain pairing data, IDs and app output.
    with suppress(Exception):
        asyncio.run(execute(json.loads(Path("request.json").read_text()), report))
    sys.stdout.write(json.dumps(report) + "\n")


if __name__ == "__main__":
    main()
