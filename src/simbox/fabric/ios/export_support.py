"""Shared time and filesystem requirements for local and remote IPA exports."""

from __future__ import annotations

import tempfile
from pathlib import Path

from simbox.core import fs
from simbox.errors import FabricError

BUILD_TIMEOUT = 1800
CHECK_TIMEOUT = 60
# Two builds, two four-command Git checks, Xcode version and codesign.
# Allow ten more minutes for SSH startup, IPA inspection, filesystem I/O and cleanup.
RECEIPT_TIMEOUT = 2 * BUILD_TIMEOUT + 10 * CHECK_TIMEOUT + 600


def publish_export(source: Path, destination: Path) -> None:
    """Keep an existing export intact and distinguish unsupported filesystems."""
    result = fs.try_rename_noreplace(source, destination)
    if result is None:
        raise FabricError(
            f"The volume containing {destination.parent} does not support exclusive rename",
            hint="Use a SIMBOX_HOME on a volume that supports exclusive directory renames.",
        )
    if not result:
        raise FabricError("Export destination already exists. The existing export was preserved.")
    fs.fsync_dir(destination.parent)


def check_export_volume(root: Path) -> None:
    """Exercise exclusive directory rename before committing to a build or transfer."""
    with tempfile.TemporaryDirectory(dir=root) as temp:
        check = Path(temp)
        (check / "source").mkdir(mode=0o700)
        publish_export(check / "source", check / "destination")
