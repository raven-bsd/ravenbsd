// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static `module.toml` manifest model and validation.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::catalog::{CapabilityKind, ModuleKind};
use crate::wire::{ErrorCode, ProtocolError, ProtocolRange, ProtocolVersion, negotiate};

use super::is_valid_name;

/// A dependency or compatibility requirement declared by a module manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestDependency {
    /// Module or extension id required.
    pub id: String,
    /// Optional package version requirement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional protocol range required from the dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ProtocolRange>,
}

/// Optional packaging and provenance metadata carried by a manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackagingMetadata {
    /// Package name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Package licence identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Packaging provenance reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
}

/// Static page metadata declared directly in `module.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestPage {
    /// Stable page id.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Numeric ordering hint.
    #[serde(default)]
    pub order: i32,
}

/// Static capability metadata declared directly in `module.toml` for navigation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestCapability {
    /// Capability id.
    pub id: String,
    /// Query, mutation or operation.
    pub kind: CapabilityKind,
    /// Short human-readable summary.
    pub summary: String,
}

/// Parsed static fields of a module or extension `module.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleManifest {
    /// Globally unique module id.
    pub id: String,
    /// Class module or extension.
    pub kind: ModuleKind,
    /// Display title.
    pub title: String,
    /// Package version.
    pub version: String,
    /// Installed and visible in navigation, but not activatable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// Class id owned by a class module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// Class owned by an extension, when it owns state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_class: Option<String>,
    /// Target class attached to by an extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_class: Option<String>,
    /// Target category attached to by an extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_category: Option<String>,
    /// Navigation category id.
    pub category: String,
    /// Optional navigation category display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_title: Option<String>,
    /// Optional navigation ordering hint.
    #[serde(default)]
    pub navigation_order: i32,
    /// Optional CLI mode/verb exposing the module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Supported protocol range.
    pub protocol: ProtocolRange,
    /// Executable filename relative to the module directory.
    pub executable: String,
    /// Least-privilege service identity requested for the module process.
    pub service_identity: String,
    /// Arguments passed to the module executable.
    #[serde(default)]
    pub service_args: Vec<String>,
    /// Declared privilege/capability requests (never an automatic grant).
    #[serde(default)]
    pub privileges: Vec<String>,
    /// Declared capability ids exposed by the module.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Static page descriptors for manifest-only navigation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<ManifestPage>,
    /// Static capability descriptors for manifest-only navigation/search.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_meta: Vec<ManifestCapability>,
    /// Declared module/extension dependencies.
    #[serde(default)]
    pub dependencies: Vec<ManifestDependency>,
    /// Namespaced ids provided by an extension.
    #[serde(default)]
    pub provides: Vec<String>,
    /// Resource keys owned by an extension.
    #[serde(default)]
    pub resources: Vec<String>,
    /// Optional packaging/provenance metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packaging: Option<PackagingMetadata>,
}

impl ModuleManifest {
    /// Parse and validate a `module.toml` string without executing module code.
    pub fn parse_toml(input: &str) -> Result<Self, ProtocolError> {
        let manifest: Self = toml::from_str(input).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Usage,
                format!("invalid module manifest: {error}"),
            )
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validate static manifest fields and identity/extension ownership rules.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        require_name("id", &self.id)?;
        require_text("title", &self.title)?;
        require_text("version", &self.version)?;
        require_name("category", &self.category)?;
        if let Some(title) = &self.category_title {
            require_text("category_title", title)?;
        }
        if let Some(mode) = &self.mode {
            require_name("mode", mode)?;
        }
        self.protocol.validate()?;
        require_text("executable", &self.executable)?;
        validate_executable(&self.executable)?;
        require_name("service_identity", &self.service_identity)?;
        validate_unique_names("privileges", &self.privileges)?;
        validate_unique_names("capabilities", &self.capabilities)?;
        validate_pages(&self.pages)?;
        validate_capability_meta(&self.capability_meta)?;
        validate_dependencies(self)?;
        validate_packaging(self)?;

        match self.kind {
            ModuleKind::Class => {
                let class = self
                    .class
                    .as_deref()
                    .ok_or_else(|| usage("class module manifest requires `class`"))?;
                require_name("class", class)?;
                for (field, value) in [
                    ("own_class", &self.own_class),
                    ("target_class", &self.target_class),
                    ("target_category", &self.target_category),
                ] {
                    if value.is_some() {
                        return Err(usage(format!(
                            "class module manifest must not set `{field}`"
                        )));
                    }
                }
                if !self.provides.is_empty() || !self.resources.is_empty() {
                    return Err(usage(
                        "class module manifest must not declare extension `provides`/`resources`",
                    ));
                }
            }
            ModuleKind::Extension => {
                if self.class.is_some() {
                    return Err(usage("extension manifest must not set `class`"));
                }
                if let Some(own_class) = &self.own_class {
                    require_name("own_class", own_class)?;
                }
                if let Some(target_class) = &self.target_class {
                    require_name("target_class", target_class)?;
                    if self.own_class.as_deref() == Some(target_class.as_str()) {
                        return Err(usage("extension `own_class` must not equal `target_class`"));
                    }
                }
                if let Some(target_category) = &self.target_category {
                    require_name("target_category", target_category)?;
                }
                if self.target_class.is_none() && self.target_category.is_none() {
                    return Err(usage(
                        "extension manifest requires `target_class` and/or `target_category`",
                    ));
                }
                validate_extension_names("provides", &self.provides, &self.id)?;
                validate_unique_names("provides", &self.provides)?;
                validate_unique_names("resources", &self.resources)?;
                validate_extension_names("capabilities", &self.capabilities, &self.id)?;
            }
        }
        Ok(())
    }

    /// Negotiate this module's protocol range against the control plane's range.
    pub fn negotiate_protocol(
        &self,
        local: &ProtocolRange,
    ) -> Result<ProtocolVersion, ProtocolError> {
        self.validate()?;
        negotiate(local, &self.protocol)
    }
}

fn usage(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Usage, message)
}

fn require_text(field: &str, value: &str) -> Result<(), ProtocolError> {
    if value.trim().is_empty() {
        Err(usage(format!("manifest `{field}` must not be empty")))
    } else {
        Ok(())
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn require_name(field: &str, value: &str) -> Result<(), ProtocolError> {
    if !is_valid_name(value) {
        Err(usage(format!(
            "manifest `{field}` must be a valid identifier, got `{value}`"
        )))
    } else {
        Ok(())
    }
}

fn validate_pages(pages: &[ManifestPage]) -> Result<(), ProtocolError> {
    let mut seen = BTreeSet::new();
    for page in pages {
        require_name("pages.id", &page.id)?;
        require_text("pages.title", &page.title)?;
        if !seen.insert(page.id.as_str()) {
            return Err(usage(format!(
                "manifest `pages` contains duplicate id `{}`",
                page.id
            )));
        }
    }
    Ok(())
}

fn validate_capability_meta(meta: &[ManifestCapability]) -> Result<(), ProtocolError> {
    let mut seen = BTreeSet::new();
    for capability in meta {
        require_name("capability_meta.id", &capability.id)?;
        require_text("capability_meta.summary", &capability.summary)?;
        if !seen.insert(capability.id.as_str()) {
            return Err(usage(format!(
                "manifest `capability_meta` contains duplicate id `{}`",
                capability.id
            )));
        }
    }
    Ok(())
}

fn validate_executable(executable: &str) -> Result<(), ProtocolError> {
    let path = std::path::Path::new(executable);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        Err(usage(
            "manifest `executable` must be a relative path without `..`",
        ))
    } else {
        Ok(())
    }
}

fn validate_unique_names(field: &str, values: &[String]) -> Result<(), ProtocolError> {
    let mut seen = BTreeSet::new();
    for value in values {
        require_name(field, value)?;
        if !seen.insert(value.as_str()) {
            return Err(usage(format!(
                "manifest `{field}` contains duplicate `{value}`"
            )));
        }
    }
    Ok(())
}

fn validate_extension_names(
    field: &str,
    values: &[String],
    extension_id: &str,
) -> Result<(), ProtocolError> {
    for value in values {
        require_name(field, value)?;
        let dot_prefix = format!("{extension_id}.");
        let slash_prefix = format!("{extension_id}/");
        if !value.starts_with(&dot_prefix) && !value.starts_with(&slash_prefix) {
            return Err(usage(format!(
                "extension `{field}` entry `{value}` must be namespaced under `{extension_id}`"
            )));
        }
    }
    Ok(())
}

fn validate_dependencies(manifest: &ModuleManifest) -> Result<(), ProtocolError> {
    let mut seen = BTreeSet::new();
    for dependency in &manifest.dependencies {
        require_name("dependency.id", &dependency.id)?;
        if dependency.id == manifest.id {
            return Err(usage("module manifest cannot depend on itself"));
        }
        if !seen.insert(dependency.id.as_str()) {
            return Err(usage(format!(
                "manifest `dependencies` contains duplicate `{}`",
                dependency.id
            )));
        }
        if let Some(version) = &dependency.version {
            require_text("dependency.version", version)?;
        }
        if let Some(protocol) = &dependency.protocol {
            protocol.validate()?;
        }
    }
    Ok(())
}

fn validate_packaging(manifest: &ModuleManifest) -> Result<(), ProtocolError> {
    let Some(packaging) = &manifest.packaging else {
        return Ok(());
    };
    for (field, value) in [
        ("packaging.package", &packaging.package),
        ("packaging.license", &packaging.license),
        ("packaging.provenance", &packaging.provenance),
    ] {
        if let Some(value) = value {
            require_text(field, value)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "manifest_ut.rs"]
mod tests;
