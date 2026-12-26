// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Class descriptor construction and validation helpers.

use std::collections::{BTreeSet, HashSet};

use crate::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, CliCommandDescriptor,
    ConfigurationDescriptor, ModuleKind, Navigation, PageDescriptor,
};
use crate::session::StateCategory;
use crate::wire::{ErrorCode, ProtocolError};

use super::is_valid_name;
use super::manifest::ModuleManifest;
use super::validation::validate_schema;

/// Validate one capability descriptor's ids, schema shape, semantics and confirmed-commit bounds.
pub fn validate_capability(capability: &CapabilityDescriptor) -> Result<(), ProtocolError> {
    if !is_valid_name(&capability.id) {
        return Err(usage(format!(
            "capability id must be a valid identifier, got `{}`",
            capability.id
        )));
    }
    if capability.summary.trim().is_empty() {
        return Err(usage(format!(
            "capability `{}` summary must not be empty",
            capability.id
        )));
    }
    validate_schema(&capability.schema)?;
    match capability.kind {
        CapabilityKind::Mutation => {
            if capability.semantics.is_none() {
                return Err(usage(format!(
                    "mutation capability `{}` must declare semantics",
                    capability.id
                )));
            }
        }
        CapabilityKind::Query | CapabilityKind::Operation => {
            if capability.semantics.is_some() {
                return Err(usage(format!(
                    "non-mutation capability `{}` must not declare semantics",
                    capability.id
                )));
            }
        }
    }
    if let Some(confirmed) = &capability.confirmed_commit {
        if confirmed.max_seconds < confirmed.min_seconds {
            return Err(usage(format!(
                "capability `{}` confirmed-commit max_seconds is below min_seconds",
                capability.id
            )));
        }
        if confirmed.supported && confirmed.min_seconds == 0 {
            return Err(usage(format!(
                "capability `{}` confirmed-commit min_seconds must be positive",
                capability.id
            )));
        }
    }
    Ok(())
}

/// Validate a complete class descriptor and its pages/capabilities.
pub fn validate_class_descriptor(descriptor: &ClassDescriptor) -> Result<(), ProtocolError> {
    require_name("class descriptor id", &descriptor.id)?;
    require_name("class descriptor category", &descriptor.category)?;
    require_name("class descriptor module", &descriptor.module)?;
    require_text("class descriptor title", &descriptor.title)?;
    require_text("class descriptor version", &descriptor.version)?;
    require_text(
        "class descriptor navigation.category_title",
        &descriptor.navigation.category_title,
    )?;

    let mut states = HashSet::new();
    for state in &descriptor.configuration.state_model {
        if !states.insert(*state) {
            return Err(usage(format!(
                "class descriptor state_model contains duplicate `{state:?}`"
            )));
        }
    }

    let mut pages = BTreeSet::new();
    for page in &descriptor.pages {
        require_name("page id", &page.id)?;
        require_text("page title", &page.title)?;
        if !pages.insert(page.id.as_str()) {
            return Err(conflict(format!(
                "class descriptor contains duplicate page `{}`",
                page.id
            )));
        }
    }

    let mut capabilities = BTreeSet::new();
    for capability in &descriptor.capabilities {
        validate_capability(capability)?;
        if !capabilities.insert(capability.id.as_str()) {
            return Err(conflict(format!(
                "class descriptor contains duplicate capability `{}`",
                capability.id
            )));
        }
    }
    validate_cli_commands(descriptor)
}

fn validate_cli_commands(descriptor: &ClassDescriptor) -> Result<(), ProtocolError> {
    let mut names = BTreeSet::new();
    for command in &descriptor.cli_commands {
        require_name("cli command name", &command.name)?;
        if !names.insert(command.name.as_str()) {
            return Err(conflict(format!(
                "class descriptor contains duplicate cli command `{}`",
                command.name
            )));
        }
        let capability = descriptor
            .capabilities
            .iter()
            .find(|capability| capability.id == command.capability)
            .ok_or_else(|| {
                usage(format!(
                    "cli command `{}` references unknown capability `{}`",
                    command.name, command.capability
                ))
            })?;
        let properties = capability
            .schema
            .get("properties")
            .and_then(serde_json::Value::as_object);
        let mut positional = BTreeSet::new();
        for field in &command.positional {
            require_name("cli positional field", field)?;
            if !positional.insert(field.as_str()) {
                return Err(conflict(format!(
                    "cli command `{}` repeats positional field `{field}`",
                    command.name
                )));
            }
            validate_cli_property(properties, &command.name, field)?;
        }
        for field in command.defaults.keys() {
            require_name("cli default field", field)?;
            validate_cli_property(properties, &command.name, field)?;
        }
    }
    Ok(())
}

fn validate_cli_property(
    properties: Option<&serde_json::Map<String, serde_json::Value>>,
    command: &str,
    field: &str,
) -> Result<(), ProtocolError> {
    if let Some(properties) = properties
        && !properties.contains_key(field)
    {
        return Err(usage(format!(
            "cli command `{command}` references unknown schema property `{field}`"
        )));
    }
    Ok(())
}

/// Builder for a class descriptor derived from a validated class manifest.
#[derive(Clone, Debug)]
pub struct DescriptorBuilder {
    descriptor: ClassDescriptor,
}

impl DescriptorBuilder {
    /// Start a descriptor from a class module or state-owning extension manifest.
    pub fn new(manifest: &ModuleManifest) -> Result<Self, ProtocolError> {
        manifest.validate()?;
        let class = match manifest.kind {
            ModuleKind::Class => manifest
                .class
                .clone()
                .ok_or_else(|| usage("class module manifest requires `class`"))?,
            ModuleKind::Extension => match manifest.own_class.clone() {
                Some(class) => class,
                None => {
                    return Err(usage(
                        "extension class descriptor requires `own_class` on the manifest",
                    ));
                }
            },
        };
        let navigation = Navigation {
            category_title: manifest
                .category_title
                .clone()
                .unwrap_or_else(|| manifest.category.clone()),
            order: manifest.navigation_order,
        };
        Ok(Self {
            descriptor: ClassDescriptor {
                id: class,
                category: manifest.category.clone(),
                navigation,
                title: manifest.title.clone(),
                module: manifest.id.clone(),
                version: manifest.version.clone(),
                configuration: ConfigurationDescriptor {
                    state_model: Vec::new(),
                    supports_confirmed_commit: false,
                },
                pages: Vec::new(),
                capabilities: Vec::new(),
                cli_commands: Vec::new(),
            },
        })
    }

    /// Set the supported configuration state model.
    pub fn state_model(mut self, state_model: Vec<StateCategory>) -> Result<Self, ProtocolError> {
        let mut seen = HashSet::new();
        for state in &state_model {
            if !seen.insert(*state) {
                return Err(usage(format!("state model contains duplicate `{state:?}`")));
            }
        }
        self.descriptor.configuration.state_model = state_model;
        Ok(self)
    }

    /// Set the class-level confirmed-commit support flag.
    pub fn supports_confirmed_commit(mut self, supported: bool) -> Self {
        self.descriptor.configuration.supports_confirmed_commit = supported;
        self
    }

    /// Add a page to the descriptor.
    pub fn page(
        mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        order: i32,
    ) -> Result<Self, ProtocolError> {
        let id = id.into();
        let title = title.into();
        require_name("page id", &id)?;
        require_text("page title", &title)?;
        if self.descriptor.pages.iter().any(|page| page.id == id) {
            return Err(conflict(format!(
                "class descriptor contains duplicate page `{id}`"
            )));
        }
        self.descriptor
            .pages
            .push(PageDescriptor { id, title, order });
        Ok(self)
    }

    /// Add a typed capability to the descriptor.
    pub fn capability(mut self, capability: CapabilityDescriptor) -> Result<Self, ProtocolError> {
        validate_capability(&capability)?;
        if self
            .descriptor
            .capabilities
            .iter()
            .any(|existing| existing.id == capability.id)
        {
            return Err(conflict(format!(
                "class descriptor contains duplicate capability `{}`",
                capability.id
            )));
        }
        self.descriptor.capabilities.push(capability);
        Ok(self)
    }

    /// Add module-provided deterministic CLI verbs mapped onto existing capabilities.
    pub fn cli_commands(
        mut self,
        cli_commands: Vec<CliCommandDescriptor>,
    ) -> Result<Self, ProtocolError> {
        self.descriptor.cli_commands = cli_commands;
        validate_cli_commands(&self.descriptor)?;
        Ok(self)
    }

    /// Validate and return the finished class descriptor.
    pub fn build(self) -> ClassDescriptor {
        self.descriptor
    }

    /// Borrow the pages added so far.
    pub fn pages(&self) -> &[PageDescriptor] {
        &self.descriptor.pages
    }
}

fn usage(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Usage, message)
}

fn conflict(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Conflict, message)
}

fn require_text(field: &str, value: &str) -> Result<(), ProtocolError> {
    if value.trim().is_empty() {
        Err(usage(format!("{field} must not be empty")))
    } else {
        Ok(())
    }
}

fn require_name(field: &str, value: &str) -> Result<(), ProtocolError> {
    if !is_valid_name(value) {
        Err(usage(format!(
            "{field} must be a valid identifier, got `{value}`"
        )))
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[path = "descriptor_ut.rs"]
mod tests;
