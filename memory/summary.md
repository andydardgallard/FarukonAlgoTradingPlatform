<!-- code-factory-memory: summary -->
project: code
project_id: 696da31598ba
repo_path: ../FarukonAlgoTradingPlatform/code

# Farukon — long-term memory summary

## Current state
Project Farukon (Rust workspace: `farukon_core` lib, `Farukon_2` bin, `strategy_lib` cdylib, `farukon_mcp` local optimizer server; Python tools in `python/` incl. six stdlib-runnable `python/tests/` files). Version `3.4.1` (patch; single source of truth `VERSION`, mirrored in workspace Cargo.toml).

Latest run (2026-12-01, run_id 20261201-1f0ca5b9, task_type implement, branch code-factory/s0-infrastructure-20261201): restored the tracked Farukon start.sh, preserved the factory launcher as executable start_factory.sh, added the ignored local Farukon Node registration beside Chrome, corrected multi-server registration tests, and added sensitive/TSLab/materials ignore rules. Acceptance SUCCESS (3 verify MET + 2 derived), final review approve with zero open findings. Regression: 201 Rust tests, six Python suites (42 checks), strict Clippy/fmt green; real registered MCP farukon_build returned ok=true/exit_code=0. Read-only materials snapshot unchanged (no such trees present); freeze list untouched. Open backlog: 2 (weekday callback capture + implement-the-spec follow-up); 6 closed cumulatively.

Market data is gitignored — a fresh clone needs data supplied separately. `./start.sh` is the Farukon build/run script; `./start_factory.sh` (`start.cmd` on Windows) launches the factory.

## Key decisions (run of 2026-09-29)
BREAKING v3.0.0: strategy ABI — `create_strategy` takes an emission callback pair (`emitter_ctx`, `emit_signal_cb`); strategies store `SignalEmitter { ctx, cb }`; only POD crosses the FFI boundary. mimalloc is the process allocator. **Every strategy dll must be rebuilt against the current farukon_core — old dlls crash the new binary** (in v3.1.0 the DataHandlerVTable volume type changed u64->f64 — rebuild again). Reference: `strategy_lib/src/lib.rs`; contract: `farukon_core/src/event.rs`.
- mimalloc kept by owner decision; the E1 crash was fixed by the allocator-safe signal boundary, not by rebuilding dlls with mimalloc.
- Position/holding snapshots no longer clone maps per bar; deals_count is computed from live state at the end.
- `calculate_final_performance` runs for any metrics mode.
- Windows/MSVC: `~/.cargo/config.toml` [env] CXXFLAGS/CL=-utf-8 for non-ASCII paths.
- LSHADE: best individual by `fitness_direction`; 1-based iteration numbering; individual bank cleared by BankClearGuard.
- Project-local MCP (v3.4.0): exactly seven optimizer tools; strict protocol/input validation, recursive outbound redaction, canonical path confinement, bounded owned process trees and create_new fixture ownership. No global registration or experimental trading subsystem.

## Verification
- `cargo test --workspace` → 201 passed / 0 failed; `cargo test -p farukon_mcp` → 90 active / 0 failed; fresh ignored lifecycle → PASS.
- `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check` → exit 0; six Python suites green.
- Real MCP lifecycle: nonempty results, status/logs, second-run stop, temporary artifacts removed, originals unchanged.
- Global cleanup and transfer guard: no global Farukon entry, local registration valid, 628 tmp files unchanged, only declared target scope.

## Recent history
- 2026-11-27: Local optimizer MCP delivered, v3.4.0, acceptance SUCCESS and reviewer approve; backlog 2 carried.
- 2026-11-01: Log-return plots, correlation layout and configurable LSHADE stall patience, v3.3.1; 111 Rust tests.
- 2026-10-31: Real-time trading/web UI research and architecture spec; report-only review.
- 2026-10-26: Combined review and cross-repository volume-contract fixes; v3.2.0.
- 2026-09-29: Thread-scaling fix and allocator-safe strategy ABI; v3.0.0.
