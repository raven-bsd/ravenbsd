// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declarative CMDB page views for the Raven Setup Hardware module.

use serde_json::{Value, json};

use raven_setup::sdk::ViewBuilder;
use raven_setup::sdk::view::{
    BINDING_EXTENSION, IMMEDIATE_ACTION_EXTENSION, INLINE_ACTION_EXTENSION, TONE_EXTENSION,
    action_node, apply_node, section_node, view_node,
};
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::asset::AssetMetadata;
use super::model::{Ci, CmdbChange, CmdbDiff, CmdbHistory, CmdbInventory};

pub(crate) const CAP_ASSET: &str = "hardware.asset";
pub(crate) const CAP_SNAPSHOT: &str = "hardware.snapshot";

/// Build the Overview page.
pub fn overview(
    inventory: &CmdbInventory,
    asset: &AssetMetadata,
    history: &CmdbHistory,
    pending: &CmdbDiff,
) -> Result<View, ProtocolError> {
    let mut asset_children = Vec::new();
    for (label, value) in asset_fields(asset) {
        let text = if value.is_empty() { "not set" } else { value };
        asset_children.push(read_only(
            format!("overview_asset_{}", asset_children.len()),
            label,
            text,
            if text == "not set" {
                Some("muted")
            } else {
                None
            },
        )?);
    }
    let asset_section = section_node("overview_asset_section", "System asset", asset_children)?;

    let system = inventory.ci("system:host");
    let board = inventory.ci("board:main");
    let os = inventory.ci("os:image");
    let mut identity_children = Vec::new();
    identity_children.push(read_only(
        "overview_hostname",
        "Hostname",
        ci_value(system, "Hostname"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_os",
        "Operating system",
        match (
            os.and_then(|ci| ci.attr("Name")),
            os.and_then(|ci| ci.attr("Version")),
        ) {
            (Some(name), Some(version)) => format!("{name} {version}"),
            (Some(name), None) => name.to_owned(),
            _ => "unavailable".to_owned(),
        },
        None,
    )?);
    identity_children.push(read_only(
        "overview_kernel",
        "Kernel",
        ci_value(system, "Kernel"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_architecture",
        "Architecture",
        ci_value(system, "Architecture"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_machine_id",
        "Machine ID",
        ci_value(system, "Machine ID"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_board_model",
        "Board model",
        ci_value(board, "Model"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_board_revision",
        "Board revision",
        ci_value(board, "Revision"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_board_serial",
        "Board serial",
        ci_value(board, "Serial number"),
        None,
    )?);
    identity_children.push(read_only(
        "overview_board_mac",
        "Board MAC address",
        ci_value(board, "MAC address"),
        None,
    )?);
    let identity_section = section_node(
        "overview_identity_section",
        "Observed identity",
        identity_children,
    )?;

    let pending_text = if history.baseline.is_none() {
        "no baseline recorded yet".to_owned()
    } else if pending.is_empty() {
        "none".to_owned()
    } else {
        format!("{} change(s)", pending.changes.len())
    };
    let summary_children = vec![
        read_only(
            "overview_ci_count",
            "Configuration items",
            inventory.cis.len().to_string(),
            None,
        )?,
        read_only(
            "overview_relationship_count",
            "Relationships",
            inventory.relationships.len().to_string(),
            None,
        )?,
        read_only(
            "overview_observed_at",
            "Last inventory",
            inventory.generated_at.clone(),
            None,
        )?,
        read_only(
            "overview_baseline",
            "Baseline recorded",
            history
                .baseline
                .as_ref()
                .map(|snapshot| snapshot.recorded_at.clone())
                .unwrap_or_else(|| "not recorded".to_owned()),
            None,
        )?,
        read_only("overview_pending", "Pending changes", pending_text, None)?,
    ];
    let summary_section =
        section_node("overview_summary_section", "CMDB summary", summary_children)?;

    let mut source_rows = vec![json!(["Source", "Status", "Detail"])];
    for source in &inventory.sources {
        let (status, tone) = match source.status.as_str() {
            "available" => ("Available", "success"),
            "partial" => ("Partial", "warning"),
            _ => ("Unavailable", "muted"),
        };
        source_rows.push(json!([
            source.source,
            cell(status, Some(tone)),
            source.detail,
        ]));
    }
    let sources_table = table("overview_sources", source_rows)?;

    let view = ViewBuilder::new("CMDB > Overview")
        .push(asset_section)?
        .push(identity_section)?
        .push(summary_section)?
        .push(section_node(
            "overview_sources_section",
            "Discovery sources",
            vec![sources_table],
        )?)?
        .build();
    Ok(view)
}

/// Build the Components page.
pub fn components(inventory: &CmdbInventory) -> Result<View, ProtocolError> {
    let board = ci_section("components_board", "Board", inventory.ci("board:main"))?;
    let cpu = ci_section("components_cpu", "Processor", inventory.ci("cpu:package0"))?;
    let memory = ci_section("components_memory", "Memory", inventory.ci("memory:main"))?;

    let mut device_rows = vec![json!(["Device", "Type and details", "Driver", "Source"])];
    for ci in inventory
        .cis
        .iter()
        .filter(|ci| matches!(ci.class.as_str(), "pci_device" | "platform_device"))
    {
        let driver = inventory
            .relationships
            .iter()
            .find(|rel| rel.kind == "binds_to" && rel.to == ci.id)
            .and_then(|rel| inventory.ci(&rel.from))
            .map(|ci| ci.name.clone())
            .unwrap_or_else(|| "not matched".to_owned());
        device_rows.push(json!([ci.name, device_detail(ci), driver, ci.source,]));
    }
    let devices_section = if device_rows.len() == 1 {
        section_node(
            "components_devices",
            "Devices",
            vec![help(
                "components_devices_empty",
                "No PCI or platform devices observed.",
            )?],
        )?
    } else {
        section_node(
            "components_devices",
            "Devices",
            vec![table("components_devices_table", device_rows)?],
        )?
    };

    let mut storage_rows = vec![json!(["Device", "Capacity", "Mode", "Details", "Source"])];
    let mut storage_identity_missing = false;
    for ci in inventory.cis_of_class("storage_device") {
        let identity = ["Model", "Serial number", "Firmware version"]
            .into_iter()
            .filter_map(|label| ci.attr(label).map(|value| format!("{label}: {value}")))
            .collect::<Vec<_>>();
        if identity.is_empty() {
            storage_identity_missing = true;
        }
        let identity = if identity.is_empty() {
            "identity data unavailable".to_owned()
        } else {
            identity.join(" · ")
        };
        let details = format!(
            "{} · {} partition(s) · {identity}",
            ci.attr("Sector size").unwrap_or("sector size unknown"),
            ci.attr("Partitions").unwrap_or("0"),
        );
        storage_rows.push(json!([
            ci.name,
            ci.display_value("Capacity"),
            ci.display_value("Mode"),
            details,
            ci.source,
        ]));
    }
    let storage_section = if storage_rows.len() == 1 {
        section_node(
            "components_storage",
            "Storage",
            vec![help(
                "components_storage_empty",
                "No block devices observed.",
            )?],
        )?
    } else {
        let mut storage_table = table("components_storage_table", storage_rows)?;
        if storage_identity_missing {
            storage_table.help = Some(
                "Model, serial number and firmware version are not exposed by the storage backend."
                    .to_owned(),
            );
        }
        section_node("components_storage", "Storage", vec![storage_table])?
    };

    let mut partition_rows = vec![json!([
        "Device",
        "Partition",
        "Start LBA",
        "Sectors",
        "Capacity"
    ])];
    for ci in inventory.cis_of_class("partition") {
        partition_rows.push(json!([
            ci.display_value("Device"),
            ci.name,
            ci.display_value("Start LBA"),
            ci.display_value("Sectors"),
            ci.display_value("Capacity"),
        ]));
    }
    let partitions_section = if partition_rows.len() == 1 {
        section_node(
            "components_partitions",
            "Partitions",
            vec![help(
                "components_partitions_empty",
                "No partitions observed.",
            )?],
        )?
    } else {
        section_node(
            "components_partitions",
            "Partitions",
            vec![table("components_partitions_table", partition_rows)?],
        )?
    };

    let mut mount_rows = vec![json!(["Mount point", "Scheme"])];
    for ci in inventory.cis_of_class("mount") {
        mount_rows.push(json!([ci.name, ci.display_value("Scheme")]));
    }
    let mounts_section = if mount_rows.len() == 1 {
        section_node(
            "components_mounts",
            "Mounts",
            vec![help(
                "components_mounts_empty",
                "No mount entries observed.",
            )?],
        )?
    } else {
        section_node(
            "components_mounts",
            "Mounts",
            vec![table("components_mounts_table", mount_rows)?],
        )?
    };

    let mut network_rows = vec![json!([
        "Interface",
        "Type",
        "MAC address",
        "MTU",
        "State",
        "Source"
    ])];
    for ci in inventory.cis_of_class("network_interface") {
        network_rows.push(json!([
            ci.name,
            ci.display_value("Type"),
            ci.display_value("MAC address"),
            ci.display_value("MTU"),
            ci.display_value("State"),
            ci.source,
        ]));
    }
    let network_section = if network_rows.len() == 1 {
        section_node(
            "components_network",
            "Network interfaces",
            vec![help(
                "components_network_empty",
                "No network interfaces observed.",
            )?],
        )?
    } else {
        section_node(
            "components_network",
            "Network interfaces",
            vec![table("components_network_table", network_rows)?],
        )?
    };

    let view = ViewBuilder::new("CMDB > Components")
        .push(board)?
        .push(cpu)?
        .push(memory)?
        .push(devices_section)?
        .push(storage_section)?
        .push(partitions_section)?
        .push(mounts_section)?
        .push(network_section)?
        .build();
    Ok(view)
}

/// Build the Software page.
pub fn software(inventory: &CmdbInventory) -> Result<View, ProtocolError> {
    let os = ci_section("software_os", "Operating system", inventory.ci("os:image"))?;
    let firmware = ci_section(
        "software_firmware",
        "Firmware",
        inventory.ci("firmware:platform"),
    )?;

    let mut driver_rows = vec![json!([
        "Driver",
        "Version",
        "Match",
        "Executable",
        "Bound to"
    ])];
    let mut driver_version_missing = false;
    for ci in inventory.cis_of_class("driver") {
        let bound = inventory
            .relationships
            .iter()
            .filter(|rel| rel.kind == "binds_to" && rel.from == ci.id)
            .filter_map(|rel| inventory.ci(&rel.to))
            .map(|device| device.name.clone())
            .collect::<Vec<_>>();
        let bound = if bound.is_empty() {
            "not matched".to_owned()
        } else {
            bound.join(", ")
        };
        let version = match ci.attr("Version") {
            Some(version) => version.to_owned(),
            None => {
                driver_version_missing = true;
                "unavailable".to_owned()
            }
        };
        driver_rows.push(json!([
            ci.name,
            version,
            ci.display_value("Match"),
            ci.display_value("Executable"),
            bound,
        ]));
    }
    let drivers_section = if driver_rows.len() == 1 {
        section_node(
            "software_drivers",
            "Drivers",
            vec![help(
                "software_drivers_empty",
                "No configured drivers found.",
            )?],
        )?
    } else {
        let mut driver_table = table("software_drivers_table", driver_rows)?;
        if driver_version_missing {
            driver_table.help = Some(
                "Driver versions are unavailable: the driver table does not declare a version."
                    .to_owned(),
            );
        }
        section_node("software_drivers", "Drivers", vec![driver_table])?
    };

    let mut service_rows = vec![json!([
        "Service",
        "Enabled",
        "Required",
        "Provides",
        "Executable"
    ])];
    for ci in inventory.cis_of_class("service") {
        service_rows.push(json!([
            ci.name,
            ci.display_value("Enabled"),
            ci.display_value("Required"),
            ci.attr("Provides").unwrap_or("—"),
            ci.display_value("Executable"),
        ]));
    }
    let services_section = if service_rows.len() == 1 {
        section_node(
            "software_services",
            "Services",
            vec![help(
                "software_services_empty",
                "No service manifests found.",
            )?],
        )?
    } else {
        section_node(
            "software_services",
            "Services",
            vec![table("software_services_table", service_rows)?],
        )?
    };

    let package_cis: Vec<&Ci> = inventory.cis_of_class("package").collect();
    let packages_section = if package_cis.is_empty() {
        let detail = inventory
            .sources
            .iter()
            .find(|source| source.source == "Packages")
            .map(|source| source.detail.as_str())
            .unwrap_or("package authority is unavailable");
        section_node(
            "software_packages",
            "Packages",
            vec![help(
                "software_packages_unavailable",
                &format!("Package inventory unavailable — {detail}."),
            )?],
        )?
    } else {
        let mut rows = vec![json!(["Package", "Version", "Lifecycle"])];
        for ci in package_cis {
            rows.push(json!([
                ci.name,
                ci.display_value("Version"),
                ci.display_value("Lifecycle"),
            ]));
        }
        section_node(
            "software_packages",
            "Packages",
            vec![table("software_packages_table", rows)?],
        )?
    };

    let view = ViewBuilder::new("CMDB > Software")
        .push(os)?
        .push(firmware)?
        .push(drivers_section)?
        .push(services_section)?
        .push(packages_section)?
        .build();
    Ok(view)
}

/// Build the Relationships page.
pub fn relationships(inventory: &CmdbInventory) -> Result<View, ProtocolError> {
    let mut rows = vec![json!(["From", "Relationship", "To", "Source"])];
    for rel in &inventory.relationships {
        rows.push(json!([
            ci_reference(inventory, &rel.from),
            rel.kind.replace('_', " "),
            ci_reference(inventory, &rel.to),
            rel.source,
        ]));
    }
    let nodes = if rows.len() == 1 {
        vec![help(
            "relationships_empty",
            "No configuration item relationships were derived.",
        )?]
    } else {
        vec![table("relationships_table", rows)?]
    };
    let section = section_node("relationships_section", "Relationships", nodes)?;
    Ok(ViewBuilder::new("CMDB > Relationships")
        .push(section)?
        .build())
}

/// Build the Changes page.
pub fn changes(history: &CmdbHistory, pending: &CmdbDiff) -> Result<View, ProtocolError> {
    let baseline = history
        .baseline
        .as_ref()
        .map(|snapshot| snapshot.recorded_at.clone())
        .unwrap_or_else(|| "not recorded".to_owned());
    let pending_text = if history.baseline.is_none() {
        "no baseline recorded".to_owned()
    } else if pending.is_empty() {
        "none".to_owned()
    } else {
        format!("{} change(s)", pending.changes.len())
    };
    let summary = section_node(
        "changes_summary",
        "Snapshot status",
        vec![
            read_only("changes_baseline", "Baseline recorded", baseline, None)?,
            read_only("changes_pending", "Pending changes", pending_text, None)?,
            read_only(
                "changes_history_count",
                "Recorded entries",
                history.entries.len().to_string(),
                None,
            )?,
        ],
    )?;

    let pending_nodes = if pending.is_empty() {
        vec![help(
            "changes_pending_empty",
            if history.baseline.is_none() {
                "Record a snapshot to establish the observed baseline."
            } else {
                "No changes since the recorded baseline."
            },
        )?]
    } else {
        let mut rows = vec![json!(["Kind", "Item", "Field", "Before", "After"])];
        for change in &pending.changes {
            rows.push(json!([
                change.kind_label(),
                change.item_label(),
                change.field_label(),
                change.before_label(),
                change.after_label(),
            ]));
        }
        vec![table("changes_pending_table", rows)?]
    };
    let pending_section =
        section_node("changes_pending_section", "Pending changes", pending_nodes)?;

    let mut snapshot_node = action_node(
        "changes_record_snapshot",
        "Record snapshot",
        CAP_SNAPSHOT,
        Some(json!({})),
    )?;
    snapshot_node
        .extensions
        .insert(INLINE_ACTION_EXTENSION.to_owned(), json!(true));
    snapshot_node
        .extensions
        .insert(IMMEDIATE_ACTION_EXTENSION.to_owned(), json!(true));
    snapshot_node.help = Some(
        "Update the baseline and append a history entry when configuration items changed."
            .to_owned(),
    );

    let history_nodes = if history.entries.is_empty() {
        vec![help("changes_history_empty", "No snapshots recorded yet.")?]
    } else {
        let mut rows = vec![json!(["Recorded", "Changes"])];
        for entry in history.entries.iter().rev() {
            rows.push(json!([entry.recorded_at, changes_summary(&entry.changes),]));
        }
        vec![table("changes_history_table", rows)?]
    };
    let history_section = section_node("changes_history_section", "History", history_nodes)?;

    Ok(ViewBuilder::new("CMDB > Changes")
        .push(summary)?
        .push(pending_section)?
        .push(snapshot_node)?
        .push(history_section)?
        .build())
}

/// Build the Asset page with editable declared metadata fields.
pub fn asset(draft: &Value, saved: &AssetMetadata) -> Result<View, ProtocolError> {
    let asset = AssetMetadata::from_draft(draft).unwrap_or_else(|_| saved.clone());
    let fields = [
        (
            "asset_asset_tag",
            "Asset tag",
            "asset_tag",
            asset.asset_tag,
            false,
            "Physical or organizational asset tag.",
        ),
        (
            "asset_owner",
            "Owner",
            "owner",
            asset.owner,
            false,
            "Responsible owner or team.",
        ),
        (
            "asset_location",
            "Location",
            "location",
            asset.location,
            false,
            "Physical location or site.",
        ),
        (
            "asset_role",
            "Role",
            "role",
            asset.role,
            false,
            "Host role, for example server, workstation or router.",
        ),
        (
            "asset_environment",
            "Environment",
            "environment",
            asset.environment,
            false,
            "Environment, for example production, staging or lab.",
        ),
        (
            "asset_support_until",
            "Support until",
            "support_until",
            asset.support_until,
            false,
            "Optional support or warranty end date, YYYY-MM-DD.",
        ),
        (
            "asset_notes",
            "Notes",
            "notes",
            asset.notes,
            true,
            "Free-form operator notes; kept separate from observed facts.",
        ),
    ];
    let mut children = Vec::new();
    for (id, label, argument, value, multiline, help_text) in fields {
        let kind = if multiline {
            ViewNodeKind::Multiline
        } else {
            ViewNodeKind::Text
        };
        let mut node = view_node(id, kind)?;
        node.label = Some(label.to_owned());
        node.value = Some(Value::String(value));
        node.help = Some(help_text.to_owned());
        node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": CAP_ASSET, "argument": argument}),
        );
        children.push(node);
    }
    children.push(apply_node("asset_apply", "Apply asset metadata")?);
    let form_section = section_node("asset_section", "Declared asset metadata", children)?;
    let help_node = help(
        "asset_help",
        "Operator-maintained asset metadata. Observed hardware and software facts stay read-only on the other pages.",
    )?;
    Ok(ViewBuilder::new("CMDB > Asset")
        .push(help_node)?
        .push(form_section)?
        .build())
}

fn asset_fields(asset: &AssetMetadata) -> [(&'static str, &str); 7] {
    [
        ("Asset tag", &asset.asset_tag),
        ("Owner", &asset.owner),
        ("Location", &asset.location),
        ("Role", &asset.role),
        ("Environment", &asset.environment),
        ("Support until", &asset.support_until),
        ("Notes", &asset.notes),
    ]
}

fn ci_value(ci: Option<&Ci>, label: &str) -> String {
    ci.map(|ci| ci.display_value(label))
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn ci_section(id: &str, title: &str, ci: Option<&Ci>) -> Result<ViewNode, ProtocolError> {
    let mut children = Vec::new();
    let Some(ci) = ci else {
        children.push(help(
            format!("{id}_missing"),
            &format!("No {title} configuration item was observed."),
        )?);
        return section_node(id, title, children);
    };
    for (index, (label, attribute)) in ci.attributes.iter().enumerate() {
        let mut node = read_only(
            format!("{id}_attr_{index}"),
            label,
            attribute.value.clone(),
            None,
        )?;
        node.help = Some(format!("Source: {}", attribute.source));
        children.push(node);
    }
    for (index, (label, reason)) in ci.unavailable.iter().enumerate() {
        let mut node = read_only(
            format!("{id}_missing_{index}"),
            label,
            format!("unavailable — {reason}"),
            Some("muted"),
        )?;
        node.help = Some("Not exposed by the current discovery source.".to_owned());
        children.push(node);
    }
    children.push(read_only(
        format!("{id}_observed"),
        "Observed",
        format!("{} · {}", ci.observed_at, ci.source),
        Some("muted"),
    )?);
    section_node(id, title, children)
}

fn device_detail(ci: &Ci) -> String {
    if ci.class == "platform_device" {
        let mut parts = Vec::new();
        if let Some(path) = ci.attr("Path") {
            parts.push(format!("path {path}"));
        }
        if let Some(compatible) = ci.attr("Compatible") {
            parts.push(format!("compatible {compatible}"));
        }
        return parts.join(" · ");
    }
    let mut parts = Vec::new();
    if let Some(vendor) = ci.attr("Vendor") {
        parts.push(format!("vendor {vendor}"));
    }
    if let Some(device) = ci.attr("Device") {
        parts.push(format!("device {device}"));
    }
    if let Some(class) = ci.attr("Class") {
        parts.push(class.to_owned());
    }
    if let Some(revision) = ci.attr("Revision") {
        parts.push(format!("revision {revision}"));
    }
    if let Some(irq) = ci.attr("IRQ") {
        parts.push(format!("IRQ {irq}"));
    }
    if let Some(bars) = ci.attr("BARs") {
        parts.push(bars.to_owned());
    }
    format!("{} · {}", ci.class, parts.join(" · "))
}

fn ci_reference(inventory: &CmdbInventory, id: &str) -> String {
    match inventory.ci(id) {
        Some(ci) => format!("{} [{}]", ci.name, ci.id),
        None => id.to_owned(),
    }
}

fn changes_summary(changes: &[CmdbChange]) -> String {
    if changes.is_empty() {
        return "Baseline recorded".to_owned();
    }
    changes
        .iter()
        .map(CmdbChange::summary)
        .collect::<Vec<_>>()
        .join("; ")
}

fn read_only(
    id: impl Into<String>,
    label: impl Into<String>,
    value: impl Into<String>,
    tone: Option<&str>,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::ReadOnly)?;
    node.label = Some(label.into());
    node.value = Some(Value::String(value.into()));
    if let Some(tone) = tone {
        node.extensions
            .insert(TONE_EXTENSION.to_owned(), json!(tone));
    }
    Ok(node)
}

fn help(id: impl Into<String>, text: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Help)?;
    node.help = Some(text.to_owned());
    Ok(node)
}

fn table(id: impl Into<String>, rows: Vec<Value>) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Table)?;
    node.value = Some(Value::Array(rows));
    Ok(node)
}

fn cell(text: &str, tone: Option<&str>) -> Value {
    match tone {
        Some(tone) => json!({"text": text, "tone": tone}),
        None => json!(text),
    }
}

/// Error helper for unknown page ids.
pub(crate) fn unknown_page(page: &str) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Unavailable,
        format!("unknown hardware page `{page}`"),
    )
}

#[cfg(test)]
#[path = "views_ut.rs"]
mod tests;
