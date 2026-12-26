// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Accepted navigation categories shared by the control plane and frontends.

/// One accepted setup navigation category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CategoryDescriptor {
    /// Stable category id referenced by module manifests.
    pub id: &'static str,
    /// Display title shown in navigation and section overviews.
    pub title: &'static str,
    /// Short Markdown description shown in section overview panels.
    pub description: &'static str,
}

/// Category id used when a module declares an unrecognized category.
pub const MISC_CATEGORY_ID: &str = "misc";

/// Canonical accepted setup categories.
pub const CATEGORIES: &[CategoryDescriptor] = &[
    CategoryDescriptor {
        id: "system",
        title: "System",
        description: "**Host identity, date and time, locale, services and logging.**\n\nConfigure the machine's name, clock, running daemons and diagnostic logging.",
    },
    CategoryDescriptor {
        id: "hardware",
        title: "Hardware",
        description: "**Physical devices, drivers, firmware, sensors and power management.**\n\nInspect detected hardware and configure the drivers that bring it up.",
    },
    CategoryDescriptor {
        id: "cmdb",
        title: "CMDB",
        description: "**Configuration items, relationships, asset metadata and change history.**\n\nMaintain the host configuration management database: observed hardware and software CIs, dependency relationships, operator asset records and recorded baselines.",
    },
    CategoryDescriptor {
        id: "storage",
        title: "Storage",
        description: "**Disks, partitions, filesystems, mounts, swap and encryption.**\n\nInspect block devices and manage how storage is laid out and mounted.",
    },
    CategoryDescriptor {
        id: "network",
        title: "Network",
        description: "**Interfaces, wireless, DNS, routing, VPN and proxy settings.**\n\nConfigure how this machine connects to and routes traffic across networks.",
    },
    CategoryDescriptor {
        id: "security",
        title: "Security",
        description: "**Accounts, firewall, authentication, certificates and trust.**\n\nControl who can access the machine, how they authenticate and what traffic is allowed.",
    },
    CategoryDescriptor {
        id: "software",
        title: "Software",
        description: "**Packages, repositories, updates and add-ons.**\n\nInstall, update and remove software and manage where packages come from.",
    },
    CategoryDescriptor {
        id: "virtualization",
        title: "Virtualization",
        description: "**Virtual machines, jails, containers and hypervisor resources.**\n\nRun isolated workloads and manage their networking, storage and resources.",
    },
    CategoryDescriptor {
        id: "sharing",
        title: "Sharing",
        description: "**File and resource sharing across the system.**\n\nExpose files, printers and other resources to other machines on the network.",
    },
    CategoryDescriptor {
        id: "backup",
        title: "Backup & Recovery",
        description: "**Backups, snapshots, boot environments and restore.**\n\nProtect system and user data and recover a working system after failure.",
    },
    CategoryDescriptor {
        id: "diagnostics",
        title: "Diagnostics",
        description: "**Logs, health, crash dumps, tracing and support bundles.**\n\nInspect system behavior, collect evidence and prepare support reports.",
    },
    CategoryDescriptor {
        id: "power",
        title: "Power",
        description: "**Power profiles, battery, suspend and thermal policy.**\n\nTune energy use, battery behavior and suspend or thermal limits.",
    },
    CategoryDescriptor {
        id: "appearance",
        title: "Appearance",
        description: "**Themes, display, fonts and accessibility.**\n\nCustomize how the interface and desktop look and feel.",
    },
];

/// Fallback category for modules that declare an unrecognized category id.
pub const MISC_CATEGORY: CategoryDescriptor = CategoryDescriptor {
    id: MISC_CATEGORY_ID,
    title: "Misc",
    description: "**Modules outside the accepted setup categories.**\n\nAny module that declares an unrecognized category is grouped here until it is assigned to a proper section.",
};

/// Resolve a manifest category id to a canonical category, falling back to Misc.
pub fn category_descriptor(id: &str) -> CategoryDescriptor {
    CATEGORIES
        .iter()
        .find(|category| category.id == id)
        .copied()
        .unwrap_or(MISC_CATEGORY)
}

#[cfg(test)]
#[path = "categories_ut.rs"]
mod tests;
