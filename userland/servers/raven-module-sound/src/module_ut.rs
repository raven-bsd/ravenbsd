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
    for bad in [
        json!({"volume":101}),
        json!({"mute":2}),
        json!({"left":-1}),
        json!({"right":101}),
    ] {
        assert!(changed([100, 0, 100, 100], &bad).is_err());
    }
    assert_eq!(
        record(&state(&[15, 1]).unwrap()).unwrap(),
        [15, 1, 100, 100]
    );
}

struct Fake {
    live: Rc<Cell<Record>>,
    original: Option<Record>,
    tones: Rc<Cell<u32>>,
}

impl Master for Fake {
    fn output(&self) -> Result<&'static str> {
        Ok("Analogue")
    }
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
    fn tone(&self, path: &'static str) -> Result<()> {
        assert_eq!(
            path,
            [
                "/usr/share/sounds/raven-left-channel.wav",
                "/usr/share/sounds/raven-right-channel.wav",
                "/usr/share/sounds/raven-both-channels.wav",
            ][self.tones.get() as usize]
        );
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
    let live = Rc::new(Cell::new([30, 0, 100, 100]));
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
    assert_eq!(
        opened.state,
        json!({"volume":30,"mute":false,"left":100,"right":100})
    );
    let fields = &view.view.nodes[0].children;
    assert_eq!(fields[0].extensions[OPTIONS_EXTENSION], json!(["Analogue"]));
    assert_eq!(fields[0].extensions[DROPDOWN_EXTENSION], true);
    for (field, label) in fields[1..4]
        .iter()
        .zip(["Left Channel", "Right Channel", "Master"])
    {
        assert_eq!(field.label.as_deref(), Some(label));
        assert_eq!(field.extensions[SLIDER_EXTENSION]["step"], 1);
    }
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
    plane
        .preview(&caller, id, SET, &json!({"left":80}))
        .unwrap();
    plane
        .preview(&caller, id, SET, &json!({"right":81}))
        .unwrap();
    for (field, caption) in fields[1..4]
        .iter()
        .zip(["Left Channel", "Right Channel", "Both Channels"])
    {
        assert_eq!(field.children.len(), 1);
        let button = &field.children[0];
        assert_eq!(button.label.as_deref(), Some(caption));
        let action = button.action.as_ref().unwrap();
        plane
            .preview(
                &caller,
                id,
                &action.capability,
                action.arguments.as_ref().unwrap(),
            )
            .unwrap();
    }
    assert_eq!(tones.get(), 3);
    assert!(test_recording(&json!({"channel":"unknown"})).is_err());
    assert_eq!(live.get(), [55, 1, 80, 81]);
    assert_eq!(fs::read(&path).unwrap(), [15, 1]);
    plane
        .reset_session_draft(&caller, id, opened.state)
        .unwrap();
    assert_eq!(live.get(), [30, 0, 100, 100]);
    let args = json!({"volume":57,"mute":true,"left":80,"right":81});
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
    assert_eq!(fs::read(&path).unwrap(), [57, 1, 80, 81]);
    plane
        .preview(&caller, id, SET, &json!({"mute":false,"right":0}))
        .unwrap();
    plane.close_session(&caller, id).unwrap();
    assert_eq!(live.get(), [57, 1, 80, 81]);
}
