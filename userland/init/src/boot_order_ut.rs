// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Boot ordering: getty's closure before getty, optional services after.

use super::*;

fn service(name: &str, needs: &[&str], provides: &[&str]) -> Manifest {
    Manifest {
        name: name.into(),
        needs: needs.iter().map(|need| (*need).into()).collect(),
        provides: provides.iter().map(|provide| (*provide).into()).collect(),
        ..Manifest::default()
    }
}

fn graph() -> Vec<Manifest> {
    vec![
        service("logd", &[], &[]),
        service("vfsd", &[], &[]),
        service("consd", &[], &[]),
        service("ptyd", &["logd"], &["scheme:pty"]),
        service("getty", &["consd", "vfsd", "scheme:pty"], &[]),
        service("sshd", &["vfsd"], &[]),
        service("ssh-hostkeys", &["vfsd"], &[]),
    ]
}

#[test]
fn every_getty_dependency_is_in_the_closure() {
    let services = graph();
    let getty = 4;
    let (closure, optional) = boot_order(&services, getty);
    for index in 0..=getty {
        assert!(
            closure[index],
            "dependency {index} is not in the getty closure"
        );
    }
    assert_eq!(optional, vec![5, 6]);
    assert!(optional.iter().all(|index| *index != getty));
}

#[test]
fn ssh_services_are_optional_and_after_getty() {
    let services = graph();
    let getty = 4;
    let (closure, optional) = boot_order(&services, getty);
    let sshd = services
        .iter()
        .position(|service| service.name == "sshd")
        .expect("sshd");
    let hostkeys = services
        .iter()
        .position(|service| service.name == "ssh-hostkeys")
        .expect("ssh-hostkeys");
    assert!(!closure[sshd] && !closure[hostkeys]);
    assert!(optional.contains(&sshd) && optional.contains(&hostkeys));
    assert!(optional.iter().all(|index| *index != getty));
}

#[test]
fn console_is_quiet_after_the_getty_prompt() {
    CONSOLE_QUIET.store(false, Ordering::Release);
    assert!(!console_quiet());
    CONSOLE_QUIET.store(true, Ordering::Release);
    assert!(console_quiet());
    CONSOLE_QUIET.store(false, Ordering::Release);
}
