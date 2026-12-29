// SPDX-License-Identifier: BSD-3-Clause
//! System → Sound. The module owns all mixer I/O and saved settings.

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::{DescriptorBuilder, ModuleManifest, view::*};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationResult, View,
    ViewNodeKind,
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
fn destination(id: u64) -> String {
    if id == 0 {
        ANALOGUE.into()
    } else {
        format!("USB audio ({id:016x})")
    }
}
fn selection(value: &Value) -> Result<u64> {
    match value.get("destination") {
        None => Ok(0),
        Some(v) if v.as_str() == Some(ANALOGUE) => Ok(0),
        Some(v) => {
            let id = v
                .as_str()
                .and_then(|v| v.strip_prefix("USB audio ("))
                .and_then(|v| v.strip_suffix(')'))
                .filter(|v| v.len() == 16)
                .ok_or_else(invalid)?;
            u64::from_str_radix(id, 16)
                .ok()
                .filter(|n| *n != 0)
                .ok_or_else(invalid)
        }
    }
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
    fn select(&mut self, _: u64) -> Result<()> {
        Ok(())
    }
    fn read(&self) -> Result<Record>;
    fn output(&self) -> Result<&'static str>;
    fn preview(&mut self, value: Record) -> Result<()>;
    fn release(&mut self);
    fn commit(&mut self, value: Record) -> Result<()>;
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
    fn select(&mut self, id: u64) -> Result<()> {
        if self.routes()?.1 == id {
            return Ok(());
        }
        let mut data = [b'O'; 9];
        data[1..].copy_from_slice(&id.to_le_bytes());
        OpenOptions::new()
            .write(true)
            .open("/dev/mixer")
            .and_then(|mut f| f.write_all(&data))
            .map_err(device)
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
    fn preview(&mut self, [level, mute, left, right]: Record) -> Result<()> {
        // audiod holds the original gain for the lifetime of this file.
        if self.mixer.is_none() {
            self.mixer = Some(
                OpenOptions::new()
                    .write(true)
                    .open("/dev/mixer")
                    .map_err(device)?,
            );
        }
        self.mixer
            .as_mut()
            .unwrap()
            .write_all(&[b'P', level, mute, left, right])
            .map_err(device)
    }
    fn release(&mut self) {
        self.mixer = None;
    }
    fn commit(&mut self, value: Record) -> Result<()> {
        OpenOptions::new()
            .write(true)
            .open("/dev/mixer")
            .and_then(|mut f| f.write_all(&value))
            .map_err(device)?;
        self.release();
        if self.read()? != value {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "Master readback differs from requested settings",
            ));
        }
        Ok(())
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

struct Sound<M> {
    master: M,
    path: PathBuf,
    preview: Option<(String, Record, Record, Option<u64>)>,
}

impl<M: Master> Sound<M> {
    fn saved(&self) -> Result<Option<(Record, u64)>> {
        match fs::read(&self.path) {
            Ok(data) if data.len() == 12 => Ok(Some((
                record(&state(&data[..4])?)?,
                u64::from_le_bytes(data[4..].try_into().unwrap()),
            ))),
            Ok(data) => Ok(Some((record(&state(&data)?)?, 0))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(storage(e)),
        }
    }
    fn save(&self, value: Record, id: u64) -> Result<()> {
        let temp = self
            .path
            .with_extension(format!("master.{}", std::process::id()));
        let mut f = File::create_new(&temp).map_err(storage)?;
        let result = f
            .write_all(&value)
            .and_then(|_| {
                if id == 0 {
                    Ok(())
                } else {
                    f.write_all(&id.to_le_bytes())
                }
            })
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
        for (id, summary, schema) in [
            (
                SET,
                "Set channel volumes, master volume and mute",
                json!({"type":"object","properties":{
                "destination":{"type":"string"},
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
        let original = self
            .preview
            .as_ref()
            .filter(|(_, _, last, _)| *last == live)
            .map_or(live, |(_, start, _, _)| *start);
        let (levels, id) = saved.unwrap_or((original, preferred));
        let mut persistent = state(&levels)?;
        let mut running = state(&live)?;
        if available != 0 || preferred != 0 || id != 0 {
            persistent["destination"] = json!(destination(id));
            running["destination"] = json!(destination(preferred));
        }
        Ok(ProbeResult {
            class: "sound".into(),
            revision: format!("{saved:?}:{original:?}"),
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
        let (available, preferred) = self.master.routes()?;
        let id = selection(draft)?;
        let selectable = available != 0 || preferred != 0 || id != 0;
        let playing = self.master.playing()?;
        let mut selector = view_node("destination", ViewNodeKind::Choice)?;
        selector.label = Some("Output:".into());
        selector.value = Some(if selectable {
            json!(destination(id))
        } else {
            json!(output)
        });
        selector.required = Some(vec![DROPDOWN_FEATURE.into()]);
        let mut choices = vec![if selectable {
            ANALOGUE.to_string()
        } else {
            output.to_string()
        }];
        for route in [available, id, preferred] {
            if route != 0 && !choices.contains(&destination(route)) {
                choices.push(destination(route));
            }
        }
        selector
            .extensions
            .insert(OPTIONS_EXTENSION.into(), json!(choices));
        selector
            .extensions
            .insert(DROPDOWN_EXTENSION.into(), json!(true));
        if selectable {
            selector.required = Some(vec![DROPDOWN_FEATURE.into(), PREVIEW_FEATURE.into()]);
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
        for (id, label, kind) in [
            ("left", "Left Channel", ViewNodeKind::Numeric),
            ("right", "Right Channel", ViewNodeKind::Numeric),
            ("volume", "Master", ViewNodeKind::Numeric),
            ("mute", "Mute", ViewNodeKind::Boolean),
        ] {
            let mut node = view_node(id, kind)?;
            node.label = Some(label.into());
            node.value = Some(draft[id].clone());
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
        controls.push(apply_node("save", "Apply")?);
        let view = View {
            title: Some("Sound".into()),
            nodes: vec![section_node("output", "Audio output", controls)?],
        };
        validate_view(&view)?;
        Ok(view)
    }

    fn preview(&mut self, session: &str, change: Option<(&str, &Value)>) -> Result<()> {
        if self
            .preview
            .as_ref()
            .is_some_and(|(owner, _, _, _)| owner != session)
        {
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
                let (available, preferred) = self.master.routes()?;
                let selected = self.preview.as_ref().and_then(|p| p.3).unwrap_or(preferred);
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
                let (start, current, mut route) = match &self.preview {
                    Some((_, start, current, route)) => (*start, *current, *route),
                    None => {
                        let current = self.master.read()?;
                        (current, current, None)
                    }
                };
                let next = changed(current, args)?;
                if args.get("destination").is_some() {
                    let id = selection(args)?;
                    self.master.stop();
                    self.master.preview_output(id)?;
                    route = Some(id);
                }
                if next == start {
                    self.master.release();
                } else if next != current {
                    self.master.preview(next)?;
                }
                self.preview = (next != start || route.is_some())
                    .then(|| (session.into(), start, next, route));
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
        let mut next = state(&changed(record(draft)?, args)?)?;
        if let Some(label) = args.get("destination").or_else(|| draft.get("destination")) {
            next["destination"] = label.clone();
            selection(&next)?;
        }
        *draft = next;
        Ok(InvokeResult::mutation(""))
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult> {
        selection(draft)?;
        record(draft)?;
        Ok(ValidationResult {
            valid: true,
            errors: vec![],
            warnings: vec![],
            draft_revision: String::new(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan> {
        record(draft)?;
        let mut plan = ModulePlan {
            diff: vec![],
            steps: vec![],
            targets: vec!["master".into()],
            warnings: vec![],
            semantics: Compensating,
            confirmation: None,
        };
        if draft != &base.persistent || draft != &base.running || self.saved()?.is_none() {
            let before = Some(base.persistent.clone());
            let after = Some(draft.clone());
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
        let original = match &self.preview {
            Some((_, value, _, _)) => *value,
            None => self.master.read()?,
        };
        Ok(json!({"running":original,"saved":self.saved()?,"preferred":self.master.routes()?.1}))
    }

    fn apply(&mut self, draft: &Value, _: &[PlanStep], _: &Value) -> Result<ModuleApplied> {
        let value = record(draft)?;
        let id = selection(draft)?;
        self.save(value, id)?;
        self.master.commit(value)?;
        self.master.select(id)?;
        self.master.release_output();
        self.preview = None;
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, snapshot: &Value) -> Result<()> {
        let saved: Option<(Record, u64)> =
            serde_json::from_value(snapshot.get("saved").ok_or_else(invalid)?.clone())
                .map_err(|_| invalid())?;
        let running: Record =
            serde_json::from_value(snapshot["running"].clone()).map_err(|_| invalid())?;
        state(&running)?;
        if let Some((saved, id)) = saved {
            state(&saved)?;
            self.save(saved, id)?;
        } else if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(storage(e));
        }
        self.master.commit(running)?;
        self.master
            .select(snapshot["preferred"].as_u64().ok_or_else(invalid)?)?;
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
