"""Build once on a paired Mac, compare with Linux and replay the same artifact."""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path
from typing import Any

from simbox.errors import FabricError
from simbox.fabric.artifacts import ArtifactStore
from simbox.fabric.drivers.remote_mesh import RemoteMeshClient, RemoteMeshDriver
from simbox.fabric.mesh_protocol import validate_source_rev
from simbox.fabric.models import BackendKind, NodeStatus, StepKind
from simbox.fabric.protocol import DriverRegistry
from simbox.fabric.runner import discover_fabric_executors
from simbox.fabric.spec import parse_project_spec_toml
from simbox.fabric.verify import VerifyPlan, replay_simtrace, run_differential_verify
from simbox.fabric.workflows import execute_named_workflow
from simbox.paths import SimboxPaths

MAC = "team-mac"
LINUX = "local-linux-x86sim"
PRODUCT = ".simbox/DerivedData/Build/Products/Debug-iphonesimulator/Demo.app"


def run(
    paths: SimboxPaths,
    client: RemoteMeshClient,
    revision: str,
    output: Path,
    *,
    registry: DriverRegistry | None = None,
    settle_seconds: float = 2,
) -> dict[str, Any]:
    if len(validate_source_rev(revision)) != 40:
        raise FabricError("Supply the full Git commit ID")
    text = Path(__file__).with_name("simbox.toml").read_text(encoding="utf-8")
    spec = parse_project_spec_toml(text)
    (device,) = spec.devices
    drivers, nodes = discover_fabric_executors(
        paths, registry=registry, remote_client=client, spec=spec
    )
    ready = {node.node_id: node.backend for node in nodes if node.status == NodeStatus.READY}
    mac = drivers.get(MAC)
    if (
        ready.get(MAC) != BackendKind.MAC_NATIVE
        or not isinstance(mac, RemoteMeshDriver)
        or not {"run-step", "cas-install"}.issubset(mac.mesh_features)
        or ready.get(LINUX) != BackendKind.LINUX_X86SIM
        or isinstance(drivers.get(LINUX), RemoteMeshDriver)
    ):
        raise FabricError(
            "Need ready local x86sim and an enrolled team-mac with remote execution and CAS"
        )
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    receipt = execute_named_workflow(
        paths,
        spec,
        "build-app",
        expected_kind=StepKind.BUILD,
        node_override=MAC,
        expected_enrollment_id=mac.enrollment_id,
        expected_source_rev=revision,
        output_artifact=PRODUCT,
        output_kind="app-bundle",
        executors=drivers,
        nodes=nodes,
    )
    if not receipt.ok or not receipt.artifact_id or receipt.source_rev != revision:
        raise FabricError(f"Mac build failed or returned unexpected provenance: {receipt.detail}")
    artifact = ArtifactStore(paths).verified_manifest(receipt.artifact_id)
    plan = VerifyPlan(
        device_name=device.name,
        platform=device.platform,
        preset=device.preset,
        runtime=device.runtime,
        artifact_id=artifact.artifact_id,
        target_node_ids=(MAC, LINUX),
        baseline_node_id=MAC,
        settle_seconds=settle_seconds,
        trace_out=output / "compare.simtrace",
        always_write_trace=True,
        spec_toml_text=text,
    )
    first = run_differential_verify(paths, plan, spec=spec, executors=drivers, nodes=nodes)
    if not first.trace_path:
        raise FabricError(f"Missing comparison trace: {first.trace_error or first.summary}")
    replay = replay_simtrace(
        paths,
        first.trace_path,
        re_run=True,
        spec=spec,
        executors=drivers,
        nodes=nodes,
        trace_out=output / "replay.simtrace",
    )["re_run"]
    if first.artifact_id != artifact.artifact_id or replay["artifact_id"] != artifact.artifact_id:
        raise FabricError("The verification artifact changed")
    return {
        "ok": first.ok and replay["ok"],
        "source_rev": receipt.source_rev,
        "artifact_id": artifact.artifact_id,
        "comparison": first.to_dict(),
        "replay": replay,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revision", help="Full Git commit ID of the clean Mac checkout")
    parser.add_argument("output", type=Path, help="New directory for traces")
    args = parser.parse_args()
    try:
        client = RemoteMeshClient(os.environ["SIMBOX_CONSOLE_URL"], os.environ["SIMBOX_AUTH_TOKEN"])
        result = run(SimboxPaths(), client, args.revision, args.output)
    except (KeyError, FabricError, OSError) as exc:
        parser.error(str(exc))
    json.dump(result, sys.stdout, indent=2)
    sys.stdout.write("\n")
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
