"""Registration for explicit local device operations and the Mac export step."""

from __future__ import annotations

import argparse

from simbox.cli.common import print_json, require_cli_path
from simbox.cli.fabric_common import make_child_json_parent
from simbox.paths import SimboxPaths


def register_physical_ios_parsers(
    subparsers: argparse._SubParsersAction[argparse.ArgumentParser],
    json_parent: argparse.ArgumentParser,
) -> None:
    group = subparsers.add_parser(
        "physical-ios",
        parents=[json_parent],
        allow_abbrev=False,
        help="Check a USB iPhone on Linux or export a signed IPA on an authorized Mac.",
    )
    commands = group.add_subparsers(dest="device_action", required=True)
    for name, help_text in (
        ("probe", "Check the sole USB iPhone using an existing pairing. No setup or app access."),
        (
            "install",
            "Install a new development IPA and check its installed build, without launching.",
        ),
        ("run", "Install, launch and check an app-generated marker via CoreDevice."),
        ("manual", "Install and wait for the operator to open the test app (shared Documents)."),
        ("export", "Archive and export a signed IPA on a prepared Mac without uploading."),
    ):
        p = commands.add_parser(
            name, parents=[make_child_json_parent()], allow_abbrev=False, help=help_text
        )
        if name != "export":
            p.add_argument("--python", help="Absolute path of the isolated USB helper's Python.")
        if name == "probe":
            p.add_argument(
                "--pin", action="store_true", help="Save this target privately for installs."
            )
            continue
        p.add_argument(
            "--bundle-id", required=True, help="Exact application identifier without team prefix."
        )
        p.add_argument(
            "--revision", required=True, help="Full source commit from the trusted build."
        )
        if name == "export":
            p.set_defaults(apple_notice=True)
            p.add_argument(
                "--mac",
                metavar="USER@HOST",
                help="Use a trusted Mac over SSH and retrieve the checked IPA.",
            )
            p.add_argument(
                "--project", required=True, help="Tracked .xcodeproj in the current checkout."
            )
            p.add_argument("--scheme", required=True, help="Shared application scheme.")
            p.add_argument("--team", required=True, help="Apple Developer team ID.")
            p.add_argument(
                "--profile", required=True, help="Installed manual signing profile UUID."
            )
            p.add_argument(
                "--method",
                choices=("debugging", "app-store-connect"),
                required=True,
                help="Select local device testing or App Store export.",
            )
            p.add_argument(
                "--dry-run", action="store_true", help="Plan offline, without invoking Xcode."
            )
        else:
            p.add_argument("--ipa", required=True, help="Unmodified development export.")
            p.add_argument("--sha256", required=True, help="Digest supplied by the trusted build.")
            mode = p.add_mutually_exclusive_group(required=True)
            mode.add_argument(
                "--confirm-install", action="store_true", help="Allow a fresh install."
            )
            mode.add_argument(
                "--dry-run", action="store_true", help="Check the IPA without USB access."
            )


def handle_physical_ios(paths: SimboxPaths, args: argparse.Namespace) -> int:
    action = args.device_action
    if action == "export":
        from simbox.fabric.ios.export import export_app

        result = export_app(
            paths.home,
            require_cli_path(args.project, "--project"),
            args.scheme,
            args.bundle_id,
            args.revision,
            args.team,
            args.profile,
            args.method,
            mac=args.mac,
            dry_run=args.dry_run,
        )
    else:
        from simbox.fabric.ios.usb import device_action

        python = require_cli_path(args.python, "--python") if args.python is not None else None
        if action == "probe":
            result = device_action(paths.home, action, python=python, pin=args.pin)
        else:
            result = device_action(
                paths.home,
                action,
                python=python,
                ipa=require_cli_path(args.ipa, "--ipa"),
                bundle=args.bundle_id,
                revision=args.revision,
                digest=args.sha256,
                confirm=args.confirm_install,
                dry_run=args.dry_run,
            )
    if args.json:
        print_json(result)
    else:
        for key, value in result.items():
            print(f"{key.replace('_', ' ')} = {value}")
    return 0 if result["ok"] else 1
