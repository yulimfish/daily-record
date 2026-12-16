//! Continuous session-scoped export consent bound to an authenticated peer identity.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Identity {
    pub device: [u8; 16],
    pub plugin: [u8; 16],
    pub pairing_generation: u64,
}

#[derive(Clone, Copy, Debug)]
struct Grant {
    session: [u8; 16],
    identity: Identity,
    last_seq: Option<u64>,
}

/// Session-scoped sync authorization that survives temporary disconnect/unavailability
/// for the exact paired identity, freezes at `last_seq` on recording stop, and revokes
/// immediately when a different peer identity presents itself.
#[derive(Clone, Copy, Debug)]
pub struct Consent {
    grant: Option<Grant>,
}

impl Consent {
    pub const fn new() -> Self {
        Self { grant: None }
    }

    pub fn allow_session(&mut self, session: [u8; 16], identity: Identity) {
        self.grant = Some(Grant {
            session,
            identity,
            last_seq: None,
        });
    }

    pub fn stop(&mut self, last_seq: u64) {
        if let Some(grant) = &mut self.grant {
            grant.last_seq = Some(grant.last_seq.map_or(last_seq, |prev| prev.min(last_seq)));
        }
    }

    pub fn revoke(&mut self) {
        self.grant = None;
    }

    pub fn is_active(&self) -> bool {
        self.grant.is_some()
    }

    pub(crate) fn session(&self) -> Option<[u8; 16]> {
        self.grant.map(|grant| grant.session)
    }

    /// Check whether `identity` matches the consented peer without naming a segment.
    /// Returns `false` without revoking when `identity` is `None`, and revokes on mismatch.
    pub fn matches_peer(&mut self, identity: Option<Identity>) -> bool {
        let Some(grant) = self.grant else {
            return false;
        };
        let Some(id) = identity else {
            return false;
        };
        if id != grant.identity {
            self.grant = None;
            return false;
        }
        true
    }

    pub fn allows(&mut self, session: [u8; 16], seq: u64, identity: Option<Identity>) -> bool {
        let Some(grant) = self.grant else {
            return false;
        };
        let Some(id) = identity else {
            return false;
        };
        if id != grant.identity {
            self.grant = None;
            return false;
        }
        if session != grant.session {
            return false;
        }
        if let Some(max_seq) = grant.last_seq {
            if seq > max_seq {
                return false;
            }
        }
        true
    }
}
