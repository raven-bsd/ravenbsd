// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Control-plane client for userland executable module processes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::sdk::ModuleManifest;
use crate::sdk::server::{ModuleRequest, ModuleResponse};
use crate::session::{InvokeResult, PlanStep, ProbeResult, ValidationResult, View};
use crate::wire::{ErrorCode, HelloResult, ProtocolError, ProtocolRange};

use super::module::{ModuleApplied, ModuleFactory, ModulePlan, SetupModule};

/// Factory that starts an installed module executable from its module directory.
pub struct ProcessModuleFactory {
    directory: PathBuf,
    control_range: ProtocolRange,
    env: BTreeMap<String, String>,
}

impl ProcessModuleFactory {
    /// Create a factory rooted at `directory` (the directory containing `module.toml`).
    pub fn new(directory: impl Into<PathBuf>, control_range: ProtocolRange) -> Self {
        Self {
            directory: directory.into(),
            control_range,
            env: BTreeMap::new(),
        }
    }

    /// Create a factory that passes additional environment variables to the module process.
    pub fn with_env(
        directory: impl Into<PathBuf>,
        control_range: ProtocolRange,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            directory: directory.into(),
            control_range,
            env,
        }
    }
}

impl ModuleFactory for ProcessModuleFactory {
    fn create(&self, manifest: &ModuleManifest) -> Result<Box<dyn SetupModule>, ProtocolError> {
        let executable = self.directory.join(&manifest.executable);
        let backend = ProcessModuleBackend::spawn_with_env(
            &executable,
            manifest,
            self.control_range,
            &self.env,
        )?;
        Ok(Box::new(backend))
    }
}

struct ProcessIo {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for ProcessIo {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A [`SetupModule`] backed by a spawned userland executable using line-delimited JSON.
pub struct ProcessModuleBackend {
    io: RefCell<ProcessIo>,
    manifest: ModuleManifest,
    supports_preview: bool,
}

impl ProcessModuleBackend {
    /// Spawn `executable` for `manifest` and perform the protocol `hello` handshake.
    pub fn spawn(
        executable: &Path,
        manifest: &ModuleManifest,
        control_range: ProtocolRange,
    ) -> Result<Self, ProtocolError> {
        Self::spawn_with_env(executable, manifest, control_range, &BTreeMap::new())
    }

    /// Spawn with additional environment variables and manifest `service_args`.
    pub fn spawn_with_env(
        executable: &Path,
        manifest: &ModuleManifest,
        control_range: ProtocolRange,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, ProtocolError> {
        let mut child = Command::new(executable);
        child
            .args(&manifest.service_args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = child.spawn().map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!(
                    "cannot start module `{}` executable `{}`: {error}",
                    manifest.id,
                    executable.display()
                ),
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| protocol_error("module process stdin is unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| protocol_error("module process stdout is unavailable"))?;
        let mut backend = Self {
            supports_preview: false,
            io: RefCell::new(ProcessIo {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            }),
            manifest: manifest.clone(),
        };
        let hello: HelloResult = backend.request_as(ModuleRequest::Hello {
            protocol_range: control_range,
        })?;
        let expected = crate::wire::negotiate(&control_range, &manifest.protocol)?;
        if hello.protocol != expected {
            return Err(ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "module `{}` selected protocol {}.{}, expected {}.{}",
                    manifest.id,
                    hello.protocol.major,
                    hello.protocol.minor,
                    expected.major,
                    expected.minor
                ),
            ));
        }
        backend.supports_preview = hello
            .features
            .is_some_and(|features| features.contains(crate::sdk::view::PREVIEW_FEATURE));
        Ok(backend)
    }

    fn request(&self, request: ModuleRequest) -> Result<Value, ProtocolError> {
        let mut io = self.io.borrow_mut();
        let encoded = serde_json::to_string(&request)
            .map_err(|error| protocol_error(format!("cannot encode module request: {error}")))?;
        io.stdin
            .write_all(encoded.as_bytes())
            .and_then(|()| io.stdin.write_all(b"\n"))
            .and_then(|()| io.stdin.flush())
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("module `{}` request failed: {error}", self.manifest.id),
                )
            })?;
        let mut line = String::new();
        let read = io.stdout.read_line(&mut line).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("module `{}` response failed: {error}", self.manifest.id),
            )
        })?;
        if read == 0 {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("module `{}` exited before responding", self.manifest.id),
            ));
        }
        let response: ModuleResponse = serde_json::from_str(line.trim()).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "module `{}` returned invalid response: {error}",
                    self.manifest.id
                ),
            )
        })?;
        if response.ok {
            response.result.ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Proto,
                    format!("module `{}` returned an empty response", self.manifest.id),
                )
            })
        } else {
            Err(response.error.unwrap_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Operation,
                    format!("module `{}` reported an unknown error", self.manifest.id),
                )
            }))
        }
    }

    fn request_as<T: DeserializeOwned>(&self, request: ModuleRequest) -> Result<T, ProtocolError> {
        let value = self.request(request)?;
        serde_json::from_value(value).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "module `{}` returned an invalid result: {error}",
                    self.manifest.id
                ),
            )
        })
    }
}

impl SetupModule for ProcessModuleBackend {
    fn supports_preview(&self) -> bool {
        self.supports_preview
    }

    fn preview(
        &mut self,
        session: &str,
        change: Option<(&str, &Value)>,
    ) -> Result<(), ProtocolError> {
        if !self.supports_preview {
            return Err(protocol_error("module does not advertise preview support"));
        }
        self.request(ModuleRequest::Preview {
            session: session.to_owned(),
            change: change.map(|(id, args)| (id.to_owned(), args.clone())),
        })
        .map(|_| ())
    }
    fn descriptor(&self) -> Result<crate::catalog::ClassDescriptor, ProtocolError> {
        self.request_as(ModuleRequest::Descriptor)
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        self.request_as(ModuleRequest::Probe)
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        self.request_as(ModuleRequest::View {
            draft: draft.clone(),
            page: page.to_owned(),
        })
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        let mut reply = self.request(ModuleRequest::Invoke {
            draft: draft.clone(),
            capability: capability.to_owned(),
            arguments: arguments.clone(),
        })?;
        let updated = reply
            .as_object_mut()
            .and_then(|object| object.remove("draft"))
            .ok_or_else(|| protocol_error("module invoke response has no draft"))?;
        let result = reply
            .as_object_mut()
            .and_then(|object| object.remove("result"))
            .ok_or_else(|| protocol_error("module invoke response has no result"))?;
        *draft = updated;
        serde_json::from_value(result).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "module `{}` returned an invalid invoke result: {error}",
                    self.manifest.id
                ),
            )
        })
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        self.request_as(ModuleRequest::Validate {
            draft: draft.clone(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        self.request_as(ModuleRequest::Plan {
            base: base.clone(),
            draft: draft.clone(),
        })
    }

    fn prepare(&mut self, draft: &Value, steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        self.request_as(ModuleRequest::Prepare {
            draft: draft.clone(),
            steps: steps.to_vec(),
        })
    }

    fn apply(
        &mut self,
        draft: &Value,
        steps: &[PlanStep],
        prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        self.request_as(ModuleRequest::Apply {
            draft: draft.clone(),
            steps: steps.to_vec(),
            prepared: prepared.clone(),
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        let _ = self.request(ModuleRequest::Compensate {
            prepared: prepared.clone(),
        })?;
        Ok(())
    }

    fn is_healthy(&self) -> bool {
        let mut io = self.io.borrow_mut();
        !matches!(io.child.try_wait(), Ok(Some(_)))
    }
}

fn protocol_error(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Proto, message)
}

#[cfg(test)]
#[path = "process_ut.rs"]
mod tests;
