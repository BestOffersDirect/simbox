"""Local, writable copies of digest-pinned app-container fixtures."""

from __future__ import annotations

import hashlib
import json
import os
import re
import tempfile
from dataclasses import dataclass
from pathlib import Path

from simbox.core.fs import (
    atomic_write_json,
    ensure_free_disk_space,
    fsync_dir,
    read_bounded_regular_bytes,
    try_rename_noreplace,
)
from simbox.core.validate import validate_safe_segment
from simbox.errors import FabricError
from simbox.fabric.protocol import validate_driver_path
from simbox.fabric.simstate import (
    MAX_SIMSTATE_JSON_BYTES,
    MAX_SIMSTATE_UNCOMPRESSED_BYTES,
    MAX_SIMSTATE_WIRE_BYTES,
    SimstateFixture,
    collect_simstate_files,
    create_simstate,
    extract_simstate,
    load_simstate,
)
from simbox.paths import SimboxPaths


@dataclass(frozen=True)
class StateFork:
    workspace: Path
    parent_state_id: str
    parent_sha256: str
    restore_method: str = "simstate-extract"

    def to_dict(self) -> dict[str, str]:
        return {
            "workspace": str(self.workspace),
            "parent_state_id": self.parent_state_id,
            "parent_sha256": self.parent_sha256,
            "restore_method": self.restore_method,
        }


def fork_simstate(
    paths: SimboxPaths,
    state_file: Path | str,
    *,
    name: str,
    parent_sha256: str,
    expected_bundle_id: str | None = None,
    expected_platform: str | None = None,
) -> StateFork:
    """Publish a private writable fixture under SIMBOX_HOME/state-forks/name."""
    validate_safe_segment(name, label="fork name", error_cls=FabricError)
    root = paths.home / "state-forks"
    target = root / name
    try:
        data = _verified_bytes(state_file, parent_sha256)
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        if root.is_symlink():
            raise FabricError("Refusing symlinked state-forks directory")
        ensure_free_disk_space(root, len(data) + MAX_SIMSTATE_UNCOMPRESSED_BYTES)
        with tempfile.TemporaryDirectory(dir=root, prefix=".fork-") as tmp:
            # Extract exactly the bytes we hashed, even if the source changes.
            snapshot = Path(tmp) / "parent.simstate"
            snapshot.write_bytes(data)
            child = Path(tmp) / "child"
            fixture = extract_simstate(snapshot, child)
            if expected_bundle_id is not None and fixture.bundle_id != expected_bundle_id:
                raise FabricError("Parent .simstate bundle ID mismatch")
            if expected_platform is not None and fixture.platform != expected_platform:
                raise FabricError("Parent .simstate platform mismatch")
            result = StateFork(target, fixture.state_id, parent_sha256)
            atomic_write_json(child / "fork.json", result.to_dict(), mode=0o600)
            fsync_dir(child)
            published = try_rename_noreplace(child, target)
            if published is None:
                raise FabricError("Filesystem lacks atomic no-replace rename for state forks")
            if not published:
                raise FabricError(f"State fork already exists: {target}")
            fsync_dir(root)
            return result
    except OSError as exc:
        raise FabricError(f"Cannot fork .simstate into {target}: {exc}") from exc


def _verified_bytes(state_file: Path | str, parent_sha256: str) -> bytes:
    if not isinstance(parent_sha256, str) or not re.fullmatch("[0-9a-f]{64}", parent_sha256):
        raise FabricError("parent_sha256 must be a lowercase SHA-256 digest")
    source = validate_driver_path(state_file, "state_file")
    data = read_bounded_regular_bytes(source, MAX_SIMSTATE_WIRE_BYTES)
    if hashlib.sha256(data).hexdigest() != parent_sha256:
        raise FabricError("Parent .simstate SHA-256 mismatch")
    return data


def _raise_walk_error(error: OSError) -> None:
    raise error


def checkpoint_simstate(
    paths: SimboxPaths, dest_path: Path | str, *, name: str, parent: Path | str, parent_sha256: str
) -> SimstateFixture:
    """Repack only the fork's app files, taking metadata from the pinned archive."""
    validate_safe_segment(name, label="fork name", error_cls=FabricError)
    root = paths.home / "state-forks"
    workspace = root / name
    dest = validate_driver_path(dest_path, "dest_path")
    try:
        if root.is_symlink() or workspace.is_symlink() or not workspace.is_dir():
            raise FabricError("Expected a private state fork directory")
        if dest.parent.resolve(strict=True).is_relative_to(root.resolve(strict=True)):
            raise FabricError("Checkpoint destination must be outside state-forks")
        data = _verified_bytes(parent, parent_sha256)
        ensure_free_disk_space(
            dest.parent, len(data) + MAX_SIMSTATE_UNCOMPRESSED_BYTES + MAX_SIMSTATE_WIRE_BYTES
        )
        with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".checkpoint-") as tmp:
            snapshot = Path(tmp) / "parent.simstate"
            snapshot.write_bytes(data)
            original = Path(tmp) / "original"
            fixture = extract_simstate(snapshot, original)
            expected = StateFork(workspace, fixture.state_id, parent_sha256)
            record = (json.dumps(expected.to_dict(), indent=2, sort_keys=True) + "\n").encode()
            if (
                read_bounded_regular_bytes(workspace / "fork.json", MAX_SIMSTATE_JSON_BYTES)
                != record
            ):
                raise FabricError("Fork lineage does not match the verified parent")
            # Only files/ is editable. Never silently replace edited metadata
            # (including optional environment and keychain fixtures) from the parent.
            metadata = {entry.name for entry in original.iterdir() if entry.name != "files"}
            for entry in workspace.iterdir():
                if entry.name not in metadata and entry.name not in {"files", "fork.json"}:
                    raise FabricError("Unexpected fork entry outside files/")
            for member in metadata:
                if (
                    read_bounded_regular_bytes(workspace / member, MAX_SIMSTATE_WIRE_BYTES)
                    != (original / member).read_bytes()
                ):
                    raise FabricError("Fork metadata does not match the verified parent")
            files = workspace / "files"
            # Check and pack the same bytes. Redaction can otherwise hide a change
            # to the plist that restore will replace with the parent's defaults.
            snapshot_files = (
                collect_simstate_files(files)
                if fixture.member_hashes or os.path.lexists(files)
                else {}
            )
            if fixture.defaults:
                prefs = f"files/Library/Preferences/{fixture.bundle_id}.plist".casefold()
                for member in fixture.member_hashes.keys() | snapshot_files.keys():
                    if member.casefold() != prefs:
                        continue
                    payload = snapshot_files.get(member)
                    if payload is None or hashlib.sha256(
                        payload
                    ).hexdigest() != fixture.member_hashes.get(member):
                        raise FabricError("Cannot edit preferences overridden by parent defaults")
            staged = Path(tmp) / "child.simstate"
            create_simstate(
                staged,
                name=fixture.name,
                bundle_id=fixture.bundle_id,
                platform=fixture.platform,
                files_map=snapshot_files,
                defaults=fixture.defaults,
                defaults_encoded=True,
                permissions=fixture.permissions,
                synthetic_keychain=fixture.synthetic_keychain,
                environment=fixture.environment,
                keychain_stubs=fixture.keychain_stubs,
                notes=fixture.notes,
                redact=fixture.redacted,
                source_backend=fixture.source_backend,
                source_device=fixture.source_device,
                parent_state_id=fixture.state_id,
                parent_sha256=parent_sha256,
            )
            child = load_simstate(staged)
            # Packing normally filters unsupported locations and keychain artifacts.
            # In a writable fork that would discard edits without telling the caller.
            if files.exists():
                for directory, dirs, names in files.walk(on_error=_raise_walk_error):
                    if any((directory / d).is_symlink() for d in dirs):
                        raise FabricError("Unexpected symlink in fork")
                    for filename in names:
                        member = (directory / filename).relative_to(workspace).as_posix()
                        if member not in child.member_hashes:
                            raise FabricError(f"Checkpoint would omit unsupported file: {member}")
            staged.chmod(0o400)
            published = try_rename_noreplace(staged, dest)
            if published is None:
                raise FabricError("Filesystem lacks atomic no-replace rename for checkpoints")
            if not published:
                raise FabricError(f"Checkpoint already exists: {dest}")
            fsync_dir(dest.parent)
            return child
    except (OSError, RuntimeError) as exc:
        raise FabricError(f"Cannot checkpoint fork {name}: {exc}") from exc
