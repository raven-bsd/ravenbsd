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

// Simulate providers finishing together for the original ordering cases.
fn root_batches(
    services: &[Manifest],
    waves: &[Vec<usize>],
    cpus: usize,
    selected: impl Fn(usize) -> bool,
) -> Vec<Vec<usize>> {
    let mut starts = RootStarts::new(waves, cpus, selected);
    let mut batches = Vec::new();
    while let Some(first) = starts.next(services, |_| true) {
        let mut batch = vec![first];
        while let Some(i) = starts.next(services, |_| false) {
            batch.push(i);
        }
        batches.push(batch);
    }
    assert!(starts.done());
    batches
}

#[test]
fn keyboard_consumer_can_start_while_an_unrelated_bus_is_still_starting() {
    let services = vec![
        service("bus", &[], &["scheme:bus"]),
        service("hid", &[], &["scheme:kbd"]),
        service("host", &["scheme:bus", "scheme:kbd"], &[]),
        service("console", &["scheme:kbd"], &[]),
    ];
    let waves = [vec![0, 1], vec![2, 3]];
    let mut starts = RootStarts::new(&waves, 2, |_| true);
    assert_eq!(starts.next(&services, |_| false), Some(0));
    assert_eq!(starts.next(&services, |_| false), Some(1));
    assert_eq!(starts.next(&services, |_| false), None);
    assert_eq!(starts.next(&services, |i| i == 1), Some(3));
    assert_eq!(starts.next(&services, |i| i == 3), None);
    assert!(!starts.done());
    assert_eq!(starts.next(&services, |i| i == 0), Some(2));
    assert_eq!(starts.next(&services, |_| true), None);
    assert!(starts.done());
}

#[test]
fn isolated_assessment_does_not_hide_runnable_jobs_after_pivot() {
    let mut services = vec![
        service("bus", &[], &[]),
        service("assess", &["bus"], &[]),
        service("logger", &["root"], &[]),
        service("consumer", &["assess"], &[]),
    ];
    services[1].readiness = raven_svc_manifest::Readiness::Exit;
    let waves = [vec![0], vec![1], vec![2, 3]];
    assert_eq!(
        root_batches(&services, &waves, 4, |_| true),
        [vec![0, 2], vec![1], vec![3]]
    );
    assert_eq!(
        root_batches(&services, &waves, 1, |_| true),
        [vec![0], vec![1], vec![2], vec![3]]
    );
}

#[test]
fn pivot_releases_independent_providers_and_keeps_real_dependencies() {
    let mut services = vec![
        service("log", &[], &[]),
        service("platform", &["log"], &["scheme:plat"]),
        service("bus", &["scheme:plat"], &["scheme:bus"]),
        service("hid", &[], &["scheme:kbd"]),
        service("input", &["scheme:bus", "scheme:kbd"], &[]),
        service("assess", &["input"], &[]),
        service("optional", &[], &[]),
    ];
    services[5].readiness = raven_svc_manifest::Readiness::Exit;
    let plan = raven_svc_manifest::start_order(&services).unwrap();
    let batches = root_batches(&services, &plan.waves, 4, |i| (2..=5).contains(&i));
    assert_eq!(batches, [vec![3, 2], vec![4], vec![5]]);
    services[2].readiness = raven_svc_manifest::Readiness::File;
    let batches = root_batches(&services, &plan.waves, 4, |i| (2..=5).contains(&i));
    assert_eq!(batches, [vec![3], vec![2], vec![4], vec![5]]);
    let many: Vec<_> = (0..10)
        .map(|i| service(&format!("s{i}"), &[], &[]))
        .collect();
    let batches = root_batches(&many, &[(0..10).collect()], 16, |_| true);
    assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [4, 4, 2]);
}

#[test]
fn root_concurrency_follows_available_cpus() {
    let services = graph();
    let waves = [vec![0, 1, 2]];
    for cpus in [0, 1] {
        assert_eq!(
            root_batches(&services, &waves, cpus, |_| true),
            [vec![0], vec![1], vec![2]]
        );
    }
    assert_eq!(
        root_batches(&services, &waves, 2, |_| true),
        [vec![0, 1], vec![2]]
    );
}

#[test]
fn every_getty_dependency_is_in_the_closure() {
    let services = graph();
    let getty = 4;
    let (closure, optional) = boot_order(&services, getty);
    for (index, member) in closure.iter().enumerate().take(getty + 1) {
        assert!(member, "dependency {index} is not in the getty closure");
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
fn product_getty_closure_excludes_network_and_ssh() {
    let getty = Manifest::parse(include_str!("../../../profiles/0.1.0-ufs.d/getty.manifest"))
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

#[test]
fn pi_keyboard_assessment_precedes_getty_and_pci_waits_for_the_mailbox() {
    let parse = |text| Manifest::parse(text).unwrap();
    let services = vec![
        service("logd", &[], &[]),
        service("consd", &[], &[]),
        service("vfsd", &[], &[]),
        service("ramfsd", &[], &[]),
        service("initfsd", &[], &[]),
        parse(include_str!("../../../profiles/pi4-rootfs.d/devd.manifest")),
        parse(include_str!(
            "../../../profiles/pi4-release.d/pcid.manifest"
        )),
        parse(include_str!(
            "../../../profiles/pi4-release.d/usb-hid.manifest"
        )),
        parse(include_str!(
            "../../../profiles/pi4-release.d/usb-xhci.manifest"
        )),
        parse(include_str!(
            "../../../profiles/pi4-release.d/usb-boot.manifest"
        )),
        parse(include_str!(
            "../../../profiles/pi4-release.d/getty.manifest"
        )),
        service("netd", &[], &["scheme:net"]),
    ];
    let (closure, optional) = boot_order(&services, 10);
    assert!(closure[..=10].iter().all(|member| *member));
    assert_eq!(optional, [11]);
    assert_eq!(services[5].provides[0], "scheme:plat");
    assert_eq!(services[6].needs, ["scheme:plat"]);
    assert_eq!(services[9].readiness, raven_svc_manifest::Readiness::Exit);
    assert!(!services[9].required);
    assert_eq!(
        services[8].readiness,
        raven_svc_manifest::Readiness::None,
        "timing out the boot check must not terminate hotplug"
    );
    let getty = Manifest::parse(include_str!(
        "../../../profiles/pi4-release.d/getty.manifest"
    ))
    .unwrap();
    assert_eq!(getty.restart, raven_svc_manifest::Restart::Always);
    assert!(getty.needs.contains(&"usb-boot".to_string()));
    assert!(getty.needs.contains(&"syslogd".to_string()));
    assert!(!getty.needs.iter().any(|need| need == "scheme:net"));
    let svcd = include_str!("../../../profiles/0.1.0-ufs.d/svcd.conf");
    assert!(
        svcd.lines()
            .map(str::trim_start)
            .filter(|line| !line.starts_with('#'))
            .all(|line| !line.starts_with("exit_when_exits"))
    );
}
