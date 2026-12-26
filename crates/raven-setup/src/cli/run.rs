// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Dynamic CLI parsing, JSON/human rendering and exit-status mapping.

use serde_json::{Map, Value, json};

use crate::auth::Caller;
use crate::catalog::{
    CapabilityDescriptor, CapabilityKind, Catalog, ClassDescriptor, CliCommandDescriptor,
    ModuleKind,
};
use crate::control::ControlPlane;
use crate::session::InvokeResult;
use crate::transaction::{TransactionState, TransactionSummary};
use crate::wire::{ErrorCode, Message, ProtocolError, ResponseEnvelope};

/// CLI result with captured output and documented process exit status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOutput {
    /// Standard output text.
    pub stdout: String,
    /// Standard error text.
    pub stderr: String,
    /// Exit status (`0..=5`).
    pub exit: u8,
}

impl CliOutput {
    fn success(text: impl Into<String>) -> Self {
        Self {
            stdout: text.into(),
            stderr: String::new(),
            exit: 0,
        }
    }

    fn failure(error: &ProtocolError, json_mode: bool, human: String) -> Self {
        let exit = error.code.exit_status();
        if json_mode {
            let envelope = ResponseEnvelope::failure("cli", error.clone());
            let text = Message::Response(envelope)
                .to_json()
                .unwrap_or_else(|_| "{}".to_owned());
            Self {
                stdout: format!("{text}\n"),
                stderr: String::new(),
                exit,
            }
        } else {
            Self {
                stdout: String::new(),
                stderr: format!("{human}\n"),
                exit,
            }
        }
    }
}

struct Flags {
    json: bool,
    yes: bool,
    dry_run: bool,
    rest: Vec<String>,
}

fn parse_flags(args: &[String]) -> Flags {
    let mut json = false;
    let mut yes = false;
    let mut dry_run = false;
    let mut rest = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--yes" | "-y" => yes = true,
            "--dry-run" => dry_run = true,
            "--wait" => {}
            "--color" => {
                index += 2;
                continue;
            }
            other if other.starts_with("--color=") => {}
            other => rest.push(other.to_owned()),
        }
        index += 1;
    }
    Flags {
        json,
        yes,
        dry_run,
        rest,
    }
}

/// Run the generic CLI for `args` (without the program name).
pub fn run(plane: &mut ControlPlane, caller: &Caller, args: &[String]) -> CliOutput {
    let flags = parse_flags(args);
    let positionals = flags.rest.clone();
    let Some(command) = positionals.first().map(String::as_str) else {
        return help_output(plane, flags.json);
    };
    match command {
        "help" | "--help" | "-h" => help_output(plane, flags.json),
        "catalog" => {
            let catalog = plane.catalog();
            render_value(&catalog, flags.json, "catalog", render_catalog)
        }
        "describe" => match positionals.get(1) {
            Some(class) => match plane.describe(caller, class) {
                Ok(descriptor) => {
                    render_value(&descriptor, flags.json, "describe", render_descriptor)
                }
                Err(error) => {
                    CliOutput::failure(&error, flags.json, format!("error: {}", error.message))
                }
            },
            None => usage_error(flags.json, "describe requires a class"),
        },
        "schema" => match positionals.get(1) {
            Some(capability) => match plane.schema(caller, capability) {
                Ok(schema) => render_value(&schema, flags.json, "schema", |schema| {
                    serde_json::to_string_pretty(&schema.schema).unwrap_or_else(|_| "{}".to_owned())
                }),
                Err(error) => {
                    CliOutput::failure(&error, flags.json, format!("error: {}", error.message))
                }
            },
            None => usage_error(flags.json, "schema requires a capability"),
        },
        "activate" => match positionals.get(1) {
            Some(module) => match plane.activate(caller, module) {
                Ok(result) => render_value(&result, flags.json, "activate", |result| {
                    format!("activated {}: {:?}", result.module, result.state)
                }),
                Err(error) => {
                    CliOutput::failure(&error, flags.json, format!("error: {}", error.message))
                }
            },
            None => usage_error(flags.json, "activate requires a module"),
        },
        "deactivate" => match positionals.get(1) {
            Some(module) => match plane.deactivate(caller, module) {
                Ok(result) => render_value(&result, flags.json, "deactivate", |result| {
                    format!("deactivated {}: {:?}", result.module, result.state)
                }),
                Err(error) => {
                    CliOutput::failure(&error, flags.json, format!("error: {}", error.message))
                }
            },
            None => usage_error(flags.json, "deactivate requires a module"),
        },
        "health" => {
            let health = plane.health();
            render_value(&health, flags.json, "health", |health| {
                health
                    .modules
                    .iter()
                    .map(|module| {
                        format!(
                            "{} {}{}",
                            module.module.as_deref().unwrap_or("control-plane"),
                            module.state,
                            module
                                .reason
                                .as_deref()
                                .map(|reason| format!(" ({reason})"))
                                .unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        "completion" => completion_output(plane, flags.json),
        "transaction" => run_transaction(plane, caller, &positionals, flags.json),
        "operation" => run_operation(plane, caller, &positionals, flags.json),
        _ => run_class_command(plane, caller, &positionals, &flags),
    }
}

fn run_class_command(
    plane: &mut ControlPlane,
    caller: &Caller,
    positionals: &[String],
    flags: &Flags,
) -> CliOutput {
    let class_token = &positionals[0];
    let class = match resolve_class(plane, class_token) {
        Some(class) => class,
        None => return usage_error(flags.json, &format!("unknown mode/class `{class_token}`")),
    };
    let descriptor = match plane.describe(caller, &class) {
        Ok(descriptor) => descriptor,
        Err(error) => {
            return CliOutput::failure(&error, flags.json, format!("error: {}", error.message));
        }
    };
    let Some(second) = positionals.get(1) else {
        return class_help(&descriptor, class_token, flags.json);
    };
    if matches!(second.as_str(), "help" | "--help" | "-h") {
        return class_help(&descriptor, class_token, flags.json);
    }
    let remaining = &positionals[2..];
    let (capability, arguments) = if let Some(command) = descriptor
        .cli_commands
        .iter()
        .find(|command| command.name == *second)
    {
        let Some(capability) = descriptor
            .capabilities
            .iter()
            .find(|capability| capability.id == command.capability)
        else {
            return usage_error(
                flags.json,
                &format!(
                    "command `{second}` references unavailable capability `{}`",
                    command.capability
                ),
            );
        };
        let arguments = match parse_cli_command_arguments(capability, command, remaining) {
            Ok(arguments) => arguments,
            Err(error) => {
                return CliOutput::failure(
                    &error,
                    flags.json,
                    format!("error: {}", error.message),
                );
            }
        };
        (capability, arguments)
    } else {
        let Some(capability) = descriptor
            .capabilities
            .iter()
            .find(|capability| capability.id == *second)
        else {
            let hint = if descriptor.cli_commands.is_empty() {
                String::new()
            } else {
                format!(
                    " (or verb: {})",
                    descriptor
                        .cli_commands
                        .iter()
                        .map(|command| command.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return usage_error(
                flags.json,
                &format!("unknown capability or command `{second}` for class `{class}`{hint}"),
            );
        };
        let arguments = match parse_capability_arguments(capability, remaining) {
            Ok(arguments) => arguments,
            Err(error) => {
                return CliOutput::failure(
                    &error,
                    flags.json,
                    format!("error: {}", error.message),
                );
            }
        };
        (capability, arguments)
    };

    let session = match plane.open_session(caller, &class) {
        Ok(session) => session,
        Err(error) => {
            return CliOutput::failure(&error, flags.json, format!("error: {}", error.message));
        }
    };
    let session_id = session.session.clone();
    let result = if capability.kind == CapabilityKind::Query {
        plane
            .invoke(caller, &session_id, &capability.id, &arguments)
            .map(CommandOutcome::Query)
    } else if flags.dry_run {
        let mutation = plane
            .invoke(caller, &session_id, &capability.id, &arguments)
            .and_then(|_| plane.plan(caller, &session_id));
        mutation.map(CommandOutcome::Plan)
    } else if flags.yes {
        plane
            .invoke(caller, &session_id, &capability.id, &arguments)
            .and_then(|_| plane.plan(caller, &session_id))
            .and_then(|plan| {
                plane
                    .apply(
                        caller,
                        &session_id,
                        &plan.plan_id,
                        &plan.base_revision,
                        &plan.draft_revision,
                        None,
                    )
                    .map(CommandOutcome::Apply)
            })
    } else {
        Err(ProtocolError::new(
            ErrorCode::Pending,
            "apply requires --yes in non-interactive mode",
        ))
    };
    let _ = plane.close_session(caller, &session_id);
    match result {
        Ok(CommandOutcome::Query(result)) => {
            let text = serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".to_owned());
            render_value(&result, flags.json, "invoke", |_| text)
        }
        Ok(CommandOutcome::Plan(plan)) => render_value(&plan, flags.json, "plan", |plan| {
            let mut lines = vec![format!(
                "plan {} semantics={:?}",
                plan.plan_id, plan.semantics
            )];
            for step in &plan.steps {
                lines.push(format!(
                    "  {} {} {} {:?}",
                    step.step_id, step.owner, step.action, step.semantics
                ));
            }
            lines.join("\n")
        }),
        Ok(CommandOutcome::Apply(result)) => {
            let text = format!(
                "transaction {} state={:?}{}",
                result.transaction_id,
                result.state,
                result
                    .deadline
                    .as_deref()
                    .map(|deadline| format!(" deadline={deadline}"))
                    .unwrap_or_default()
            );
            if result.state == TransactionState::AwaitingConfirmation {
                let json_value = serde_json::to_value(&result).unwrap_or(Value::Null);
                if flags.json {
                    let envelope = ResponseEnvelope::success("cli", json_value);
                    let encoded = Message::Response(envelope)
                        .to_json()
                        .unwrap_or_else(|_| "{}".to_owned());
                    return CliOutput {
                        stdout: format!("{encoded}\n"),
                        stderr: String::new(),
                        exit: 4,
                    };
                }
                return CliOutput {
                    stdout: format!("{text}\n"),
                    stderr: String::new(),
                    exit: 4,
                };
            }
            render_value(&result, flags.json, "apply", |_| text)
        }
        Err(error) => CliOutput::failure(&error, flags.json, format!("error: {}", error.message)),
    }
}

enum CommandOutcome {
    Query(InvokeResult),
    Plan(crate::session::PlanResult),
    Apply(crate::session::ApplyResult),
}

fn run_transaction(
    plane: &mut ControlPlane,
    caller: &Caller,
    positionals: &[String],
    json_mode: bool,
) -> CliOutput {
    let Some(sub) = positionals.get(1).map(String::as_str) else {
        return usage_error(json_mode, "transaction requires status|confirm|rollback");
    };
    let Some(id) = positionals.get(2) else {
        return usage_error(json_mode, "transaction command requires an id");
    };
    match sub {
        "status" => match plane.transaction_get(caller, id) {
            Ok(summary) => render_value(&summary, json_mode, "transaction_get", render_transaction),
            Err(error) => {
                CliOutput::failure(&error, json_mode, format!("error: {}", error.message))
            }
        },
        "confirm" => match plane.confirm(caller, id) {
            Ok(summary) => render_value(&summary, json_mode, "confirm", render_transaction),
            Err(error) => {
                CliOutput::failure(&error, json_mode, format!("error: {}", error.message))
            }
        },
        "rollback" => {
            let token = if let Some(token) = positionals.get(3) {
                token.clone()
            } else {
                match plane.transaction_get(caller, id) {
                    Ok(summary) => summary
                        .rollback
                        .and_then(|rollback| rollback.token)
                        .unwrap_or_default(),
                    Err(error) => {
                        return CliOutput::failure(
                            &error,
                            json_mode,
                            format!("error: {}", error.message),
                        );
                    }
                }
            };
            match plane.rollback(caller, id, &token) {
                Ok(result) => render_value(&result, json_mode, "rollback", |result| {
                    format!("rollback {} state={:?}", result.id, result.state)
                }),
                Err(error) => {
                    CliOutput::failure(&error, json_mode, format!("error: {}", error.message))
                }
            }
        }
        _ => usage_error(json_mode, &format!("unknown transaction command `{sub}`")),
    }
}

fn run_operation(
    plane: &mut ControlPlane,
    caller: &Caller,
    positionals: &[String],
    json_mode: bool,
) -> CliOutput {
    let Some(sub) = positionals.get(1).map(String::as_str) else {
        return usage_error(json_mode, "operation requires status|wait|cancel");
    };
    let Some(id) = positionals.get(2) else {
        return usage_error(json_mode, "operation command requires an id");
    };
    match sub {
        "status" => match plane.get_operation(caller, id) {
            Ok(status) => render_value(&status, json_mode, "operation_get", render_operation),
            Err(error) => {
                CliOutput::failure(&error, json_mode, format!("error: {}", error.message))
            }
        },
        "wait" => match plane.get_operation(caller, id) {
            Ok(status) => {
                let text = render_operation(&status);
                if matches!(
                    status.state,
                    crate::operation::OperationState::Succeeded
                        | crate::operation::OperationState::Failed
                        | crate::operation::OperationState::Cancelled
                        | crate::operation::OperationState::RolledBack
                ) {
                    render_value(&status, json_mode, "operation_get", |_| text)
                } else {
                    let mut output = render_value(&status, json_mode, "operation_get", |_| text);
                    output.exit = 4;
                    output
                }
            }
            Err(error) => {
                CliOutput::failure(&error, json_mode, format!("error: {}", error.message))
            }
        },
        "cancel" => match plane.cancel_operation(caller, id) {
            Ok(result) => render_value(&result, json_mode, "operation_cancel", |result| {
                format!("operation {} state={:?}", result.operation_id, result.state)
            }),
            Err(error) => {
                CliOutput::failure(&error, json_mode, format!("error: {}", error.message))
            }
        },
        _ => usage_error(json_mode, &format!("unknown operation command `{sub}`")),
    }
}

fn resolve_class(plane: &ControlPlane, token: &str) -> Option<String> {
    let catalog = plane.catalog();
    for module in &catalog.modules {
        if module.class == token || module.id == token || module.title.eq_ignore_ascii_case(token) {
            return Some(module.class.clone());
        }
    }
    for module in plane.registry().catalog().modules {
        if let Some(manifest) = plane.registry().manifest(&module.id)
            && manifest.mode.as_deref() == Some(token)
        {
            return Some(module.class);
        }
    }
    None
}

fn parse_cli_command_arguments(
    capability: &CapabilityDescriptor,
    command: &CliCommandDescriptor,
    tokens: &[String],
) -> Result<Value, ProtocolError> {
    let split = tokens
        .iter()
        .position(|token| token.starts_with("--"))
        .unwrap_or(tokens.len());
    let positional_tokens = &tokens[..split];
    if positional_tokens.len() > command.positional.len() {
        return Err(ProtocolError::new(
            ErrorCode::Usage,
            format!(
                "`{}` takes at most {} positional argument(s), got {}",
                command.name,
                command.positional.len(),
                positional_tokens.len()
            ),
        ));
    }
    let mut object = Map::new();
    for (key, value) in &command.defaults {
        object.insert(key.clone(), value.clone());
    }
    if split < tokens.len() {
        let flagged = parse_capability_arguments(capability, &tokens[split..])?;
        if let Some(flagged) = flagged.as_object() {
            for (key, value) in flagged {
                object.insert(key.clone(), value.clone());
            }
        }
    }
    for (field, value) in command.positional.iter().zip(positional_tokens) {
        object.insert(field.clone(), Value::String(value.clone()));
    }
    Ok(Value::Object(object))
}

fn parse_capability_arguments(
    capability: &CapabilityDescriptor,
    tokens: &[String],
) -> Result<Value, ProtocolError> {
    if tokens.len() == 1 && tokens[0].starts_with('{') {
        return serde_json::from_str(&tokens[0]).map_err(|error| {
            ProtocolError::new(ErrorCode::Usage, format!("invalid JSON arguments: {error}"))
        });
    }
    let mut object = Map::new();
    let properties = capability
        .schema
        .get("properties")
        .and_then(Value::as_object);
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        let Some(rest) = token.strip_prefix("--") else {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                format!("unexpected positional argument `{token}`"),
            ));
        };
        let (key, value_token) = if let Some((key, value)) = rest.split_once('=') {
            (key.to_owned(), Some(value.to_owned()))
        } else {
            let value = if index + 1 < tokens.len() && !tokens[index + 1].starts_with("--") {
                index += 1;
                Some(tokens[index].clone())
            } else {
                None
            };
            (rest.to_owned(), value)
        };
        let schema = properties.and_then(|properties| properties.get(&key));
        let value = match schema
            .and_then(|schema| schema.get("type"))
            .and_then(Value::as_str)
        {
            Some("boolean") => Value::Bool(match value_token.as_deref() {
                Some("true") | None => true,
                Some("false") => false,
                Some(other) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Usage,
                        format!("argument `--{key}` expects boolean, got `{other}`"),
                    ));
                }
            }),
            Some("integer") => {
                let value = value_token.ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Usage, format!("--{key} requires a value"))
                })?;
                Value::Number(
                    value
                        .parse::<i64>()
                        .map_err(|_| {
                            ProtocolError::new(
                                ErrorCode::Usage,
                                format!("argument `--{key}` expects integer"),
                            )
                        })?
                        .into(),
                )
            }
            Some("number") => {
                let value = value_token.ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Usage, format!("--{key} requires a value"))
                })?;
                let value: f64 = value.parse().map_err(|_| {
                    ProtocolError::new(
                        ErrorCode::Usage,
                        format!("argument `--{key}` expects number"),
                    )
                })?;
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Usage, format!("invalid number for --{key}"))
                    })?
            }
            Some("object") | Some("array") => {
                let value = value_token.ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Usage, format!("--{key} requires a JSON value"))
                })?;
                serde_json::from_str(&value).map_err(|error| {
                    ProtocolError::new(
                        ErrorCode::Usage,
                        format!("argument `--{key}` expects JSON: {error}"),
                    )
                })?
            }
            _ => Value::String(value_token.unwrap_or_default()),
        };
        object.insert(key, value);
        index += 1;
    }
    Ok(Value::Object(object))
}

fn class_help(descriptor: &ClassDescriptor, token: &str, json_mode: bool) -> CliOutput {
    let cli_commands: Vec<(String, &CliCommandDescriptor, &CapabilityDescriptor)> = descriptor
        .cli_commands
        .iter()
        .filter_map(|command| {
            descriptor
                .capabilities
                .iter()
                .find(|capability| capability.id == command.capability)
                .map(|capability| (format!("{token} {}", command.name), command, capability))
        })
        .collect();
    let commands: Vec<Value> = if cli_commands.is_empty() {
        descriptor
            .capabilities
            .iter()
            .map(|capability| {
                json!({
                    "command": format!("{} {}", descriptor.id, capability.id),
                    "summary": capability.summary,
                    "kind": capability.kind,
                })
            })
            .collect()
    } else {
        cli_commands
            .iter()
            .map(|(command, metadata, capability)| {
                json!({
                    "command": command,
                    "summary": metadata
                        .summary
                        .as_deref()
                        .unwrap_or(capability.summary.as_str()),
                    "kind": capability.kind,
                    "capability": capability.id,
                })
            })
            .collect()
    };
    if json_mode {
        let envelope = ResponseEnvelope::success("cli", json!({"commands": commands}));
        let text = Message::Response(envelope)
            .to_json()
            .unwrap_or_else(|_| "{}".to_owned());
        return CliOutput::success(format!("{text}\n"));
    }
    let mut lines = vec![format!("{} — {}", descriptor.title, descriptor.id)];
    if cli_commands.is_empty() {
        for capability in &descriptor.capabilities {
            lines.push(format!(
                "  {} {} — {}",
                descriptor.id, capability.id, capability.summary
            ));
        }
    } else {
        for (command, metadata, capability) in &cli_commands {
            let positional = if metadata.positional.is_empty() {
                String::new()
            } else {
                format!(" {}", metadata.positional.join(" "))
            };
            lines.push(format!(
                "  {command}{positional} — {}",
                metadata
                    .summary
                    .as_deref()
                    .unwrap_or(capability.summary.as_str())
            ));
        }
    }
    CliOutput::success(format!("{}\n", lines.join("\n")))
}

fn help_output(plane: &ControlPlane, json_mode: bool) -> CliOutput {
    let catalog = plane.catalog();
    let domain = |module: &crate::catalog::ModuleSummary| {
        plane
            .registry()
            .manifest(&module.id)
            .and_then(|manifest| manifest.mode.as_deref())
            .unwrap_or(module.class.as_str())
            .to_owned()
    };
    let mut commands = Vec::new();
    for module in &catalog.modules {
        commands.push(json!({
            "command": domain(module),
            "title": module.title,
            "kind": module.kind,
            "state": module.state,
        }));
    }
    for extension in &catalog.extensions {
        commands.push(json!({
            "command": extension.id,
            "kind": ModuleKind::Extension,
            "state": extension.state,
        }));
    }
    if json_mode {
        let envelope = ResponseEnvelope::success("cli", json!({"commands": commands}));
        let text = Message::Response(envelope)
            .to_json()
            .unwrap_or_else(|_| "{}".to_owned());
        return CliOutput::success(format!("{text}\n"));
    }
    let mut lines = vec!["raven — dynamic Raven Setup CLI".to_owned()];
    lines.push("  catalog | describe <class> | schema <capability> | help | completion".to_owned());
    lines.push("  transaction status|confirm|rollback <id>".to_owned());
    lines.push("  operation status|wait|cancel <id>".to_owned());
    for module in &catalog.modules {
        lines.push(format!("  {} — {}", domain(module), module.title));
    }
    CliOutput::success(format!("{}\n", lines.join("\n")))
}

fn completion_output(plane: &ControlPlane, json_mode: bool) -> CliOutput {
    let catalog = plane.catalog();
    let mut words = vec![
        "catalog".to_owned(),
        "describe".to_owned(),
        "schema".to_owned(),
        "activate".to_owned(),
        "deactivate".to_owned(),
        "help".to_owned(),
        "completion".to_owned(),
        "transaction".to_owned(),
        "operation".to_owned(),
    ];
    for module in &catalog.modules {
        words.push(module.class.clone());
        let domain = plane
            .registry()
            .manifest(&module.id)
            .and_then(|manifest| manifest.mode.clone())
            .unwrap_or_else(|| module.class.clone());
        if domain != module.class {
            words.push(domain.clone());
        }
        if let Ok(descriptor) = plane.registry().active_descriptor_for_class(&module.class) {
            for command in &descriptor.cli_commands {
                words.push(format!("{domain} {}", command.name));
            }
        }
    }
    for (_, capability) in plane.registry().active_capabilities() {
        words.push(capability.id);
    }
    words.sort();
    words.dedup();
    if json_mode {
        let envelope = ResponseEnvelope::success("cli", json!({"completions": words}));
        let text = Message::Response(envelope)
            .to_json()
            .unwrap_or_else(|_| "{}".to_owned());
        return CliOutput::success(format!("{text}\n"));
    }
    CliOutput::success(format!("{}\n", words.join("\n")))
}

fn render_catalog(catalog: &Catalog) -> String {
    let mut lines = Vec::new();
    for module in &catalog.modules {
        lines.push(format!(
            "{} ({}) state={:?} compatible={}",
            module.class, module.title, module.state, module.compatible
        ));
    }
    for extension in &catalog.extensions {
        lines.push(format!(
            "{} (extension) state={:?}",
            extension.id, extension.state
        ));
    }
    lines.join("\n")
}

fn render_value<T: serde::Serialize>(
    value: &T,
    json_mode: bool,
    _method: &str,
    human: impl FnOnce(&T) -> String,
) -> CliOutput {
    if json_mode {
        let value = serde_json::to_value(value).unwrap_or(Value::Null);
        let envelope = ResponseEnvelope::success("cli", value);
        let text = Message::Response(envelope)
            .to_json()
            .unwrap_or_else(|_| "{}".to_owned());
        CliOutput::success(format!("{text}\n"))
    } else {
        CliOutput::success(format!("{}\n", human(value)))
    }
}

fn render_descriptor(descriptor: &ClassDescriptor) -> String {
    let mut lines = vec![format!("{} ({})", descriptor.title, descriptor.id)];
    for page in &descriptor.pages {
        lines.push(format!("  page {} — {}", page.id, page.title));
    }
    for capability in &descriptor.capabilities {
        lines.push(format!(
            "  capability {} {:?} — {}",
            capability.id, capability.kind, capability.summary
        ));
    }
    lines.join("\n")
}

fn render_transaction(summary: &TransactionSummary) -> String {
    let mut lines = vec![format!(
        "transaction {} state={:?} semantics={:?}",
        summary.transaction_id, summary.state, summary.semantics
    )];
    if let Some(deadline) = &summary.confirmation_deadline {
        lines.push(format!("  confirmation_deadline={deadline}"));
    }
    if let Some(rollback) = &summary.rollback {
        lines.push(format!(
            "  rollback available={} token={}",
            rollback.available,
            rollback.token.as_deref().unwrap_or("-")
        ));
    }
    lines.join("\n")
}

fn render_operation(status: &crate::operation::OperationStatus) -> String {
    format!(
        "operation {} state={:?} {}/{} {}",
        status.id, status.state, status.progress.done, status.progress.total, status.progress.unit
    )
}

fn usage_error(json_mode: bool, message: &str) -> CliOutput {
    let error = ProtocolError::new(ErrorCode::Usage, message);
    CliOutput::failure(&error, json_mode, format!("usage error: {message}"))
}

#[cfg(test)]
#[path = "run_ut.rs"]
mod tests;
