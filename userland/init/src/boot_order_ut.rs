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

#[test]
fn product_getty_closure_excludes_network_and_ssh() {
    let getty =
        Manifest::parse(include_str!("../../../profiles/0.1.0-ufs.d/getty.manifest"))
            .expect("product getty manifest");
    assert!(
        !getty.needs.iter().any(|need| need == "scheme:net"),
        "getty must not wait for the network"
    );
    let services = vec![
        service("logd", &[], &[]),
        service("vfsd", &[], &[]),
        service("consd", &[], &[]),
        service("ramfsd", &[], &[]),
        service("initfsd", &[], &[]),
        service("ptyd", &["logd"], &["scheme:pty"]),
        getty,
        service("netd", &[], &["scheme:net"]),
        service("resolvd", &["netd"], &[]),
        service("sshd", &["netd", "ptyd"], &[]),
    ];
    let getty = services
        .iter()
        .position(|service| service.name == "getty")
        .expect("getty");
    let (closure, optional) = boot_order(&services, getty);
    for name in ["logd", "vfsd", "consd", "ramfsd", "initfsd", "ptyd"] {
        let index = services
            .iter()
            .position(|service| service.name == name)
            .expect("dependency");
        assert!(closure[index], "{name} must precede getty");
    }
    for name in ["netd", "resolvd", "sshd"] {
        let index = services
            .iter()
            .position(|service| service.name == name)
            .expect("optional");
        assert!(!closure[index], "{name} must follow getty");
        assert!(optional.contains(&index), "{name} must be optional");
    }
}
