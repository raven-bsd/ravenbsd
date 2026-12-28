// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable module server protocol: line-delimited JSON over stdin/stdout.

use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::registry::SetupModule;
use crate::session::{PlanStep, ProbeResult};
use crate::wire::{ErrorCode, HelloResult, ProtocolError, ProtocolRange, negotiate};

use super::manifest::ModuleManifest;

/// One request sent by the control plane to an executable module process.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum ModuleRequest {
    /// Negotiate the module protocol range and verify the module server.
    Hello {
        /// Control-plane protocol range.
        protocol_range: ProtocolRange,
    },
    /// Return the validated class descriptor.
    Descriptor,
    /// Temporary, session-scoped changes independent of the persistent draft.
    Preview {
        /// Owner of the temporary state.
        session: String,
        /// Capability and arguments, or None to discard.
        change: Option<(String, Value)>,
    },
    /// Observe authoritative state and opaque revision.
    Probe,
    /// Render one declarative page view.
    View {
        /// Candidate draft.
        draft: Value,
        /// Page id.
        page: String,
    },
    /// Invoke one typed capability against the candidate draft.
    Invoke {
        /// Candidate draft.
        draft: Value,
        /// Capability id.
        capability: String,
        /// Validated capability arguments.
        arguments: Value,
    },
    /// Validate the candidate draft.
    Validate {
        /// Candidate draft.
        draft: Value,
    },
    /// Produce a plan proposal from the base and candidate draft.
    Plan {
        /// Authoritative base probe.
        base: ProbeResult,
        /// Candidate draft.
        draft: Value,
    },
    /// Capture a prepare snapshot/token before apply.
    Prepare {
        /// Candidate draft.
        draft: Value,
        /// Plan steps owned by this module.
        steps: Vec<PlanStep>,
    },
    /// Apply one prepared module segment.
    Apply {
        /// Candidate draft.
        draft: Value,
        /// Plan steps owned by this module.
        steps: Vec<PlanStep>,
        /// Prepared snapshot/token from [`ModuleRequest::Prepare`].
        prepared: Value,
    },
    /// Compensate one prepared segment.
    Compensate {
        /// Prepared snapshot/token.
        prepared: Value,
    },
    /// Return module health.
    Health,
}

/// One response returned by an executable module process.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModuleResponse {
    /// Whether the request succeeded.
    pub ok: bool,
    /// Serialized result on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Typed error on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ProtocolError>,
}

impl ModuleResponse {
    /// Successful response.
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// Failed response.
    pub fn error(error: ProtocolError) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

/// One module process server bound to a concrete [`SetupModule`] implementation.
pub struct ModuleServer<'a> {
    module: &'a mut dyn SetupModule,
    manifest: &'a ModuleManifest,
    negotiated: Option<crate::wire::ProtocolVersion>,
}

impl<'a> ModuleServer<'a> {
    /// Create a server for `module` and its static `manifest`.
    pub fn new(module: &'a mut dyn SetupModule, manifest: &'a ModuleManifest) -> Self {
        Self {
            module,
            manifest,
            negotiated: None,
        }
    }

    /// Protocol selected by the successful `hello`, if any.
    pub fn negotiated(&self) -> Option<crate::wire::ProtocolVersion> {
        self.negotiated
    }

    /// Handle one decoded request and return a typed response.
    pub fn handle(&mut self, request: ModuleRequest) -> ModuleResponse {
        let result = match request {
            ModuleRequest::Hello { protocol_range } => self.hello(protocol_range),
            ModuleRequest::Descriptor => encode(self.module.descriptor()),
            ModuleRequest::Preview { session, change } => self
                .module
                .preview(
                    &session,
                    change.as_ref().map(|(id, args)| (id.as_str(), args)),
                )
                .map(|()| json!({})),
            ModuleRequest::Probe => encode(self.module.probe()),
            ModuleRequest::View { draft, page } => encode(self.module.view(&draft, &page)),
            ModuleRequest::Invoke {
                mut draft,
                capability,
                arguments,
            } => self
                .module
                .invoke(&mut draft, &capability, &arguments)
                .map(|result| json!({"result": result, "draft": draft})),
            ModuleRequest::Validate { draft } => encode(self.module.validate(&draft)),
            ModuleRequest::Plan { base, draft } => encode(self.module.plan(&base, &draft)),
            ModuleRequest::Prepare { draft, steps } => encode(self.module.prepare(&draft, &steps)),
            ModuleRequest::Apply {
                draft,
                steps,
                prepared,
            } => encode(self.module.apply(&draft, &steps, &prepared)),
            ModuleRequest::Compensate { prepared } => {
                self.module.compensate(&prepared).map(|()| json!({}))
            }
            ModuleRequest::Health => Ok(json!({"healthy": self.module.is_healthy()})),
        };
        match result {
            Ok(value) => ModuleResponse::ok(value),
            Err(error) => ModuleResponse::error(error),
        }
    }

    fn hello(&mut self, protocol_range: ProtocolRange) -> Result<Value, ProtocolError> {
        let selected = negotiate(&self.manifest.protocol, &protocol_range)?;
        self.negotiated = Some(selected);
        to_value(
            HelloResult {
                protocol: selected,
                features: self.module.supports_preview().then(|| {
                    let mut features = crate::wire::FeatureSet::new();
                    features.insert(crate::sdk::view::PREVIEW_FEATURE);
                    features
                }),
                server: self.manifest.id.clone(),
            },
            "hello result",
        )
    }
}

fn encode<T: Serialize>(result: Result<T, ProtocolError>) -> Result<Value, ProtocolError> {
    let value = result?;
    to_value(value, "module result")
}

fn to_value<T: Serialize>(value: T, label: &str) -> Result<Value, ProtocolError> {
    serde_json::to_value(value).map_err(|error| {
        ProtocolError::new(
            ErrorCode::Operation,
            format!("failed to serialize {label}: {error}"),
        )
    })
}

/// Run one module process server over arbitrary line-oriented streams.
///
/// The caller normally passes stdin/stdout; tests pass an in-memory reader/writer. The loop
/// stops cleanly on EOF and writes exactly one response line per request line.
pub fn serve_stream<R: BufRead, W: Write>(
    module: &mut dyn SetupModule,
    manifest: &ModuleManifest,
    mut input: R,
    mut output: W,
) -> io::Result<()> {
    let mut server = ModuleServer::new(module, manifest);
    let mut line = String::new();
    loop {
        line.clear();
        let read = input.read_line(&mut line)?;
        if read == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<ModuleRequest>(trimmed) {
            Ok(request) => server.handle(request),
            Err(error) => ModuleResponse::error(ProtocolError::new(
                ErrorCode::Usage,
                format!("invalid module request: {error}"),
            )),
        };
        let encoded = serde_json::to_string(&response).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("cannot encode module response: {error}"),
            )
        })?;
        output.write_all(encoded.as_bytes())?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

/// Run the executable module server on the process stdin/stdout.
pub fn serve(module: &mut dyn SetupModule, manifest: &ModuleManifest) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stream(module, manifest, stdin.lock(), stdout.lock())
}

#[cfg(test)]
#[path = "server_ut.rs"]
mod tests;
