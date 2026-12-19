//! Admission uses probed capabilities. Operators may tighten the mandatory floor.
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::SafeSegment;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
#[serde(rename_all = "kebab-case")]
pub enum BackendKind {
    #[serde(rename = "linux-x86sim")]
    LinuxX86Sim,
    LinuxKvmVm,
    MacNative,
    MacTartVm,
    PhysicalIos,
    Android,
    ExternalInterop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
#[serde(rename_all = "kebab-case")]
pub enum HardwareProvenance {
    AppleHardware,
    LinuxEmulated,
    LinuxKvm,
    PhysicalDevice,
    AndroidHost,
    ExternalProvider,
}

impl BackendKind {
    fn provenance(self) -> HardwareProvenance {
        use HardwareProvenance::*;
        match self {
            Self::LinuxX86Sim => LinuxEmulated,
            Self::LinuxKvmVm => LinuxKvm,
            Self::MacNative | Self::MacTartVm => AppleHardware,
            Self::PhysicalIos => PhysicalDevice,
            Self::Android => AndroidHost,
            Self::ExternalInterop => ExternalProvider,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
#[serde(rename_all = "kebab-case")]
pub enum StepKind {
    Preflight,
    DevRun,
    Build,
    Test,
    #[serde(rename = "xctest")]
    XcTest,
    KmpLink,
    XcodeAsset,
    Sign,
    Archive,
    Release,
    Verify,
    Sweep,
    Boot,
}

impl StepKind {
    pub const fn requires_apple(self) -> bool {
        matches!(
            self,
            Self::Sign | Self::Archive | Self::Release | Self::KmpLink | Self::XcodeAsset
        )
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    pub require_apple_hardware_for: Vec<StepKind>,
    pub deny: Vec<StepKind>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeCapabilities {
    pub id: SafeSegment,
    pub backend: BackendKind,
    pub provenance: HardwareProvenance,
    pub ready: bool,
    pub supported_steps: Vec<StepKind>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RouteError {
    #[error("policy forbids this step")]
    Denied,
    #[error("no ready, compatible node meets the provenance requirement")]
    Unavailable,
}

/// The caller orders candidates by preference and supplies verified inventory.
/// Never infer provenance from a user-selected backend alone.
pub fn route_step<'a>(
    step: StepKind,
    policy: &PolicyConfig,
    nodes: &'a [NodeCapabilities],
) -> Result<&'a NodeCapabilities, RouteError> {
    if policy.deny.contains(&step) {
        return Err(RouteError::Denied);
    }
    let restricted = step.requires_apple() || policy.require_apple_hardware_for.contains(&step);
    nodes
        .iter()
        .find(|node| {
            node.ready
                && node.supported_steps.contains(&step)
                && node.provenance == node.backend.provenance()
                && (!restricted
                    || matches!(
                        node.provenance,
                        HardwareProvenance::AppleHardware | HardwareProvenance::PhysicalDevice
                    ))
        })
        .ok_or(RouteError::Unavailable)
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(5)]
    fn overrides_preserve_provenance() {
        let step = kani::any();
        let policy = PolicyConfig {
            require_apple_hardware_for: if kani::any() { vec![step] } else { vec![] },
            deny: if kani::any() { vec![step] } else { vec![] },
        };
        let nodes = [NodeCapabilities {
            id: SafeSegment::new("n").unwrap(),
            backend: kani::any(),
            provenance: kani::any(),
            ready: kani::any(),
            supported_steps: vec![kani::any()],
        }];
        let result = route_step(step, &policy, &nodes);
        let candidate = &nodes[0];
        if candidate.ready
            && candidate.backend == BackendKind::MacNative
            && candidate.provenance == HardwareProvenance::AppleHardware
            && candidate.supported_steps[0] == step
            && policy.deny.is_empty()
        {
            assert!(result.is_ok());
        }
        if let Ok(node) = result {
            assert!(node.ready && node.supported_steps[0] == step && policy.deny.is_empty());
            if matches!(
                step,
                StepKind::Sign
                    | StepKind::Archive
                    | StepKind::Release
                    | StepKind::KmpLink
                    | StepKind::XcodeAsset
            ) || !policy.require_apple_hardware_for.is_empty()
            {
                assert!(matches!(
                    node.provenance,
                    HardwareProvenance::AppleHardware | HardwareProvenance::PhysicalDevice
                ));
                assert!(matches!(
                    node.backend,
                    BackendKind::MacNative | BackendKind::MacTartVm | BackendKind::PhysicalIos
                ));
            }
        }
    }
}
