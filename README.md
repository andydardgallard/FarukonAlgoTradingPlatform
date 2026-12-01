# 🚀 Farukon Algo Trading Platform v3.4.1
<!-- code-factory-version: 3.4.1 -->

**Ultra-Fast, Low-Latency, Event-Driven Algorithmic Trading Engine**

Farukon is a high-performance, Rust-based algorithmic trading platform designed for **ultra-low-latency backtesting and multi-strategy optimization** with **simulated order execution**. Built **with zero-copy FlatBuffers, SIMD-accelerated calculations, and a multi-threaded event-driven architecture,** Farukon enables researchers and traders to prototype, test, and validate strategies with minimal overhead.

> ⚠️ **Scope**: execution is **simulated only** (`SimulatedExecutionHandler`). Live/real-time trading against a broker or exchange is **not implemented**; every run replays historical market data.

The platform supports dynamic strategy loading via `.dll`/`.so`/`.dylib` libraries, grid search, genetic algorithm and LSHADE-RSP optimization, margin-aware position sizing, and per-bar performance tracking.

 ## 🚀 Key Features

* ✅ **Event-Driven Architecture**: Decouples data, strategy, portfolio, and execution for maximum modularity and speed.
* ✅ **Zero-Copy Data Access**: Uses FlatBuffers + `mmap` for memory-mapped OHLCV data — no copying, no allocations.
* ✅ **Structure-of-Arrays (SOA) Format**: Data is stored and processed in SOA format (`[open1, open2, ...], [high1, high2, ...]`), which is **optimized for SIMD operations** and cache-friendly access
* ✅ **SIMD Optimization**: Leverages the `wide` crate for vectorized computations on indicators, returns, and drawdowns.
* ✅ **Multi-Threading**: Full parallelization across strategies, data loading, and optimization (up to 128+ threads).
* ✅ **Dynamic Strategy Loading**: Compile strategies as shared libraries (`cdylib`) and load them at runtime — no recompilation needed.
* ✅ **Multi-Strategy & Multi-Asset Support**: Run independent strategies on different instruments simultaneously.
* ✅ **Advanced Optimization**: Grid Search and Genetic Algorithm optimizers with composite fitness functions.
* ✅ **Margin & Risk Management**: Automatic position sizing, margin call detection, and forced liquidation.
* ✅ **JSON Configuration**: All settings are externally configurable — ideal for automated experimentation.

## 🎯 Design Philosophy: Fast & Event-Driven

1. **Event-driven correctness model.** The engine makes a single FIFO pass over a unified,
   pre-resampled timeline: a new bar on any symbol is a MARKET event that triggers the
   strategy's `calculate_signals`, then SIGNAL → ORDER → FILL → portfolio update
   (`Farukon_2/src/backtest.rs`). Strategies are bar-event handlers: they see every bar of
   every symbol in order and react to any instrument at any moment. This model is fixed —
   changes must preserve event semantics.
2. **Speed as a constraint, not an afterthought.** Zero-copy SOA data access, SIMD metrics,
   per-candidate isolation, rayon-parallel optimizers. The per-bar hot path must stay
   allocation-light (no per-bar heap churn, no repeated FFI symbol resolution, no re-parsing
   of immutable metadata). Performance work must never convert the event model into a
   batch/vectorized one — optimize inside the event semantics, not around them.

## 📦 Project Structure
```
FarukonAlgoTradingPlatform/
├── Farukon_2_0/ # Main backtesting executable
│ ├── src/
│ │ ├── main.rs # Entry point
│ │ ├── cli.rs # CLI parser
│ │ ├── backtest.rs # Core backtesting loop
│ │ ├── execution.rs # Simulated execution engine
│ │ ├── optimizers.rs # Grid Search & Genetic Algorithm
│ │ ├── portfolio.rs # Portfolio & risk management
│ │ ├── risks.rs # Margin call logic
│ │ ├── strategy_loader.rs # Dynamic .dylib loader
│ │ └── data_engine/ # Data handling and storage module
│ │ ├── mod.rs # Module declaration
│ │ ├── data_handler.rs # Zero-copy SOA data handler (implements DataHandler trait)
│ │ ├── global_data_storage.rs # Centralized store for pre-resampled SOA data
│ │ ├── ohlcv_soa_generated.rs # FlatBuffer generated code (SOA format)
│ │ └── utils.rs # Helper functions for data loading, resampling, and alignment
│ └── Cargo.toml
├── farukon_core/ # Shared core library
│ ├── src/
│ │ ├── event.rs # Event system (MARKET, SIGNAL, ORDER, FILL)
│ │ ├── data_handler.rs # DataHandler trait definition
│ │ ├── execution.rs # ExecutionHandler trait
│ │ ├── portfolio.rs # Position, Holding, Equity state
│ │ ├── performance.rs # SIMD-backed metrics (APR, DD, Recovery)
│ │ ├── indicators.rs # SMA, etc. (can use SOA data efficiently)
│ │ ├── instruments_info.rs # Instrument metadata
│ │ ├── commission_plans.rs # Commission rules
│ │ ├── settings.rs # Config parsing & validation
│ │ ├── optimization.rs # Grid + GA logic
│ │ ├── pos_sizers.rs # MPR, fixed_ratio, etc.
│ │ ├── utils.rs # Helpers
│ │ └── lib.rs # Public API
│ └── Cargo.toml
├── strategy_lib/ # Example strategy (Moving Average Cross)
│ ├── src/
│ │ └── lib.rs # Compiled as cdylib → libstrategy_lib.dylib
│ └── Cargo.toml
├── farukon_mcp/ # Project-local MCP server (stdio JSON-RPC, seven optimizer tools)
│ ├── src/
│ │ ├── main.rs # stdio server: five methods, run registry, shutdown
│ │ ├── jsonrpc.rs # Newline-delimited JSON-RPC 2.0 framing and typed errors
│ │ ├── process.rs # Bounded, spawn-owned child processes and redaction
│ │ └── tools.rs # The seven tools and their closed argument schemas
│ └── Cargo.toml
├── .kimi-code/ # MCP registration: launcher + mcp.example.json (committed) / mcp.json (local)
├── Tickers/ # Market data directory (FlatBuffers .soa.bin/.idx files)
├── Portfolios/ # Strategy configuration files (.json)
├── commission_plans.json # Commission structure per exchange
├── instruments_info.json # Contract metadata (margin, step, expiration)
├── LICENSE
├── USER_MANUAL.md
└── README.md
```
> 💡 **Note**: The [csv-to-flatbuffer](https://github.com/andydardgallard/csv-to-flatbuffer) utility (see below) generates `.bin` and `.idx` files for the `Tickers/` directory.

## 🛠 Getting Started

1. **Prerequisites**: Install [Rust 1.85+](https://rust-lang.org/tools/install/) — every crate in the
   workspace uses the Rust 2024 edition, which was stabilized in Rust 1.85, so older toolchains
   cannot build it.
2. **Clone the Repository:**
   ```bash
   git clone https://github.com/andydardgallard/FarukonAlgoTradingPlatform.git
   cd FarukonAlgoTradingPlatform
   ```
3. **Build the Project**:
   ```bash
   cargo build --release
   ```
4. **Prepare Market Data**
Place your OHLCV data in the `Tickers/` directory as FlatBuffer `soa.bin` + `soa.idx` files. These files store data in the **Structure-of-Arrays (SOA) format**.
> ✅ Generate these files using our companion tool:
>
> 🔗 [csv-to-flatbuffer](https://github.com/andydardgallard/csv-to-flatbuffer)
>
> High-performance tool to convert CSV/TXT financial tick/OHLCV data into FlatBuffer SOA binary format for ultra-fast backtesting.
* ✅ Zero-copy reading via mmap
* ✅ Multi-threaded conversion
* ✅ Resampling to 1/2/3/4/5min, 1d
* ✅ Fast random access via .idx index
* ✅ Stores data in SOA format for SIMD optimization
> 
> Example:
> ```bash
> cargo run --release -- \
>    -i ./Tickers/FBS/Si \
>    -o ./Tickers/FBS/Si/Si-12.23.bin \
>    -t 8 \
>    -r 4min
> ```

5. **Configure Strategy**
   Edit `Portfolios/Debug_Portfolio.json` (see Configuration section below).
6. **Run the Backtester**
   ```bash
   cargo run --release -- --config Portfolios/Debug_Portfolio.json
   ```

## ⚙️ Configuration (JSON Settings)

All behavior is controlled via a single JSON config file passed with `--config`.

**Top-Level Object**
```json
{
  "common": { ... },
  "portfolio": { ... }
}
```
`common` **(Object): Global Settings**
* `mode` (String): Operational mode. Valid values: `"Debug"`, `"Optimize"`, `"Visual"`.
* `initial_capital` (float): Starting capital for the entire portfolio, in base currency (e.g., USD). No need to sum strategy weights to 1.0 — unused capital remains in cash.
`portfolio` **(Object): Strategy Definitions**

A map where keys are unique strategy IDs (e.g., `"Strategy_1"`), and values are strategy configurations.

**Strategy Configuration** (`portfolio.<strategy_id>`)
```json
{
  "threads": 8,
  "strategy_name": "MovingAverageCrossStrategy",
  "strategy_path": "target/release/strategy_lib.dll",
  "strategy_weight": 1.0,
  "slippage": [0.005],
  "data": { ... },
  "symbols": ["Si-12.23", "Si-3.24"],
  "strategy_params": { ... },
  "pos_sizer_params": { ... },
  "margin_params": { ... },
  "portfolio_settings_for_strategy": { ... },
  "optimizer_type": "Grid_Search"
}
```

* `threads` (int, optional): Number of CPU threads to use for this strategy’s calculations. Defaults to `num_cpus::get()`.
✅ Fully multi-threaded: Each strategy runs independently in its own thread pool.
* `strategy_name` (string): Name of the strategy class (e.g., `MovingAverageCrossStrategy`). Must match the exported symbol in the strategy library.
* `strategy_path` (string): Path to the compiled dynamic library. The file name is platform-specific: Cargo emits `strategy_lib.dll` on Windows/MSVC, `libstrategy_lib.so` on Linux and `libstrategy_lib.dylib` on macOS — edit the example above to match your platform.
* `strategy_weight` (float): Proportion of `initial_capital` allocated to this strategy. Unused capital remains in cash — no need to sum to 1.0.
* `slippage` (array of float OR range object):
Slippage applied to market orders as a percentage of price.
  * Single value: `[0.005]`
  * Range: `{"start": 0.001, "end": 0.01, "step": 0.001}` → generates `[0.001, 0.002, ..., 0.01]`
* `data` (object): Data source configuration.
  * `data_path` (string): Path to directory containing `.bin`/`.idx` files (e.g., `"Tickers/FBS/Si"`).
  * `timeframe` (string): Target resampled timeframe. Valid values: `"1min"`, `"2min"`, `"3min"`, `"4min"`, `"5min"`, `"1d"`.
* `symbols` (array of strings): List of contract symbols to trade (e.g., `["Si-12.23", "Si-3.24"]`). Must exist in `instruments_info.json`.
* `strategy_params` (object): Strategy hyperparameters.
Each key is a parameter name; value is an array of discrete values or a range object.
  * Discrete: `"short_window": [50, 100, 150]`
  * Range: `"long_window": {"start": 500, "end": 1000, "step": 100}` → `generates [500, 600, 700, 800, 900, 1000]`
* `pos_sizer_params` (object): Position sizing configuration.
  * `pos_sizer_name` (string): Sizing method. Valid: `"mpr"`, `"poe"`, `"fixed_ratio"`, `"1"`.
  * `pos_sizer_params` (object, optional): Additional parameters (currently unused for `mpr`).
  * `pos_sizer_value` (array of float OR range object): Value(s) for the position sizer parameter.
    * Single: `[1.5]`
    * Range: `{"start": 1.0, "end": 3.0, "step": 0.5}` → generates `[1.0, 1.5, 2.0, 2.5, 3.0]`
* `margin_params` (object): Risk control.
  * `min_margin` (float): Minimum margin requirement as fraction of strategy capital (e.g., 0.5 = 50%).
  * `margin_call_type` (string): Action on margin breach. Currently only `"close_deal"` supported.
* `portfolio_settings_for_strategy` (object): Performance metrics mode.
  * `metrics_calculation_mode` (string):
    * `"offline"`: Calculate metrics once at end of backtest (faster).
    * `"realtime"`: Update metrics incrementally during backtest (slower, for visualization).
* `optimizer_type` (string or object): Optimization method.
  * `"Grid_Search"`: Exhaustive search over all parameter combinations.
  * `{ "Genetic": { "ga_params": { ... } } }`: Genetic Algorithm optimizer.
    * `ga_params` (object):
      * `population_size` (int): Number of individuals per generation.
      * `p_crossover` (float): Crossover probability (0.0–1.0).
      * `p_mutation` (float): Mutation probability (0.0–1.0).
      * `max_generations` (int): Max generations to run.
      * `fitness_params` (object):
        * `fitness_direction` (string): `"max"` or `"min"` (optimize for max or min fitness).
        * `fitness_value` (string or object): Metric(s) to optimize.
          * Single: `"APR"`, `"Total_Return"`, `"Total_Return_%"`, `"Max_Drawdown"`, `"APR/DD_factor"`, `"Recovery_Factor"`, `"Deals_Count"`.
          * Composite:
            ```json
            {
              "Composite": {
                "metrics": ["APR/DD_factor", "Recovery_Factor", "Deals_Count"]
              }
            }
            ```
            Accepted composite names: `Total_Return`, `Total_Return_%`, `APR`, `max_DD`,
            `max_DD_%`, `max_DD_30%`, `APR/DD_factor`, `APR/DD_factor_3`, `Recovery_Factor`,
            `Recovery_Factor_5`, `Deals_Count`, `Composite` (each contributes with equal weight; an
            unknown name is a hard error, never a silent zero).

## 🧠 For AI Systems
Farukon is designed to be **AI-native** — a platform for automated strategy discovery and hyperparameter optimization.

* **Standardized API**: The `farukon_core::strategy::Strategy` trait defines a clean interface for AI agents to implement trading logic.
* **Structured Configuration Space**: JSON config allows AI to generate, mutate, and evaluate millions of parameter combinations automatically.
* **Vectorized Performance Metrics**: `PerformanceManager` uses SIMD to compute returns, drawdowns, and APR — ideal for gradient-free optimization.
* **Parallelized Optimization**: Grid Search and Genetic Algorithm run across 100s of threads — AI can spawn thousands of parallel evaluations.
* **Zero-Copy Data Access**: AI models query OHLCV data directly from memory-mapped `.bin` files — no serialization overhead.
* **Dynamic Strategy Loading**: AI can compile and load new strategy libraries on-the-fly without restarting the engine.
* **Fitness Evaluation Hook**: The `calculate_fitness_score` function in `optimizers.rs` exposes raw metrics (`TotalReturn`, `APR/DD`, etc.) for reinforcement learning or Bayesian optimization pipelines.
* **MCP Surface**: The `farukon_mcp` crate serves seven optimizer tools (build, test, start, stop, status, results, logs) to an MCP client over stdio — see [MCP Server](#-mcp-server-project-local-optimizer-control).

> ### 💡 Suggested AI Workflow:
> 
> Use Farukon as a **fitness function evaluator**.
> 
> An AI agent (e.g., Optuna, BayesianOptimization, or custom RL) generates parameter sets → > Farukon runs backtest → Returns metrics → Agent updates policy → Repeat.

### LSHADE-RSP Optimizer

**LSHADE-RSP** (Linear Success-History based Adaptive Differential Evolution with Rank-based Selective Pressure) is a state-of-the-art Differential Evolution variant that combines:
- **LPSR** (Linear Population Size Reduction) — the population shrinks during optimization, focusing evaluations on the most promising regions
- **SHADE** (Success-History based Adaptive Differential Evolution) — adaptive F (mutation factor) and CR (crossover rate) parameters automatically tuned from historical memory
- **RSP** (Rank-based Selective Pressure) — individuals are selected for mutation based on their rank, directing search toward high-fitness areas

This is the third optimizer available in the platform, alongside Grid Search and Genetic Algorithm.

**JSON Configuration Example:**
```json
"optimizer_type": {
  "LSHADE_RSP": {
    "lshade_params": {
      "population_size": 50,
      "max_evaluations": 100,
      "p_best": 0.1,
      "archive_rate": 1.0,
      "memory_size": 5,
      "fitness_params": {
        "fitness_direction": "max",
        "fitness_value": "APR/DD_factor"
      }
    }
  }
}
```

**Full Settings Reference:**

| Parameter | Type | Default | Description | Affects | Recommended |
|-----------|------|---------|-------------|--------|-------------|
| `population_size` | int | 50 | Initial population size | Wider initial search coverage; more = better diversity, slower per iteration | 20–200 |
| `max_evaluations` | int | 200 | Maximum fitness evaluations (stop criterion) | Primary stop condition; more = longer search, potentially better optimum | 100–10,000 |
| `p_best` | float | 0.1 | Fraction of best individuals used for mutation direction | Greediness: higher = faster convergence, higher risk of premature convergence | 0.05–0.3 |
| `archive_rate` | float | 1.0 | External archive size as fraction of current population | Diversity: archive stores displaced solutions used for mutation diversity | 0.5–1.5 |
| `memory_size` | int | 5 | Size of historical memory for adaptive F and CR | Adaptation speed: smaller = faster adaptation but noisier | 3–10 |
| `stall_patience` | int | 100 | Optional. Consecutive iterations without a relative fitness improvement above `1e-6` before the run stops early | Early stop: smaller = shorter runs, higher risk of stopping before a late improvement | 50–500 |
| `fitness_params` | object | — | Fitness function configuration (same as Genetic) | Target metric and optimization direction (max/min) | Same as GA |

**How to Run:**
```bash
# Build the strategy library first
cargo build -p strategy_lib --release

# Run LSHADE-RSP optimization
cargo run --release -- -c portfolios/lshade_si_25_apr_dd.json
```

**Output:** Every iteration appends one row to `lshade_optimization_results.csv` in the
strategy's `exit_results_path` (the file is recreated with its header at the start of each run,
and iterations are numbered from 1). Columns: `strategy_name`, `iteration`, `best_fitness`,
`worst_fitness`, `mean_fitness`, `population_size`, `evaluations`, `Best_Individual` (the best
individual's strategy parameters, position-sizer value/additional parameters and slippage,
formatted like the console `BestChromosome` line); the evaluated parameter sets are written to
`optimization_results.csv` as for the other optimizers. The configured `fitness_direction`
(`"max"` / `"min"`) is honoured by selection, by the best/worst statistics and by the convergence
check. The search stops early when the best fitness has not improved by more than a relative
`1e-6` for `stall_patience` consecutive iterations (default 100) and prints
`LSHADE-RSP converged: no relative improvement > 0.000001 for N consecutive iterations ...`;
leaving `stall_patience` out of the config keeps the default of 100.

> 💡 **Comparison Note:** LSHADE-RSP uses adaptive F/CR parameters (automatically tuned from historical memory) and Linear Population Size Reduction — the population shrinks during optimization, focusing evaluations on the most promising regions. This typically finds equal or better solutions than Genetic Algorithm in fewer evaluations.

## 🤖 MCP Server (Project-Local Optimizer Control)

The workspace crate `farukon_mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server that exposes this repository's build, test and optimizer workflows to an MCP client over
stdio. It is **project-local**: it is registered by a checked-in Node launcher inside this
repository, there is no global or user-wide registration, and the server runs only on the machine
that hosts the repository.

The release `Farukon_2` binary and `cargo` are the only executables it can run, and it resolves
both itself: a client can never name an executable, a shell string, an environment map or a Cargo
flag.

### Registration

| File | Role |
|---|---|
| `.kimi-code/mcp.example.json` | Committed template: `"command": "node"`, `"args": [".kimi-code/farukon-mcp-launcher.js"]`, `"cwd": "."`. Copy it as-is into a client configuration that resolves `cwd` against the repository root. |
| `.kimi-code/mcp.json` | The machine-local registration actually used on this host; it carries an absolute `cwd` and is gitignored. |
| `.kimi-code/farukon-mcp-launcher.js` | The launcher the registration runs. Dependency-free Node: it resolves a real `cargo` (never the rustup shim, which rejects `-p`), builds `farukon_mcp` in release **once** when the binary is missing or older than its sources, and then starts it on the inherited stdio. Every build diagnostic goes to stderr, because stdout carries the protocol and nothing else. |

Launcher options: `--print-cargo-path`, `--print-binary-path`, `--help`. Documented environment
inputs: `FARUKON_MCP_BUILD_TIMEOUT_MS` (build bound, 1000–86400000 ms, default 30 minutes),
`CARGO_TARGET_DIR` (build directory), plus `CARGO`/`CARGO_HOME`/`RUSTUP_HOME` for cargo
resolution. A launcher build is owned as a process tree and is ended with the bound.

### Tools

`tools/list` publishes exactly seven tools; nothing else is dispatchable:

| Tool | Behavior |
|---|---|
| `farukon_build` | `cargo build --workspace [--release]`; internal 20-minute bound. |
| `farukon_cargo_test` | `cargo test -p <crate> [--test <known integration target>] [-- --ignored]` for `Farukon_2`, `farukon_core`, `farukon_mcp`, `strategy_lib`; `timeout_ms` 1000–600000 (default 600000). |
| `farukon_start` | Starts the release `Farukon_2` binary on one validated config (`--config <path>`) and returns a server-issued `run-N` id; `timeout_ms` 1000–3600000 (default 3600000). |
| `farukon_stop` | Ends one run's whole process tree within `timeout_ms` 1–120000 (default 10000); reports `already_exited`, `exit_code`, `timed_out`, `stop_ms`. |
| `farukon_status` | One run's state (running, elapsed, timeout, exit code, result directories), or at most 32 tracked runs when no id is named. |
| `farukon_results` | Lists the result files of one run below `opt_results/`, or returns the bounded tail of one file (`limit` 1–400, default 100). |
| `farukon_logs` | Bounded, redacted captured stdout/stderr of one run (`limit` 1–400 lines per stream, `stream` = `stdout`/`stderr`/`both`). |

The protocol surface is equally closed: `initialize`, `notifications/initialized`, `ping`,
`tools/list`, `tools/call`, newline-delimited JSON-RPC 2.0 with one message per line (no
`Content-Length` framing, no batch form), at most 1 MiB per message. Protocol versions
`2025-11-25` (newest, the version-less fallback), `2025-06-18`, `2025-03-26` and `2024-11-05` are
accepted and echoed back; anything else is refused with `invalid_params`.

### Safety boundaries

* **Local only.** No web server, no HTTP/SSE transport, no external connector, no network tool.
* **Closed arguments.** Every argument schema sets `additionalProperties: false`; an explicit
  `null` for a typed field is refused rather than read as omission; no tool accepts an environment
  map, a shell string, an executable, a Cargo flag or an output path.
* **Repository confinement.** The repository root is the nearest ancestor of the working directory
  with a `[workspace]` manifest. A run config must be a regular `.json` file **directly under
  `portfolios/`**, non-empty and at most 1 MiB, in mode `"Optimize"`; every path it references
  (`common.commission_plans_path`, `common.instrument_info_path`, each `strategy_path` and
  `data.data_path`) must resolve inside the repository, and every `exit_results_path` must stay
  strictly below `opt_results/`. Links and junctions are resolved (including the longest existing
  ancestor of a directory that does not exist yet), result files are canonicalised again
  immediately before reading, and a path that escapes is refused.
* **No pid kills.** Each child is owned by a job object on Windows
  (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) and by a process group of its own on Unix (ended with
  `killpg`). A timeout, `farukon_stop`, the end of stdio, an interrupt or the death of the server
  ends the whole tree; nothing is ever killed by process id.
* **Bounded output.** 64 KiB and 400 lines are kept per captured stream (oldest dropped first,
  `truncated`/`total_bytes` reported); result-file tails read at most 64 KiB; at most 32 runs are
  tracked at once, and a further `farukon_start` is refused while all tracked runs are still
  running.
* **Redaction.** Every string in an outbound frame — tool payloads and envelope errors alike — is
  scrubbed: environment values with secret-looking names (password, token, secret, api_key, …) and
  the value after a `password=…` / `"token": "…"` sign become `<redacted>`. Run environments are
  never captured.
* **Platform scope.** Process-tree ownership is implemented for Windows (job objects) and Unix
  (process groups); on a platform with neither, only the direct child is reaped. The verification
  below was executed on the Windows/MSVC host of this repository — the Unix path compiles through
  the same code but was not exercised here.

### Verification

```bash
cargo test -p farukon_mcp                     # 90 active tests (70 unit + 20 integration), 5 ignored
cargo test --workspace                        # 201 tests: 36 Farukon_2 + 75 farukon_core + 90 MCP
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo test -p farukon_mcp --test optimizer_lifecycle -- --ignored --nocapture   # real optimizer run (~80 s)
node .kimi-code/farukon-mcp-launcher.js --print-binary-path
```

The five ignored tests are the slow or image-moving ones (launcher rebuild and build-failure paths,
the nested-Cargo redaction probe, the redaction probe, the real optimizer lifecycle); run them on
demand with `--ignored`.

## 📈 Why FlatBuffers + SOA + SIMD?
Farukon is engineered for **ultra-low-latency**:
| Feature | Benefit |
|--------|-----------|
| ✅ **FlatBuffers** `.bin` + `.idx`| Zero-copy memory mapping; no parsing overhead. Random access to any timestamp via `.idx`. |
| ✅ `mmap` | Load 10GB of OHLCV data in < 0.1s — data stays in OS page cache. |
| ✅ **Structure-of-Arrays (SOA) Format** | Stores data as separate arrays (e.g., `opens`, `highs`). **Optimal for SIMD** and cache-friendly access |
| ✅ **SIMD (**`wide` **crate)** | Vectorized SMA, returns, and drawdown calculations — 4x–8x speedup. |
| ✅ **Multi-threaded Data Loader** | Each strategy loads its own data in parallel. |
| ✅ **Multi-threaded Optimization** | Grid search and GA run across all CPU cores — 100k+ combinations in minutes. |
| ✅ **Dynamic Libraries** | Strategies compiled separately → hot-swappable without recompiling engine. |

## 📁 File Structure Reference

`Tickers/`
```
Tickers/
└── FBS/
    └── Si/
        ├── Si-12.23.soa.bin     ← FlatBuffer OHLCV data
        ├── Si-12.23.soa.idx     ← Index: timestamps, daily ranges, resampled bars
        ├── Si-3.24.soa.bin
        └── Si-3.24.soa.idx
```
`Portfolios/`
```
Portfolios/
└── Debug_Portfolio.json   ← Main config
└── Optimize_Portfolio.json ← For GA optimization
```

`instruments_info.json`

Defines contract meta margin, step, expiration, commission type.
See provided example in repo.

`commission_plans.json`

Defines commission rates per exchange and instrument type.
See provided example in repo.

Current version: **3.4.1**
