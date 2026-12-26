// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Shutdown retains storage, closes supervision races, and waits for real exits.
use super::*;

fn service(name: &str, needs: &[&str], provides: &[&str]) -> Manifest {
    Manifest {
        name: name.into(),
        exec: alloc::format!("/usr/libexec/{name}"),
        needs: needs.iter().map(|name| (*name).into()).collect(),
        provides: provides.iter().map(|name| (*name).into()).collect(),
        restart: Restart::Always,
        ..Manifest::default()
    }
}

fn graph() -> Supervisor {
    let mut additional = service("extra-fs", &["blockd"], &["scheme:extra"]);
    additional.shutdown_storage = true;
    Supervisor::new(alloc::vec![
        service("driver", &[], &["scheme:disk"]),
        service("blockd", &["scheme:disk"], &["scheme:block"]),
        service("fsd", &["scheme:block"], &["scheme:ufs"]),
        service("vfsd", &["scheme:ufs"], &["scheme:file"]),
        service("getty", &["vfsd"], &[]),
        service("writer", &["vfsd"], &[]),
        service("child-writer", &["writer"], &[]),
        additional,
    ])
    .unwrap()
}

fn running() -> Supervisor {
    let mut supervisor = graph();
    for index in 0..supervisor.len() {
        let generation = supervisor.start(index, 0).unwrap();
        assert!(supervisor.claim_spawn(index, generation));
        supervisor.spawned(index, generation, Handle(index as u32 + 10), 0);
    }
    supervisor
}

#[test]
fn pi_shutdown_keeps_the_providers_mounted_under_dev() {
    let vfsd =
        Manifest::parse(include_str!("../../../profiles/pi4-rootfs.d/vfsd.manifest")).unwrap();
    let services = alloc::vec![
        vfsd,
        service("logd", &[], &[]),
        service("initfsd", &[], &[]),
        service("ramfsd", &[], &[]),
        service("fsd-ufs", &[], &[]),
        service("tmpfs", &[], &["scheme:tmpfs"]),
        service("nulld", &[], &["scheme:null"]),
        service("zerod", &[], &["scheme:zero"]),
        service("randd", &[], &["scheme:rand"]),
    ];
    let mut supervisor = Supervisor::new(services).unwrap();
    for index in 0..supervisor.len() {
        let generation = supervisor.start(index, 0).unwrap();
        supervisor.spawned(index, generation, Handle(index as u32 + 10), 0);
        supervisor.ready(index, generation, 0);
    }
    assert_eq!(
        supervisor.prepare_shutdown().unwrap(),
        (ShutdownState::Ready, Vec::new())
    );
}

#[test]
fn aborted_shutdown_restarts_stopped_services_in_dependency_order() {
    let mut supervisor = running();
    assert!(!supervisor.recovery_pending());
    assert_eq!(supervisor.prepare_shutdown().unwrap().1, [Handle(16)]);
    supervisor.exited(6, supervisor.runtime[6].generation, 0, 1);
    assert_eq!(supervisor.prepare_shutdown().unwrap().1, [Handle(15)]);

    supervisor.abort_shutdown();
    assert!(!supervisor.shutting_down());
    assert!(supervisor.recovery_pending());
    assert!(supervisor.resume_shutdown_services(2).is_empty());
    supervisor.exited(5, supervisor.runtime[5].generation, 0, 3);
    let first = supervisor.resume_shutdown_services(3);
    assert_eq!(
        first.iter().map(|start| start.index).collect::<Vec<_>>(),
        [5]
    );
    supervisor.spawned(5, first[0].generation, Handle(99), 4);
    let second = supervisor.resume_shutdown_services(4);
    assert_eq!(
        second.iter().map(|start| start.index).collect::<Vec<_>>(),
        [6]
    );
    assert!(supervisor.resume_shutdown_services(5).is_empty());
    assert!(!supervisor.recovery_pending());
}

#[test]
fn storage_closure_is_retained_and_consumers_stop_in_reverse_dependency_order() {
    let mut supervisor = running();
    let (state, handles) = supervisor.prepare_shutdown().unwrap();
    assert_eq!(state, ShutdownState::Pending);
    assert_eq!(handles, [Handle(16)]); // child-writer, not its provider/writer yet.
    assert!(!supervisor.runtime[5].stop_requested);
    assert_eq!(
        supervisor.prepare_shutdown().unwrap(),
        (ShutdownState::Pending, Vec::new())
    );
    supervisor.exited(6, supervisor.runtime[6].generation, 0, 1);
    assert_eq!(
        supervisor.prepare_shutdown().unwrap(),
        (ShutdownState::Pending, alloc::vec![Handle(15)])
    );
    supervisor.exited(5, supervisor.runtime[5].generation, 0, 2);
    assert_eq!(
        supervisor.prepare_shutdown().unwrap(),
        (ShutdownState::Ready, Vec::new())
    );
    for index in [0, 1, 2, 3, 4, 7] {
        assert_eq!(supervisor.runtime[index].state, State::Running);
        assert!(!supervisor.runtime[index].stop_requested);
    }
}

#[test]
fn preparation_is_idempotent_and_blocks_all_start_restart_and_merge_paths() {
    let mut supervisor = running();
    supervisor.prepare_shutdown().unwrap();
    assert!(supervisor.start(5, 1).is_none());
    assert!(supervisor.request_start(5, 1).is_none());
    assert!(!supervisor.begin_restart(5, supervisor.runtime[5].generation, 1));
    assert!(!supervisor.claim_spawn(5, supervisor.runtime[5].generation));
    assert!(!supervisor.should_start(StartRequest {
        index: 5,
        generation: supervisor.runtime[5].generation
    }));
    assert_eq!(
        supervisor.merge(Vec::new(), None),
        Err(MergeError::ShuttingDown)
    );
    assert!(
        supervisor
            .exited(6, supervisor.runtime[6].generation, 1, 2)
            .restart
            .is_none()
    );
    supervisor.prepare_shutdown().unwrap();
    assert!(
        supervisor
            .exited(5, supervisor.runtime[5].generation, 1, 3)
            .restart
            .is_none()
    );
    assert_eq!(
        supervisor.prepare_shutdown().unwrap().0,
        ShutdownState::Ready
    );
}

#[test]
fn an_inflight_spawn_must_publish_and_exit_before_the_barrier_can_finish() {
    let mut supervisor = graph();
    for index in [0, 1, 2, 3, 4, 7] {
        let generation = supervisor.start(index, 0).unwrap();
        supervisor.spawned(index, generation, Handle(index as u32 + 10), 0);
    }
    let generation = supervisor.start(5, 0).unwrap();
    assert!(supervisor.claim_spawn(5, generation));
    assert_eq!(
        supervisor.prepare_shutdown().unwrap(),
        (ShutdownState::Pending, Vec::new())
    );
    assert!(supervisor.stop_pending(5, generation));
    supervisor.spawned(5, generation, Handle(99), 1);
    assert!(supervisor.stop_pending(5, generation));
    assert_eq!(
        supervisor.prepare_shutdown().unwrap().0,
        ShutdownState::Pending
    );
    supervisor.exited(5, generation, 0, 2);
    assert_eq!(
        supervisor.prepare_shutdown().unwrap().0,
        ShutdownState::Ready
    );
}

#[test]
fn queued_unclaimed_spawns_are_invalidated_without_inventing_a_child_exit() {
    let mut supervisor = running();
    supervisor.exited(6, supervisor.runtime[6].generation, 1, 1);
    supervisor.runtime[6].state = State::Stopped;
    let generation = supervisor.start(6, 2).unwrap();
    supervisor.prepare_shutdown().unwrap();
    assert!(!supervisor.claim_spawn(6, generation));
    assert_eq!(supervisor.runtime[6].handle, None);
    assert_eq!(supervisor.runtime[6].state, State::Stopped);
}

#[test]
fn provider_loss_and_unconfirmed_waits_never_report_shutdown_ready() {
    let mut supervisor = running();
    supervisor.prepare_shutdown().unwrap();
    supervisor.exited(6, supervisor.runtime[6].generation, -1, 1);
    assert_eq!(
        supervisor.prepare_shutdown().unwrap_err(),
        "consumer exit was not confirmed"
    );
    let mut supervisor = running();
    supervisor.prepare_shutdown().unwrap();
    supervisor.exited(0, supervisor.runtime[0].generation, 1, 1);
    assert!(supervisor.prepare_shutdown().is_err());
    assert!(!supervisor.begin_restart(0, supervisor.runtime[0].generation, 2));
}

#[test]
fn readiness_failure_requires_exit_confirmation_before_shutdown_can_continue() {
    for (shutdown_during_cleanup, code) in [(false, 0), (true, 0), (true, -1)] {
        let vfsd = service("vfsd", &[], &["scheme:file"]);
        let mut consumer = service("sshd", &["vfsd"], &[]);
        consumer.readiness = Readiness::File;
        consumer.ready_timeout_ms = 10;
        let mut supervisor = Supervisor::new(alloc::vec![vfsd, consumer]).unwrap();
        let storage_generation = supervisor.start(0, 0).unwrap();
        supervisor.spawned(0, storage_generation, Handle(10), 0);
        let generation = supervisor.start(1, 0).unwrap();
        let handle = Handle(11);
        assert!(supervisor.claim_spawn(1, generation));
        supervisor.spawned(1, generation, handle, 0);
        assert_eq!(supervisor.readiness_timed_out(1, generation, 10).len(), 1);
        assert_eq!(supervisor.runtime[1].state, State::GaveUp);
        assert!(supervisor.request_start(1, 10).is_none());

        if shutdown_during_cleanup {
            assert_eq!(
                supervisor.prepare_shutdown().unwrap(),
                (ShutdownState::Pending, alloc::vec![handle])
            );
            assert_eq!(
                supervisor.prepare_shutdown().unwrap(),
                (ShutdownState::Pending, Vec::new())
            );
        }

        // Report the native wait result before the worker closes its handle.
        let outcome = supervisor.exited(1, generation, code, 11);
        assert!(outcome.restart.is_none() && outcome.start.is_none());
        assert_eq!(supervisor.runtime[1].handle, None);
        assert_eq!(supervisor.runtime[1].last_exit, Some(code));
        assert_eq!(supervisor.runtime[1].state, State::GaveUp);
        if code == 0 {
            assert_eq!(
                supervisor.prepare_shutdown().unwrap(),
                (ShutdownState::Ready, Vec::new())
            );
        } else {
            assert_eq!(
                supervisor.prepare_shutdown().unwrap_err(),
                "consumer exit was not confirmed"
            );
        }
        assert_eq!(supervisor.runtime[0].handle, Some(Handle(10)));
        assert_eq!(supervisor.runtime[0].state, State::Running);
    }
}

#[test]
fn shutdown_control_rejects_bad_authority_or_output_before_state_changes() {
    assert_eq!(
        authorize_shutdown(1000, false, 1),
        Err(ShutdownControlError::Unauthorized)
    );
    assert_eq!(
        authorize_shutdown(0, true, 1),
        Err(ShutdownControlError::NotDirectory)
    );
    assert_eq!(
        authorize_shutdown(0, false, 0),
        Err(ShutdownControlError::ShortReply)
    );
    assert_eq!(authorize_shutdown(0, false, 1), Ok(()));
}

#[test]
fn inactive_storage_does_not_block_but_disabled_live_storage_is_retained() {
    let mut supervisor = running();
    supervisor.runtime[7].handle = None;
    supervisor.runtime[7].state = State::Stopped;
    assert!(supervisor.prepare_shutdown().is_ok());
    let mut supervisor = running();
    supervisor.services[7].enable = false;
    assert_eq!(supervisor.prepare_shutdown().unwrap().1, [Handle(16)]);
    assert!(!supervisor.runtime[7].stop_requested);
}

#[test]
fn file_provider_is_retained_even_when_no_console_getty_exists() {
    let mut supervisor = running();
    supervisor.services[4].name = "console-disabled".into();
    supervisor.runtime[4].handle = None;
    supervisor.runtime[4].state = State::Stopped;
    supervisor.prepare_shutdown().unwrap();
    for index in 0..4 {
        assert!(!supervisor.runtime[index].stop_requested);
        assert!(supervisor.shutdown.as_ref().unwrap().keep[index]);
    }
}

#[test]
fn product_mount_providers_survive_the_bootstrap_to_root_manifest_merge() {
    let boot_vfs = Manifest::parse(include_str!(
        "../../../profiles/0.1.0-ufs.d/vfsd-boot.manifest"
    ))
    .unwrap();
    let root_vfs = Manifest::parse(include_str!("../../../etc/services.d/vfsd.toml")).unwrap();
    let procfs = Manifest::parse(include_str!("../../../etc/services.d/procfsd.toml")).unwrap();
    let mut manifests = alloc::vec![boot_vfs, procfs];
    for (name, scheme) in [
        ("logd", "scheme:log"),
        ("initfsd", "scheme:initfs"),
        ("ramfsd", "scheme:ramfs"),
        ("nulld", "scheme:null"),
        ("zerod", "scheme:zero"),
        ("randd", "scheme:rand"),
        ("ptyd", "scheme:pty"),
        ("tmpfs", "scheme:tmpfs"),
        ("fsd", "scheme:ufs"),
    ] {
        let mut provider = service(name, &[], &[scheme]);
        provider.shutdown_storage =
            matches!(scheme, "scheme:ramfs" | "scheme:tmpfs" | "scheme:ufs");
        manifests.push(provider);
    }
    let mut supervisor = Supervisor::new(manifests).unwrap();
    for index in 0..supervisor.len() {
        let generation = supervisor.start(index, 0).unwrap();
        supervisor.spawned(index, generation, Handle(index as u32 + 10), 0);
        supervisor.ready(index, generation, 1);
    }
    // Pivot preserves the old mounts, but replaces vfsd's manifest. In particular,
    // procfs is intentionally optional for console boot in the root manifest.
    supervisor.merge(alloc::vec![root_vfs], None).unwrap();
    let (state, _) = supervisor.prepare_shutdown().unwrap();
    for line in include_str!("../../../profiles/0.1.0-ufs.d/procfs-mounts").lines() {
        let line = line.split('#').next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        let scheme = line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .trim_end_matches(':');
        let need = alloc::format!("scheme:{scheme}");
        let index = supervisor
            .services
            .iter()
            .position(|service| service.provides.contains(&need))
            .unwrap();
        assert!(
            supervisor.shutdown.as_ref().unwrap().keep[index],
            "mounted {scheme}: provider was removed before VFS sync"
        );
        assert_eq!(supervisor.runtime[index].state, State::Running);
        assert!(!supervisor.runtime[index].stop_requested);
    }
    assert_eq!(state, ShutdownState::Ready);
}
