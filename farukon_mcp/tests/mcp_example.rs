//! The tracked MCP registration template and the machine-local copy it documents.
//!
//! `.kimi-code/mcp.example.json` is committed: it carries the farukon entry with a
//! relative `cwd` placeholder and runs the checked-in Node launcher. The real
//! registration, `.kimi-code/mcp.json`, is machine-local (it names an absolute
//! repository path) and gitignored; when it is present this test checks that the
//! farukon entry points at this repository and carries no secret. Other client
//! servers may live next to it (this machine also registers Chrome DevTools), so
//! only the farukon entry is constrained — every other entry is left as its own
//! client owns it.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// The repository root: the parent of this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate directory has a parent")
        .to_path_buf()
}

/// Parses one JSON document, naming the path on failure.
fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()))
}

/// Asserts the shared shape of the farukon registration entry.
fn assert_farukon_shape(farukon: &Value) {
    assert_eq!(farukon["command"], "node", "{farukon}");
    let args: Vec<&str> = farukon["args"]
        .as_array()
        .expect("args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(args, [".kimi-code/farukon-mcp-launcher.js"], "{farukon}");
    // The registration never carries a secret.
    let text = serde_json::to_string(farukon).expect("serialised");
    for signing in ["TOKEN", "PASSWORD", "SECRET", "API_KEY"] {
        assert!(
            !text.contains(signing),
            "the registration carries {signing}: {text}"
        );
    }
}

#[test]
fn the_tracked_template_parses_and_registers_farukon_with_a_relative_cwd() {
    let example = read_json(&repo_root().join(".kimi-code/mcp.example.json"));

    let servers = example["mcpServers"]
        .as_object()
        .expect("an mcpServers object");
    assert_eq!(
        servers.keys().collect::<Vec<_>>(),
        vec!["farukon"],
        "the template registers only the local farukon server: {servers:?}"
    );
    let farukon = servers
        .get("farukon")
        .expect("the template registers the farukon server");
    assert_farukon_shape(farukon);

    // The template runs the checked-in launcher, never `cargo run`: the rustup shim
    // rejects `-p` before cargo starts, so a cargo line can never work here.
    let cwd = farukon["cwd"].as_str().expect("a cwd placeholder");
    assert!(
        !Path::new(cwd).is_absolute() && !cwd.contains(":\\"),
        "the template must not name a machine-absolute path: {cwd}"
    );
}

#[test]
fn the_machine_local_registration_names_this_repository_when_present() {
    let path = repo_root().join(".kimi-code/mcp.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        // The local registration is gitignored: absent on a fresh clone.
        eprintln!(
            "skip: {} is absent (machine-local registration)",
            path.display()
        );
        return;
    };
    let local: Value = serde_json::from_str(&text).expect("the local registration is JSON");
    let servers = local["mcpServers"]
        .as_object()
        .expect("an mcpServers object");
    // Unrelated client servers may be registered next to farukon; only the farukon
    // entry is this test's contract.
    let farukon = servers
        .get("farukon")
        .unwrap_or_else(|| panic!("the local registration keeps the farukon entry: {servers:?}"));
    assert_farukon_shape(farukon);
    let expected = repo_root().to_string_lossy().replace('\\', "/");
    let cwd = farukon["cwd"]
        .as_str()
        .expect("an absolute local cwd")
        .replace('\\', "/");
    assert!(
        cwd.eq_ignore_ascii_case(&expected),
        "the local cwd is this machine's repository root: {cwd} vs {expected}"
    );
}
