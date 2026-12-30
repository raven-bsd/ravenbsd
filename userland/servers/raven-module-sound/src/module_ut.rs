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
    preview_id: Option<u64>,
    routes: (u64, u64),
    live: Rc<Cell<Record>>,
    original: Option<Record>,
    tones: Rc<Cell<u32>>,
}

impl Master for Fake {
    fn active_usb(&self) -> Result<bool> {
        Ok(self.preview_id.unwrap_or(self.routes.1) != 0 && self.routes.0 != 0)
    }
    fn preview_output(&mut self, id: u64) -> Result<()> {
        self.preview_id = Some(id);
        Ok(())
    }
    fn release_output(&mut self) {
        self.preview_id = None;
    }
    fn routes(&self) -> Result<(u64, u64)> {
        Ok(self.routes)
    }
    fn usb_name(&self) -> Result<String> {
        Ok("Studio speakers".into())
    }
    fn install(&mut self, settings: &Settings, id: u64) -> Result<()> {
        self.live.set(settings.get(id));
        self.original = None;
        self.routes.1 = id;
        Ok(())
    }
    fn output(&self) -> Result<&'static str> {
        Ok("Analogue")
    }
    fn read(&self) -> Result<Record> {
        Ok(self.live.get())
    }
    fn preview(&mut self, value: Record, _: Equaliser, _: Compressor) -> Result<()> {
        self.original.get_or_insert(self.live.get());
        self.live.set(value);
        Ok(())
    }
    fn release(&mut self) {
        if let Some(value) = self.original.take() {
            self.live.set(value);
        }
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
fn compressor_presets_keep_custom_and_other_output_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = Sound {
        path: dir.path().join("audio.master"),
        preview: None,
        master: Fake {
            preview_id: None,
            routes: (33, 0),
            live: Rc::new(Cell::new([85, 0, 100, 100])),
            original: None,
            tones: Rc::new(Cell::new(0)),
        },
    };
    let mut draft = m.probe().unwrap().running;
    m.invoke(&mut draft, SET, &json!({"tab":"Compressor"}))
        .unwrap();
    let view = m.view(&draft, "mixer").unwrap();
    let fields = &view.nodes[0].children;
    assert_eq!(
        fields
            .iter()
            .filter(|n| n.kind == ViewNodeKind::Numeric)
            .count(),
        6
    );
    assert_eq!(
        fields.iter().find(|f| f.id == "compress").unwrap().value,
        Some(json!(false))
    );
    assert_eq!(
        fields
            .iter()
            .find(|f| f.id == "reduction")
            .unwrap()
            .value
            .as_ref()
            .unwrap()["done"],
        0
    );
    let snapshot = m.prepare(&draft, &[]).unwrap();
    for args in [
        json!({"compression":"Music","compress":true}),
        json!({"threshold":-27,"attack":3}),
        json!({"compression":"Night Mode"}),
        json!({"compression":"Custom"}),
        json!({"destination":"Studio speakers"}),
        json!({"compression":"Voice"}),
    ] {
        m.invoke(&mut draft, SET, &args).unwrap();
    }
    m.apply(&draft, &[], &snapshot).unwrap();
    let s = settings(&m.probe().unwrap().persistent).unwrap();
    assert_eq!(s.compressor(0).parameters(), [-27, 3, 3, 180, 3, 8]);
    assert!(s.compressor(0).enabled);
    assert!(!s.compressor(33).enabled);
    assert_eq!(s.compressor(33).preset, 2);
    for bad in [
        json!({"threshold":-61}),
        json!({"release":2001}),
        json!({"ratio":0}),
        json!({"attack":256}),
        json!({"knee":-1}),
        json!({"makeup":25}),
    ] {
        assert!(m.invoke(&mut draft, SET, &bad).is_err());
    }
    m.compensate(&snapshot).unwrap();
    assert_eq!(m.saved().unwrap(), None);
}

#[test]
fn custom_curve_survives_reset_presets_output_changes_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = Sound {
        path: dir.path().join("audio.master"),
        preview: None,
        master: Fake {
            preview_id: None,
            routes: (33, 0),
            live: Rc::new(Cell::new([85, 0, 100, 100])),
            original: None,
            tones: Rc::new(Cell::new(0)),
        },
    };
    let mut draft = m.probe().unwrap().running;
    m.invoke(&mut draft, SET, &json!({"tab":"Equaliser"}))
        .unwrap();
    let v = m.view(&draft, "mixer").unwrap();
    let fields = &v.nodes[0].children;
    assert_eq!(fields[0].id, "destination");
    assert_eq!(fields.last().unwrap().id, "save");
    assert_eq!(
        fields
            .iter()
            .find(|f| f.id == "bands")
            .unwrap()
            .children
            .len(),
        11
    );
    for args in [
        json!({"preset":"Metal"}),
        json!({"band0":-9,"preamp":-4}),
        json!({"preset":"Pop"}),
        json!({"reset":true}),
    ] {
        m.invoke(&mut draft, SET, &args).unwrap();
    }
    let eq = settings(&draft).unwrap().equaliser(0);
    assert_eq!(eq.bands(), [0; 10]);
    assert_eq!(eq.preamp, 0);
    assert_eq!(eq.custom[0], -9);
    assert_eq!(eq.custom[1], 5);
    m.invoke(&mut draft, SET, &json!({"destination":"Studio speakers"}))
        .unwrap();
    assert_eq!(settings(&draft).unwrap().equaliser(33), Equaliser::FLAT);
    m.invoke(&mut draft, SET, &json!({"preset":"Vocal","enabled":false}))
        .unwrap();
    m.invoke(&mut draft, SET, &json!({"destination":ANALOGUE}))
        .unwrap();
    m.invoke(&mut draft, SET, &json!({"preset":"Custom"}))
        .unwrap();
    assert_eq!(draft["tab"], "Equaliser");
    m.apply(&draft, &[], &Value::Null).unwrap();
    let saved = m.saved().unwrap().unwrap();
    assert_eq!(saved.equaliser(0).bands()[0], -9);
    assert_eq!(saved.equaliser(33).preset, 5);
    assert!(!saved.equaliser(33).enabled);
    assert!(m.invoke(&mut draft, SET, &json!({"band4":13})).is_err());
}

#[test]
fn applying_usb_preserves_level_edits_and_compensation_restores_analogue() {
    let dir = tempfile::tempdir().unwrap();
    let id = 0xfedcba9876543210;
    let mut m = Sound {
        path: dir.path().join("audio.master"),
        preview: None,
        master: Fake {
            preview_id: None,
            routes: (id, 0),
            live: Rc::new(Cell::new([85, 0, 100, 100])),
            original: None,
            tones: Rc::new(Cell::new(0)),
        },
    };
    let mut draft = m.probe().unwrap().running;
    let destination = |_: u64| "Studio speakers";
    m.preview("test", Some((SET, &json!({"destination":destination(id)}))))
        .unwrap();
    m.preview("test", Some((SET, &json!({"volume":71}))))
        .unwrap();
    m.preview("test", Some((SET, &json!({"volume":85}))))
        .unwrap();
    assert_eq!(m.master.preview_id, Some(id));
    m.preview("test", Some((TEST, &json!({"channel":"left"}))))
        .unwrap();
    m.master.routes.0 = 0;
    assert!(
        m.preview("test", Some((TEST, &json!({"channel":"right"}))))
            .is_err()
    );
    assert_eq!(m.master.tones.get(), 1);
    m.master.routes.0 = id;
    m.preview("test", Some((SET, &json!({"destination":ANALOGUE}))))
        .unwrap();
    assert_eq!(m.master.preview_id, Some(0));
    m.preview("test", Some((SET, &json!({"destination":destination(id)}))))
        .unwrap();
    assert_eq!(m.master.routes.1, 0);
    m.preview("test", None).unwrap();
    assert_eq!(m.master.preview_id, None);
    let view = m.view(&draft, "mixer").unwrap();
    assert_eq!(
        view.nodes[0].children[0].extensions[OPTIONS_EXTENSION],
        json!([ANALOGUE, destination(id)])
    );
    assert_eq!(
        view.nodes[0].children[1].label.as_deref(),
        Some("Set default")
    );
    m.invoke(&mut draft, SET, &json!({"volume":42,"left":34,"mute":true}))
        .unwrap();
    m.invoke(&mut draft, SET, &json!({"destination":destination(id)}))
        .unwrap();
    m.invoke(&mut draft, SET, &json!({"volume":71})).unwrap();
    assert_eq!(record(&draft).unwrap(), [71, 0, 100, 100]);
    m.master.routes.0 = 0;
    let unplugged = m.view(&draft, "mixer").unwrap();
    let list = &unplugged.nodes[0].children[0];
    assert_eq!(list.extensions[LIVE_OPTIONS_EXTENSION], true);
    assert_eq!(list.value, Some(json!("USB audio (disconnected)")));
    m.master.routes.0 = id;
    let restored = m.view(&draft, "mixer").unwrap();
    assert_eq!(
        restored.nodes[0].children[0].value,
        Some(json!("Studio speakers"))
    );
    assert_eq!(record(&draft).unwrap(), [71, 0, 100, 100]);
    assert_eq!(settings(&draft).unwrap().default_id, 0);
    m.invoke(&mut draft, SET, &json!({"destination":ANALOGUE}))
        .unwrap();
    assert_eq!(record(&draft).unwrap(), [42, 1, 34, 100]);
    m.invoke(&mut draft, SET, &json!({"destination":destination(id)}))
        .unwrap();
    assert_eq!(record(&draft).unwrap(), [71, 0, 100, 100]);
    m.invoke(&mut draft, SET, &json!({"set_default":true}))
        .unwrap();
    assert_eq!(m.master.routes.1, 0);
    let snapshot = m.prepare(&draft, &[]).unwrap();
    m.preview("test", Some((SET, &json!({"destination":destination(id)}))))
        .unwrap();
    m.apply(&draft, &[], &snapshot).unwrap();
    assert_eq!(m.master.preview_id, None);
    let saved = m.saved().unwrap().unwrap();
    assert_eq!(saved.default_id, id);
    assert_eq!(saved.get(0), [42, 1, 34, 100]);
    assert_eq!(saved.get(id), [71, 0, 100, 100]);
    m.master.routes.0 = 0;
    assert_eq!(m.probe().unwrap().persistent, draft);
    m.compensate(&snapshot).unwrap();
    assert_eq!(m.master.routes.1, 0);
    assert_eq!(m.saved().unwrap(), None);
}

#[test]
fn hardware_volume_during_eq_does_not_invalidate_apply_but_another_save_does() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.master");
    let mut plane = ControlPlane::new(ControlConfig::new(dir.path().join("journal"))).unwrap();
    let caller = Caller::new("tester");
    plane.policy_mut().grant("tester", Grant::all("sound"));
    let live = Rc::new(Cell::new([85, 0, 100, 100]));
    let (a, p) = (live.clone(), path.clone());
    plane
        .register_builtin_module(
            manifest().unwrap(),
            Box::new(move |_: &ModuleManifest| -> Result<Box<dyn SetupModule>> {
                Ok(Box::new(Sound {
                    master: Fake {
                        preview_id: None,
                        routes: (33, 33),
                        live: a.clone(),
                        tones: Rc::new(Cell::new(0)),
                        original: None,
                    },
                    path: p.clone(),
                    preview: None,
                }))
            }),
        )
        .unwrap();
    let (opened, _) = plane.open_session_view(&caller, "sound", "mixer").unwrap();
    let id = &opened.session;
    plane
        .invoke(&caller, id, SET, &json!({"tab":"Equaliser"}))
        .unwrap();
    live.set([95, 0, 100, 100]);
    let edit = json!({"band4":7});
    plane.preview(&caller, id, SET, &edit).unwrap();
    plane.invoke(&caller, id, SET, &edit).unwrap();
    let plan = plane.plan(&caller, id).unwrap();
    live.set([95, 1, 100, 100]);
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
    let saved = Settings::decode(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.get(33), [95, 1, 100, 100]);
    assert_eq!(saved.equaliser(33).bands()[4], 7);
    plane.invoke(&caller, id, SET, &json!({"band4":6})).unwrap();
    let mut competing = saved;
    competing.set_equaliser(33, Equaliser::FLAT).unwrap();
    let mut bytes = [0; MAX_SETTINGS];
    let n = competing.encode(&mut bytes);
    fs::write(&path, &bytes[..n]).unwrap();
    assert_eq!(plane.plan(&caller, id).unwrap_err().code, ErrorCode::Stale);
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
                        preview_id: None,
                        routes: (0, 0),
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
    assert_eq!(fields[0].extensions[CHOICE_LIST_EXTENSION], true);
    for (field, label) in fields[2..5]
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
    for (field, caption) in
        fields[2..5]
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
