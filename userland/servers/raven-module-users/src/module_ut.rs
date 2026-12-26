// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::{LiveUsersBackend, UsersModule};
use crate::manifest::manifest;
use raven_setup::auth::{Caller, Grant};
use raven_setup::control::{ControlConfig, ControlPlane};
use raven_setup::registry::{ModuleFactory, SetupModule};
use raven_setup::sdk::view::{
    ABILITIES_EXTENSION, BINDING_EXTENSION, DELETE_EXTENSION, INLINE_ACTION_EXTENSION,
    OPTIONS_EXTENSION, SELECTION_EXTENSION,
};
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use raven_setup::wire::ErrorCode;

fn temp_root(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("raven-module-users-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etc/raven")).expect("dirs");
    std::fs::create_dir_all(root.join("usr/bin")).expect("usr/bin");
    std::fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/usr/bin/rsh\n").expect("passwd");
    std::fs::write(root.join("etc/group"), "root:x:0:\n").expect("group");
    std::fs::write(root.join("etc/shadow"), "root:!:0:0:99999:7:-1:-1:0\n").expect("shadow");
    let shell = root.join("usr/bin/rsh");
    std::fs::write(&shell, "#!/usr/bin/sh\n").expect("shell");
    let mut perms = std::fs::metadata(&shell).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shell, perms).expect("chmod");
    root
}

fn snapshot_files(root: &Path) -> Vec<(String, Option<String>)> {
    [
        "etc/passwd",
        "etc/group",
        "etc/shadow",
        "etc/raven/autologin.toml",
    ]
    .iter()
    .map(|relative| {
        (
            (*relative).to_owned(),
            std::fs::read_to_string(root.join(relative)).ok(),
        )
    })
    .collect()
}

#[test]
fn loads_accounts_and_exposes_list_and_action_capabilities() {
    let root = temp_root("load");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "users");
    assert_eq!(descriptor.pages[0].id, "users");
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["users"][0]["name"], "root");
    assert_eq!(probe.persistent["groups"][0]["name"], "root");
    assert_eq!(probe.persistent["autologin"]["enabled"], false);
    assert!(probe.observed.get("shadow").is_none());
    let mut draft = probe.persistent.clone();
    let list = module
        .invoke(&mut draft, "users.list", &json!({}))
        .expect("list");
    assert_eq!(list.result.expect("result")["users"][0]["uid"], 0);
    let view = module.view(&probe.persistent, "users").expect("view");
    assert!(find_node(&view.nodes, "users_tabs").is_some());
    assert!(find_node(&view.nodes, "users_table").is_some());
    assert_eq!(descriptor.pages.len(), 1);
    assert_eq!(descriptor.pages[0].id, "users");
    assert_eq!(descriptor.pages[0].title, "Users & Groups");
    let _ = std::fs::remove_dir_all(&root);
}

fn find_node<'a>(nodes: &'a [ViewNode], id: &str) -> Option<&'a ViewNode> {
    for node in nodes {
        if node.id == id {
            return Some(node);
        }
        if let Some(found) = find_node(&node.children, id) {
            return Some(found);
        }
    }
    None
}

fn assert_field_hints(view: &View, ids: &[&str]) {
    for id in ids {
        let node = find_node(&view.nodes, id).unwrap_or_else(|| panic!("missing node {id}"));
        assert!(
            node.help.as_deref().is_some_and(|help| !help.trim().is_empty()),
            "field {id} needs an always-visible hint"
        );
        assert!(
            node.extensions.contains_key(BINDING_EXTENSION),
            "field {id} needs a capability binding"
        );
    }
}

#[test]
fn views_use_tabs_full_page_tables_dialogs_and_visible_hints() {
    let root = temp_root("views");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    let page = module.view(&draft, "users").expect("users tab view");
    let tabs = find_node(&page.nodes, "users_tabs").expect("tabs");
    assert!(tabs.extensions.contains_key("x-setup-tabs"));
    assert_eq!(tabs.extensions[OPTIONS_EXTENSION], json!(["Users", "Groups"]));
    let table = find_node(&page.nodes, "users_table").expect("users table");
    assert_eq!(table.kind, ViewNodeKind::Table);
    assert!(table.extensions.contains_key("x-setup-table-fill"));
    assert_eq!(table.extensions[SELECTION_EXTENSION]["capability"], "users.select");
    assert!(find_node(&page.nodes, "users_dialog").is_none());

    module
        .invoke(&mut draft, "users.select", &json!({"name": "+ New user"}))
        .expect("open new user dialog");
    let users = module.view(&draft, "users").expect("users dialog view");
    let dialog = find_node(&users.nodes, "users_dialog").expect("user dialog");
    assert_eq!(dialog.kind, ViewNodeKind::Dialogs);
    assert!(find_node(&users.nodes, "users_table").is_some());
    assert_field_hints(
        &users,
        &[
            "user_name",
            "user_uid",
            "user_primary_group",
            "user_home",
            "user_shell",
            "user_password",
            "user_password_confirm",
            "user_autologin",
        ],
    );
    assert_eq!(
        find_node(&users.nodes, "user_password").expect("password").kind,
        ViewNodeKind::Secret
    );
    assert_eq!(
        find_node(&users.nodes, "user_uid").expect("uid").kind,
        ViewNodeKind::Numeric
    );
    let shell = find_node(&users.nodes, "user_shell").expect("shell");
    assert_eq!(shell.kind, ViewNodeKind::Choice);
    assert!(shell.extensions.contains_key(OPTIONS_EXTENSION));
    let cancel = find_node(&users.nodes, "users_cancel").expect("cancel");
    assert_eq!(cancel.extensions["x-setup-dialog-cancel"], true);

    module
        .invoke(&mut draft, "users.tab", &json!({"tab": "Groups"}))
        .expect("switch tab");
    assert!(find_node(&module.view(&draft, "users").expect("groups tab").nodes, "users_dialog").is_none());
    module
        .invoke(&mut draft, "groups.select", &json!({"name": "+ New group"}))
        .expect("open new group dialog");
    let groups = module.view(&draft, "users").expect("groups dialog view");
    let add_group = find_node(&groups.nodes, "groups_new").expect("add group button");
    assert_eq!(add_group.kind, ViewNodeKind::Action);
    assert_eq!(add_group.extensions[INLINE_ACTION_EXTENSION], true);
    let groups_table = find_node(&groups.nodes, "groups_table").expect("groups table");
    assert_eq!(groups_table.kind, ViewNodeKind::Table);
    assert!(groups_table.extensions.contains_key("x-setup-table-fill"));
    assert!(groups_table.extensions.contains_key(DELETE_EXTENSION));
    let members = find_node(&groups.nodes, "group_members_table").expect("members table");
    assert_eq!(members.kind, ViewNodeKind::Table);
    assert_eq!(
        members
            .extensions
            .get(ABILITIES_EXTENSION)
            .expect("member abilities")["columns"][1]["kind"],
        "checkbox"
    );
    assert_field_hints(&groups, &["group_name", "group_gid"]);
    let all_views = format!("{page:?}{users:?}{groups:?}");
    assert!(!all_views.contains("$6$"), "views must not expose shadow hashes");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn form_flow_adds_edits_and_deletes_users_with_compensation() {
    let root = temp_root("form-users");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let base = module.probe().expect("probe");
    let before_files = snapshot_files(&root);
    let mut draft = base.persistent.clone();

    module
        .invoke(&mut draft, "users.select", &json!({"name": "+ New user"}))
        .expect("select new");
    module
        .invoke(
            &mut draft,
            "users.configure",
            &json!({
                "name": "alice",
                "uid": 1000,
                "primary_group": "+ Create matching group",
                "home": "",
                "shell": "/usr/bin/rsh",
                "password": "alice-secret",
                "password_confirm": "alice-secret",
                "autologin": true
            }),
        )
        .expect("configure add");
    assert!(module.validate(&draft).expect("validate add").valid);
    let plan = module.plan(&base, &draft).expect("plan add");
    let plan_text = serde_json::to_string(&plan).expect("plan json");
    assert!(!plan_text.contains("alice-secret"));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare add");
    module.apply(&draft, &plan.steps, &prepared).expect("apply add");
    assert!(std::fs::read_to_string(root.join("etc/passwd")).expect("read").contains("alice:x:1000:1000::/home/alice:/usr/bin/rsh"));
    assert!(std::fs::read_to_string(root.join("etc/shadow")).expect("read").contains("alice:$6$"));
    assert!(std::fs::read_to_string(root.join("etc/group")).expect("read").contains("alice:x:1000:"));
    assert!(root.join("etc/raven/autologin.toml").exists());

    let after_add = module.probe().expect("probe after add");
    let mut edit_draft = after_add.persistent.clone();
    module
        .invoke(&mut edit_draft, "users.select", &json!({"name": "alice"}))
        .expect("select alice");
    module
        .invoke(
            &mut edit_draft,
            "users.configure",
            &json!({
                "uid": 1001,
                "home": "/srv/alice",
                "shell": "/usr/bin/rsh",
                "autologin": false,
                "password": "changed-secret",
                "password_confirm": "changed-secret"
            }),
        )
        .expect("configure edit");
    let plan = module.plan(&after_add, &edit_draft).expect("plan edit");
    module.apply(&edit_draft, &plan.steps, &prepared).expect("apply edit");
    let passwd = std::fs::read_to_string(root.join("etc/passwd")).expect("read");
    assert!(passwd.contains("alice:x:1001:1000::/srv/alice:/usr/bin/rsh"));
    assert!(std::fs::read_to_string(root.join("etc/raven/autologin.toml")).expect("read").contains("enabled = false"));

    let after_edit = module.probe().expect("probe after edit");
    let mut delete_draft = after_edit.persistent.clone();
    module
        .invoke(&mut delete_draft, "users.select", &json!({"name": "alice"}))
        .expect("select alice delete");
    module
        .invoke(&mut delete_draft, "users.configure", &json!({"delete": true}))
        .expect("configure delete");
    let plan = module.plan(&after_edit, &delete_draft).expect("plan delete");
    module.apply(&delete_draft, &plan.steps, &prepared).expect("apply delete");
    assert!(!std::fs::read_to_string(root.join("etc/passwd")).expect("read").contains("alice:"));
    module.compensate(&prepared).expect("compensate");
    assert_eq!(snapshot_files(&root), before_files);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn password_confirmation_mismatch_and_root_delete_are_rejected() {
    let root = temp_root("form-validation");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "users.select", &json!({"name": "+ New user"}))
        .expect("select new");
    let error = module
        .invoke(
            &mut draft,
            "users.configure",
            &json!({
                "name": "bob",
                "password": "one-secret",
                "password_confirm": "different"
            }),
        )
        .expect_err("mismatch");
    assert_eq!(error.code, ErrorCode::Validation);
    assert!(!error.message.contains("one-secret"));
    assert!(!error.message.contains("different"));

    let mut root_draft = base.persistent.clone();
    module
        .invoke(&mut root_draft, "users.select", &json!({"name": "root"}))
        .expect("select root");
    module
        .invoke(&mut root_draft, "users.configure", &json!({"delete": true}))
        .expect("stage root delete");
    assert!(!module.validate(&root_draft).expect("validate root").valid);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn group_form_adds_edits_members_and_deletes_with_validation() {
    let root = temp_root("form-groups");
    add_user_for_group_test(&root);
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let base = module.probe().expect("probe");
    let before_files = snapshot_files(&root);
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "groups.select", &json!({"name": "+ New group"}))
        .expect("select new group");
    module
        .invoke(
            &mut draft,
            "groups.configure",
            &json!({"name": "staff", "gid": 2000}),
        )
        .expect("configure group");
    module
        .invoke(
            &mut draft,
            "groups.member",
            &json!({"user": "alice", "member": true}),
        )
        .expect("toggle member");
    assert!(module.validate(&draft).expect("validate group").valid);
    let plan = module.plan(&base, &draft).expect("plan group");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare group");
    module.apply(&draft, &plan.steps, &prepared).expect("apply group");
    assert!(std::fs::read_to_string(root.join("etc/group")).expect("read").contains("staff:x:2000:alice"));

    let after_add = module.probe().expect("probe after group add");
    let mut edit = after_add.persistent.clone();
    module
        .invoke(&mut edit, "groups.select", &json!({"name": "staff"}))
        .expect("select staff");
    module
        .invoke(
            &mut edit,
            "groups.configure",
            &json!({"name": "operators", "gid": 2001}),
        )
        .expect("rename group");
    module
        .invoke(
            &mut edit,
            "groups.member",
            &json!({"user": "root", "member": true}),
        )
        .expect("add root member");
    module
        .invoke(
            &mut edit,
            "groups.member",
            &json!({"user": "alice", "member": false}),
        )
        .expect("remove alice member");
    let plan = module.plan(&after_add, &edit).expect("plan edit group");
    module.apply(&edit, &plan.steps, &prepared).expect("apply edit group");
    assert!(std::fs::read_to_string(root.join("etc/group")).expect("read").contains("operators:x:2001:root"));

    let after_edit = module.probe().expect("probe after group edit");
    let mut delete = after_edit.persistent.clone();
    module
        .invoke(&mut delete, "groups.select", &json!({"name": "operators"}))
        .expect("select operators");
    module
        .invoke(&mut delete, "groups.configure", &json!({"delete": true}))
        .expect("delete operators");
    let plan = module.plan(&after_edit, &delete).expect("plan delete group");
    module.apply(&delete, &plan.steps, &prepared).expect("apply delete group");
    assert!(!std::fs::read_to_string(root.join("etc/group")).expect("read").contains("operators:"));

    module.compensate(&prepared).expect("compensate group");
    assert_eq!(snapshot_files(&root), before_files);

    let mut locked = after_add.persistent.clone();
    module
        .invoke(&mut locked, "groups.select", &json!({"name": "alice"}))
        .expect("select alice group");
    module
        .invoke(&mut locked, "groups.configure", &json!({"delete": true}))
        .expect("stage primary delete");
    assert!(!module.validate(&locked).expect("validate primary").valid);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn control_plane_registers_both_pages_and_stages_form_edits() {
    let root = temp_root("plane");
    let backend_root = root.clone();
    let mut plane =
        ControlPlane::new(ControlConfig::new(root.join("journal"))).expect("control plane");
    let factory: Box<dyn ModuleFactory> = Box::new(
        move |_manifest: &raven_setup::sdk::ModuleManifest|
              -> Result<Box<dyn SetupModule>, raven_setup::wire::ProtocolError> {
            Ok(Box::new(UsersModule::new(LiveUsersBackend::at(
                backend_root.clone(),
            ))) as Box<dyn SetupModule>)
        },
    );
    plane
        .register_builtin_module(manifest(), factory)
        .expect("register module");
    plane
        .policy_mut()
        .grant("root", Grant::all("users"));
    let caller = Caller::new("root");
    let (session, _) = plane
        .open_session_view(&caller, "users", "users")
        .expect("open users page");
    plane
        .invoke(
            &caller,
            &session.session,
            "users.select",
            &json!({"name": "+ New user"}),
        )
        .expect("select new user");
    let result = plane
        .invoke(
            &caller,
            &session.session,
            "users.configure",
            &json!({
                "name": "carol",
                "uid": 1000,
                "primary_group": "+ Create matching group",
                "shell": "/usr/bin/rsh",
                "password": "carol-secret",
                "password_confirm": "carol-secret"
            }),
        )
        .expect("configure new user");
    assert!(
        result
            .validation
            .as_ref()
            .is_some_and(|validation| validation.valid),
        "configured form should validate: {:?}",
        result.validation
    );
    let plan = plane.plan(&caller, &session.session).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    plane
        .apply(
            &caller,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect("apply");
    assert!(std::fs::read_to_string(root.join("etc/passwd"))
        .expect("passwd")
        .contains("carol:x:1000:1000::/home/carol:/usr/bin/rsh"));

    plane
        .invoke(
            &caller,
            &session.session,
            "users.tab",
            &json!({"tab": "Groups"}),
        )
        .expect("switch to groups tab");
    let group_session = session;
    plane
        .invoke(
            &caller,
            &group_session.session,
            "groups.select",
            &json!({"name": "+ New group"}),
        )
        .expect("select new group");
    plane
        .invoke(
            &caller,
            &group_session.session,
            "groups.configure",
            &json!({"name": "media", "gid": 2000}),
        )
        .expect("configure group");
    plane
        .invoke(
            &caller,
            &group_session.session,
            "groups.member",
            &json!({"user": "carol", "member": true}),
        )
        .expect("toggle membership");
    let group_plan = plane
        .plan(&caller, &group_session.session)
        .expect("plan group");
    plane
        .apply(
            &caller,
            &group_session.session,
            &group_plan.plan_id,
            &group_plan.base_revision,
            &group_plan.draft_revision,
            None,
        )
        .expect("apply group");
    assert!(std::fs::read_to_string(root.join("etc/group"))
        .expect("group")
        .contains("media:x:2000:carol"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delete_request_opens_confirmation_and_root_or_primary_is_rejected() {
    let root = temp_root("delete-flow");
    add_user_for_group_test(&root);
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let error = module
        .invoke(&mut draft, "users.delete_request", &json!({"name": "root"}))
        .expect_err("root delete rejected");
    assert_eq!(error.code, ErrorCode::Validation);
    module
        .invoke(&mut draft, "users.delete_request", &json!({"name": "alice"}))
        .expect("request user delete");
    let view = module.view(&draft, "users").expect("confirm view");
    let dialog = find_node(&view.nodes, "users_delete_dialog").expect("user delete dialog");
    assert_eq!(dialog.kind, ViewNodeKind::Dialogs);
    assert!(find_node(&view.nodes, "users_delete_yes").is_some());
    assert!(find_node(&view.nodes, "users_delete_no").is_some());
    assert!(module.validate(&draft).expect("validate").valid);
    let plan = module.plan(&base, &draft).expect("plan delete");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply delete");
    assert!(!std::fs::read_to_string(root.join("etc/passwd"))
        .expect("passwd")
        .contains("alice:"));

    let base = module.probe().expect("probe groups");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "users.tab", &json!({"tab": "Groups"}))
        .expect("groups tab");
    let primary_root = module
        .invoke(&mut draft, "groups.delete_request", &json!({"name": "root"}))
        .expect_err("root group delete rejected");
    assert_eq!(primary_root.code, ErrorCode::Validation);
    module
        .invoke(&mut draft, "groups.select", &json!({"name": "+ New group"}))
        .expect("new group");
    module
        .invoke(&mut draft, "groups.configure", &json!({"name": "staff", "gid": 2000}))
        .expect("configure group");
    let plan = module.plan(&base, &draft).expect("plan group add");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare group add");
    module.apply(&draft, &plan.steps, &prepared).expect("apply group add");
    let base = module.probe().expect("probe after group");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "groups.delete_request", &json!({"name": "staff"}))
        .expect("request group delete");
    let view = module.view(&draft, "users").expect("group confirm view");
    assert!(find_node(&view.nodes, "groups_delete_dialog").is_some());
    assert!(find_node(&view.nodes, "groups_delete_yes").is_some());
    assert!(find_node(&view.nodes, "groups_delete_no").is_some());
    let _ = std::fs::remove_dir_all(&root);
}

fn add_user_for_group_test(root: &Path) {
    let mut module = UsersModule::new(LiveUsersBackend::at(root));
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "users.select", &json!({"name": "+ New user"}))
        .expect("select new");
    module
        .invoke(
            &mut draft,
            "users.configure",
            &json!({
                "name": "alice",
                "uid": 1000,
                "primary_group": "+ Create matching group",
                "shell": "/usr/bin/rsh",
                "password": "secret",
                "password_confirm": "secret"
            }),
        )
        .expect("configure");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
}

#[test]
fn add_edit_delete_validation_apply_and_compensation_roundtrip() {
    let root = temp_root("roundtrip");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let before_files = snapshot_files(&root);
    let base = module.probe().expect("probe");
    let before_revision = base.revision.clone();
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "users.action",
            &json!({
                "operation": "add",
                "name": "alice",
                "password": "super-secret",
                "autologin": true
            }),
        )
        .expect("invoke add");
    assert!(module.validate(&draft).expect("validate").valid);
    let plan = module.plan(&base, &draft).expect("plan");
    let plan_text = serde_json::to_string(&plan).expect("json");
    assert!(!plan_text.contains("super-secret"));
    assert_eq!(plan.steps.len(), 1);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let passwd = std::fs::read_to_string(root.join("etc/passwd")).expect("passwd");
    assert!(passwd.contains("alice:x:1000:1000::/home/alice:/usr/bin/rsh"));
    let shadow = std::fs::read_to_string(root.join("etc/shadow")).expect("shadow");
    assert!(shadow.contains("alice:$6$"));
    assert!(!shadow.contains("super-secret"));
    assert!(root.join("home/alice").is_dir());
    let autologin =
        std::fs::read_to_string(root.join("etc/raven/autologin.toml")).expect("autologin");
    assert!(autologin.contains("alice"));
    let after = module.probe().expect("after");
    assert_ne!(after.revision, before_revision);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(snapshot_files(&root), before_files);

    let mut duplicate = after.persistent.clone();
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "delete", "name": "root"}),
        )
        .expect_err("root delete rejected");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "add", "name": "bad/name", "password": "x"}),
        )
        .expect_err("invalid name");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "add", "name": "bob"}),
        )
        .expect_err("missing password");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "add", "name": "bob", "password": "x", "extra": 1}),
        )
        .expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::Validation);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn external_change_updates_revision_and_missing_database_is_reported() {
    let root = temp_root("external");
    let module = UsersModule::new(LiveUsersBackend::at(&root));
    let first = module.probe().expect("probe").revision;
    std::fs::write(
        root.join("etc/passwd"),
        "root:x:0:0:changed:/root:/usr/bin/rsh\n",
    )
    .expect("external edit");
    let second = module.probe().expect("probe").revision;
    assert_ne!(first, second);
    let missing = temp_root("missing");
    std::fs::remove_file(missing.join("etc/passwd")).expect("remove");
    let module = UsersModule::new(LiveUsersBackend::at(&missing));
    let error = module.probe().expect_err("missing passwd");
    assert_eq!(error.code, ErrorCode::Unavailable);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&missing);
}

#[test]
fn busy_account_lock_is_reported() {
    let root = temp_root("busy");
    std::fs::write(root.join("etc/.pwd.lock"), "other-writer\n").expect("lock");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "users.action",
            &json!({"operation": "add", "name": "locked", "password": "x"}),
        )
        .expect("stage");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("busy lock");
    assert_eq!(error.code, ErrorCode::Busy);
    let _ = std::fs::remove_dir_all(&root);
}
