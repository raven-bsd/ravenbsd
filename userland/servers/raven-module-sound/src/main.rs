// SPDX-License-Identifier: BSD-3-Clause
//! System → Sound. The module owns all mixer I/O and saved settings.

use raven_proto_audio::settings::{
    CENTRES, COMP_BYTES, COMP_CUSTOM, COMP_PRESETS, COMP_RANGES, CUSTOM, Compressor, EQ_BYTES,
    Equaliser, MAX_SETTINGS, PRESETS, Settings,
};
use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::{DescriptorBuilder, ModuleManifest, view::*};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationResult, View,
    ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics::Compensating;
use raven_setup::wire::{ErrorCode, ProtocolError};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

type Result<T> = std::result::Result<T, ProtocolError>;
type Record = [u8; 4];
const SET: &str = "sound.configure";
const TEST: &str = "sound.test";
const ANALOGUE: &str = "Raspberry Pi 4 analogue (3.5 mm)";
const TABS: [&str; 3] = ["Volume", "Equaliser", "Compressor"];
const PARAMETERS: [(&str, &str, &str, i16); 6] = [
    ("threshold", "Threshold", " dBFS", 1),
    ("ratio", "Ratio", ":1", 1),
    ("attack", "Attack", " ms", 1),
    ("release", "Release", " ms", 10),
    ("makeup", "Make-up gain", " dB", 1),
    ("knee", "Soft knee", " dB", 1),
];

fn edit_compressor(mut c: Compressor, args: &Value) -> Result<Compressor> {
    if let Some(v) = args.get("compress") {
        c.enabled = v.as_bool().ok_or_else(invalid)?;
    }
    if let Some(v) = args.get("compression") {
        c.preset = COMP_PRESETS
            .iter()
            .position(|&s| v == s)
            .ok_or_else(invalid)? as u8;
    }
    for (i, (key, ..)) in PARAMETERS.iter().enumerate() {
        if let Some(v) = args.get(*key) {
            if c.preset != COMP_CUSTOM {
                c.custom = c.parameters();
                c.preset = COMP_CUSTOM;
            }
            c.custom[i] = v
                .as_i64()
                .and_then(|n| i16::try_from(n).ok())
                .ok_or_else(invalid)?;
        }
    }
    c.valid().then_some(c).ok_or_else(invalid)
}

fn edit_eq(mut eq: Equaliser, args: &Value) -> Result<Equaliser> {
    if let Some(value) = args.get("enabled") {
        eq.enabled = value.as_bool().ok_or_else(invalid)?;
    }
    if let Some(value) = args.get("preset") {
        eq.preset = PRESETS
            .iter()
            .position(|&s| value == s)
            .ok_or_else(invalid)? as u8;
    }
    let gain = |v: &Value| {
        v.as_i64()
            .filter(|n| (-12..=12).contains(n))
            .map(|n| n as i8)
            .ok_or_else(invalid)
    };
    if let Some(value) = args.get("preamp") {
        eq.preamp = gain(value)?;
    }
    for i in 0..CENTRES.len() {
        if let Some(value) = args.get(format!("band{i}")) {
            if eq.preset != CUSTOM {
                eq.custom = eq.bands();
                eq.preset = CUSTOM;
            }
            eq.custom[i] = gain(value)?;
        }
    }
    if args["reset"] == true {
        eq.preset = 0;
        eq.preamp = 0;
    }
    Ok(eq)
}
fn selection(value: &Value) -> Result<u64> {
    value
        .get("destination")
        .map_or(Ok(0), |v| v.as_u64().ok_or_else(invalid))
}

fn effect_header(
    controls: &mut Vec<ViewNode>,
    choice: &str,
    toggle: &str,
    options: &[&str],
    index: u8,
    on: bool,
) -> Result<()> {
    let mut preset = view_node(choice, ViewNodeKind::Choice)?;
    preset.label = Some("Preset".into());
    preset.value = Some(json!(options[index as usize]));
    preset.required = Some(vec![DROPDOWN_FEATURE.into(), PREVIEW_FEATURE.into()]);
    preset
        .extensions
        .insert(DROPDOWN_EXTENSION.into(), json!(true));
    preset
        .extensions
        .insert(OPTIONS_EXTENSION.into(), json!(options));
    preset.extensions.insert(
        BINDING_EXTENSION.into(),
        json!({"capability":SET,"argument":choice}),
    );
    preset
        .extensions
        .insert(PREVIEW_EXTENSION.into(), json!(true));
    preset
        .extensions
        .insert(DRAFT_ACTION_EXTENSION.into(), json!(true));
    controls.push(preset);
    let mut enabled = view_node(toggle, ViewNodeKind::Boolean)?;
    enabled.label = Some("Enabled".into());
    enabled.value = Some(json!(on));
    enabled.required = Some(vec![PREVIEW_FEATURE.into()]);
    enabled.extensions.insert(
        BINDING_EXTENSION.into(),
        json!({"capability":SET,"argument":toggle}),
    );
    enabled
        .extensions
        .insert(PREVIEW_EXTENSION.into(), json!(true));
    controls.push(enabled);
    Ok(())
}

fn compressor_controls(controls: &mut Vec<ViewNode>, c: Compressor, reduction: u8) -> Result<()> {
    effect_header(
        controls,
        "compression",
        "compress",
        &COMP_PRESETS,
        c.preset,
        c.enabled,
    )?;
    for (((id, label, suffix, step), (min, max)), value) in
        PARAMETERS.into_iter().zip(COMP_RANGES).zip(c.parameters())
    {
        let mut slider = view_node(id, ViewNodeKind::Numeric)?;
        slider.label = Some(label.into());
        slider.value = Some(json!(value));
        slider.required = Some(vec![SLIDER_FEATURE.into(), PREVIEW_FEATURE.into()]);
        slider.extensions.insert(
            SLIDER_EXTENSION.into(),
            json!({"min":min,"max":max,"step":step,"suffix":suffix}),
        );
        slider.extensions.insert(
            BINDING_EXTENSION.into(),
            json!({"capability":SET,"argument":id}),
        );
        slider
            .extensions
            .insert(PREVIEW_EXTENSION.into(), json!(true));
        slider
            .extensions
            .insert(SPACING_EXTENSION.into(), json!("compact"));
        if c.preset != COMP_CUSTOM {
            slider
                .extensions
                .insert(DRAFT_ACTION_EXTENSION.into(), json!(true));
        }
        controls.push(slider);
    }
    let mut meter = view_node("reduction", ViewNodeKind::Progress)?;
    meter.label = Some("Gain reduction".into());
    meter
        .extensions
        .insert(LIVE_READING_EXTENSION.into(), json!(true));
    meter
        .extensions
        .insert(SPACING_EXTENSION.into(), json!("compact"));
    meter.value = Some(json!({"done":reduction,"total":60,"message":format!("{reduction} dB")}));
    controls.push(meter);
    Ok(())
}

fn equaliser_controls(controls: &mut Vec<ViewNode>, eq: Equaliser) -> Result<()> {
    effect_header(
        controls, "preset", "enabled", &PRESETS, eq.preset, eq.enabled,
    )?;
    let mut bank = view_node("bands", ViewNodeKind::Form)?;
    bank.extensions.insert(
        VERTICAL_SLIDERS_EXTENSION.into(),
        json!({"unit":"dB","bottom_margin":1}),
    );
    let mut add = |id: String, label: String, gain: i8| -> Result<()> {
        let mut slider = view_node(id.clone(), ViewNodeKind::Numeric)?;
        slider.label = Some(label);
        slider.value = Some(json!(gain));
        slider.required = Some(vec![SLIDER_FEATURE.into(), PREVIEW_FEATURE.into()]);
        slider.extensions.insert(
            SLIDER_EXTENSION.into(),
            json!({"min":-12,"max":12,"step":1,"vertical":true}),
        );
        slider.extensions.insert(
            BINDING_EXTENSION.into(),
            json!({"capability":SET,"argument":id}),
        );
        slider
            .extensions
            .insert(PREVIEW_EXTENSION.into(), json!(true));
        if id != "preamp" && eq.preset != CUSTOM {
            slider
                .extensions
                .insert(DRAFT_ACTION_EXTENSION.into(), json!(true));
        }
        bank.children.push(slider);
        Ok(())
    };
    add("preamp".into(), "Pre".into(), eq.preamp)?;
    for (i, (hz, db)) in CENTRES.into_iter().zip(eq.bands()).enumerate() {
        let label = if hz < 1000 {
            hz.to_string()
        } else {
            format!("{}k", hz / 1000)
        };
        add(format!("band{i}"), label, db)?;
    }
    controls.push(bank);
    let mut reset = action_node("reset_eq", "Reset to 0", SET, Some(json!({"reset":true})))?;
    reset.required = Some(vec![PREVIEW_FEATURE.into()]);
    reset
        .extensions
        .insert(PREVIEW_EXTENSION.into(), json!(true));
    reset
        .extensions
        .insert(DRAFT_ACTION_EXTENSION.into(), json!(true));
    controls.push(reset);
    Ok(())
}

fn settings(draft: &Value) -> Result<Settings> {
    let mut s = Settings::INITIAL;
    if let Some(entries) = draft.get("profiles") {
        for pair in entries.as_array().ok_or_else(invalid)? {
            let (id, levels): (u64, Record) =
                serde_json::from_value(pair.clone()).map_err(|_| invalid())?;
            s.set(id, levels).ok_or_else(invalid)?;
        }
        s.default_id = draft["default"].as_u64().ok_or_else(invalid)?;
        if !s.entries().iter().any(|e| e.0 == s.default_id) {
            return Err(invalid());
        }
    }
    s.set(selection(draft)?, record(draft)?)
        .ok_or_else(invalid)?;
    if let Some(profiles) = draft.get("equalisers") {
        for item in profiles.as_array().ok_or_else(invalid)? {
            let (id, bytes): (u64, [u8; EQ_BYTES]) =
                serde_json::from_value(item.clone()).map_err(|_| invalid())?;
            s.set_equaliser(id, Equaliser::decode(&bytes).ok_or_else(invalid)?)
                .ok_or_else(invalid)?;
        }
    }
    if let Some(profiles) = draft.get("compressors") {
        for item in profiles.as_array().ok_or_else(invalid)? {
            let (id, bytes): (u64, [u8; COMP_BYTES]) =
                serde_json::from_value(item.clone()).map_err(|_| invalid())?;
            s.set_compressor(id, Compressor::decode(&bytes).ok_or_else(invalid)?)
                .ok_or_else(invalid)?;
        }
    }
    Ok(s)
}

fn model(s: &Settings, id: u64, selectable: bool) -> Result<Value> {
    let mut v = state(&s.get(id))?;
    let eq: Vec<_> = s
        .entries()
        .iter()
        .filter_map(|&(id, _)| {
            let e = s.equaliser(id);
            (e != Equaliser::FLAT).then(|| (id, e.encode()))
        })
        .collect();
    if !eq.is_empty() {
        v["equalisers"] = json!(eq);
    }
    let comp: Vec<_> = s
        .entries()
        .iter()
        .filter_map(|&(id, _)| {
            let c = s.compressor(id);
            (c != Compressor::OFF).then(|| (id, c.encode()))
        })
        .collect();
    if !comp.is_empty() {
        v["compressors"] = json!(comp);
    }
    if selectable {
        v["destination"] = json!(id);
        v["profiles"] = json!(s.entries());
        v["default"] = json!(s.default_id);
    }
    Ok(v)
}

fn test_recording(args: &Value) -> Result<&'static str> {
    match args.get("channel").map(Value::as_str) {
        Some(Some("left")) => Ok("/usr/share/sounds/raven-left-channel.wav"),
        Some(Some("right")) => Ok("/usr/share/sounds/raven-right-channel.wav"),
        None | Some(Some("both")) => Ok("/usr/share/sounds/raven-both-channels.wav"),
        _ => Err(ProtocolError::new(
            ErrorCode::Validation,
            "Unknown test channel",
        )),
    }
}

fn manifest() -> Result<ModuleManifest> {
    ModuleManifest::parse_toml(include_str!("../module.toml"))
}

fn invalid() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Validation,
        "Expected master and channel volumes from 0 to 100 and a Boolean mute setting",
    )
}

fn record(value: &Value) -> Result<Record> {
    if ["volume", "mute", "left", "right"]
        .iter()
        .any(|k| value.get(*k).is_none())
    {
        return Err(invalid());
    }
    changed([100, 0, 100, 100], value)
}

fn state(bytes: &[u8]) -> Result<Value> {
    match bytes {
        [level, mute] => state(&[*level, *mute, 100, 100]),
        [
            level @ 0..=100,
            mute @ 0..=1,
            left @ 0..=100,
            right @ 0..=100,
        ] => Ok(json!({"volume":level,"mute":*mute==1,"left":left,"right":right})),
        _ => Err(invalid()),
    }
}

fn changed(mut base: Record, args: &Value) -> Result<Record> {
    for (name, i) in [("volume", 0), ("left", 2), ("right", 3)] {
        if let Some(level) = args.get(name) {
            base[i] = level.as_u64().filter(|v| *v <= 100).ok_or_else(invalid)? as u8;
        }
    }
    if let Some(mute) = args.get("mute") {
        base[1] = u8::from(mute.as_bool().ok_or_else(invalid)?);
    }
    Ok(base)
}

fn storage(error: io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Apply,
        format!("Saving /etc/audio.master: {error}"),
    )
}

fn device(error: io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Unavailable,
        format!("/dev/mixer (audio:master): {error}"),
    )
}

trait Master {
    fn active_usb(&self) -> Result<bool>;
    fn preview_output(&mut self, id: u64) -> Result<()>;
    fn release_output(&mut self);
    fn routes(&self) -> Result<(u64, u64)> {
        Ok((0, 0))
    }
    fn usb_name(&self) -> Result<String>;
    fn install(&mut self, settings: &Settings, id: u64) -> Result<()>;
    fn read(&self) -> Result<Record>;
    fn output(&self) -> Result<&'static str>;
    fn preview(&mut self, value: Record, eq: Equaliser, c: Compressor) -> Result<()>;
    fn reduction(&self) -> Result<u8> {
        Ok(0)
    }
    fn release(&mut self);
    fn tone(&self, path: &'static str) -> Result<()>;
    fn playing(&self) -> Result<Option<&'static str>> {
        Ok(None)
    }
    fn stop(&self) {}
}

#[derive(Default)]
struct Live {
    route: Option<(File, u64)>,
    mixer: Option<File>,
    player: RefCell<Option<(&'static str, Child)>>,
}

fn playback_error(e: io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::Operation, format!("play: {e}"))
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Live {
    fn status(&self) -> Result<(Record, u8)> {
        let mut bytes = [0; 5];
        File::open("/dev/mixer")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(device)?;
        let [level, mute, left, right, output] = bytes;
        let levels = [level, mute, left, right];
        state(&levels)?;
        Ok((levels, output))
    }
}

impl Master for Live {
    fn active_usb(&self) -> Result<bool> {
        Ok(self.status()?.1 == 3)
    }
    fn preview_output(&mut self, id: u64) -> Result<()> {
        let (mut file, previous) = match self.route.take() {
            Some((file, previous)) => (file, Some(previous)),
            None => (
                OpenOptions::new()
                    .write(true)
                    .open("/dev/mixer")
                    .map_err(device)?,
                None,
            ),
        };
        let mut request = [b'R'; 9];
        request[1..].copy_from_slice(&id.to_le_bytes());
        if let Err(e) = file.write_all(&request) {
            self.route = previous.map(|old| (file, old));
            return Err(device(e));
        }
        for _ in 0..40 {
            if self.status()?.1 == if id == 0 { 1 } else { 3 } {
                self.route = Some((file, id));
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if let Some(old) = previous {
            request[1..].copy_from_slice(&old.to_le_bytes());
            file.write_all(&request).map_err(device)?;
            self.route = Some((file, old));
        }
        Err(ProtocolError::new(
            ErrorCode::Unavailable,
            "Selected audio output did not become active",
        ))
    }
    fn release_output(&mut self) {
        self.route = None;
    }
    fn routes(&self) -> Result<(u64, u64)> {
        let mut bytes = [0; 21];
        let n = File::open("/dev/mixer")
            .and_then(|mut f| f.read(&mut bytes))
            .map_err(device)?;
        match n {
            5 => Ok((0, 0)),
            21 => Ok((
                u64::from_le_bytes(bytes[5..13].try_into().unwrap()),
                u64::from_le_bytes(bytes[13..].try_into().unwrap()),
            )),
            _ => Err(invalid()),
        }
    }
    fn usb_name(&self) -> Result<String> {
        let mut bytes = [0; 117];
        let n = File::open("/dev/mixer")
            .and_then(|mut f| f.read(&mut bytes))
            .map_err(device)?;
        let text = std::str::from_utf8(bytes.get(21..n).unwrap_or_default())
            .unwrap_or_default()
            .trim_matches('\0')
            .trim();
        Ok(if text.is_empty() || text == ANALOGUE {
            "USB audio".into()
        } else {
            text.into()
        })
    }
    fn install(&mut self, s: &Settings, id: u64) -> Result<()> {
        let mut bytes = [0; MAX_SETTINGS];
        let n = s.encode(&mut bytes);
        let mut data = vec![b'D'];
        data.extend_from_slice(&id.to_le_bytes());
        data.extend_from_slice(&bytes[..n]);
        OpenOptions::new()
            .write(true)
            .open("/dev/mixer")
            .and_then(|mut f| f.write_all(&data))
            .map_err(device)?;
        self.release();
        if self.routes()?.1 != id {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "Output readback differs from requested settings",
            ));
        }
        Ok(())
    }
    fn read(&self) -> Result<Record> {
        Ok(self.status()?.0)
    }
    fn output(&self) -> Result<&'static str> {
        Ok(match self.status()?.1 {
            0 => "Null output",
            1 => ANALOGUE,
            2 => "HD Audio",
            3 => "USB audio",
            _ => return Err(invalid()),
        })
    }
    fn reduction(&self) -> Result<u8> {
        let mut bytes = [0; 118];
        File::open("/dev/mixer")
            .and_then(|mut f| f.read(&mut bytes))
            .map_err(device)?;
        Ok(bytes[117])
    }
    fn preview(&mut self, value: Record, eq: Equaliser, c: Compressor) -> Result<()> {
        // audiod holds the original gain for the lifetime of this file.
        if self.mixer.is_none() {
            self.mixer = Some(
                OpenOptions::new()
                    .write(true)
                    .open("/dev/mixer")
                    .map_err(device)?,
            );
        }
        let mut packet = [b'P'; 5 + EQ_BYTES + COMP_BYTES];
        packet[1..5].copy_from_slice(&value);
        packet[5..5 + EQ_BYTES].copy_from_slice(&eq.encode());
        packet[5 + EQ_BYTES..].copy_from_slice(&c.encode());
        self.mixer
            .as_mut()
            .unwrap()
            .write_all(&packet)
            .map_err(device)
    }
    fn release(&mut self) {
        self.mixer = None;
    }
    fn tone(&self, path: &'static str) -> Result<()> {
        if self.playing()? == Some(path) {
            return Ok(());
        }
        self.stop();
        // The module's stdin/stdout carry the Setup protocol.
        let child = Command::new("/usr/bin/play")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(playback_error)?;
        *self.player.borrow_mut() = Some((path, child));
        Ok(())
    }
    fn playing(&self) -> Result<Option<&'static str>> {
        let mut slot = self.player.borrow_mut();
        let Some((path, child)) = slot.as_mut() else {
            return Ok(None);
        };
        let Some(status) = child.try_wait().map_err(playback_error)? else {
            return Ok(Some(*path));
        };
        *slot = None;
        if !status.success() {
            return Err(ProtocolError::new(
                ErrorCode::Operation,
                format!("play: {status}"),
            ));
        }
        Ok(None)
    }
    fn stop(&self) {
        if let Some((_, mut child)) = self.player.borrow_mut().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Clone)]
struct Preview {
    owner: String,
    original: Record,
    initial_id: u64,
    selected: u64,
    levels: Settings,
}
struct Sound<M> {
    master: M,
    path: PathBuf,
    preview: Option<Preview>,
}

impl<M: Master> Sound<M> {
    // Effects tabs have no volume widgets to collect button events.
    // Keep the preview's USB levels across a switch, and sample the active
    // device again at review and commit for presses after the last edit.
    fn with_button_levels(&self, draft: &Value) -> Result<Settings> {
        let mut s = settings(draft)?;
        let id = selection(draft)?;
        if (draft["tab"] == TABS[1] || draft["tab"] == TABS[2])
            && id != 0
            && let Some(p) = &self.preview
        {
            let levels =
                if p.selected == id && self.master.routes()?.0 == id && self.master.active_usb()? {
                    self.master.read()?
                } else {
                    p.levels.get(id)
                };
            let mut record = s.get(id);
            record[..2].copy_from_slice(&levels[..2]);
            s.set(id, record).ok_or_else(invalid)?;
        }
        Ok(s)
    }

    fn review(&self, draft: &Value) -> Result<Value> {
        let s = settings(draft)?;
        let available = self.master.routes()?.0;
        let name = self.master.usb_name()?;
        let native = if draft.get("profiles").is_some() {
            ANALOGUE
        } else {
            self.master.output()?
        };
        let label = |id: u64| {
            if id == 0 {
                native.to_string()
            } else if id == available {
                name.clone()
            } else {
                let index = s.entries().iter().position(|p| p.0 == id).unwrap_or(0);
                format!("USB audio {index} (disconnected)")
            }
        };
        let mut outputs = Vec::new();
        for &(id, levels) in s.entries() {
            let eq = s.equaliser(id);
            let curve = |bands: [i8; 10]| {
                CENTRES
                    .into_iter()
                    .zip(bands)
                    .map(|(hz, db)| format!("{hz} Hz: {db:+}"))
                    .collect::<Vec<_>>()
            };
            let mut item = state(&levels)?;
            item["device"] = json!(label(id));
            item["equaliser"] = json!({"enabled":eq.enabled,"preset":PRESETS[eq.preset as usize],"preamp (dB)":eq.preamp,"bands (dB)":curve(eq.bands())});
            if eq.preset != CUSTOM && eq.custom != [0; 10] {
                item["equaliser"]["custom (dB)"] = json!(curve(eq.custom));
            }
            let c = s.compressor(id);
            let display = |params: [i16; 6]| {
                PARAMETERS
                    .into_iter()
                    .zip(params)
                    .map(|((_, label, unit, _), v)| format!("{label}: {v}{unit}"))
                    .collect::<Vec<_>>()
            };
            item["compressor"] = json!({"enabled":c.enabled,"preset":COMP_PRESETS[c.preset as usize],"controls":display(c.parameters())});
            if c.preset != COMP_CUSTOM && c.custom != Compressor::OFF.custom {
                item["compressor"]["custom"] = json!(display(c.custom));
            }
            outputs.push(item);
        }
        Ok(
            json!({"default":label(s.default_id),"selected":label(selection(draft)?),"outputs":outputs}),
        )
    }

    fn resolve(&self, args: &Value) -> Result<u64> {
        let label = args["destination"].as_str().ok_or_else(invalid)?;
        if label == ANALOGUE {
            return Ok(0);
        }
        let id = self.master.routes()?.0;
        if id == 0 || label != self.master.usb_name()? {
            return Err(invalid());
        }
        Ok(id)
    }
    fn saved(&self) -> Result<Option<Settings>> {
        match fs::read(&self.path) {
            Ok(data) => Settings::decode(&data).map(Some).ok_or_else(invalid),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(storage(e)),
        }
    }
    fn save(&self, settings: &Settings) -> Result<()> {
        let mut data = [0; MAX_SETTINGS];
        let len = settings.encode(&mut data);
        let temp = self
            .path
            .with_extension(format!("master.{}", std::process::id()));
        let mut f = File::create_new(&temp).map_err(storage)?;
        let result = f
            .write_all(&data[..len])
            .and_then(|_| f.sync_all())
            .and_then(|_| fs::rename(&temp, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result.map_err(storage)
    }
}

fn categories() -> Vec<StateCategory> {
    vec![
        StateCategory::Observed,
        StateCategory::Running,
        StateCategory::Persistent,
        StateCategory::Candidate,
    ]
}

impl<M: Master> SetupModule for Sound<M> {
    fn supports_preview(&self) -> bool {
        true
    }

    fn descriptor(&self) -> Result<ClassDescriptor> {
        let mut builder = DescriptorBuilder::new(&manifest()?)?
            .state_model(categories())?
            .page("mixer", "Sound", 10)?;
        for (id, summary, mut schema) in [
            (
                SET,
                "Set channel volumes, master volume, mute, equaliser and compressor",
                json!({"type":"object","properties":{
                "destination":{"type":"string"},
                "tab":{"type":"string","enum":TABS},
                "compress":{"type":"boolean"},
                "compression":{"type":"string","enum":COMP_PRESETS},
                "enabled":{"type":"boolean"},
                "preset":{"type":"string","enum":PRESETS},
                "reset":{"type":"boolean"},
                "set_default":{"type":"boolean"},
                "volume":{"type":"integer","minimum":0,"maximum":100},"mute":{"type":"boolean"},
                "left":{"type":"integer","minimum":0,"maximum":100},
                "right":{"type":"integer","minimum":0,"maximum":100}
            },"minProperties":1,"additionalProperties":false}),
            ),
            (
                TEST,
                "Test left, right or both output channels",
                json!({"type":"object","properties":{"channel":{"type":"string","enum":["left","right","both"]}},"additionalProperties":false}),
            ),
        ] {
            if id == SET {
                for ((key, ..), (min, max)) in PARAMETERS.into_iter().zip(COMP_RANGES) {
                    schema["properties"][key] =
                        json!({"type":"integer","minimum":min,"maximum":max});
                }
                for key in std::iter::once("preamp".to_string())
                    .chain((0..CENTRES.len()).map(|i| format!("band{i}")))
                {
                    schema["properties"][key] =
                        json!({"type":"integer","minimum":-12,"maximum":12});
                }
            }
            builder = builder.capability(CapabilityDescriptor {
                id: id.into(),
                kind: CapabilityKind::Mutation,
                summary: summary.into(),
                schema,
                semantics: Some(Compensating),
                confirmed_commit: None,
            })?;
        }
        Ok(builder.build())
    }

    fn probe(&self) -> Result<ProbeResult> {
        let live = self.master.read()?;
        let saved = self.saved()?;
        let (available, preferred) = self.master.routes()?;
        let active = if self.master.active_usb()? {
            available
        } else {
            0
        };
        let (original, id) = self
            .preview
            .as_ref()
            .map_or((live, active), |p| (p.original, p.initial_id));
        let mut s = saved.unwrap_or(Settings::INITIAL);
        let selectable = available != 0 || preferred != 0 || s.entries().len() > 1;
        if saved.is_none() {
            s.set(id, original).ok_or_else(invalid)?;
        }
        let persistent = model(&s, s.default_id, selectable)?;
        s.set(id, original).ok_or_else(invalid)?;
        let running = model(&s, id, selectable)?;
        Ok(ProbeResult {
            class: "sound".into(),
            // Only a competing save invalidates the draft. Consumer Control
            // events and fallback routes change the observed mixer state.
            revision: format!(
                "{:?}",
                saved.as_ref().map(|s| (
                    s.default_id,
                    s.entries(),
                    &persistent["equalisers"],
                    &persistent["compressors"]
                ))
            ),
            state_model: categories(),
            observed: state(&live)?,
            running,
            persistent,
            differences: Vec::new(),
            updated_at: raven_setup::control::format_timestamp(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            ),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View> {
        if page != "mixer" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                "Unknown Sound page",
            ));
        }
        record(draft)?;
        let output = self.master.output()?;
        let (available, _) = self.master.routes()?;
        let id = selection(draft)?;
        let selectable = draft.get("profiles").is_some() || available != 0;
        let default = settings(draft)?.default_id;
        let usb = self.master.usb_name()?;
        let label = |route: u64| {
            if route == 0 {
                ANALOGUE
            } else if route == available {
                usb.as_str()
            } else {
                "USB audio (disconnected)"
            }
        };
        let playing = self.master.playing()?;
        let mut selector = view_node("destination", ViewNodeKind::Choice)?;
        let heading = format!(
            "Output (default: {}):",
            if selectable { label(default) } else { output }
        );
        selector.label = Some("Device".into());
        selector
            .extensions
            .insert(SPACING_EXTENSION.into(), json!("compact"));
        selector.value = Some(if selectable {
            json!(label(id))
        } else {
            json!(output)
        });
        selector.required = Some(vec![CHOICE_LIST_FEATURE.into()]);
        let mut choices = vec![if selectable {
            ANALOGUE.to_string()
        } else {
            output.to_string()
        }];
        for route in [available, id, default] {
            if route != 0 && !choices.iter().any(|v| v == label(route)) {
                choices.push(label(route).to_string());
            }
        }
        selector
            .extensions
            .insert(OPTIONS_EXTENSION.into(), json!(choices));
        selector
            .extensions
            .insert(CHOICE_LIST_EXTENSION.into(), json!(true));
        selector
            .extensions
            .insert(LIVE_OPTIONS_EXTENSION.into(), json!(true));
        if selectable {
            selector.required = Some(vec![CHOICE_LIST_FEATURE.into(), PREVIEW_FEATURE.into()]);
            selector
                .extensions
                .insert(PREVIEW_EXTENSION.into(), json!(true));
            selector.extensions.insert(
                BINDING_EXTENSION.into(),
                json!({"capability":SET,"argument":"destination"}),
            );
        } else {
            selector
                .extensions
                .insert(EPHEMERAL_EXTENSION.into(), json!(true));
        }
        let mut controls = vec![selector];
        if selectable {
            let mut button = action_node(
                "default_output",
                "Set default",
                SET,
                Some(json!({"set_default":true})),
            )?;
            button
                .extensions
                .insert(INLINE_ACTION_EXTENSION.into(), json!(true));
            button
                .extensions
                .insert(DRAFT_ACTION_EXTENSION.into(), json!(true));
            button
                .extensions
                .insert(SPACING_EXTENSION.into(), json!("compact"));
            controls.push(button);
        }
        let mut tabs = view_node("sound_tabs", ViewNodeKind::Choice)?;
        tabs.label = Some("Sound".into());
        tabs.extensions
            .insert(SPACING_EXTENSION.into(), json!("compact"));
        tabs.value = Some(draft.get("tab").cloned().unwrap_or(json!(TABS[0])));
        tabs.extensions.insert(TABS_EXTENSION.into(), json!(true));
        tabs.extensions
            .insert(OPTIONS_EXTENSION.into(), json!(TABS));
        tabs.extensions
            .insert(EPHEMERAL_EXTENSION.into(), json!(true));
        tabs.extensions.insert(
            BINDING_EXTENSION.into(),
            json!({"capability":SET,"argument":"tab"}),
        );
        controls.push(tabs);
        if draft["tab"] == TABS[1] {
            equaliser_controls(&mut controls, settings(draft)?.equaliser(id))?;
        } else if draft["tab"] == TABS[2] {
            let active = if self.master.active_usb()? {
                available
            } else {
                0
            };
            compressor_controls(
                &mut controls,
                settings(draft)?.compressor(id),
                if id == active {
                    self.master.reduction()?
                } else {
                    0
                },
            )?;
        } else {
            let reading = if selectable && id != 0 && available == id && self.master.active_usb()? {
                Some(state(&self.master.read()?)?)
            } else {
                None
            };
            for (id, label, kind) in [
                ("left", "Left Channel", ViewNodeKind::Numeric),
                ("right", "Right Channel", ViewNodeKind::Numeric),
                ("volume", "Master", ViewNodeKind::Numeric),
                ("mute", "Mute", ViewNodeKind::Boolean),
            ] {
                let mut node = view_node(id, kind)?;
                node.label = Some(label.into());
                node.value = Some(draft[id].clone());
                if let Some(live) = &reading {
                    node.extensions
                        .insert(LIVE_READING_EXTENSION.into(), live[id].clone());
                }
                node.extensions.insert(
                    BINDING_EXTENSION.into(),
                    json!({"capability":SET,"argument":id}),
                );
                node.extensions
                    .insert(PREVIEW_EXTENSION.into(), json!(true));
                let mut features = vec![PREVIEW_FEATURE.into()];
                if kind == ViewNodeKind::Numeric {
                    features.push(SLIDER_FEATURE.into());
                    node.extensions.insert(
                        SLIDER_EXTENSION.into(),
                        json!({"min":0,"max":100,"step":1,"suffix":"%"}),
                    );
                    let (channel, caption) = match id {
                        "left" => ("left", "Left Channel"),
                        "right" => ("right", "Right Channel"),
                        _ => ("both", "Both Channels"),
                    };
                    let mut test = action_node(
                        format!("test_{channel}"),
                        caption,
                        TEST,
                        Some(json!({"channel":channel})),
                    )?;
                    test.required = Some(vec![PREVIEW_FEATURE.into()]);
                    test.extensions
                        .insert(PREVIEW_EXTENSION.into(), json!(true));
                    test.extensions
                        .insert(INLINE_ACTION_EXTENSION.into(), json!(true));
                    if playing == Some(test_recording(&json!({"channel":channel}))?) {
                        test.extensions
                            .insert(BUSY_CAPTION_EXTENSION.into(), json!("Playing..."));
                    }
                    node.children.push(test);
                }
                node.required = Some(features);
                controls.push(node);
            }
        }
        controls.push(apply_node("save", "Apply")?);
        let view = View {
            title: Some("Sound".into()),
            nodes: vec![section_node("output", heading, controls)?],
        };
        validate_view(&view)?;
        Ok(view)
    }

    fn preview(&mut self, session: &str, change: Option<(&str, &Value)>) -> Result<()> {
        if self.preview.as_ref().is_some_and(|p| p.owner != session) {
            if change.is_none() {
                return Ok(());
            }
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                "Another session is previewing sound",
            ));
        }
        match change {
            None => {
                self.master.stop();
                self.master.release();
                self.master.release_output();
                self.preview = None;
            }
            Some((TEST, args)) => {
                let path = test_recording(args)?;
                let (available, _) = self.master.routes()?;
                let selected = self.preview.as_ref().map_or(
                    if self.master.active_usb()? {
                        available
                    } else {
                        0
                    },
                    |p| p.selected,
                );
                if (selected != 0 && available != selected)
                    || self.master.active_usb()? != (selected != 0)
                {
                    return Err(ProtocolError::new(
                        ErrorCode::Unavailable,
                        "Selected USB output is unavailable",
                    ));
                }
                return self.master.tone(path);
            }
            Some((SET, args)) => {
                let mut p = match &self.preview {
                    Some(p) => p.clone(),
                    None => {
                        let original = self.master.read()?;
                        let initial_id = if self.master.active_usb()? {
                            self.master.routes()?.0
                        } else {
                            0
                        };
                        let mut levels = self.saved()?.unwrap_or(Settings::INITIAL);
                        levels.set(initial_id, original).ok_or_else(invalid)?;
                        Preview {
                            owner: session.into(),
                            original,
                            initial_id,
                            selected: initial_id,
                            levels,
                        }
                    }
                };
                let active = if self.master.active_usb()? {
                    self.master.routes()?.0
                } else {
                    0
                };
                if p.selected == active {
                    p.levels
                        .set(p.selected, self.master.read()?)
                        .ok_or_else(invalid)?;
                } else if args.get("destination").is_none() {
                    return Err(ProtocolError::new(
                        ErrorCode::Unavailable,
                        "Selected output is unavailable",
                    ));
                }
                if args.get("destination").is_some() {
                    let id = self.resolve(args)?;
                    self.master.stop();
                    self.master.preview_output(id)?;
                    self.master.release();
                    p.selected = id;
                }
                let next = changed(p.levels.get(p.selected), args)?;
                p.levels.set(p.selected, next).ok_or_else(invalid)?;
                let eq = edit_eq(p.levels.equaliser(p.selected), args)?;
                p.levels.set_equaliser(p.selected, eq).ok_or_else(invalid)?;
                let c = edit_compressor(p.levels.compressor(p.selected), args)?;
                p.levels.set_compressor(p.selected, c).ok_or_else(invalid)?;
                self.master.preview(next, eq, c)?;
                self.preview = Some(p);
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        args: &Value,
    ) -> Result<InvokeResult> {
        if capability != SET {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                "Stereo test requires a live preview",
            ));
        }
        if let Some(tab) = args.get("tab") {
            if !TABS.iter().any(|&v| tab == v) {
                return Err(invalid());
            }
            draft["tab"] = tab.clone();
            return Ok(InvokeResult::mutation(""));
        }
        let tab = draft.get("tab").cloned();
        let mut s = self.with_button_levels(draft)?;
        let switching = args.get("destination").is_some();
        let id = if switching {
            self.resolve(args)?
        } else {
            selection(draft)?
        };
        s.set(id, changed(s.get(id), args)?).ok_or_else(invalid)?;
        s.set_equaliser(id, edit_eq(s.equaliser(id), args)?)
            .ok_or_else(invalid)?;
        s.set_compressor(id, edit_compressor(s.compressor(id), args)?)
            .ok_or_else(invalid)?;
        if args["set_default"] == true {
            s.default_id = id;
        }
        *draft = model(&s, id, switching || draft.get("profiles").is_some())?;
        if let Some(tab) = tab {
            draft["tab"] = tab;
        }
        Ok(InvokeResult::mutation(""))
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult> {
        settings(draft)?;
        Ok(ValidationResult {
            valid: true,
            errors: vec![],
            warnings: vec![],
            draft_revision: String::new(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan> {
        record(draft)?;
        let content = model(
            &self.with_button_levels(draft)?,
            selection(draft)?,
            draft.get("profiles").is_some(),
        )?;
        let draft = &content;
        let mut plan = ModulePlan {
            diff: vec![],
            steps: vec![],
            targets: vec!["master".into()],
            warnings: vec![],
            semantics: Compensating,
            confirmation: None,
        };
        if draft != &base.persistent || draft != &base.running || self.saved()?.is_none() {
            let before = Some(self.review(&base.persistent)?);
            let after = Some(self.review(draft)?);
            plan.diff.push(PlanDiffEntry {
                target: "master".into(),
                action: "set".into(),
                field: None,
                before: before.clone(),
                after: after.clone(),
                sensitive: false,
            });
            plan.steps.push(PlanStep {
                step_id: "master".into(),
                owner: "sound".into(),
                target: "master".into(),
                action: "set".into(),
                field: None,
                before,
                after,
                sensitive: false,
                semantics: Compensating,
                resources: vec!["sound/master".into()],
                depends_on: vec![],
            });
        }
        Ok(plan)
    }

    fn prepare(&mut self, draft: &Value, _: &[PlanStep]) -> Result<Value> {
        record(draft)?;
        let base = self.probe()?;
        Ok(
            json!({"running":base.running,"saved":self.saved()?.map(|_|base.persistent),"preferred":self.master.routes()?.1}),
        )
    }

    fn apply(&mut self, draft: &Value, _: &[PlanStep], _: &Value) -> Result<ModuleApplied> {
        let value = self.with_button_levels(draft)?;
        let id = selection(draft)?;
        self.save(&value)?;
        self.master.install(&value, id)?;
        self.master.release_output();
        self.preview = None;
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, snapshot: &Value) -> Result<()> {
        let running = settings(&snapshot["running"])?;
        if !snapshot.get("saved").ok_or_else(invalid)?.is_null() {
            self.save(&settings(&snapshot["saved"])?)?;
        } else if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(storage(e));
        }
        self.master.install(
            &running,
            snapshot["preferred"].as_u64().ok_or_else(invalid)?,
        )?;
        self.master.release_output();
        self.preview = None;
        Ok(())
    }
}

fn main() -> std::io::Result<()> {
    let mut module = Sound {
        master: Live::default(),
        path: "/etc/audio.master".into(),
        preview: None,
    };
    raven_setup::sdk::serve(
        &mut module,
        &manifest().map_err(|e| io::Error::other(e.message))?,
    )
}

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
