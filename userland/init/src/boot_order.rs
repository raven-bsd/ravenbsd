// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure getty dependency selection, shared by native startup and host tests.
use alloc::vec::Vec;
use raven_svc_manifest::Manifest;

pub(crate) const MAX_ROOT_STARTS: usize = 4;

/// Compact an already validated topological order after root activation.
/// A provider started during bootstrap no longer costs its consumer a wave.
/// Bound simultaneous executable reads and keep one-shot and file-readiness
/// jobs isolated, including the keyboard assessment before the login banner.
pub(crate) fn root_batches(
    services: &[Manifest],
    waves: &[Vec<usize>],
    cpus: usize,
    pending: impl Fn(usize) -> bool,
) -> Vec<Vec<usize>> {
    use raven_svc_manifest::Readiness;
    let limit = cpus.clamp(1, MAX_ROOT_STARTS);
    if limit == 1 {
        return waves
            .iter()
            .flatten()
            .copied()
            .filter(|&i| pending(i))
            .map(|i| alloc::vec![i])
            .collect();
    }
    let mut depths = alloc::vec![0usize; services.len()];
    let mut levels: Vec<Vec<usize>> = Vec::new();
    for &index in waves.iter().flatten().filter(|&&i| pending(i)) {
        let depth = services[index]
            .needs
            .iter()
            .filter_map(|need| {
                services.iter().position(|s| {
                    s.enable
                        && if need.starts_with("scheme:") {
                            s.provides.contains(need)
                        } else {
                            s.name == *need
                        }
                })
            })
            .map(|i| depths[i])
            .max()
            .unwrap_or(0);
        depths[index] = depth + 1;
        if depth == levels.len() {
            levels.push(Vec::new());
        }
        levels[depth].push(index);
    }

    let mut batches = Vec::new();
    for level in levels {
        let mut group = Vec::new();
        for index in level {
            let alone = matches!(services[index].readiness, Readiness::File | Readiness::Exit);
            if !group.is_empty() && (alone || group.len() == limit) {
                batches.push(core::mem::take(&mut group));
            }
            group.push(index);
            if alone {
                batches.push(core::mem::take(&mut group));
            }
        }
        if !group.is_empty() {
            batches.push(group);
        }
    }
    batches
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
