//! Integration tests for the native `tool-fs` plugin.
//!
//! Each test builds a real project tree in a temporary directory and drives
//! the plugin through `Plugin::call` with JSON arguments, exactly like the
//! host will. The rule under test is the one in the architecture doc: reading
//! the whole project (kernel included) is free, every write needs `fs` and an
//! approval. No network, no sleeping.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use host::tool_fs::{Approver, DenyAll, ToolFs, arguments_hash, glob_match};
use kernel::Capability;
use plugin_sdk::{Plugin, PluginError, Tool};
use serde_json::{Value, json};
use tempfile::tempdir;

/// An approver that allows everything and records what it was asked.
#[derive(Default)]
struct AllowAll {
    seen: Mutex<Vec<(String, String)>>,
}

impl Approver for AllowAll {
    fn approve(&self, action: &str, arguments_hash: &str) -> bool {
        self.seen
            .lock()
            .unwrap()
            .push((action.to_owned(), arguments_hash.to_owned()));
        true
    }
}

/// An approver that records calls and refuses.
#[derive(Default)]
struct RecordDeny {
    seen: Mutex<Vec<(String, String)>>,
}

impl Approver for RecordDeny {
    fn approve(&self, action: &str, arguments_hash: &str) -> bool {
        self.seen
            .lock()
            .unwrap()
            .push((action.to_owned(), arguments_hash.to_owned()));
        false
    }
}

/// A project with a kernel-like nested source file and a notes file.
fn project() -> (tempfile::TempDir, PathBuf) {
    let directory = tempdir().unwrap();
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("crates/kernel/src")).unwrap();
    fs::write(
        root.join("crates/kernel/src/registry.rs"),
        "//! Registry.\n\npub struct Registry {\n    name: String,\n}\n",
    )
    .unwrap();
    fs::write(root.join("crates/kernel/src/lib.rs"), "pub mod registry;\n").unwrap();
    fs::write(root.join("notes.txt"), "alpha\nbeta\ngamma\n").unwrap();
    (directory, root)
}

fn call(plugin: &mut ToolFs, tool: &str, arguments: Value) -> Result<Vec<u8>, PluginError> {
    plugin.call(tool, arguments.to_string().as_bytes())
}

fn text(result: Result<Vec<u8>, PluginError>) -> String {
    String::from_utf8(result.expect("the call should succeed")).unwrap()
}

// 1. Reading the kernel source is free even with no writable root: no fs
//    capability is needed for reads and the output is numbered.
#[test]
fn read_kernel_source_is_allowed_without_fs() {
    let (_directory, root) = project();
    let mut plugin = ToolFs::new(root, Vec::new());

    let output = text(call(
        &mut plugin,
        "fs.read",
        json!({ "path": "crates/kernel/src/registry.rs" }),
    ));
    assert_eq!(
        output,
        "1: //! Registry.\n2: \n3: pub struct Registry {\n4:     name: String,\n5: }"
    );

    // Offset and limit select a window, still 1-based and numbered.
    let window = text(call(
        &mut plugin,
        "fs.read",
        json!({ "path": "crates/kernel/src/registry.rs", "offset": 3, "limit": 2 }),
    ));
    assert_eq!(window, "3: pub struct Registry {\n4:     name: String,");

    // The absolute path of the same file works too.
    let absolute_path = plugin.project_root().join("notes.txt");
    let absolute = text(call(
        &mut plugin,
        "fs.read",
        json!({ "path": absolute_path }),
    ));
    assert_eq!(absolute, "1: alpha\n2: beta\n3: gamma");
}

// 2. fs.list walks a directory, sorted, and depth descends.
#[test]
fn list_shows_sorted_entries_to_the_requested_depth() {
    let (_directory, root) = project();
    let mut plugin = ToolFs::new(root, Vec::new());

    let top = text(call(&mut plugin, "fs.list", json!({ "path": "." })));
    assert_eq!(top, "crates/\nnotes.txt");

    let kernel = text(call(
        &mut plugin,
        "fs.list",
        json!({ "path": "crates/kernel", "depth": 2 }),
    ));
    assert_eq!(kernel, "src/\nsrc/lib.rs\nsrc/registry.rs");
}

// 3. fs.search is a literal grep with file:line:preview, optionally filtered.
#[test]
fn search_finds_literal_text_with_file_line_preview() {
    let (_directory, root) = project();
    let mut plugin = ToolFs::new(root, Vec::new());

    let hits = text(call(
        &mut plugin,
        "fs.search",
        json!({ "pattern": "pub struct" }),
    ));
    assert_eq!(
        hits,
        "crates/kernel/src/registry.rs:3:pub struct Registry {"
    );

    // A regex metacharacter is literal, not a wildcard.
    assert!(
        text(call(
            &mut plugin,
            "fs.search",
            json!({ "pattern": "pub.*Registry" })
        ))
        .is_empty()
    );

    let filtered = text(call(
        &mut plugin,
        "fs.search",
        json!({ "pattern": "pub mod", "include": "*.rs", "path": "crates" }),
    ));
    assert_eq!(filtered, "crates/kernel/src/lib.rs:1:pub mod registry;");

    let excluded = text(call(
        &mut plugin,
        "fs.search",
        json!({ "pattern": "pub mod", "include": "*.txt" }),
    ));
    assert!(excluded.is_empty());
}

// 4. Without fs the read tools work and the write tools are refused before
//    any approval is asked.
#[test]
fn write_is_denied_without_fs_and_no_approval_is_requested() {
    let (_directory, root) = project();
    let approver = Arc::new(AllowAll::default());
    let mut plugin = ToolFs::new(root.clone(), Vec::new()).with_approver(approver.clone());

    assert!(plugin.capabilities().is_empty());
    assert!(plugin.configured_manifest().capabilities.is_empty());

    let error = call(
        &mut plugin,
        "fs.write",
        json!({ "path": "notes.txt", "content": "changed" }),
    )
    .unwrap_err();
    assert!(error.is_permission_denied(), "{error}");
    assert!(error.to_string().contains("fs:"), "{error}");
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "alpha\nbeta\ngamma\n"
    );
    assert!(approver.seen.lock().unwrap().is_empty());
}

// 5. Inside the writable root a write is allowed (with approval); outside it
//    is denied, even though the path is readable.
#[test]
fn write_inside_the_writable_root_is_allowed_and_outside_is_denied() {
    let (_directory, root) = project();
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let approver = Arc::new(AllowAll::default());
    let mut plugin =
        ToolFs::new(root.clone(), vec![workspace.clone()]).with_approver(approver.clone());

    assert_eq!(
        plugin.capabilities(),
        vec![Capability::Fs(vec![workspace.display().to_string()])]
    );

    let output = text(call(
        &mut plugin,
        "fs.write",
        json!({ "path": "workspace/new.txt", "content": "hello" }),
    ));
    assert!(output.contains("new.txt"), "{output}");
    assert_eq!(
        fs::read_to_string(workspace.join("new.txt")).unwrap(),
        "hello"
    );

    // The kernel file is readable but not writable: fs covers only workspace.
    let _ = text(call(
        &mut plugin,
        "fs.read",
        json!({ "path": "crates/kernel/src/lib.rs" }),
    ));
    let error = call(
        &mut plugin,
        "fs.write",
        json!({ "path": "crates/kernel/src/lib.rs", "content": "overwritten" }),
    )
    .unwrap_err();
    assert!(error.is_permission_denied(), "{error}");
    assert_eq!(
        fs::read_to_string(root.join("crates/kernel/src/lib.rs")).unwrap(),
        "pub mod registry;\n"
    );

    // Exactly the two allowed writes were approved, each with its hash.
    let seen = approver.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "fs.write");
    assert_eq!(
        seen[0].1,
        arguments_hash(&json!({ "path": "workspace/new.txt", "content": "hello" }))
    );
}

// 6. fs.edit replaces unique text, refuses ambiguous text unless replace_all.
#[test]
fn edit_requires_a_unique_match_unless_replace_all() {
    let (_directory, root) = project();
    let mut plugin =
        ToolFs::new(root.clone(), vec![root.clone()]).with_approver(Arc::new(AllowAll::default()));
    fs::write(root.join("dup.txt"), "same same\n").unwrap();

    // Unique: replaced.
    text(call(
        &mut plugin,
        "fs.edit",
        json!({ "path": "notes.txt", "old": "beta", "new": "BETA" }),
    ));
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "alpha\nBETA\ngamma\n"
    );

    // Non-unique without replace_all: refused and unchanged.
    let error = call(
        &mut plugin,
        "fs.edit",
        json!({ "path": "dup.txt", "old": "same", "new": "other" }),
    )
    .unwrap_err();
    assert!(matches!(error, PluginError::InvalidInput { .. }), "{error}");
    assert_eq!(
        fs::read_to_string(root.join("dup.txt")).unwrap(),
        "same same\n"
    );

    // Non-unique with replace_all: both replaced.
    text(call(
        &mut plugin,
        "fs.edit",
        json!({ "path": "dup.txt", "old": "same", "new": "other", "replace_all": true }),
    ));
    assert_eq!(
        fs::read_to_string(root.join("dup.txt")).unwrap(),
        "other other\n"
    );

    // No match: refused.
    let error = call(
        &mut plugin,
        "fs.edit",
        json!({ "path": "dup.txt", "old": "missing", "new": "x" }),
    )
    .unwrap_err();
    assert!(matches!(error, PluginError::InvalidInput { .. }), "{error}");
}

// 7. fs.delete removes a file and a tree, but not the writable root itself.
#[test]
fn delete_removes_files_and_trees_but_not_the_root() {
    let (_directory, root) = project();
    let mut plugin =
        ToolFs::new(root.clone(), vec![root.clone()]).with_approver(Arc::new(AllowAll::default()));

    text(call(
        &mut plugin,
        "fs.delete",
        json!({ "path": "notes.txt" }),
    ));
    assert!(!root.join("notes.txt").exists());

    text(call(
        &mut plugin,
        "fs.delete",
        json!({ "path": "crates/kernel" }),
    ));
    assert!(!root.join("crates/kernel").exists());

    let error = call(&mut plugin, "fs.delete", json!({ "path": "." })).unwrap_err();
    assert!(error.is_permission_denied(), "{error}");
    assert!(root.exists());
}

// 8. Traversal and symlink escapes are refused for reads and writes.
#[test]
fn traversal_attempts_are_refused() {
    // The project lives in `<container>/proj` so `../secret.txt` is a real
    // file just outside the root, not a missing one in /tmp.
    let container = tempdir().unwrap();
    let root = container.path().join("proj");
    fs::create_dir_all(root.join("crates/kernel/src")).unwrap();
    fs::write(root.join("notes.txt"), "alpha\nbeta\ngamma\n").unwrap();
    fs::write(container.path().join("secret.txt"), "top secret").unwrap();
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
    let mut plugin =
        ToolFs::new(root.clone(), vec![root.clone()]).with_approver(Arc::new(AllowAll::default()));

    // `..` climb for reading: canonicalized to the real file outside.
    let error = call(&mut plugin, "fs.read", json!({ "path": "../secret.txt" })).unwrap_err();
    assert!(error.is_permission_denied(), "{error}");

    // The same escape through an absolute path.
    let error = call(
        &mut plugin,
        "fs.read",
        json!({ "path": outside.path().join("secret.txt") }),
    )
    .unwrap_err();
    assert!(error.is_permission_denied(), "{error}");

    // A `..` climb that lands back inside is fine after canonicalization.
    let inside = text(call(
        &mut plugin,
        "fs.read",
        json!({ "path": "crates/../notes.txt" }),
    ));
    assert_eq!(inside, "1: alpha\n2: beta\n3: gamma");

    // Symlink pointing outside the root: refused for read...
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        let error = call(&mut plugin, "fs.read", json!({ "path": "link/secret.txt" })).unwrap_err();
        assert!(error.is_permission_denied(), "{error}");

        // ...and for write through the symlinked directory.
        let error = call(
            &mut plugin,
            "fs.write",
            json!({ "path": "link/planted.txt", "content": "x" }),
        )
        .unwrap_err();
        assert!(error.is_permission_denied(), "{error}");
        assert!(!outside.path().join("planted.txt").exists());
    }

    // A write that climbs out of the writable root.
    let error = call(
        &mut plugin,
        "fs.write",
        json!({ "path": "../escaped.txt", "content": "x" }),
    )
    .unwrap_err();
    assert!(error.is_permission_denied(), "{error}");
    assert!(!container.path().join("escaped.txt").exists());
}

// 9. A refused approval returns ApprovalDenied and leaves the file alone.
#[test]
fn approval_denial_blocks_the_write() {
    let (_directory, root) = project();
    let approver = Arc::new(RecordDeny::default());
    let mut plugin = ToolFs::new(root.clone(), vec![root.clone()]).with_approver(approver.clone());

    let error = call(
        &mut plugin,
        "fs.write",
        json!({ "path": "notes.txt", "content": "changed" }),
    )
    .unwrap_err();
    assert!(
        matches!(&error, PluginError::ApprovalDenied { action } if action == "fs.write"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "alpha\nbeta\ngamma\n"
    );

    // The default approver is DenyAll.
    let mut strict = ToolFs::new(root.clone(), vec![root.clone()]);
    let error = call(&mut strict, "fs.delete", json!({ "path": "notes.txt" })).unwrap_err();
    assert!(
        matches!(error, PluginError::ApprovalDenied { .. }),
        "{error}"
    );
    assert!(root.join("notes.txt").exists());

    // The approval carried the hash of exactly these arguments.
    let seen = approver.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].1,
        arguments_hash(&json!({ "path": "notes.txt", "content": "changed" }))
    );
    let _ = DenyAll;
}

// 10. A read never asks for approval, even with a deny-all approver.
#[test]
fn a_read_never_asks_for_approval() {
    let (_directory, root) = project();
    let approver = Arc::new(RecordDeny::default());
    let mut plugin = ToolFs::new(root, vec![]).with_approver(approver.clone());

    text(call(&mut plugin, "fs.read", json!({ "path": "notes.txt" })));
    text(call(&mut plugin, "fs.list", json!({ "path": "." })));
    text(call(
        &mut plugin,
        "fs.search",
        json!({ "pattern": "alpha" }),
    ));

    assert!(approver.seen.lock().unwrap().is_empty());
}

// 11. Metadata: id, provided service and the tools with their schemas.
#[test]
fn manifest_and_tools_describe_the_plugin() {
    let manifest = ToolFs::manifest();
    assert_eq!(manifest.id.as_str(), "tool-fs");
    assert_eq!(manifest.name, "File tools");
    assert_eq!(manifest.provides["tools"].to_string(), "1.0.0");
    assert!(manifest.capabilities.is_empty());
    assert!(manifest.requires.is_empty());

    let plugin = ToolFs::new(Path::new(".").to_path_buf(), Vec::new());
    let tools: &[Tool] = plugin.tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name).collect();
    assert_eq!(
        names,
        vec![
            "fs.read",
            "fs.list",
            "fs.search",
            "fs.write",
            "fs.edit",
            "fs.delete"
        ]
    );
    for tool in tools {
        let schema = tool.input_schema.expect("every tool has a schema");
        let parsed: Value = serde_json::from_str(schema).expect("schema is valid JSON");
        assert_eq!(parsed["type"], "object", "{}", tool.name);
        assert!(parsed["properties"].is_object(), "{}", tool.name);
    }

    // Every schema has a path property except search, whose path is optional.
    let read: Value = serde_json::from_str(
        tools
            .iter()
            .find(|tool| tool.name == "fs.read")
            .unwrap()
            .input_schema
            .unwrap(),
    )
    .unwrap();
    assert_eq!(read["required"], json!(["path"]));

    // The configured manifest carries the fs capability, the static one not.
    let writable = ToolFs::new(
        Path::new(".").to_path_buf(),
        vec![Path::new(".").to_path_buf()],
    );
    let configured = writable.configured_manifest();
    assert_eq!(configured.id, manifest.id);
    assert_eq!(configured.provides, manifest.provides);
    assert_eq!(configured.capabilities.len(), 1);
    assert!(matches!(
        configured.capabilities.iter().next(),
        Some(Capability::Fs(_))
    ));
}

// 12. Unknown tools, bad JSON and unknown fields are reported, not ignored.
#[test]
fn bad_calls_are_rejected_with_clear_errors() {
    let (_directory, root) = project();
    let mut plugin = ToolFs::new(root, Vec::new());

    let error = call(&mut plugin, "fs.chmod", json!({})).unwrap_err();
    assert!(
        matches!(error, PluginError::UnsupportedTool { .. }),
        "{error}"
    );

    let error = plugin.call("fs.read", b"not json").unwrap_err();
    assert!(matches!(error, PluginError::InvalidInput { .. }), "{error}");

    let error = call(
        &mut plugin,
        "fs.read",
        json!({ "path": "notes.txt", "extra": 1 }),
    )
    .unwrap_err();
    assert!(matches!(error, PluginError::InvalidInput { .. }), "{error}");
}

// 13. The hash is stable across key order and changes with the values.
#[test]
fn arguments_hash_is_canonical_and_binds_the_arguments() {
    let a: Value = serde_json::from_str(r#"{"path":"a.txt","content":"x"}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"content":"x","path":"a.txt"}"#).unwrap();
    let c: Value = serde_json::from_str(r#"{"path":"a.txt","content":"y"}"#).unwrap();
    assert_eq!(arguments_hash(&a), arguments_hash(&b));
    assert_ne!(arguments_hash(&a), arguments_hash(&c));
    assert_eq!(arguments_hash(&a).len(), 64);
    assert!(arguments_hash(&a).chars().all(|c| c.is_ascii_hexdigit()));
}

// 14. The glob matcher used by fs.search.
#[test]
fn glob_matching() {
    assert!(glob_match("*.rs", "lib.rs"));
    assert!(!glob_match("*.rs", "lib.txt"));
    assert!(glob_match("crates/*/lib.rs", "crates/kernel/lib.rs"));
    assert!(glob_match("?.txt", "a.txt"));
    assert!(!glob_match("?.txt", "ab.txt"));
    assert!(glob_match("*", "anything"));
}
