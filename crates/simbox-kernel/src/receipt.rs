//! An integrity pin must come from a trusted channel independent of the receipt.
//! A digest alone authenticates neither the emitter nor their hardware.
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{EvidenceTier, Sha256Digest, manifest::canonical_json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationReceipt {
    pub parent_world_sha256: Sha256Digest,
    pub spec_sha256: Sha256Digest,
    pub candidate_sha256: Sha256Digest,
    /// Digest of the complete ordered seed schedule and its outcomes.
    pub seed_summary: Sha256Digest,
    pub evidence_tier: EvidenceTier,
}

#[derive(Debug, Error)]
pub enum ReceiptError {
    #[error("cannot encode verification receipt")]
    Encoding(#[from] serde_json::Error),
    #[error("receipt does not match its trusted digest")]
    PinMismatch,
    #[error("the requested kind of evidence is absent")]
    WrongTier,
}

impl VerificationReceipt {
    pub fn pin(&self) -> Result<Sha256Digest, ReceiptError> {
        let mut bytes = b"simbox.verification-receipt.v1\0".to_vec();
        bytes.extend(canonical_json(self)?);
        Ok(Sha256Digest::of(&bytes))
    }

    /// Require exact evidence. Even a formal proof cannot assert a live run.
    pub fn verify(
        &self,
        trusted_pin: Sha256Digest,
        required: EvidenceTier,
    ) -> Result<(), ReceiptError> {
        if self.pin()? != trusted_pin {
            return Err(ReceiptError::PinMismatch);
        }
        if self.evidence_tier != required {
            return Err(ReceiptError::WrongTier);
        }
        Ok(())
    }
}
