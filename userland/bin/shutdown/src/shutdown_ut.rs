// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Controls over the exact target-used ordering, not the host CLI stub.
use super::*;

#[derive(Default)]
struct Model {
    events: Vec<&'static str>,
    fail: Option<Phase>,
    storage_alive: bool,
    consumers_alive: bool,
}

impl Backend for Model {
    fn quiesce(&mut self) -> Result<(), Errno> {
        self.events.push("quiesce");
        if self.fail == Some(Phase::Quiesce) {
            return Err(Errno::ETIMEDOUT);
        }
        self.consumers_alive = false;
        Ok(())
    }
    fn sync(&mut self) -> Result<(), Errno> {
        self.events.push("sync");
        assert!(
            self.storage_alive,
            "sync after removing its own storage stack"
        );
        assert!(!self.consumers_alive, "sync before stopping consumers");
        if self.fail == Some(Phase::Sync) {
            return Err(Errno::EIO);
        }
        Ok(())
    }
    fn power(&mut self, _kind: Kind) -> Result<(), Errno> {
        self.events.push("power");
        if self.fail == Some(Phase::Power) {
            return Err(Errno::EPERM);
        }
        Ok(())
    }
}

#[test]
fn all_power_kinds_use_quiesce_then_sync_then_power() {
    for kind in [Kind::Reboot, Kind::Halt, Kind::PowerOff] {
        let mut model = Model {
            storage_alive: true,
            consumers_alive: true,
            ..Model::default()
        };
        assert_eq!(execute(&mut model, 0, kind), Ok(()));
        assert_eq!(model.events, ["quiesce", "sync", "power"]);
        assert!(model.storage_alive);
    }
}

#[test]
fn no_phase_can_turn_its_failure_into_a_power_action() {
    for phase in [Phase::Quiesce, Phase::Sync, Phase::Power] {
        let mut model = Model {
            storage_alive: true,
            consumers_alive: true,
            fail: Some(phase),
            ..Model::default()
        };
        let failed = execute(&mut model, 0, Kind::Reboot).unwrap_err();
        assert_eq!(failed.phase, phase);
        match phase {
            Phase::Quiesce => assert_eq!(model.events, ["quiesce"]),
            Phase::Sync => assert_eq!(model.events, ["quiesce", "sync"]),
            Phase::Power => assert_eq!(model.events, ["quiesce", "sync", "power"]),
            Phase::Authorize => unreachable!(),
        }
    }
}

#[test]
fn nonroot_requests_cannot_quiesce_or_flush_anything() {
    for euid in [1, 1000, u32::MAX] {
        let mut model = Model::default();
        assert_eq!(
            execute(&mut model, euid, Kind::PowerOff),
            Err(Failure {
                phase: Phase::Authorize,
                error: Errno::EPERM
            })
        );
        assert!(model.events.is_empty());
    }
}
