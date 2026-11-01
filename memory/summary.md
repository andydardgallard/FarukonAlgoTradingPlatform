<!-- code-factory-memory: summary -->
project: code
project_id: 696da31598ba
repo_path: ../FarukonAlgoTradingPlatform/code

# Farukon — long-term memory summary

## Current state
Project Farukon (Rust workspace: `farukon_core` lib, `Farukon_2` bin, `strategy_lib` cdylib; Python tools in `python/` incl. stdlib-runnable `python/tests/`). Version `3.3.1` (minor; single source of truth `VERSION`, mirrored in workspace Cargo.toml).

Latest run (2026-11-01, run_id 20261101-85052459, task_type implement, commit 6a0033dd, branch feat/plots-lshade-stall): backlog items 1-2 resolved + LSHADE config feature. Returns plots in `python/plot_portfolio_performance.py` (main + portfolio overlay) and `python/visual.py` now show cumulative LOG returns `np.log(capital/capital.iloc[0])` with a `ratio > 0` NaN guard, axis 'Log Returns'; correlation matrix stretched to figsize (14,8) + imshow aspect=auto (post-acceptance centering fix v3.3.1 with vaccine test, owner-reported right shift removed; matplotlib, no seaborn — owner decision); LSHADE-RSP early-stop stall patience is configurable via optional `lshade_params.stall_patience` (default 100, backward compatible), `const STALL_PATIENCE` removed, the console message echoes the configured N. Acceptance SUCCESS 6 criteria (5 verify MET + 1 derived); reviewer approve at iteration 3 (2 major test-matcher findings reworked, 15/15 mutants killed); business: real run with stall_patience=5 prints "for 5 consecutive iterations", config without the field runs unchanged; rendered PNGs verified. Regression: 111 Rust tests (75+36, 2 new serde tests) + 6 python suites green, FRESH ledger. matplotlib/pandas/numpy installed to user site-packages (owner-approved; no project venv). Open backlog: 2 (weekday callback capture + implement-the-spec follow-up); 6 closed cumulatively.

Latest run (2026-10-31, run_id 20261031-8498ae36, task_type review, report-only): research + architecture spec for real-time trading and web UI delivered as `materials/DETAILED_ARCH_SPEC.md` (EN, 2094 lines) + RU reading copy. Live relay capture of the TSLab↔QUIK bus on the owner stand (`.code-factory/logs/capture/session2.log`, 78881 lines): JSONL envelope, cp1251, connect sequence, and a NEWER live QuikLua2-style command set; callback channel 34131 carried zero bytes (closed market) — event catalog stays [decompiled]. Acceptance SUCCESS 7/7 verify MET; reviewer: iteration 1 request_changes (8 major/4 minor) → rework → iteration 2 confirmed 11/12, last major fixed post-review. Regression: 109 Rust tests green, FRESH ledger. Open backlog: 4 (2 carried plot items + weekday callback capture + implement-the-spec follow-up at `.code-factory/review/fix-tasks.yaml`). Skill base created: `skill-base/` (5 skills, untracked).

Latest run (2026-10-26, run_id 20261026-3f117829, task_type implement): all 40 findings of review 20261026-2f16ea3a fixed across BOTH repos. Volume contract u64->f64 landed producer-side (schemas `double` + `file_identifier` OHL1/OHS1, roots finished with identifiers, f64 CSV parsing/resampling) and consumer-side (vendored identifier helpers; loader REJECTS legacy u64-volume buffers with a MIGRATION error; equal-length vector validation; padding bars volume 0.0). Consumer: error propagation (backtest C1, candidate gate C8 + LshadeStatsCsvGuard), portfolio PnL accounting (partial-exit basis, multi-fill accumulator, add-on carried market move), core hardening (checked_mul, sysinfo bytes, one-point curves, SIMD zero lanes, full-ParameterSet fitness cache), Visual dispatches by optimizer_type, generic volume API in both handlers, python plotting fixes, start.sh platform library selection, MA_cross date memoization. Producer: sorting+dedup, no output-dir wipe (atomic replace, aliasing rejected), thread cap honored, csv+txt case-insensitive, failures propagate with exit 1, reader validation + short-buffer guard, lib target + 40 tests, fmt/clippy clean. Acceptance SUCCESS 5/5 verify MET; reviewer approve at iteration 2 (iteration 1: 6 critical + 11 major, all reworked); business parity MATCH vs base-clone old stack (10/10 metrics, equity byte-identical); market data regenerated: 51 RTS .soa.bin+.idx (302 MB, OHS1) into `Tickers_fbs/soa/RTS`. Regression: consumer 36+73=109 Rust tests, producer 24+15+1=40, 6 python suites green. Open backlog: 0.

Previous run (2026-10-26, run_id 20261026-2f16ea3a, task_type review, report-only): combined review of farukon_v3.1.0 + csv-to-flatbuffer — verdict request_changes, 40 merged findings (critical 30, major 7, minor 3) over 4 shards, 50/50 quotes verified, run acceptance SUCCESS 5/5. Follow-up task generated at `.code-factory/review/fix-tasks.yaml` (closed by the run above).

Note: market data now lives in `Tickers_fbs/soa/RTS/` (f64 volumes, converted this run; old CNY/Si deleted by the owner and committed as deletions). Data files are gitignored — a fresh clone needs the data copied in. The local start.sh on disk is the factory launcher; the tracked start.sh is the Farukon build/run script.


## Key decisions (run of 2026-09-29)
BREAKING v3.0.0: strategy ABI — `create_strategy` takes an emission callback pair (`emitter_ctx`, `emit_signal_cb`); strategies store `SignalEmitter { ctx, cb }`; only POD crosses the FFI boundary. mimalloc is the process allocator. **Every strategy dll must be rebuilt against the current farukon_core — old dlls crash the new binary** (in v3.1.0 the DataHandlerVTable volume type changed u64->f64 — rebuild again). Reference: `strategy_lib/src/lib.rs`; contract: `farukon_core/src/event.rs`.
- mimalloc kept by owner decision; the E1 crash (mimalloc exe + old dlls) was fixed by redesigning the signal boundary (allocator-safe callback), NOT by rebuilding dlls with mimalloc (disproven empirically).
- Position/holding snapshots no longer clone maps per bar (empty maps; no readers exist — grep-verified); deals_count is computed from live state at the end.
- `calculate_final_performance` runs for any metrics mode (was Offline only) — hence Max_Drawdown_DateTime for Grid/GA/realtime.
- Windows/MSVC: `~/.cargo/config.toml` [env] CXXFLAGS/CL=-utf-8 — otherwise libmimalloc-sys does not build with a Cyrillic user path.
- LSHADE: best individual by `fitness_direction`; 1-based iteration numbering; individual bank cleared by BankClearGuard (from run 2026-09-10, still current).

## Verification
- `cargo test --workspace` → 111 passed / 0 failed (baseline of run 20261101-85052459); `cargo clippy --workspace` → 0/0; `cargo fmt --check` → exit 0.
- Benchmarks 1m arc 16thr and 2m arc 32thr: checker `.code-factory/scripts_run/bench_check.py {1m|2m}` exit 0 (speedup + metric parity).
- E1 probe (1 candidate 1m, mimalloc + new ABI): EXIT=0, full run 1169.9 s.

## Recent history
- 2026-10-26: Combined review farukon+csv-to-flatbuffer (run 20261026-2f16ea3a) — request_changes, 40 findings (volume u64/f64 contract break confirmed), fix-tasks.yaml generated, backlog 0 → 1.
- 2026-10-26: Fix run (run 20261026-aefd4f09) — 29 findings + owner A-D, approve iter 4, v3.1.0, backlog 1 -> 0.
- 2026-10-26: Pre-publication whole-repo review (run 20261026-b300cde5) — request_changes, 29 findings (17 critical), fix-tasks.yaml generated, backlog 0 → 1.
- 2026-09-29: Thread-scaling fix (run 20260929-f24b5e53) — success, v3.0.0 (major, ABI break), 6.13x/12.12x on benchmarks, backlog 2 → 0.
- 2026-09-29: Thread-scaling review (run 20260929-b81785fd) — root cause found, fix_task.yaml created, DEGRADED accepted (the review changed no code).
- 2026-09-10: LSHADE rework + cache + handlers — success, 34 tests, e2e run, review approve, v2.1.0.
