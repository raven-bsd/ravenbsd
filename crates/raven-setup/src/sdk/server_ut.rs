// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::io::Cursor;

use serde_json::{Value, json};

use super::{ModuleRequest, ModuleResponse, ModuleServer, serve_stream};
use crate::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, ConfigurationDescriptor, ModuleKind,
    Navigation, PageDescriptor,
};
use crate::registry::{ModuleApplied, ModulePlan, SetupModule};
use crate::sdk::ModuleManifest;
use crate::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult,
};
use crate::transaction::TransactionSemantics;
use crate::wire::{ErrorCode, ProtocolError, ProtocolRange};

fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-test".to_owned(),
        kind: ModuleKind::Class,
        title: "Test".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("test".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "system".to_owned(),
        category_title: Some("System".to_owned()),
        navigation_order: 10,
        mode: Some("test".to_owned()),
        protocol: ProtocolRange::CURRENT,
        executable: "module".to_owned(),
        service_identity: "svc-test".to_owned(),
        service_args: Vec::new(),
        privileges: Vec::new(),
        capabilities: vec!["test.set".to_owned()],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: None,
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

struct TestModule {
    value: String,
}

impl SetupModule for TestModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Ok(ClassDescriptor {
            id: "test".to_owned(),
            category: "system".to_owned(),
            navigation: Navigation {
                category_title: "System".to_owned(),
                order: 10,
            },
            title: "Test".to_owned(),
            module: "raven-module-test".to_owned(),
            version: "1.0.0".to_owned(),
            configuration: ConfigurationDescriptor {
                state_model: vec![StateCategory::Observed, StateCategory::Persistent],
                supports_confirmed_commit: false,
            },
            pages: vec![PageDescriptor {
                id: "main".to_owned(),
                title: "Main".to_owned(),
                order: 10,
            }],
            capabilities: vec![CapabilityDescriptor {
                id: "test.set".to_owned(),
                kind: CapabilityKind::Mutation,
                summary: "Set test".to_owned(),
                schema: json!({"type": "object", "properties": {"value": {"type": "string"}}}),
                semantics: Some(TransactionSemantics::Compensating),
                confirmed_commit: None,
            }],
            cli_commands: Vec::new(),
        })
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let state = json!({"value": self.value});
        Ok(ProbeResult {
            class: "test".to_owned(),
            revision: format!("rev-{}", self.value),
            state_model: vec![StateCategory::Observed, StateCategory::Persistent],
            observed: state.clone(),
            running: state.clone(),
            persistent: state,
            differences: Vec::new(),
            updated_at: "1970-01-01T00:00:00Z".to_owned(),
        })
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        if capability != "test.set" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                "unknown capability",
            ));
        }
        let value = arguments
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "value required"))?;
        draft["value"] = json!(value);
        self.value = value.to_owned();
        Ok(InvokeResult::mutation("draft-2"))
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let valid = draft.get("value").and_then(Value::as_str).is_some();
        Ok(ValidationResult {
            valid,
            errors: if valid {
                Vec::new()
            } else {
                vec![ValidationIssue {
                    path: Some("value".to_owned()),
                    code: Some("required".to_owned()),
                    message: "value required".to_owned(),
                }]
            },
            warnings: Vec::new(),
            draft_revision: "draft-2".to_owned(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let before = base.persistent.get("value").cloned();
        let after = draft.get("value").cloned();
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "value".to_owned(),
                action: "set".to_owned(),
                field: Some("value".to_owned()),
                before: before.clone(),
                after: after.clone(),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: "test:1".to_owned(),
                owner: "raven-module-test".to_owned(),
                target: "value".to_owned(),
                action: "set".to_owned(),
                field: Some("value".to_owned()),
                before,
                after,
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["value".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["value".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(json!({"value": self.value}))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        self.value = draft["value"].as_str().unwrap_or_default().to_owned();
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.value = prepared["value"].as_str().unwrap_or_default().to_owned();
        Ok(())
    }
}

#[test]
fn compensate_success_roundtrips_over_a_process_response() {
    let manifest = manifest();
    let mut module = TestModule {
        value: "new".to_owned(),
    };
    let mut server = ModuleServer::new(&mut module, &manifest);
    let response = server.handle(ModuleRequest::Compensate {
        prepared: json!({"value": "old"}),
    });
    assert!(response.ok, "{response:?}");
    let encoded = serde_json::to_string(&response).expect("response json");
    let decoded: ModuleResponse = serde_json::from_str(&encoded).expect("response decode");
    assert!(
        decoded.result.is_some(),
        "unit responses must carry an object so process clients do not treat them as empty"
    );
    assert_eq!(module.value, "old");
}

#[test]
fn server_handles_handshake_descriptor_probe_and_draft_invoke() {
    let manifest = manifest();
    let mut module = TestModule {
        value: "old".to_owned(),
    };
    let mut server = ModuleServer::new(&mut module, &manifest);
    let hello = server.handle(ModuleRequest::Hello {
        protocol_range: ProtocolRange::CURRENT,
    });
    assert!(hello.ok);
    assert_eq!(server.negotiated(), Some(ProtocolRange::CURRENT.min));

    let descriptor = server.handle(ModuleRequest::Descriptor);
    assert!(descriptor.ok);
    assert_eq!(descriptor.result.expect("descriptor")["id"], "test");

    let invoke = server.handle(ModuleRequest::Invoke {
        draft: json!({"value": "old"}),
        capability: "test.set".to_owned(),
        arguments: json!({"value": "new"}),
    });
    assert!(invoke.ok);
    let result = invoke.result.expect("invoke result");
    assert_eq!(result["draft"]["value"], "new");
    assert_eq!(result["result"]["draft_revision"], "draft-2");
}

#[test]
fn server_protocol_reports_typed_errors_and_line_stream_roundtrips() {
    let manifest = manifest();
    let mut module = TestModule {
        value: "old".to_owned(),
    };
    let mut server = ModuleServer::new(&mut module, &manifest);
    let response = server.handle(ModuleRequest::Invoke {
        draft: json!({}),
        capability: "missing".to_owned(),
        arguments: json!({}),
    });
    assert!(!response.ok);
    assert_eq!(response.error.expect("error").code, ErrorCode::Unavailable);

    let hello = serde_json::to_string(&ModuleRequest::Hello {
        protocol_range: ProtocolRange::CURRENT,
    })
    .expect("hello");
    let probe = serde_json::to_string(&ModuleRequest::Probe).expect("probe");
    let input = format!("{hello}\n\n{probe}\n");
    let mut output = Vec::new();
    let mut module = TestModule {
        value: "old".to_owned(),
    };
    serve_stream(
        &mut module,
        &manifest,
        Cursor::new(input.as_bytes()),
        &mut output,
    )
    .expect("serve");
    let text = String::from_utf8(output).expect("utf8");
    let responses: Vec<ModuleResponse> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("response"))
        .collect();
    assert_eq!(responses.len(), 2);
    assert!(responses.iter().all(|response| response.ok));
    assert_eq!(
        responses[1].result.as_ref().expect("probe")["revision"],
        "rev-old"
    );
}
