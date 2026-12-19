//! A trusted issuer supplies a fresh, random 256-bit token for each grant.
//! There is one authoritative instance. Keep it under the revocation lock.
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{SafeSegment, Sha256Digest};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
#[serde(rename_all = "snake_case")]
pub enum GrantRole {
    View,
    Fork,
    Control,
}

/// Exact scope. Control does not implicitly include the ability to fork.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub project: SafeSegment,
    pub target: SafeSegment,
    pub role: GrantRole,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GrantError {
    #[error("grant must expire after issuance")]
    InvalidLifetime,
    #[error("capability denied")]
    Denied,
}

/// No plaintext, cloning, public setters or client-supplied serialized state.
pub struct Grant {
    digest: Sha256Digest,
    scope: Scope,
    issued_at: u64,
    expires_at: u64,
    revoked: bool,
}

impl Grant {
    /// Both times are seconds on the same trusted clock.
    pub fn issue(
        token: &[u8; 32],
        scope: Scope,
        issued_at: u64,
        expires_at: u64,
    ) -> Result<Self, GrantError> {
        if expires_at <= issued_at {
            return Err(GrantError::InvalidLifetime);
        }
        Ok(Self {
            digest: Sha256Digest::of(token),
            scope,
            issued_at,
            expires_at,
            revoked: false,
        })
    }

    pub fn revoke(&mut self) {
        self.revoked = true;
    }

    pub fn verify(&self, token: &[u8; 32], scope: &Scope, now: u64) -> Result<(), GrantError> {
        self.verify_digest(Sha256Digest::of(token), scope, now)
    }

    fn verify_digest(
        &self,
        digest: Sha256Digest,
        scope: &Scope,
        now: u64,
    ) -> Result<(), GrantError> {
        // Fixed-size constant-time digest comparison, even for invalid public scopes.
        let valid = (digest == self.digest)
            & !self.revoked
            & (self.issued_at <= now)
            & (now < self.expires_at)
            & (scope == &self.scope);
        valid.then_some(()).ok_or(GrantError::Denied)
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(34)]
    fn exact_capability_only() {
        fn scope(project: bool, target: bool, role: GrantRole) -> Scope {
            Scope {
                project: SafeSegment::new(if project { "a" } else { "b" }).unwrap(),
                target: SafeSegment::new(if target { "x" } else { "y" }).unwrap(),
                role,
            }
        }
        let (project, target, role, now) = (kani::any(), kani::any(), kani::any(), kani::any());
        let bytes: [u8; 32] = kani::any();
        let given: [u8; 32] = kani::any();
        let mut grant = Grant {
            digest: Sha256Digest::from_bytes(bytes),
            scope: scope(true, true, kani::any()),
            issued_at: kani::any(),
            expires_at: kani::any(),
            revoked: kani::any(),
        };
        let request = scope(project, target, role);
        let presented = Sha256Digest::from_bytes(given);
        let allowed = grant.verify_digest(presented, &request, now).is_ok();
        assert_eq!(
            allowed,
            bytes == given
                && project
                && target
                && role == grant.scope.role
                && !grant.revoked
                && (grant.issued_at..grant.expires_at).contains(&now)
        );
        grant.revoke();
        assert!(grant.verify_digest(presented, &request, now).is_err());
    }
}
