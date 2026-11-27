//! A deliberately failing probe that prints secret-shaped text.
//!
//! It is `#[ignore]`d so the suite stays green; `farukon_cargo_test` runs it with
//! `ignored: true` and the MCP server must return its panic output with every
//! secret-shaped value replaced by `<redacted>`. Nothing of the kind is ever
//! printed by a passing test, which is why this probe exists at all.
//!
//! Every value here is synthetic. The probe prints:
//! * a `password=…` assignment, which the signing pass redacts;
//! * the value of `FARUKON_MCP_SYNTHETIC_TOKEN`, whose name carries the `TOKEN`
//!   sign, so the configured-value scrub redacts it wherever it appears — even
//!   without a signing key next to it.
//!
//! Run it through the server:
//! `cargo test -p farukon_mcp --test stdio_tools -- --ignored --nocapture`

/// Panics with the synthetic secrets so the redaction passes are exercised.
#[test]
#[ignore = "run through farukon_cargo_test to prove output redaction"]
fn emits_secret_shaped_text() {
    let token = std::env::var("FARUKON_MCP_SYNTHETIC_TOKEN").unwrap_or_default();
    panic!("upstream failure: password=hunter2secret raw environment value: {token}");
}
