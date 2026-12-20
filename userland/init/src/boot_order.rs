// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure getty dependency selection, shared by native startup and host tests.
use alloc::vec::Vec;
use raven_svc_manifest::Manifest;

pub(crate) const MAX_ROOT_STARTS: usize = 4;

/// Pending entries retain validated topological order. Only entries in
/// this post-pivot selection can block one another; the bootstrap is over.
pub(crate) struct RootStarts {
    pending: Vec<usize>,
    active: Vec<usize>,
    limit: usize,
}

fn provides(service: &Manifest, need: &str) -> bool {
    service.enable
        && if need.starts_with("scheme:") {
            service.provides.iter().any(|name| name == need)
        } else {
            service.name == need
        }
}

impl RootStarts {
    pub(crate) fn new(waves: &[Vec<usize>], cpus: usize, selected: impl Fn(usize) -> bool) -> Self {
        let limit = cpus.clamp(1, MAX_ROOT_STARTS);
        Self {
            pending: waves
                .iter()
                .flatten()
                .copied()
                .filter(|&i| selected(i))
                .collect(),
            active: Vec::with_capacity(limit),
            limit,
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.active.is_empty() && self.pending.is_empty()
    }

    /// Make one admission at a time. Waiting for an unrelated provider
    /// must not delay a runnable consumer. File and exit jobs run alone;
    /// independent jobs may still start while an earlier job is active.
    pub(crate) fn next(
        &mut self,
        services: &[Manifest],
        settled: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        use raven_svc_manifest::Readiness;
        self.active.retain(|&i| !settled(i));
        let alone = |i: usize| matches!(services[i].readiness, Readiness::File | Readiness::Exit);
        if self.active.len() == self.limit || self.active.iter().any(|&i| alone(i)) {
            return None;
        }
        for (pos, &i) in self.pending.iter().enumerate() {
            if alone(i) && (pos != 0 || !self.active.is_empty()) {
                continue;
            }
            // A dependency can only be active or earlier in this order.
            if services[i].needs.iter().any(|need| {
                self.active
                    .iter()
                    .chain(&self.pending[..pos])
                    .any(|&j| provides(&services[j], need))
            }) {
                continue;
            }
            self.active.push(self.pending.remove(pos));
            return Some(i);
        }
        None
    }
}

pub(crate) fn boot_order(services: &[Manifest], getty: usize) -> (Vec<bool>, Vec<usize>) {
    let mut closure = alloc::vec![false; services.len()];
    let mut stack = alloc::vec![getty];
    while let Some(index) = stack.pop() {
        if closure.get(index).copied().unwrap_or(false) {
            continue;
        }
        if let Some(slot) = closure.get_mut(index) {
            *slot = true;
        }
        let Some(service) = services.get(index) else {
            continue;
        };
        for need in &service.needs {
            let provider = services
                .iter()
                .position(|candidate| provides(candidate, need));
            if let Some(provider) = provider {
                stack.push(provider);
            }
        }
    }
    let optional = services
        .iter()
        .enumerate()
        .filter(|(index, service)| {
            service.enable && *index != getty && !closure.get(*index).copied().unwrap_or(false)
        })
        .map(|(index, _)| index)
        .collect();
    (closure, optional)
}

#[cfg(test)]
#[path = "boot_order_ut.rs"]
mod tests;
