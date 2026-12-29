// SPDX-License-Identifier: BSD-3-Clause
use super::*;
use raven_setup::auth::{Caller, Grant};
use raven_setup::control::{ControlConfig, ControlPlane};
use std::{cell::Cell, rc::Rc};

#[test]
fn module_declares_system_sound_and_rejects_bad_values() {
    let m = manifest().unwrap();
    assert_eq!(m.category, "system");
    assert_eq!(m.pages[0].title, "Sound");
    assert!(record(&json!({"volume":101,"mute":false})).is_err());
    assert!(record(&json!({"volume":0,"mute":2})).is_err());
}

struct Fake {
    live: Rc<Cell<Record>>,
    original: Option<Record>,
    tones: Rc<Cell<u32>>,
}

impl Master for Fake {
    fn read(&self) -> Result<Record> {
        Ok(self.live.get())
    }
    fn preview(&mut self, value: Record) -> Result<()> {
        self.original.get_or_insert(self.live.get());
        self.live.set(value);
        Ok(())
    }
    fn release(&mut self) {
        if let Some(value) = self.original.take() {
            self.live.set(value);
        }
    }
    fn commit(&mut self, value: Record) -> Result<()> {
        self.live.set(value);
        self.original = None;
        Ok(())
    }
    fn tone(&self) -> Result<()> {
        self.tones.set(self.tones.get() + 1);
        Ok(())
    }
}

#[test]
fn live_preview_discard_close_and_transactional_apply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.master");
    fs::write(&path, [15, 1]).unwrap();
    let mut plane = ControlPlane::new(ControlConfig::new(dir.path().join("journal"))).unwrap();
    let caller = Caller::new("tester");
    plane.policy_mut().grant("tester", Grant::all("sound"));
    let live = Rc::new(Cell::new([30, 0]));
    let tones = Rc::new(Cell::new(0));
    let (a, b, p) = (live.clone(), tones.clone(), path.clone());
    plane
        .register_builtin_module(
            manifest().unwrap(),
            Box::new(move |_: &ModuleManifest| -> Result<Box<dyn SetupModule>> {
                Ok(Box::new(Sound {
                    master: Fake {
                        live: a.clone(),
                        tones: b.clone(),
                        original: None,
                    },
                    path: p.clone(),
                    preview: None,
                }))
            }),
        )
        .unwrap();
    let (opened, view) = plane.open_session_view(&caller, "sound", "mixer").unwrap();
    let id = &opened.session;
    assert_eq!(opened.state, json!({"volume":30,"mute":false}));
    assert_eq!(
        view.view.nodes[0].children[0].extensions[SLIDER_EXTENSION]["step"],
        5
    );
    assert!(
        plane
            .preview(&Caller::new("other"), id, SET, &json!({"volume":10}))
            .is_err()
    );
    plane
        .preview(&caller, id, SET, &json!({"volume":55}))
        .unwrap();
    plane
        .preview(&caller, id, SET, &json!({"mute":true}))
        .unwrap();
    plane.preview(&caller, id, TEST, &json!({})).unwrap();
    assert_eq!(tones.get(), 1);
    assert_eq!(live.get(), [55, 1]);
    assert_eq!(fs::read(&path).unwrap(), [15, 1]);
    plane
        .reset_session_draft(&caller, id, opened.state)
        .unwrap();
    assert_eq!(live.get(), [30, 0]);
    let args = json!({"volume":65,"mute":true});
    plane.preview(&caller, id, SET, &args).unwrap();
    plane.invoke(&caller, id, SET, &args).unwrap();
    let plan = plane.plan(&caller, id).unwrap();
    plane
        .apply(
            &caller,
            id,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), [65, 1]);
    plane
        .preview(&caller, id, SET, &json!({"mute":false}))
        .unwrap();
    plane.close_session(&caller, id).unwrap();
    assert_eq!(live.get(), [65, 1]);
}
