//! Exact recovery intents and observation-only reconciliation.

use serde::{Deserialize, Serialize};

pub const POLICY_VERSION: u32 = 1;
pub const PLAN_LIFETIME_SECONDS: i64 = 15 * 60;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskIdentity {
    pub path: String,
    pub owner: String,
    pub definition: String,
    pub access: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskState {
    pub identity: TaskIdentity,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub id: String,
    pub requester: String,
    pub before: TaskState,
    pub undo_for: Option<String>,
    pub policy_version: u32,
    pub created_at: i64,
    pub expires_at: i64,
}

impl Intent {
    pub fn new(id: String, before: TaskState, undo_for: Option<String>, now: i64) -> Option<Self> {
        let intent = Self {
            id,
            requester: before.identity.owner.clone(),
            before,
            undo_for,
            policy_version: POLICY_VERSION,
            created_at: now,
            expires_at: now.checked_add(PLAN_LIFETIME_SECONDS)?,
        };
        intent.is_well_formed().then_some(intent)
    }

    pub fn is_well_formed(&self) -> bool {
        valid_id(&self.id)
            && self.policy_version == POLICY_VERSION
            && self.requester == self.before.identity.owner
            && self.expires_at.checked_sub(self.created_at) == Some(PLAN_LIFETIME_SECONDS)
            && match &self.undo_for {
                None => self.before.enabled,
                Some(original) => {
                    !self.before.enabled && original != &self.id && valid_id(original)
                }
            }
    }

    pub fn is_current(&self, requester: &str, now: i64) -> bool {
        self.is_well_formed()
            && self.requester == requester
            && self.created_at <= now
            && now < self.expires_at
    }

    pub fn intended_enabled(&self) -> bool {
        !self.before.enabled
    }

    pub fn reconcile(&self, observed: Option<&TaskState>) -> Readback {
        match observed {
            Some(state) if self.is_well_formed() && state.identity == self.before.identity => {
                if state.enabled == self.intended_enabled() {
                    Readback::Verified
                } else {
                    Readback::Unchanged
                }
            }
            _ => Readback::ManualRecovery,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Readback {
    Verified,
    Unchanged,
    ManualRecovery,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_is_scoped_and_reconciliation_requires_the_exact_identity() {
        let before = TaskState {
            identity: TaskIdentity {
                path: "\\Fixture".into(),
                owner: "owner".into(),
                definition: "one logon trigger".into(),
                access: "owner and system".into(),
            },
            enabled: true,
        };
        let apply =
            Intent::new("a".repeat(32), before.clone(), None, 10).expect("valid apply plan");
        assert!(apply.is_current("owner", 10));
        assert!(!apply.is_current("owner", 9));
        assert!(!apply.is_current("owner", 910));
        assert!(!apply.is_current("other", 10));
        assert_eq!(apply.reconcile(Some(&before)), Readback::Unchanged);
        assert_eq!(apply.reconcile(None), Readback::ManualRecovery);

        let mut after = before.clone();
        after.enabled = false;
        assert_eq!(apply.reconcile(Some(&after)), Readback::Verified);
        let undo = Intent::new("b".repeat(32), after.clone(), Some(apply.id.clone()), 20)
            .expect("valid undo plan");
        assert_eq!(undo.reconcile(Some(&before)), Readback::Verified);
        after.identity.definition.push_str(" changed");
        assert_eq!(apply.reconcile(Some(&after)), Readback::ManualRecovery);
    }
}
