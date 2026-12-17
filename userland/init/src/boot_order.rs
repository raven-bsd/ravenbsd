// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure getty dependency selection, shared by native startup and host tests.
use alloc::vec::Vec;
use raven_svc_manifest::Manifest;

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
            let provider = if need.starts_with("scheme:") {
                services.iter().position(|candidate| {
                    candidate.enable && candidate.provides.iter().any(|provide| provide == need)
                })
            } else {
                services
                    .iter()
                    .position(|candidate| candidate.enable && candidate.name == *need)
            };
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
