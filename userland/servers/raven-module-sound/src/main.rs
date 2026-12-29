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
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Command;

type Result<T> = std::result::Result<T, ProtocolError>;
type Record = [u8; 2];
const SET: &str = "sound.configure";
const TEST: &str = "sound.test";

fn manifest() -> Result<ModuleManifest> {
    ModuleManifest::parse_toml(include_str!("../module.toml"))
}

fn invalid() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Validation,
        "Expected a volume from 0 to 100 and a Boolean mute setting",
    )
}

fn record(value: &Value) -> Result<Record> {
    let level = value["volume"]
        .as_u64()
        .filter(|v| *v <= 100)
        .ok_or_else(invalid)?;
    let mute = value["mute"].as_bool().ok_or_else(invalid)?;
    Ok([level as u8, u8::from(mute)])
}

fn state(bytes: &[u8]) -> Result<Value> {
    match bytes {
        [level @ 0..=100, mute @ 0..=1] => Ok(json!({"volume":level,"mute":*mute==1})),
        _ => Err(invalid()),
    }
}

fn changed(mut base: Record, args: &Value) -> Result<Record> {
    if let Some(level) = args.get("volume") {
        base[0] = level.as_u64().filter(|v| *v <= 100).ok_or_else(invalid)? as u8;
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
    fn read(&self) -> Result<Record>;
    fn preview(&mut self, value: Record) -> Result<()>;
    fn release(&mut self);
    fn commit(&mut self, value: Record) -> Result<()>;
    fn tone(&self) -> Result<()>;
}

struct Live(Option<File>);

impl Master for Live {
    fn read(&self) -> Result<Record> {
        let mut bytes = [0; 2];
        File::open("/dev/mixer")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(device)?;
        state(&bytes)?;
        Ok(bytes)
    }
    fn preview(&mut self, [level, mute]: Record) -> Result<()> {
        // audiod holds the original gain for the lifetime of this file.
        if self.0.is_none() {
            self.0 = Some(
                OpenOptions::new()
                    .write(true)
                    .open("/dev/mixer")
                    .map_err(device)?,
            );
        }
        self.0
            .as_mut()
            .unwrap()
            .write_all(&[b'P', level, mute])
            .map_err(device)
    }
    fn release(&mut self) {
        self.0 = None;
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
    fn tone(&self) -> Result<()> {
        let output = Command::new("/usr/bin/play")
            .arg("/usr/share/sounds/raven-soundcheck-verification.wav")
            .output()
            .map_err(|e| ProtocolError::new(ErrorCode::Operation, format!("play: {e}")))?;
        if !output.status.success() {
            return Err(ProtocolError::new(
                ErrorCode::Operation,
                format!(
                    "play: {} {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ),
            ));
        }
        Ok(())
    }
}

struct Sound<M> {
    master: M,
    path: PathBuf,
    preview: Option<(String, Record, Record)>,
}

impl<M: Master> Sound<M> {
    fn saved(&self) -> Result<Option<Record>> {
        match fs::read(&self.path) {
            Ok(data) => Ok(Some(record(&state(&data)?)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(storage(e)),
        }
    }
    fn save(&self, value: Record) -> Result<()> {
        let temp = self
            .path
            .with_extension(format!("master.{}", std::process::id()));
        let mut f = File::create_new(&temp).map_err(storage)?;
        let result = f
            .write_all(&value)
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
                "Set master volume and mute",
                json!({"type":"object","properties":{
                "volume":{"type":"integer","minimum":0,"maximum":100},"mute":{"type":"boolean"}
            },"minProperties":1,"additionalProperties":false}),
            ),
            (
                TEST,
                "Play the stereo verification recording",
                json!({"type":"object","properties":{},"additionalProperties":false}),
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
        let original = self
            .preview
            .as_ref()
            .filter(|(_, _, last)| *last == live)
            .map_or(live, |(_, start, _)| *start);
        Ok(ProbeResult {
            class: "sound".into(),
            revision: format!("{saved:?}:{original:?}"),
            state_model: categories(),
            observed: state(&live)?,
            running: state(&live)?,
            persistent: state(&saved.unwrap_or(original))?,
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
        let mut controls = Vec::new();
        for (id, label, kind) in [
            ("volume", "Master volume", ViewNodeKind::Numeric),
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
                    json!({"min":0,"max":100,"step":5,"suffix":"%"}),
                );
            }
            node.required = Some(features);
            controls.push(node);
        }
        let mut test = action_node("test", "Test both channels (10 s)", TEST, Some(json!({})))?;
        test.required = Some(vec![PREVIEW_FEATURE.into()]);
        test.extensions
            .insert(PREVIEW_EXTENSION.into(), json!(true));
        test.extensions
            .insert(INLINE_ACTION_EXTENSION.into(), json!(true));
        controls.push(test);
        controls.push(apply_node("save", "Apply")?);
        let view = View {
            title: Some("Sound".into()),
            nodes: vec![section_node("output", "Analogue output", controls)?],
        };
        validate_view(&view)?;
        Ok(view)
    }

    fn preview(&mut self, session: &str, change: Option<(&str, &Value)>) -> Result<()> {
        if self
            .preview
            .as_ref()
            .is_some_and(|(owner, _, _)| owner != session)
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
                self.master.release();
                self.preview = None;
            }
            Some((TEST, _)) => return self.master.tone(),
            Some((SET, args)) => {
                let (start, current) = match &self.preview {
                    Some((_, start, current)) => (*start, *current),
                    None => {
                        let current = self.master.read()?;
                        (current, current)
                    }
                };
                let next = changed(current, args)?;
                if next == start {
                    self.master.release();
                    self.preview = None;
                } else {
                    self.master.preview(next)?;
                    self.preview = Some((session.into(), start, next));
                }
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
        *draft = state(&changed(record(draft)?, args)?)?;
        Ok(InvokeResult::mutation(""))
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult> {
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
            Some((_, value, _)) => *value,
            None => self.master.read()?,
        };
        Ok(json!({"running":original,"saved":self.saved()?}))
    }

    fn apply(&mut self, draft: &Value, _: &[PlanStep], _: &Value) -> Result<ModuleApplied> {
        let value = record(draft)?;
        self.save(value)?;
        self.master.commit(value)?;
        self.preview = None;
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, snapshot: &Value) -> Result<()> {
        let saved: Option<Record> =
            serde_json::from_value(snapshot.get("saved").ok_or_else(invalid)?.clone())
                .map_err(|_| invalid())?;
        let running: Record =
            serde_json::from_value(snapshot["running"].clone()).map_err(|_| invalid())?;
        state(&running)?;
        if let Some(saved) = saved {
            state(&saved)?;
            self.save(saved)?;
        } else if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(storage(e));
        }
        self.master.commit(running)?;
        self.preview = None;
        Ok(())
    }
}

fn main() -> std::io::Result<()> {
    let mut module = Sound {
        master: Live(None),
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
