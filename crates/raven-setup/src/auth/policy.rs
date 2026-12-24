// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Capability policy: caller identity is bound by the trusted transport, never the request body.

use std::collections::{BTreeMap, BTreeSet};

use crate::wire::{ErrorCode, ProtocolError};

/// Caller identity bound by the trusted control-plane transport (human or optional agent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    /// Authenticated principal name.
    pub principal: String,
    /// Whether this caller is the optional agent frontend.
    pub agent: bool,
}

impl Caller {
    /// Construct a human caller.
    pub fn new(principal: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            agent: false,
        }
    }

    /// Construct an agent caller.
    pub fn agent(principal: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            agent: true,
        }
    }
}

/// Actions guarded by capability-specific policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    /// Discovery, probe, view, query capabilities and session creation.
    Observe,
    /// Validation, planning and session refresh.
    Plan,
    /// Invoking mutation or operation capabilities.
    Invoke,
    /// Applying a one-use plan.
    Apply,
    /// Confirming an awaiting-confirmation transaction.
    Confirm,
    /// Explicit rollback/compensation.
    Rollback,
    /// Starting, inspecting or cancelling operations.
    ControlOperation,
    /// Explicit module activation or deactivation.
    ManageModule,
}

impl Permission {
    /// All permissions, for convenient full-class grants.
    pub const ALL: [Self; 8] = [
        Self::Observe,
        Self::Plan,
        Self::Invoke,
        Self::Apply,
        Self::Confirm,
        Self::Rollback,
        Self::ControlOperation,
        Self::ManageModule,
    ];
}

/// One policy grant for a principal, class and optional capability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// Class id, or `*` for every class.
    pub class: String,
    /// Optional capability id restriction; `None` grants all capabilities in the class.
    pub capability: Option<String>,
    /// Permissions granted by this rule.
    pub permissions: BTreeSet<Permission>,
}

impl Grant {
    /// Grant permissions on one class.
    pub fn class(
        class: impl Into<String>,
        permissions: impl IntoIterator<Item = Permission>,
    ) -> Self {
        Self {
            class: class.into(),
            capability: None,
            permissions: permissions.into_iter().collect(),
        }
    }

    /// Grant permissions on one capability in a class.
    pub fn capability(
        class: impl Into<String>,
        capability: impl Into<String>,
        permissions: impl IntoIterator<Item = Permission>,
    ) -> Self {
        Self {
            class: class.into(),
            capability: Some(capability.into()),
            permissions: permissions.into_iter().collect(),
        }
    }

    /// Grant every permission on one class.
    pub fn all(class: impl Into<String>) -> Self {
        Self::class(class, Permission::ALL)
    }
}

/// Default-deny policy over trusted caller principals.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    grants: BTreeMap<String, Vec<Grant>>,
    agent_enabled: bool,
}

impl Policy {
    /// Construct a default-deny policy with the optional agent disabled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Allow or forbid agent callers.
    pub fn with_agent_enabled(mut self, enabled: bool) -> Self {
        self.agent_enabled = enabled;
        self
    }

    /// Install a grant for `principal`.
    pub fn grant(&mut self, principal: impl Into<String>, grant: Grant) {
        self.grants.entry(principal.into()).or_default().push(grant);
    }

    /// Check whether `caller` may perform `permission` on `class`/`capability`.
    pub fn allow(
        &self,
        caller: &Caller,
        permission: Permission,
        class: Option<&str>,
        capability: Option<&str>,
    ) -> Result<(), ProtocolError> {
        if caller.principal.trim().is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::Auth,
                "caller identity is not bound",
            ));
        }
        if caller.agent && !self.agent_enabled {
            return Err(ProtocolError::new(
                ErrorCode::AgentDisabled,
                "optional agent frontend is disabled",
            ));
        }
        let allowed = self.grants.get(&caller.principal).is_some_and(|grants| {
            grants.iter().any(|grant| {
                grant.permissions.contains(&permission)
                    && class.is_some_and(|class| grant.class == "*" || grant.class == class)
                    && capability.is_none_or(|capability| {
                        grant.capability.is_none()
                            || grant.capability.as_deref() == Some(capability)
                    })
            })
        });
        if allowed {
            Ok(())
        } else {
            let mut error = ProtocolError::new(
                ErrorCode::Denied,
                format!(
                    "principal `{}` lacks permission `{permission:?}`",
                    caller.principal
                ),
            );
            if let Some(class) = class {
                error = error.with_class(class);
            }
            Err(error)
        }
    }

    /// Whether a principal has any grant (used for global discovery/health visibility).
    pub fn has_any_grant(&self, caller: &Caller) -> bool {
        self.grants
            .get(&caller.principal)
            .is_some_and(|grants| !grants.is_empty())
    }

    /// Check a permission across any class (for global list/operation operations).
    pub fn allow_any(&self, caller: &Caller, permission: Permission) -> Result<(), ProtocolError> {
        if caller.principal.trim().is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::Auth,
                "caller identity is not bound",
            ));
        }
        if caller.agent && !self.agent_enabled {
            return Err(ProtocolError::new(
                ErrorCode::AgentDisabled,
                "optional agent frontend is disabled",
            ));
        }
        let allowed = self.grants.get(&caller.principal).is_some_and(|grants| {
            grants
                .iter()
                .any(|grant| grant.permissions.contains(&permission))
        });
        if allowed {
            Ok(())
        } else {
            Err(ProtocolError::new(
                ErrorCode::Denied,
                format!(
                    "principal `{}` lacks permission `{permission:?}`",
                    caller.principal
                ),
            ))
        }
    }

    /// Whether the optional agent frontend is enabled.
    pub fn agent_enabled(&self) -> bool {
        self.agent_enabled
    }
}

#[cfg(test)]
#[path = "policy_ut.rs"]
mod tests;
