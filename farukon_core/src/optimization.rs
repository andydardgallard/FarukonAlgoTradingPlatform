// farukon_core/src/optimization.rs

//! Optimization engine for hyperparameter tuning.
//! Supports Grid Search (exhaustive), Genetic Algorithm (evolutionary) and
//! LSHADE-RSP (adaptive differential evolution) optimizers.
//! Uses Rayon for parallel evaluation of thousands of parameter combinations.

use ::std::io::Write;
use itertools::Itertools;
use rand::prelude::*;
use rayon::prelude::*;
use std::hash::Hash;
use std::hash::Hasher;

use crate::performance;
use crate::settings;
use crate::utils;

/// Represents the result of evaluating a single parameter set.
/// Contains the parameters used and the resulting performance metrics.
#[derive(Debug, Clone)]
pub struct OptimizationResult {
    parameters: ParameterSet,
    results: performance::PerformanceMetrics,
}

impl Default for OptimizationResult {
    fn default() -> Self {
        Self::new()
    }
}

impl OptimizationResult {
    /// Creates a new, empty OptimizationResult.
    pub fn new() -> Self {
        Self {
            parameters: ParameterSet::new(),
            results: performance::PerformanceMetrics::default(),
        }
    }

    /// Sets the parameters for this result.
    pub fn with_parameters(mut self, parameters: ParameterSet) -> Self {
        self.parameters = parameters;
        self
    }

    /// Sets the performance metrics for this result.
    pub fn with_results(mut self, results: performance::PerformanceMetrics) -> Self {
        self.results = results;
        self
    }

    /// --- Getters ---
    pub fn get_parameters(&self) -> &ParameterSet {
        &self.parameters
    }

    pub fn get_results(&self) -> &performance::PerformanceMetrics {
        &self.results
    }
}

/// Represents a single set of strategy, position sizing, and slippage parameters.
/// Used as input to the backtest engine during optimization.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterSet {
    /// Strategy-specific parameters (e.g., short_window, long_window).
    strategy_params: Vec<(String, serde_json::Value)>,
    /// Name of the position sizing method (e.g., "mpr", "fixed_ratio").
    pos_sizer_name: String,
    /// Value for the position sizing method (e.g., 1.5 for MPR).
    pos_sizer_value: f64,
    /// Additional parameters for the position sizer (currently unused for MPR).
    pos_sizer_additional_params: Vec<(String, serde_json::Value)>,
    /// Slippage value to apply during execution (percentage of price).
    slippage: f64,
}

impl Default for ParameterSet {
    fn default() -> Self {
        Self::new()
    }
}

impl ParameterSet {
    /// Creates a new, empty ParameterSet.
    pub fn new() -> Self {
        Self {
            strategy_params: Vec::<(String, serde_json::Value)>::new(),
            pos_sizer_name: String::new(),
            pos_sizer_value: 0.0,
            pos_sizer_additional_params: Vec::<(String, serde_json::Value)>::new(),
            slippage: 0.0,
        }
    }

    /// Sets the strategy parameters.
    pub fn with_strategy_params(mut self, params: Vec<(String, serde_json::Value)>) -> Self {
        self.strategy_params = params;
        self
    }

    /// Sets the name of the position sizing method.
    pub fn with_pos_sizer_name(mut self, name: String) -> Self {
        self.pos_sizer_name = name;
        self
    }

    /// Sets the value for the position sizing method.
    pub fn with_pos_sizer_value(mut self, value: f64) -> Self {
        self.pos_sizer_value = value;
        self
    }

    /// Sets additional parameters for the position sizer.
    pub fn with_pos_sizer_additional_params(
        mut self,
        params: Vec<(String, serde_json::Value)>,
    ) -> Self {
        self.pos_sizer_additional_params = params;
        self
    }

    /// Sets the slippage value.
    pub fn with_slippage(mut self, value: f64) -> Self {
        self.slippage = value;
        self
    }

    /// --- Getters ---
    /// Returns a reference to the strategy parameters.
    pub fn get_strategy_params(&self) -> &Vec<(String, serde_json::Value)> {
        &self.strategy_params
    }

    /// Returns a reference to the position sizer value.
    pub fn get_pos_sizer_value(&self) -> &f64 {
        &self.pos_sizer_value
    }

    /// Returns a reference to the position sizer name
    pub fn get_pos_sizer_name(&self) -> &String {
        &self.pos_sizer_name
    }

    /// Returns a reference to the position sizer additional parameters
    pub fn get_pos_sizer_additional_params(&self) -> &Vec<(String, serde_json::Value)> {
        &self.pos_sizer_additional_params
    }

    /// Returns a reference to the slippage value.
    pub fn get_slippage(&self) -> &f64 {
        &self.slippage
    }

    /// Generates a human-readable string representation for logging and display.
    pub fn format_for_display(&self) -> String {
        // Human-readable string for logging.

        let strategy_str = if self.strategy_params.is_empty() {
            "{}".to_string()
        } else {
            let params_str = self
                .strategy_params
                .iter()
                .map(|(k, v)| format!("'{}': {}", k, v))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{}}}", params_str)
        };

        let additional_params_str = if self.pos_sizer_additional_params.is_empty() {
            "".to_string()
        } else {
            let params_str = self
                .pos_sizer_additional_params
                .iter()
                .map(|(k, v)| format!("'{}': {}", k, v))
                .collect::<Vec<_>>()
                .join(", ");
            params_str.to_string()
        };

        let pos_sizer_str = format!(
            "{{'pos_sizer_type': '{}', 'pos_sizer_value': {:.2}, 'pos_sizer_additional_params': {}}}",
            self.pos_sizer_name, self.pos_sizer_value, additional_params_str,
        );

        let slippage_str = format!("{{'slippage': {}}}", self.slippage);

        format!("{} {} {}", strategy_str, pos_sizer_str, slippage_str)
    }

    pub fn aproximate_size_in_bytes(&self) -> usize {
        let mut total = 0;

        // strategy_params: Vec<(String, serde_json::Value)>
        for (s, v) in &self.strategy_params {
            total += std::mem::size_of_val(s);
            total += s.len();
            total += std::mem::size_of::<serde_json::Value>();
            if let serde_json::Value::String(s_val) = v {
                total += s_val.len();
            }
        }

        // pos_sizer_name: String
        total += std::mem::size_of_val(&self.pos_sizer_name);
        total += self.pos_sizer_name.len();

        // pos_sizer_value: f64
        total += std::mem::size_of_val(&self.pos_sizer_value);

        // pos_sizer_additional_params: Vec<(String, serde_json::Value)>
        for (s, v) in &self.pos_sizer_additional_params {
            total += std::mem::size_of_val(s);
            total += s.len();
            total += std::mem::size_of::<serde_json::Value>();
            if let serde_json::Value::String(s_val) = v {
                total += s_val.len();
            }
        }

        // slippage: f64
        total += std::mem::size_of_val(&self.slippage);

        total
    }
}

/// Configuration for the optimization process.
/// Defines the ranges of values to test for each parameter.
#[derive(Debug, Clone)]
pub struct OptimizationConfig {
    /// Maps strategy parameter names to lists of possible values.
    strategy_params_ranges: std::collections::HashMap<String, settings::ParamSpec>,
    /// List of possible values for the position sizer.
    pos_sizer_value_range: settings::ParamSpec,
    /// List of possible values for slippage.
    slippage_range: settings::ParamSpec,
    /// Position sizer name
    pos_sizer_name: String,
    /// Maps position sizer additional params
    pos_sizer_additional_params: std::collections::HashMap<String, settings::ParamSpec>,
}

impl Default for OptimizationConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl OptimizationConfig {
    /// Creates a new, empty OptimizationConfig.
    pub fn new() -> Self {
        Self {
            strategy_params_ranges: std::collections::HashMap::new(),
            pos_sizer_value_range: settings::ParamSpec::Discrete(vec![]),
            slippage_range: settings::ParamSpec::Discrete(vec![]),
            pos_sizer_name: String::new(),
            pos_sizer_additional_params: std::collections::HashMap::new(),
        }
    }

    /// Sets the ranges for strategy parameters.
    pub fn with_strategy_params_ranges(
        mut self,
        ranges: std::collections::HashMap<String, settings::ParamSpec>,
    ) -> Self {
        self.strategy_params_ranges = ranges;
        self
    }

    /// Sets position sizer name
    pub fn with_pos_sizer_name(mut self, name: String) -> Self {
        self.pos_sizer_name = name;
        self
    }

    /// Sets position sizer additional parameters
    pub fn with_pos_sizer_additional_params(
        mut self,
        params: std::collections::HashMap<String, settings::ParamSpec>,
    ) -> Self {
        self.pos_sizer_additional_params = params;
        self
    }

    /// Sets the range of values for the position sizer.
    pub fn with_pos_sizer_value_ranges(mut self, range: settings::ParamSpec) -> Self {
        self.pos_sizer_value_range = range;
        self
    }

    /// Sets the range of values for slippage.
    pub fn with_slippage_range(mut self, range: settings::ParamSpec) -> Self {
        self.slippage_range = range;
        self
    }

    /// Returns a reference to the strategy parameters ranges.
    pub fn get_strategy_params_ranges(
        &self,
    ) -> &std::collections::HashMap<String, settings::ParamSpec> {
        &self.strategy_params_ranges
    }

    /// Returns a reference to the pos sizer value range.
    pub fn get_pos_sizer_value_range(&self) -> &settings::ParamSpec {
        &self.pos_sizer_value_range
    }

    /// Returns a reference to the slippage range.
    pub fn get_slippage_range(&self) -> &settings::ParamSpec {
        &self.slippage_range
    }

    /// Returns a reference to the pos sizer name.
    pub fn get_pos_sizer_name(&self) -> &String {
        &self.pos_sizer_name
    }

    /// Generates an iterator over all possible combinations of parameters.
    ///
    /// This method creates a lazy iterator that produces `ParameterSet` objects by combining:
    /// - All strategy parameters defined in `strategy_params_ranges` (using cartesian product).
    /// - All values from `pos_sizer_value_range`.
    /// - All values from `slippage_range`.
    /// - Additional position sizer parameters from `pos_sizer_additional_params`.
    ///
    /// Each `ParameterSet` contains:
    /// - Strategy parameters (e.g., `short_window`, `long_window`).
    ///
    /// An iterator that yields `ParameterSet` objects.
    fn generate_all_combinations_iter(&self) -> impl Iterator<Item = ParameterSet> + '_ {
        // Strategy parameters and additional position-sizer parameters form one Cartesian
        // product: every value of every parameter is part of the search, so the number of
        // produced sets matches `calculate_total_combinations`.
        let mut combination_names: Vec<String> = Vec::new();
        let mut combination_ranges: Vec<Vec<serde_json::Value>> = Vec::new();

        for (name, spec) in &self.strategy_params_ranges {
            let values = spec.expand();
            if values.is_empty() {
                // An empty spec contributes no axis, exactly like the count of 1 used by
                // `calculate_total_combinations`.
                continue;
            }
            combination_names.push(name.clone());
            combination_ranges.push(values);
        }
        let strategy_param_count = combination_names.len();

        for (name, spec) in &self.pos_sizer_additional_params {
            let values = spec.expand();
            if values.is_empty() {
                continue;
            }
            combination_names.push(name.clone());
            combination_ranges.push(values);
        }

        let pos_sizer_values_raw: Vec<f64> = self
            .pos_sizer_value_range
            .expand()
            .into_iter()
            .filter_map(|v| v.as_f64())
            .collect();
        let pos_sizer_values = if pos_sizer_values_raw.is_empty() {
            vec![0.0]
        } else {
            pos_sizer_values_raw
        };

        let slippage_values: Vec<f64> = self
            .slippage_range
            .expand()
            .into_iter()
            .filter_map(|v| v.as_f64())
            .collect();

        let pos_sizer_name = self.pos_sizer_name.clone();

        slippage_values.into_iter().flat_map(move |slippage| {
            let pos_sizer_name = pos_sizer_name.clone();
            let combination_names = combination_names.clone();
            let combination_ranges = combination_ranges.clone();
            pos_sizer_values
                .clone()
                .into_iter()
                .flat_map(move |pos_sizer_val| {
                    let pos_sizer_name = pos_sizer_name.clone();
                    let combination_names = combination_names.clone();
                    combination_ranges
                        .clone()
                        .into_iter()
                        .multi_cartesian_product()
                        .map(move |values| {
                            let mut values = values.into_iter();
                            let strategy_params: Vec<(String, serde_json::Value)> =
                                combination_names
                                    .iter()
                                    .take(strategy_param_count)
                                    .zip(values.by_ref())
                                    .map(|(name, value)| (name.clone(), value))
                                    .collect();
                            let pos_sizer_additional_params: Vec<(String, serde_json::Value)> =
                                combination_names
                                    .iter()
                                    .skip(strategy_param_count)
                                    .zip(values)
                                    .map(|(name, value)| (name.clone(), value))
                                    .collect();

                            ParameterSet::new()
                                .with_strategy_params(strategy_params)
                                .with_pos_sizer_name(pos_sizer_name.clone())
                                .with_pos_sizer_additional_params(pos_sizer_additional_params)
                                .with_pos_sizer_value(pos_sizer_val)
                                .with_slippage(slippage)
                        })
                })
        })
    }
}

// --- GRID SEARCH OPTIMIZER ---

/// A simple, exhaustive optimizer that tests every combination of parameters.
#[derive(Debug, Clone)]
pub struct GridSearchOptimizer {
    config: OptimizationConfig,
}

impl Default for GridSearchOptimizer {
    fn default() -> Self {
        Self::new()
    }
}

impl GridSearchOptimizer {
    /// Creates a new GridSearchOptimizer.
    pub fn new() -> Self {
        Self {
            config: OptimizationConfig::new(),
        }
    }

    /// Sets the optimization configuration.
    pub fn with_optimization_config(mut self, config: OptimizationConfig) -> Self {
        self.config = config;
        self
    }

    /// Returns a reference to the optimization configuration.
    pub fn get_config(&self) -> &OptimizationConfig {
        &self.config
    }

    /// Calculates the total number of parameter combinations to test.
    ///
    /// The count is accumulated with `checked_mul` per axis: an overflowing product is reported as
    /// an error naming the axis that overflowed, instead of wrapping (release) or panicking
    /// (overflow-checked builds) inside the grid generation.
    pub fn calculate_total_combinations(&self) -> anyhow::Result<u128> {
        let mut axes: Vec<(String, u128)> = Vec::new();

        for (name, spec) in &self.config.strategy_params_ranges {
            axes.push((name.clone(), spec.count_expanded_values()?.max(1)));
        }
        for (name, spec) in &self.config.pos_sizer_additional_params {
            axes.push((name.clone(), spec.count_expanded_values()?.max(1)));
        }
        axes.push((
            "pos_sizer_value_range".to_string(),
            self.config
                .pos_sizer_value_range
                .count_expanded_values()?
                .max(1),
        ));
        axes.push((
            "slippage_range".to_string(),
            self.config.slippage_range.count_expanded_values()?.max(1),
        ));
        // Deterministic order, so an overflow always names the same axis for the same config.
        axes.sort_by(|a, b| a.0.cmp(&b.0));

        let mut total_combinations: u128 = 1;
        for (axis, count) in &axes {
            total_combinations = total_combinations.checked_mul(*count).ok_or_else(|| {
                anyhow::anyhow!(
                    "Grid search parameter space is too large: combining the '{}' axis ({} values) overflows the combination count (u128::MAX). Reduce the number of values in that axis.",
                    axis,
                    count,
                )
            })?;
        }

        anyhow::Ok(total_combinations.max(1))
    }

    /// Checks if the total memory required for grid search exceeds available system memory.
    ///
    /// This method estimates the total memory needed to store all parameter combinations
    /// generated by `generate_all_combinations_iter()` and compares it against 80% of available RAM.
    /// If the estimated memory usage exceeds the limit, it returns an error to prevent OOM (Out of Memory).
    ///
    /// The estimation is based on:
    /// - Total number of combinations calculated via `calculate_total_combinations()`.
    /// - Approximate size in bytes of a single `ParameterSet` (obtained by generating one sample set).
    /// - 80% of available system memory as the safe threshold.
    ///
    /// # Arguments
    /// * `config` - The optimization configuration containing parameter ranges to estimate memory for.
    ///
    /// # Returns
    /// * `Ok(())` if memory usage is within limits.
    /// * `Err` with a descriptive message if memory usage would exceed available RAM.
    pub fn check_memory_limit(&self, config: &OptimizationConfig) -> anyhow::Result<()> {
        let total_combinations = self.calculate_total_combinations()?;
        if total_combinations == 0 {
            return anyhow::Ok(());
        }

        if total_combinations > usize::MAX as u128 {
            anyhow::bail!(
                "Total combinations ({}) exceed maximum possible value ({}).",
                total_combinations,
                usize::MAX
            );
        }

        let sample_set = config.generate_all_combinations_iter().next();
        let aprox_size_per_set = if let Some(set) = sample_set {
            set.aproximate_size_in_bytes()
        } else {
            ParameterSet::new().aproximate_size_in_bytes()
        };

        let mut sys = sysinfo::System::new_all();
        sys.refresh_memory();
        // `sysinfo` 0.36 reports `available_memory()` in BYTES already; the former `* 1024`
        // conversion inflated the OOM threshold 1024x and let the guard pass allocations it was
        // meant to reject.
        let available_memory_bytes = sys.available_memory();

        Self::check_estimated_memory(
            total_combinations,
            aprox_size_per_set,
            available_memory_bytes,
        )
    }

    /// Applies the OOM guard to an explicitly supplied available-memory value (in bytes).
    ///
    /// Split out of [`Self::check_memory_limit`] so the guard can be tested against a known memory
    /// value instead of the machine's real amount of RAM.
    fn check_estimated_memory(
        total_combinations: u128,
        aprox_size_per_set: usize,
        available_memory_bytes: u64,
    ) -> anyhow::Result<()> {
        let total_combinations_u64 = u64::try_from(total_combinations).map_err(|_| {
            anyhow::anyhow!(
                "Total combinations ({}) do not fit in a u64.",
                total_combinations
            )
        })?;
        let estimated_bytes = total_combinations_u64
            .checked_mul(aprox_size_per_set as u64)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Cannot estimate grid-search memory: {} combinations * ~{} bytes per set overflows u64.",
                    total_combinations,
                    aprox_size_per_set,
                )
            })?;

        let limit_memory = (available_memory_bytes as f64 * 0.8) as u64;

        if estimated_bytes > limit_memory {
            anyhow::bail!(
                "Grid search would require ~{} bytes ({} combinations * ~{} bytes per set), but only ~{} bytes are available (80% of available memory).",
                estimated_bytes,
                total_combinations,
                aprox_size_per_set,
                limit_memory
            );
        }

        anyhow::Ok(())
    }

    /// Runs the grid search optimization.
    /// Evaluates each parameter set in parallel using the provided fitness function.
    /// # Arguments
    /// * `fitness_function` - A function that takes a ParameterSet and returns an OptimizationResult.
    /// * `threads` - Number of threads to use for parallel evaluation.
    /// * `combinations` - Vector of ParameterSet objects to evaluate.
    /// # Returns
    /// * A vector of OptimizationResult objects.
    pub fn run_optimization<F>(
        &self,
        fitness_function: F,
        threads: usize,
        config: &OptimizationConfig,
    ) -> Vec<OptimizationResult>
    where
        F: Fn(&ParameterSet) -> OptimizationResult + Send + Sync + 'static,
    {
        let combinations: Vec<ParameterSet> = config.generate_all_combinations_iter().collect();

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("Failed to create thread pool");

        pool.install(|| {
            combinations
                .into_par_iter()
                .map(|parameter_set| fitness_function(&parameter_set))
                .collect()
        })
    }
}

// --- GENETIC ALGORITHM OPTIMIZER ---

/// Statistics for a single generation of the Genetic Algorithm.
#[derive(Debug, Clone)]
pub struct GAStatsPerGeneration {
    best_fitness: f64,
    worst_fitness: f64,
    mean_fitness: f64,
    std_dev: f64,
    best_chromosome_id: Vec<String>,
    generation: usize,
}

impl Default for GAStatsPerGeneration {
    fn default() -> Self {
        Self::new()
    }
}

impl GAStatsPerGeneration {
    /// Creates a new, empty GAStatsPerGeneration.
    pub fn new() -> Self {
        Self {
            best_fitness: 0.0,
            worst_fitness: 0.0,
            mean_fitness: 0.0,
            std_dev: 0.0,
            best_chromosome_id: Vec::new(),
            generation: 0,
        }
    }

    /// Sets the best fitness score for this generation.
    pub fn with_best_fitness(mut self, value: f64) -> Self {
        self.best_fitness = value;
        self
    }

    /// Sets the worst fitness score for this generation.
    pub fn with_worst_fitness(mut self, value: f64) -> Self {
        self.worst_fitness = value;
        self
    }

    /// Sets the mean fitness score for this generation.
    pub fn with_mean_fitness(mut self, value: f64) -> Self {
        self.mean_fitness = value;
        self
    }

    /// Sets the standart_deviation fitness score for this generation.
    pub fn with_standart_deviation(mut self, std_dev: f64) -> Self {
        self.std_dev = std_dev;
        self
    }

    /// Sets the ID of the best chromosome for this generation.
    pub fn with_best_chromosome_id(mut self, id: Vec<String>) -> Self {
        self.best_chromosome_id = id;
        self
    }

    /// Sets the generation number.
    pub fn with_generation(mut self, number: usize) -> Self {
        self.generation = number;
        self
    }
}

/// Configuration for the Genetic Algorithm.
#[derive(Debug, Clone)]
pub struct GAConfig {
    population_size: usize,
    elite_size: usize,
    max_generations: usize,
    p_crossover: f64,
    p_mutation: f64,
    fitness_metric: settings::FitnessValue,
    fitness_direction: String,
    std_stop: f64,
}

impl Default for GAConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl GAConfig {
    /// Creates a new, empty GAConfig.
    pub fn new() -> Self {
        Self {
            population_size: 0,
            elite_size: 0,
            max_generations: 0,
            p_crossover: 0.0,
            p_mutation: 0.0,
            fitness_metric: settings::FitnessValue::default(),
            fitness_direction: String::new(),
            std_stop: 0.0,
        }
    }

    /// Creates a GAConfig from the provided GAParams.
    pub fn from_settings(ga_params: &settings::GAParams) -> Self {
        Self {
            population_size: ga_params.population_size,
            elite_size: ga_params.elite_size,
            max_generations: ga_params.max_generations,
            p_crossover: ga_params.p_crossover,
            p_mutation: ga_params.p_mutation,
            fitness_metric: ga_params.fitness_params.fitness_value.clone(),
            fitness_direction: ga_params.fitness_params.fitness_direction.clone(),
            std_stop: ga_params.std_stop,
        }
    }

    /// Returns a reference to the fitness metric.
    pub fn get_fitness_metric(&self) -> &settings::FitnessValue {
        &self.fitness_metric
    }

    /// Returns a reference to the fitness direction.
    pub fn get_fitness_direction(&self) -> &String {
        &self.fitness_direction
    }

    /// Validates the population settings before a run starts.
    ///
    /// The tournament selection needs at least one elite individual (the first parent is
    /// always drawn from the elite pool) and at least one non-elite individual (the second
    /// parent is drawn from the rest of the population), so a population of one or an empty
    /// elite pool can never work.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.population_size < 2 {
            anyhow::bail!(
                "GA population_size must be at least 2 (got {}).",
                self.population_size
            );
        }
        if self.elite_size == 0 {
            anyhow::bail!("GA elite_size must be at least 1 (got 0).");
        }
        if self.elite_size >= self.population_size {
            anyhow::bail!(
                "GA elite_size ({}) must be smaller than population_size ({}).",
                self.elite_size,
                self.population_size
            );
        }
        if self.max_generations == 0 {
            anyhow::bail!("GA max_generations must be at least 1 (got 0).");
        }
        anyhow::Ok(())
    }
}

/// The main Genetic Algorithm optimizer.
pub struct GeneticAlgorythm {
    ga_config: GAConfig,
    optimization_config: OptimizationConfig,
    chromosome_bank: std::sync::Arc<std::sync::Mutex<FitnessCache>>,
    populations: Vec<Vec<ParameterSet>>,
}

impl Default for GeneticAlgorythm {
    fn default() -> Self {
        Self::new()
    }
}

impl GeneticAlgorythm {
    /// Creates a new GeneticAlgorythm.
    pub fn new() -> Self {
        Self {
            ga_config: GAConfig::new(),
            optimization_config: OptimizationConfig::new(),
            chromosome_bank: std::sync::Arc::new(std::sync::Mutex::new(FitnessCache::new())),
            populations: Vec::new(),
        }
    }

    /// Sets the GA configuration.
    pub fn with_ga_config(mut self, ga_config: GAConfig) -> Self {
        self.ga_config = ga_config;
        self
    }

    /// Sets the optimization configuration.
    pub fn with_optimization_config(mut self, opt_config: OptimizationConfig) -> Self {
        self.optimization_config = opt_config;
        self
    }

    /// Runs the genetic algorithm optimization.
    /// # Arguments
    /// * `initial_strategy_settings` - The initial strategy settings.
    /// * `evaluate` - A function that takes a ParameterSet and returns a fitness score.
    /// # Returns
    /// * A vector of GAStatsPerGeneration objects.
    pub fn run<F>(
        &mut self,
        initial_strategy_settings: &settings::StrategySettings,
        evaluate: F,
    ) -> anyhow::Result<Vec<GAStatsPerGeneration>>
    where
        F: Fn(&ParameterSet) -> f64 + Send + Sync + Clone + 'static,
    {
        let threads = initial_strategy_settings.threads.unwrap_or(num_cpus::get());
        self.ga_config.validate()?;
        let mut stats = Vec::new();
        let total_population = self.ga_config.population_size;
        self.create_initial_population(total_population);

        for gen_idx in 0..self.ga_config.max_generations {
            let start_time = std::time::Instant::now();
            println!("Generation: # {}", gen_idx);

            // Beginer population
            let current_population = self.populations[gen_idx].clone();
            let results =
                self.evaluate_population(threads, &current_population, evaluate.clone())?;

            let stat = self.calculate_generation_stats(&results, gen_idx);
            stats.push(stat.clone());

            println!(
                "Generation {}: Time elapsed: {:.3} seconds, Best Fitness= {:.5}, Worst Fitness= {:.5}, Mean Fitness= {:.5}, std fitness= {:.5}, Chromosome ID: {:?}",
                gen_idx,
                start_time.elapsed().as_secs_f64(),
                stat.best_fitness,
                stat.worst_fitness,
                stat.mean_fitness,
                stat.std_dev,
                stat.best_chromosome_id
            );

            // Check Convergence Criteria "GA parameter: std_stop"
            if stat.std_dev < self.ga_config.std_stop {
                println!(
                    "Genetic Algorythm stopped due to meet of Convergence Criteria. Current std= {}, GA stop_std= {}",
                    stat.std_dev, self.ga_config.std_stop,
                );
                break;
            }

            // Next Populations
            if gen_idx + 1 < self.ga_config.max_generations {
                let next_population = self.tournament_selection(&results);
                self.populations.push(next_population);
            }
        }

        anyhow::Ok(stats)
    }

    /// Evaluates a population of parameter sets in parallel.
    /// Caches fitness scores to avoid redundant calculations.
    fn evaluate_population<F>(
        &self,
        threads: usize,
        population: &[ParameterSet],
        evaluate: F,
    ) -> anyhow::Result<Vec<(ParameterSet, f64)>>
    where
        F: Fn(&ParameterSet) -> f64 + Send + Sync + Clone + 'static,
    {
        let chromosome_bank = self.chromosome_bank.clone();

        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let total_evaluations = population.len();

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("Failed to create thread pool");

        let results = pool.install(|| {
            population
                .par_iter()
                .map(|params| {
                    let start_time = std::time::Instant::now();
                    let current_count =
                        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;

                    println!(
                        "# {} from {} {}",
                        current_count,
                        total_evaluations,
                        params.format_for_display()
                    );

                    let cached_fitness = {
                        let bank = chromosome_bank.lock().unwrap();
                        cache_lookup(&bank, params)
                    };

                    let fitness = if let Some(cahed_f) = cached_fitness {
                        println!(
                            "# {} from {} is done in {:.3} seconds, fitnesss= {}",
                            current_count,
                            total_evaluations,
                            start_time.elapsed().as_secs_f64(),
                            cahed_f
                        );
                        cahed_f
                    } else {
                        let calculated_f = evaluate(params);
                        let mut bank = chromosome_bank.lock().unwrap();
                        cache_store(&mut bank, params, calculated_f);
                        drop(bank);

                        println!(
                            "# {} from {} is done in {:.3} seconds, fitnesss= {}",
                            current_count,
                            total_evaluations,
                            start_time.elapsed().as_secs_f64(),
                            calculated_f
                        );
                        calculated_f
                    };
                    (params.clone(), fitness)
                })
                .collect()
        });

        anyhow::Ok(results)
    }

    /// Creates the initial population by sampling from all possible parameter combinations.
    fn create_initial_population(&mut self, target_size: usize) {
        let mut rng = rand::thread_rng();
        let population = utils::generate_lhs_parameter_sets(
            &self.optimization_config.strategy_params_ranges,
            &self.optimization_config.pos_sizer_value_range,
            &self.optimization_config.slippage_range,
            &self.optimization_config.pos_sizer_additional_params,
            &self.optimization_config.pos_sizer_name,
            target_size,
            &mut rng,
        );
        self.populations.push(population);
    }

    /// Creates a human-readable ID for a chromosome (parameter set) for display.
    fn create_chromosome_id_for_display(&self, params: &ParameterSet) -> Vec<String> {
        let mut id = Vec::new();
        for (k, v) in &params.strategy_params {
            id.push(format!("{}:{:?}", k, v));
        }
        id.push(format!("pos_sizer_value:{}", params.pos_sizer_value));
        id.push(format!("slippage:{}", params.slippage));
        id
    }

    /// Calculates statistics (mean, standart deviation) for a vector of fitness scores.
    fn calculate_stats(&self, values: &[f64]) -> (f64, f64) {
        if values.is_empty() {
            return (0.0, 0.0);
        }

        let mut sum = 0.0;
        for &value in values {
            sum += value;
        }
        let mean = sum / values.len() as f64;

        let chunks = values.chunks_exact(4);
        let remainder = chunks.remainder();

        let mut sum_sq_diffs = [0.0; 4];
        for chunk in chunks {
            for i in 0..4 {
                let diff = chunk[i] - mean;
                sum_sq_diffs[i] += diff * diff;
            }
        }
        for (i, &value) in remainder.iter().enumerate() {
            let diff = value - mean;
            sum_sq_diffs[i] += diff * diff;
        }

        let total_sum_sq_diffs: f64 = sum_sq_diffs.iter().sum();
        let variance = total_sum_sq_diffs / values.len() as f64;
        let std_dev = variance.sqrt();

        (mean, std_dev)
    }

    /// Calculates statistics for a generation.
    fn calculate_generation_stats(
        &self,
        results: &[(ParameterSet, f64)],
        gen_idx: usize,
    ) -> GAStatsPerGeneration {
        let fitness_values: Vec<f64> = results.iter().map(|(_, f)| *f).collect();
        let (mean, std_dev) = self.calculate_stats(&fitness_values);
        if results.is_empty() {
            return GAStatsPerGeneration::new().with_generation(gen_idx);
        }

        let best_result_entry = match self.ga_config.fitness_direction.as_str() {
            "max" => results
                .iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)),
            "min" => results
                .iter()
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)),
            _ => results
                .iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)),
        };

        let (best_params, best_fitness_actual) = best_result_entry.unwrap();

        let worst_result_entry = match self.ga_config.fitness_direction.as_str() {
            "max" => results
                .iter()
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)),
            "min" => results
                .iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)),
            _ => results
                .iter()
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)),
        };
        let worst_fitness_actual = worst_result_entry.unwrap().1;

        let best_chromosome_id = self.create_chromosome_id_for_display(best_params);

        GAStatsPerGeneration::new()
            .with_best_fitness(*best_fitness_actual)
            .with_worst_fitness(worst_fitness_actual)
            .with_mean_fitness(mean)
            .with_standart_deviation(std_dev)
            .with_best_chromosome_id(best_chromosome_id)
            .with_generation(gen_idx)
    }

    /// Performs crossover and mutation on two parent chromosomes to create a child.
    fn crossover_mutation(&self, a: &ParameterSet, b: &ParameterSet) -> ParameterSet {
        let max_attempts = (self.ga_config.population_size as f64).sqrt() as usize;
        for _ in 0..max_attempts {
            // 1. Crossover
            let child_after_crossover = self.perform_crossover(a, b);

            // 2. Mutation
            let new_set = self.perform_mutation(child_after_crossover);

            // 3. Check in chromosome bank
            let bank = self.chromosome_bank.lock().unwrap();
            if !cache_contains(&bank, &new_set) {
                drop(bank);
                return new_set;
            }
            drop(bank);
        }
        a.clone()
    }

    /// Applies mutation to a single `ParameterSet`.
    ///
    /// This function iterates through each parameter (strategy, pos_sizer_value, slippage, pos_sizer_additional_params)
    /// and applies mutation based on the configured `p_mutation` probability.
    /// For each parameter, it retrieves the corresponding `ParamSpec` and uses it to generate a new value.
    /// The mutated `ParameterSet` is returned.
    ///
    /// # Arguments
    /// * `param_set` - The `ParameterSet` to mutate.
    ///
    /// # Returns
    /// A new `ParameterSet` with potentially mutated parameters.
    fn perform_mutation(&self, mut param_set: ParameterSet) -> ParameterSet {
        let mut rng = thread_rng();

        // 5 Mutation for strategy_params
        param_set.strategy_params = param_set
            .strategy_params
            .into_iter()
            .map(|(name, old_val)| {
                if rng.r#gen::<f64>() < self.ga_config.p_mutation {
                    let new_val = self.mutate_param_value(
                        &name,
                        old_val.clone(),
                        &self.optimization_config.strategy_params_ranges,
                    );
                    (name, new_val)
                } else {
                    (name, old_val)
                }
            })
            .collect::<Vec<_>>();

        // 6 Mutation for pos_sizer_value
        if rng.r#gen::<f64>() < self.ga_config.p_mutation {
            param_set.pos_sizer_value = self.mutate_param_f64(
                param_set.pos_sizer_value,
                &self.optimization_config.pos_sizer_value_range,
            );
        }

        // 7 Mutation for slippage
        if rng.r#gen::<f64>() < self.ga_config.p_mutation {
            param_set.slippage =
                self.mutate_param_f64(param_set.slippage, &self.optimization_config.slippage_range);
        }

        // 8 Mutation for pos_sizer_additional_params
        param_set.pos_sizer_additional_params = param_set
            .pos_sizer_additional_params
            .into_iter()
            .map(|(name, old_val)| {
                if rng.r#gen::<f64>() < self.ga_config.p_mutation {
                    if let Some(spec) = self
                        .optimization_config
                        .pos_sizer_additional_params
                        .get(&name)
                    {
                        let new_val = self.mutate_param_value_json(old_val.clone(), spec);
                        (name, new_val)
                    } else {
                        (name, old_val)
                    }
                } else {
                    (name, old_val)
                }
            })
            .collect::<Vec<_>>();
        param_set
    }

    /// Mutates an `f64` value based on its `ParamSpec`.
    ///
    /// Handles both `Discrete` and `Range` specifications.
    /// For `Discrete`, selects a random value from the list.
    /// For `Range`, generates a random value within the bounds, applying the step if defined.
    ///
    /// # Arguments
    /// * `old_val` - The current `f64` value.
    /// * `spec` - The `settings::ParamSpec` defining the valid values for this parameter.
    ///
    /// # Returns
    /// A new `f64` value resulting from the mutation.
    fn mutate_param_f64(&self, old_val: f64, spec: &settings::ParamSpec) -> f64 {
        let mut rng = thread_rng();
        match spec {
            settings::ParamSpec::Discrete(values) => {
                if !values.is_empty() {
                    if let Some(random_json_value) = values.choose(&mut rng) {
                        if let Some(random_f64_val) = random_json_value.as_f64() {
                            random_f64_val
                        } else {
                            old_val
                        }
                    } else {
                        old_val
                    }
                } else {
                    old_val
                }
            }
            settings::ParamSpec::Range { start, end, .. } => {
                let mut val = rng.gen_range(*start..=*end);
                if let Some(step_val) = spec.step() {
                    val = (val / step_val).round() * step_val;
                    val = val.clamp(*start, *end);
                }
                val
            }
        }
    }

    /// Delegates mutation of a `serde_json::Value` based on its name and the overall parameter map.
    ///
    /// Looks up the `ParamSpec` for the given parameter name and calls `mutate_param_value_json`.
    ///
    /// # Arguments
    /// * `_name` - The name of the parameter (used to find its spec).
    /// * `old_val` - The current `serde_json::Value`.
    /// * `config_map` - A map of parameter names to their `ParamSpec`.
    ///
    /// # Returns
    /// A new `serde_json::Value` resulting from the mutation.
    fn mutate_param_value(
        &self,
        _name: &str,
        old_val: serde_json::Value,
        config_map: &std::collections::HashMap<String, settings::ParamSpec>,
    ) -> serde_json::Value {
        if let Some(spec) = config_map.get(_name) {
            self.mutate_param_value_json(old_val, spec)
        } else {
            old_val
        }
    }

    /// Mutates a `serde_json::Value` based on its `ParamSpec`.
    ///
    /// Handles both `Discrete` and `Range` specifications.
    /// For `Discrete`, selects a random `Value` from the list.
    /// For `Range`, generates a new `f64` value and wraps it in a `Value::Number`.
    ///
    /// # Arguments
    /// * `_old_val` - The current `serde_json::Value` (not directly used here, but passed in for consistency).
    /// * `spec` - The `settings::ParamSpec` defining the valid values for this parameter.
    ///
    /// # Returns
    /// A new `serde_json::Value` resulting from the mutation.
    fn mutate_param_value_json(
        &self,
        _old_val: serde_json::Value,
        spec: &settings::ParamSpec,
    ) -> serde_json::Value {
        let mut rng = thread_rng();
        match spec {
            settings::ParamSpec::Discrete(values) => {
                if !values.is_empty() {
                    let random_val = values.choose(&mut rng).unwrap();
                    random_val.clone()
                } else {
                    _old_val
                }
            }
            settings::ParamSpec::Range { start, end, .. } => {
                let mut val = rng.gen_range(*start..=*end);
                if let Some(step_val) = spec.step() {
                    val = (val / step_val).round() * step_val;
                    val = val.clamp(*start, *end);
                }
                serde_json::Value::Number(serde_json::Number::from_f64(val).unwrap())
            }
        }
    }

    /// Performs crossover between two parent `ParameterSet`s.
    ///
    /// This function combines parameters from two parents (`a` and `b`) to create a new offspring.
    /// Crossover is applied to `strategy_params`, `pos_sizer_value`, `slippage`, and `pos_sizer_additional_params`
    /// based on the configured `p_crossover` probability.
    /// Parameters are matched by name (using HashMaps for efficient lookup).
    ///
    /// # Arguments
    /// * `a` - The first parent `ParameterSet`.
    /// * `b` - The second parent `ParameterSet`.
    ///
    /// # Returns
    /// A new `ParameterSet` representing the offspring.
    fn perform_crossover(&self, a: &ParameterSet, b: &ParameterSet) -> ParameterSet {
        let mut rng = thread_rng();

        // 1. Crossover for strategy_params
        let b_params_map: std::collections::HashMap<&String, &serde_json::Value> =
            b.strategy_params.iter().map(|(k, v)| (k, v)).collect();
        let mut new_strategy_params = Vec::new();
        for (name_a, val_a) in &a.strategy_params {
            if let Some(val_b) = b_params_map.get(name_a) {
                if rng.r#gen::<f64>() < self.ga_config.p_crossover {
                    new_strategy_params.push((name_a.clone(), (*val_a).clone()));
                } else {
                    new_strategy_params.push((name_a.clone(), (*val_b).clone()));
                }
            } else {
                new_strategy_params.push((name_a.clone(), (*val_a).clone()));
            }
        }

        // 2. Crossover for pos_sizer_value
        let pos_sizer_value_after_crossover = if rng.r#gen::<f64>() < self.ga_config.p_crossover {
            a.pos_sizer_value
        } else {
            b.pos_sizer_value
        };

        // 3. Crossover for slippage
        let slippage_after_crossover = if rng.r#gen::<f64>() < self.ga_config.p_crossover {
            a.slippage
        } else {
            b.slippage
        };

        // 4. Crossover for pos_sizer_additional_params
        let b_psap_map: std::collections::HashMap<&String, &serde_json::Value> = b
            .pos_sizer_additional_params
            .iter()
            .map(|(k, v)| (k, v))
            .collect();
        let mut new_pos_sizer_additional_params = Vec::new();
        for (name_a, val_a) in &a.pos_sizer_additional_params {
            if let Some(val_b) = b_psap_map.get(name_a) {
                if rng.r#gen::<f64>() < self.ga_config.p_crossover {
                    new_pos_sizer_additional_params.push((name_a.clone(), (*val_a).clone()));
                } else {
                    new_pos_sizer_additional_params.push((name_a.clone(), (*val_b).clone()));
                }
            } else {
                new_pos_sizer_additional_params.push((name_a.clone(), (*val_a).clone()));
            }
        }

        ParameterSet::new()
            .with_strategy_params(new_strategy_params)
            .with_pos_sizer_name(a.pos_sizer_name.clone())
            .with_pos_sizer_value(pos_sizer_value_after_crossover)
            .with_pos_sizer_additional_params(new_pos_sizer_additional_params)
            .with_slippage(slippage_after_crossover)
    }

    /// Performs tournament selection to create the next generation.
    fn tournament_selection(&self, results: &[(ParameterSet, f64)]) -> Vec<ParameterSet> {
        let mut next_gen = Vec::with_capacity(self.ga_config.population_size);
        let mut rng = rand::thread_rng();

        // 1. Save best individs
        let mut sorted_results = results.to_vec();
        sorted_results.sort_by(|a, b| match self.ga_config.fitness_direction.as_str() {
            "max" => b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal),
            "min" => a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal),
            _ => b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal),
        });

        let elite_count = self
            .ga_config
            .elite_size
            .min(self.ga_config.population_size)
            .min(sorted_results.len());
        let mut elite = Vec::with_capacity(elite_count);
        for sorted_result in &sorted_results[..elite_count] {
            let elite_individ = sorted_result.0.clone();
            next_gen.push(elite_individ.clone());
            elite.push(elite_individ);
        }
        // Defensive fallback: the caller validates the configuration, but selection must
        // stay total even if the incoming results are empty.
        let fallback_elite = elite
            .first()
            .cloned()
            .or_else(|| sorted_results.first().map(|(params, _)| params.clone()));

        // 2. add random individs
        let random_count = (self.ga_config.population_size as f64).sqrt() as usize;
        let random_sets = utils::generate_lhs_parameter_sets(
            &self.optimization_config.strategy_params_ranges,
            &self.optimization_config.pos_sizer_value_range,
            &self.optimization_config.slippage_range,
            &self.optimization_config.pos_sizer_additional_params,
            &self.optimization_config.pos_sizer_name,
            random_count,
            &mut rng,
        );
        for random_set in random_sets {
            let bank = self.chromosome_bank.lock().unwrap();
            if !cache_contains(&bank, &random_set) {
                drop(bank);
                next_gen.push(random_set);
            } else {
                drop(bank);
                let fallback = self.generate_random_individ();
                next_gen.push(fallback);
            }
        }

        // 3. tournament selection
        // `saturating_sub` guards against the elite plus random individuals already filling
        // (or exceeding) the population; the result is truncated below.
        let remaining_slots = self
            .ga_config
            .population_size
            .saturating_sub(next_gen.len());
        let elite_set: std::collections::HashSet<u64> =
            elite.iter().map(hash_parameter_set).collect();
        let mut seen_hashes = std::collections::HashSet::new();
        let mut uniqe_other_results = Vec::new();
        for (params, fitness) in &sorted_results {
            let hash = hash_parameter_set(params);
            if elite_set.contains(&hash) || seen_hashes.contains(&hash) {
                continue;
            }
            seen_hashes.insert(hash);
            uniqe_other_results.push((params, fitness));
        }

        for _ in 0..remaining_slots {
            // choose parant_a randomly from elite (fall back to any evaluated individual)
            let elite_parent = match elite.as_slice() {
                [] => match &fallback_elite {
                    Some(params) => params.clone(),
                    None => break,
                },
                elite_pool => elite_pool[rng.gen_range(0..elite_pool.len())].clone(),
            };
            let other_results = &uniqe_other_results;

            if other_results.is_empty() {
                let non_elite_in_next_gen: Vec<_> = next_gen
                    .iter()
                    .filter(|individ| !elite.iter().any(|elite_params| elite_params == *individ))
                    .collect();

                let fallback_parent = if !non_elite_in_next_gen.is_empty() {
                    non_elite_in_next_gen[rng.gen_range(0..non_elite_in_next_gen.len())].clone()
                } else {
                    // No non-elite candidate at all: mutate a copy of the elite parent.
                    elite_parent.clone()
                };

                let child = self.crossover_mutation(&elite_parent, &fallback_parent);
                next_gen.push(child);
                continue;
            }

            let tournament_size = 2;
            let mut tournament_contestants = Vec::new();
            for _ in 0..tournament_size {
                let idx = rng.gen_range(0..other_results.len());
                tournament_contestants.push(other_results[idx]);
            }
            let parent_b = match self.ga_config.fitness_direction.as_str() {
                "max" => tournament_contestants
                    .iter()
                    .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)),
                "min" => tournament_contestants
                    .iter()
                    .min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)),
                _ => tournament_contestants
                    .iter()
                    .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)),
            };
            if let Some((params_b, _)) = parent_b {
                let child = self.crossover_mutation(&elite_parent, params_b);
                next_gen.push(child);
            } else {
                let fallback_parent = &other_results[rng.gen_range(0..other_results.len())].0;
                let child = self.crossover_mutation(&elite_parent, fallback_parent);
                next_gen.push(child);
            }
        }

        // Keep the population size exactly as configured (the elite and random individuals
        // may overshoot it for very small populations).
        next_gen.truncate(self.ga_config.population_size);
        next_gen.shuffle(&mut rng);
        next_gen
    }

    /// Saves Genetic Algorithm generation statistics to a CSV file for later analysis and plotting.
    ///
    /// This function writes the collected generation statistics to a CSV file in a format compatible
    /// with the Python plotting script. The output file contains columns for generation number,
    /// best fitness value, mean fitness value, and the chromosome ID of the best individual.
    ///
    /// The file is saved to `{exit_results_path}/ga_optimization_results.csv` where `exit_results_path`
    /// is taken from the provided `strategy_settings`.
    ///
    /// # Arguments
    /// - `best_individ`: Best fitness value in that generation
    /// - `mean`: Average fitness value in that generation
    /// - `best_hromosome_ID`: String representation of the best individual's parameters
    pub fn save_generation_stats_to_csv(
        &self,
        stats: &[GAStatsPerGeneration],
        strategy_settings: &settings::StrategySettings,
    ) -> anyhow::Result<()> {
        let filename = format!(
            "{}/ga_optimization_results.csv",
            strategy_settings.exit_results_path,
        );
        let path = std::path::Path::new(&filename);
        std::fs::create_dir_all(strategy_settings.exit_results_path.clone())?;
        let file_exist = path.exists();

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&filename)?;

        if !file_exist {
            let headers = &[
                "strategy_name;",
                "number_of_generation;",
                "best_individ;",
                "mean;",
                "best_hromosome_ID",
            ];

            for header in headers {
                write!(file, "{}", header)?;
            }
            let _ = writeln!(file);
        }

        for stat in stats {
            let records = &[
                strategy_settings.strategy_name.clone(),
                stat.generation.to_string(),
                stat.best_fitness.to_string(),
                stat.mean_fitness.to_string(),
                stat.best_chromosome_id.join(", "),
            ];

            for record in &records[0..records.len() - 1] {
                write!(file, "{};", record)?;
            }
            let _ = writeln!(file, "{}", records.last().unwrap());
        }

        anyhow::Ok(())
    }

    /// Generates a completely random `ParameterSet` by sampling values according to their `ParamSpec`.
    ///
    /// This function is intended as a fallback mechanism when generating unique individuals fails
    /// or when creating initial random blood. It respects both `Discrete` lists (choosing randomly)
    /// and `Range` definitions (generating values within bounds and steps).
    ///
    /// # Returns
    /// A new `ParameterSet` with randomly sampled parameter values.
    fn generate_random_individ(&self) -> ParameterSet {
        let mut rng = rand::thread_rng();

        // 1. Generate strategy_params
        let strategy_params: Vec<(String, serde_json::Value)> = self
            .optimization_config
            .strategy_params_ranges
            .iter()
            .map(|(name, spec)| {
                let val_f64 = self.sample_param_value_from_spec(spec, &mut rng);
                (
                    name.clone(),
                    serde_json::Value::Number(serde_json::Number::from_f64(val_f64).unwrap()),
                )
            })
            .collect();

        // 2. Get pos_sizer_value
        let pos_sizer_value = {
            let spec = &self.optimization_config.pos_sizer_value_range;
            self.sample_param_value_from_spec(spec, &mut rng)
        };

        // 3. Get slippage
        let slippage = {
            let spec = &self.optimization_config.slippage_range;
            self.sample_param_value_from_spec(spec, &mut rng)
        };

        // 4. Generate pos_sizer_additional_params
        let pos_sizer_additional_params: Vec<(String, serde_json::Value)> = self
            .optimization_config
            .pos_sizer_additional_params
            .iter()
            .map(|(name, spec)| {
                let val_f64 = self.sample_param_value_from_spec(spec, &mut rng);
                (
                    name.clone(),
                    serde_json::Value::Number(serde_json::Number::from_f64(val_f64).unwrap()),
                )
            })
            .collect();

        // 5. Create ParameterSet
        ParameterSet::new()
            .with_strategy_params(strategy_params)
            .with_pos_sizer_name(self.optimization_config.pos_sizer_name.clone())
            .with_pos_sizer_additional_params(pos_sizer_additional_params)
            .with_pos_sizer_value(pos_sizer_value)
            .with_slippage(slippage)
    }

    /// Samples a single `f64` value from a `ParamSpec` using the provided random number generator.
    ///
    /// This helper function encapsulates the logic for handling both `Discrete` and `Range` parameter
    /// specifications, ensuring correct sampling for each type.
    ///
    /// # Arguments
    /// * `spec` - A reference to the `settings::ParamSpec` defining the parameter space.
    /// * `rng` - A mutable reference to a random number generator implementing `rand::Rng`.
    ///
    /// # Returns
    /// An `f64` value sampled according to the rules defined in `spec`.
    fn sample_param_value_from_spec(
        &self,
        spec: &settings::ParamSpec,
        rng: &mut impl rand::Rng,
    ) -> f64 {
        match spec {
            settings::ParamSpec::Discrete(values) => {
                if !values.is_empty() {
                    if let Some(random_json_val) = values.choose(rng) {
                        if let Some(random_f64_val) = random_json_val.as_f64() {
                            random_f64_val
                        } else {
                            eprintln!(
                                "Warning: Discrete value {:?} is not a number, returning 0.0",
                                random_json_val
                            );
                            0.0
                        }
                    } else {
                        0.0
                    }
                } else {
                    eprintln!("Warning: Discrete list is empty, returning 0.0");
                    0.0
                }
            }
            settings::ParamSpec::Range {
                start,
                end,
                step: _,
            } => {
                let mut val = rng.gen_range(*start..=*end);
                if let Some(step_val) = spec.step() {
                    val = (val / step_val).round() * step_val;
                    val = val.clamp(*start, *end);
                }
                val
            }
        }
    }
}

/// Hashes a ParameterSet for caching fitness scores.
fn hash_parameter_set(params: &ParameterSet) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();

    hash_params(&params.strategy_params, &mut hasher);
    params.pos_sizer_name.hash(&mut hasher);
    params.pos_sizer_value.to_bits().hash(&mut hasher);
    params.slippage.to_bits().hash(&mut hasher);
    hash_params(&params.pos_sizer_additional_params, &mut hasher);

    hasher.finish()
}

/// Fitness cache shared by the optimizers: the `DefaultHasher` digest of a `ParameterSet` maps to
/// the candidates that produced it, each stored with its fitness.
///
/// The digest alone must never be treated as the key. It is 64 bits wide, so two different
/// candidates can hash to the same value; a cache that returned the entry found under the digest
/// would hand one candidate another candidate's fitness. Every stored candidate is therefore kept
/// next to its fitness and compared with `==` on lookup (a collision simply yields a cache miss).
type FitnessCache = std::collections::HashMap<u64, Vec<(ParameterSet, f64)>>;

/// Returns the cached fitness of `params`, or `None` when it has not been evaluated yet.
fn cache_lookup(bank: &FitnessCache, params: &ParameterSet) -> Option<f64> {
    bank.get(&hash_parameter_set(params))?
        .iter()
        .find(|(candidate, _)| candidate == params)
        .map(|(_, fitness)| *fitness)
}

/// Tells whether `params` already has a cached fitness.
fn cache_contains(bank: &FitnessCache, params: &ParameterSet) -> bool {
    bank.get(&hash_parameter_set(params))
        .is_some_and(|bucket| bucket.iter().any(|(candidate, _)| candidate == params))
}

/// Stores the fitness of `params`, keeping the colliding candidates apart in the same bucket.
fn cache_store(bank: &mut FitnessCache, params: &ParameterSet, fitness: f64) {
    let bucket = bank.entry(hash_parameter_set(params)).or_default();
    match bucket.iter_mut().find(|(candidate, _)| candidate == params) {
        Some((_, cached)) => *cached = fitness,
        None => bucket.push((params.clone(), fitness)),
    }
}

/// Hashes a slice of key-value pairs representing parameters using a provided hasher.
///
/// This function ensures consistent hashing by first sorting the parameters by their keys.
/// For numeric values (`serde_json::Value::Number`), it normalizes the string representation
/// to mitigate potential differences caused by internal `i64`, `u64`, or `f64` storage,
/// ensuring that logically identical numbers produce the same hash.
///
/// # Arguments
/// * `params` - A slice of tuples containing parameter names (String) and their values (serde_json::Value).
/// * `state` - A mutable reference to a hasher implementing the `Hasher` trait, used to accumulate the hash.
fn hash_params<H: std::hash::Hasher>(params: &[(String, serde_json::Value)], state: &mut H) {
    // Create a mutable vector from the input slice to allow sorting.
    let mut sorted_params = params.to_vec();
    // Sort the parameters by their string keys to ensure a consistent order for hashing,
    // regardless of the original order in the ParameterSet.
    sorted_params.sort_by(|a, b| a.0.cmp(&b.0));

    // Iterate over the sorted parameters.
    for (k, v) in sorted_params {
        k.hash(state);

        // Normalize the string representation of the parameter value before hashing.
        // This is crucial for numeric values to ensure consistency.
        let normalized_value_str = match v {
            // Handle the case where the value is a JSON number.
            serde_json::Value::Number(n) => {
                if let Some(f) = n.as_f64() {
                    // Check if the f64 value is effectively an integer within the i64 range.
                    // If so, convert it to i64 and then to a string (e.g., 10.0 -> "10").
                    // Otherwise, convert the f64 directly to a string (e.g., 10.5 -> "10.5").
                    if f.fract() == 0.0 && f >= (i64::MIN as f64) && f <= (i64::MAX as f64) {
                        (f as i64).to_string()
                    } else {
                        f.to_string()
                    }
                // If it's not an f64, attempt i64.
                } else if let Some(i) = n.as_i64() {
                    i.to_string()
                // If it's not an i64, attempt u64.
                } else if let Some(u) = n.as_u64() {
                    u.to_string()
                // If none of the standard numeric conversions work, fall back to the
                // internal string representation of the Number object.
                } else {
                    n.to_string()
                }
            }
            // For non-numeric values (String, Bool, Null, Array, Object), use the standard
            // serde_json serialization to get a consistent string representation.
            _ => serde_json::to_string(&v).expect("Failed to serialize param value for hashing"),
        };

        // Hash the normalized string representation of the parameter value.
        normalized_value_str.hash(state);
    }
}

// --- LSHADE-RSP OPTIMIZER ---

/// Configuration for the LSHADE-RSP optimizer.
#[derive(Debug, Clone)]
pub struct LshadeRspConfig {
    population_size: usize,
    max_evaluations: usize,
    p_best: f64,
    archive_rate: f64,
    memory_size: usize,
    fitness_metric: settings::FitnessValue,
    /// `"max"` or `"min"`; applied to selection, best/worst statistics and early stopping.
    fitness_direction: String,
    /// Consecutive iterations without a relative fitness improvement above
    /// `1e-6` tolerated before the run stops early (mirrors
    /// `lshade_params.stall_patience`, default 100).
    stall_patience: usize,
}

impl Default for LshadeRspConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl LshadeRspConfig {
    pub fn new() -> Self {
        Self {
            population_size: 50,
            max_evaluations: 0,
            p_best: 0.1,
            archive_rate: 1.0,
            memory_size: 5,
            fitness_metric: settings::FitnessValue::default(),
            fitness_direction: String::new(),
            stall_patience: 100,
        }
    }

    pub fn from_settings(lshade_params: &settings::LshadeRspParams) -> Self {
        Self {
            population_size: lshade_params.population_size,
            max_evaluations: lshade_params.max_evaluations,
            p_best: lshade_params.p_best,
            archive_rate: lshade_params.archive_rate,
            memory_size: lshade_params.memory_size,
            fitness_metric: lshade_params.fitness_params.fitness_value.clone(),
            fitness_direction: lshade_params.fitness_params.fitness_direction.clone(),
            stall_patience: lshade_params.stall_patience,
        }
    }

    pub fn get_fitness_metric(&self) -> &settings::FitnessValue {
        &self.fitness_metric
    }
    pub fn get_fitness_direction(&self) -> &String {
        &self.fitness_direction
    }

    /// Validates the LSHADE-RSP settings together with the parameter search space.
    ///
    /// The DE operators pick three mutually distinct population members (`target`, `r1`,
    /// `r2`) plus the `pbest` individual, and LPSR never shrinks the population below four
    /// individuals, so a population smaller than four can never satisfy those constraints.
    /// An empty strategy parameter map leaves nothing to evolve and an empty memory makes
    /// the F/CR sampling panic.
    pub fn validate(&self, optimization_config: &OptimizationConfig) -> anyhow::Result<()> {
        if self.population_size < 4 {
            anyhow::bail!(
                "LSHADE-RSP population_size must be at least 4 (got {}).",
                self.population_size
            );
        }
        if self.max_evaluations < self.population_size {
            anyhow::bail!(
                "LSHADE-RSP max_evaluations ({}) must be at least population_size ({}).",
                self.max_evaluations,
                self.population_size
            );
        }
        if self.memory_size == 0 {
            anyhow::bail!("LSHADE-RSP memory_size must be at least 1 (got 0).");
        }
        if !(self.p_best > 0.0 && self.p_best <= 1.0) {
            anyhow::bail!("LSHADE-RSP p_best must be in (0, 1] (got {}).", self.p_best);
        }
        if optimization_config.strategy_params_ranges.is_empty() {
            anyhow::bail!(
                "LSHADE-RSP needs at least one optimizable strategy parameter (got none)."
            );
        }
        anyhow::Ok(())
    }
}

/// Statistics for one iteration of LSHADE-RSP.
#[derive(Debug, Clone)]
pub struct LshadeRspIterationStats {
    /// 1-based iteration number; the initial population is iteration 1.
    pub iteration: usize,
    /// Best fitness in the population, interpreted according to `fitness_direction`.
    pub best_fitness: f64,
    /// Worst fitness in the population, interpreted according to `fitness_direction`.
    pub worst_fitness: f64,
    /// Mean fitness of the current population.
    pub mean_fitness: f64,
    /// Population size after the LPSR reduction of this iteration.
    pub population_size: usize,
    /// Cumulative number of fitness evaluations performed so far.
    pub evaluations: usize,
}

/// Path of the LSHADE-RSP statistics CSV written by a run.
pub fn lshade_stats_csv_path(strategy_settings: &settings::StrategySettings) -> std::path::PathBuf {
    std::path::Path::new(&strategy_settings.exit_results_path)
        .join("lshade_optimization_results.csv")
}

/// Removes the LSHADE-RSP statistics CSV on drop unless the run is explicitly accepted.
///
/// A run appends one statistics row per iteration while it executes, so a run that is later
/// reported as failed (a candidate backtest failed) would otherwise leave a plausible but partial
/// per-iteration history behind. The owner of the acceptance decision calls `commit` only once the
/// whole search is accepted; every other exit path drops the guard uncommitted and removes the file.
pub struct LshadeStatsCsvGuard {
    path: std::path::PathBuf,
    keep: bool,
}

impl LshadeStatsCsvGuard {
    /// Creates a guard for the statistics CSV `strategy_settings` points at.
    pub fn new(strategy_settings: &settings::StrategySettings) -> Self {
        Self {
            path: lshade_stats_csv_path(strategy_settings),
            keep: false,
        }
    }

    /// Path guarded by this instance.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Keeps the statistics CSV instead of removing it on drop.
    pub fn commit(mut self) {
        self.keep = true;
    }
}

impl Drop for LshadeStatsCsvGuard {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "warning: failed to remove the incomplete LSHADE-RSP statistics CSV {}: {}",
                self.path.display(),
                error
            ),
        }
    }
}

/// Clears and releases the LSHADE chromosome bank when it goes out of scope.
struct BankClearGuard {
    bank: std::sync::Arc<std::sync::Mutex<FitnessCache>>,
}

impl Drop for BankClearGuard {
    fn drop(&mut self) {
        let mut bank = self.bank.lock().unwrap_or_else(|e| e.into_inner());
        bank.clear();
        bank.shrink_to_fit();
    }
}

/// One numeric component of an LSHADE-RSP vector.
///
/// The DE operators evolve every optimizable parameter as a single flat vector: the strategy
/// parameters, the position-sizer value, the slippage and the additional position-sizer
/// parameters are all part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DeComponent {
    Strategy(String),
    PosSizerValue,
    Slippage,
    PosSizerAdditional(String),
}

/// Snaps a raw numeric value to the closest value allowed by `spec`.
///
/// The DE arithmetic is unconstrained, so every mutated or crossovered value has to be mapped
/// back into its parameter domain: a `Range` value is clamped to `[start, end]` and moved onto
/// the step grid, a `Discrete` value becomes the nearest allowed entry (the original JSON value
/// is kept, so non-numeric discrete values survive).
fn snap_to_spec(spec: &settings::ParamSpec, raw: f64) -> serde_json::Value {
    match spec {
        settings::ParamSpec::Discrete(values) => {
            let mut best: Option<(f64, &serde_json::Value)> = None;
            if raw.is_finite() {
                for value in values {
                    if let Some(candidate) = value.as_f64() {
                        let distance = (candidate - raw).abs();
                        if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                            best = Some((distance, value));
                        }
                    }
                }
            }
            match best {
                Some((_, value)) => value.clone(),
                // Empty list or non-numeric values only: fall back to the first entry.
                None => values.first().cloned().unwrap_or(serde_json::Value::Null),
            }
        }
        settings::ParamSpec::Range { start, end, step } => {
            let value = if raw.is_finite() {
                let mut value = raw.clamp(*start, *end);
                if *step > 0.0 {
                    // The grid is anchored at `start` (as `ParamSpec::expand` does), not at
                    // zero: start=1, step=2 must allow 1, 3, 5, ... and not 2, 4, ...
                    value = (*start + ((value - start) / step).round() * step).clamp(*start, *end);
                }
                value
            } else {
                *start
            };
            serde_json::Value::Number(
                serde_json::Number::from_f64(value)
                    .unwrap_or_else(|| serde_json::Number::from_f64(*start).unwrap()),
            )
        }
    }
}

/// The LSHADE-RSP (Linear Population Size Reduction with SHADE) optimizer.
/// Differential evolution with rank-based selective pressure.
pub struct LshadeRspOptimizer {
    config: LshadeRspConfig,
    optimization_config: OptimizationConfig,
    /// Caches fitness per hashed `ParameterSet` for the duration of a single `run`.
    chromosome_bank: std::sync::Arc<std::sync::Mutex<FitnessCache>>,
    population: Vec<ParameterSet>,
    fitness_values: Vec<f64>,
    archive: Vec<ParameterSet>,
    memory_cr: Vec<f64>,
    memory_f: Vec<f64>,
    memory_index: usize,
    eval_count: usize,
}

impl Default for LshadeRspOptimizer {
    fn default() -> Self {
        Self::new()
    }
}

impl LshadeRspOptimizer {
    pub fn new() -> Self {
        Self {
            config: LshadeRspConfig::new(),
            optimization_config: OptimizationConfig::new(),
            chromosome_bank: std::sync::Arc::new(std::sync::Mutex::new(FitnessCache::new())),
            population: Vec::new(),
            fitness_values: Vec::new(),
            archive: Vec::new(),
            memory_cr: Vec::new(),
            memory_f: Vec::new(),
            memory_index: 0,
            eval_count: 0,
        }
    }

    pub fn with_config(mut self, config: LshadeRspConfig) -> Self {
        self.config = config;
        self
    }

    pub fn with_optimization_config(mut self, opt_config: OptimizationConfig) -> Self {
        self.optimization_config = opt_config;
        self
    }

    /// Evaluates a parameter set through the chromosome bank, reusing cached fitness values.
    fn evaluate_cached<F>(
        params: &ParameterSet,
        bank: &std::sync::Arc<std::sync::Mutex<FitnessCache>>,
        evaluate: &F,
    ) -> f64
    where
        F: Fn(&ParameterSet) -> f64,
    {
        let cached = {
            let bank = bank.lock().unwrap_or_else(|e| e.into_inner());
            cache_lookup(&bank, params)
        };
        if let Some(cached) = cached {
            return cached;
        }
        let fitness = evaluate(params);
        {
            let mut bank = bank.lock().unwrap_or_else(|e| e.into_inner());
            cache_store(&mut bank, params, fitness);
        }
        fitness
    }

    /// Returns the index of the best individual according to the configured fitness direction.
    fn best_index(&self) -> usize {
        if self.fitness_values.is_empty() {
            return 0;
        }
        let min_direction = self.config.get_fitness_direction().as_str() == "min";
        let comparator = |a: &f64, b: &f64| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal);
        let selected = if min_direction {
            self.fitness_values
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| comparator(a, b))
        } else {
            self.fitness_values
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| comparator(a, b))
        };
        selected.map(|(i, _)| i).unwrap_or(0)
    }

    /// Returns a human-readable display of the best individual's chromosome.
    fn best_chromosome_display(&self) -> String {
        if self.population.is_empty() {
            return String::new();
        }
        self.population[self.best_index()].format_for_display()
    }

    /// Folds fitness values into the best value for the configured direction.
    fn direction_best(&self, values: &[f64]) -> f64 {
        if self.config.get_fitness_direction().as_str() == "min" {
            values.iter().cloned().fold(f64::INFINITY, f64::min)
        } else {
            values.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        }
    }

    /// Folds fitness values into the worst value for the configured direction.
    fn direction_worst(&self, values: &[f64]) -> f64 {
        if self.config.get_fitness_direction().as_str() == "min" {
            values.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        } else {
            values.iter().cloned().fold(f64::INFINITY, f64::min)
        }
    }

    /// Builds the iteration statistics for the current population state.
    fn build_iteration_stats(&self, iteration: usize) -> LshadeRspIterationStats {
        let mean = if self.fitness_values.is_empty() {
            0.0
        } else {
            self.fitness_values.iter().sum::<f64>() / self.fitness_values.len() as f64
        };
        LshadeRspIterationStats {
            iteration,
            best_fitness: self.direction_best(&self.fitness_values),
            worst_fitness: self.direction_worst(&self.fitness_values),
            mean_fitness: mean,
            population_size: self.population.len(),
            evaluations: self.eval_count,
        }
    }

    /// Initializes the historical memory with default values.
    fn init_memory(&mut self) {
        let msize = self.config.memory_size;
        self.memory_cr = vec![0.5; msize];
        self.memory_f = vec![0.5; msize];
        self.memory_index = 0;
    }

    /// Builds the ordered layout of the DE vector.
    ///
    /// The vector holds every optimizable strategy parameter (sorted by name for a
    /// deterministic order), the position-sizer value, the slippage and every additional
    /// position-sizer parameter (sorted by name), each with the `ParamSpec` it must obey.
    fn de_layout(&self) -> Vec<(DeComponent, settings::ParamSpec)> {
        let strategy_ranges = &self.optimization_config.strategy_params_ranges;
        let mut strategy_names: Vec<&String> = strategy_ranges.keys().collect();
        strategy_names.sort();

        let mut layout: Vec<(DeComponent, settings::ParamSpec)> = strategy_names
            .into_iter()
            .filter_map(|name| {
                strategy_ranges
                    .get(name)
                    .map(|spec| (DeComponent::Strategy(name.clone()), spec.clone()))
            })
            .collect();

        layout.push((
            DeComponent::PosSizerValue,
            self.optimization_config.pos_sizer_value_range.clone(),
        ));
        layout.push((
            DeComponent::Slippage,
            self.optimization_config.slippage_range.clone(),
        ));

        let additional_ranges = &self.optimization_config.pos_sizer_additional_params;
        let mut additional_names: Vec<&String> = additional_ranges.keys().collect();
        additional_names.sort();
        for name in additional_names {
            if let Some(spec) = additional_ranges.get(name) {
                layout.push((DeComponent::PosSizerAdditional(name.clone()), spec.clone()));
            }
        }

        layout
    }

    /// Reads the numeric value of a single component from a parameter set.
    fn component_value(params: &ParameterSet, component: &DeComponent) -> Option<f64> {
        match component {
            DeComponent::Strategy(name) => params
                .strategy_params
                .iter()
                .find(|(param_name, _)| param_name == name)
                .and_then(|(_, value)| value.as_f64()),
            DeComponent::PosSizerValue => Some(params.pos_sizer_value),
            DeComponent::Slippage => Some(params.slippage),
            DeComponent::PosSizerAdditional(name) => params
                .pos_sizer_additional_params
                .iter()
                .find(|(param_name, _)| param_name == name)
                .and_then(|(_, value)| value.as_f64()),
        }
    }

    /// Returns the first numeric value of a spec, used when a component is missing.
    fn first_spec_value(spec: &settings::ParamSpec) -> Option<f64> {
        match spec {
            settings::ParamSpec::Discrete(values) => values.iter().find_map(|v| v.as_f64()),
            settings::ParamSpec::Range { start, .. } => Some(*start),
        }
    }

    /// Extracts the numeric vector of `params`, aligned with `layout`.
    fn parameter_vector(
        params: &ParameterSet,
        layout: &[(DeComponent, settings::ParamSpec)],
    ) -> Vec<f64> {
        layout
            .iter()
            .map(|(component, spec)| {
                Self::component_value(params, component)
                    .or_else(|| Self::first_spec_value(spec))
                    .unwrap_or(0.0)
            })
            .collect()
    }

    /// Builds a `ParameterSet` from a vector aligned with `layout`, snapping every value back
    /// into its parameter domain.
    fn parameter_set_from_vector(
        layout: &[(DeComponent, settings::ParamSpec)],
        vector: &[f64],
        pos_sizer_name: &str,
    ) -> ParameterSet {
        let mut params = ParameterSet::new().with_pos_sizer_name(pos_sizer_name.to_string());

        for ((component, spec), raw) in layout.iter().zip(vector.iter()) {
            let value = snap_to_spec(spec, *raw);
            match component {
                DeComponent::Strategy(name) => {
                    params.strategy_params.push((name.clone(), value));
                }
                DeComponent::PosSizerValue => {
                    params.pos_sizer_value = value.as_f64().unwrap_or(0.0);
                }
                DeComponent::Slippage => {
                    params.slippage = value.as_f64().unwrap_or(0.0);
                }
                DeComponent::PosSizerAdditional(name) => {
                    params
                        .pos_sizer_additional_params
                        .push((name.clone(), value));
                }
            }
        }

        params
    }

    /// Picks a random index below `pool_size` that is not in `excluded`.
    ///
    /// Returns `None` when the pool cannot satisfy the constraint, so callers can fall back
    /// instead of looping forever (the configuration validation rules this case out).
    fn pick_distinct_index(
        pool_size: usize,
        excluded: &[usize],
        rng: &mut impl rand::Rng,
    ) -> Option<usize> {
        let candidates: Vec<usize> = (0..pool_size)
            .filter(|index| !excluded.contains(index))
            .collect();
        if candidates.is_empty() {
            None
        } else {
            Some(candidates[rng.gen_range(0..candidates.len())])
        }
    }

    /// Generates a random initial population within the parameter bounds.
    ///
    /// Every component of the DE vector is sampled - strategy parameters, position-sizer
    /// value, slippage and the additional position-sizer parameters - so the operators below
    /// can evolve all of them.
    fn create_initial_population(&mut self, pop_size: usize) {
        let mut rng = rand::thread_rng();
        self.population.clear();
        let layout = self.de_layout();
        let pos_sizer_name = self.optimization_config.get_pos_sizer_name().clone();

        for _ in 0..pop_size {
            let mut ps = ParameterSet::new().with_pos_sizer_name(pos_sizer_name.clone());

            for (component, spec) in &layout {
                let value = Self::random_value_in_spec(spec, &mut rng);
                match component {
                    DeComponent::Strategy(name) => {
                        ps.strategy_params.push(((*name).to_string(), value));
                    }
                    DeComponent::PosSizerValue => {
                        ps.pos_sizer_value = value.as_f64().unwrap_or(0.0);
                    }
                    DeComponent::Slippage => {
                        ps.slippage = value.as_f64().unwrap_or(0.005);
                    }
                    DeComponent::PosSizerAdditional(name) => {
                        ps.pos_sizer_additional_params
                            .push(((*name).to_string(), value));
                    }
                }
            }

            self.population.push(ps);
        }
    }

    /// Generates a random value conforming to the ParamSpec.
    fn random_value_in_spec(
        spec: &settings::ParamSpec,
        rng: &mut impl rand::Rng,
    ) -> serde_json::Value {
        match spec {
            settings::ParamSpec::Discrete(values) => values
                .choose(rng)
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            settings::ParamSpec::Range { start, end, step } => {
                let mut val = rng.gen_range(*start..=*end);
                if *step > 0.0 {
                    val = (val / step).round() * step;
                    val = val.clamp(*start, *end);
                }
                serde_json::Value::Number(
                    serde_json::Number::from_f64(val)
                        .unwrap_or(serde_json::Number::from_f64(*start).unwrap()),
                )
            }
        }
    }

    /// Selects the pbest index: a random pick among the top `p_best` fraction of the
    /// population, ordered by fitness according to the configured direction.
    fn pbest_index(&self, rng: &mut impl rand::Rng) -> usize {
        let pop_size = self.population.len();
        let p_num = ((pop_size as f64 * self.config.p_best).max(1.0) as usize).min(pop_size);
        let min_direction = self.config.get_fitness_direction().as_str() == "min";

        let mut indices: Vec<usize> = (0..pop_size).collect();
        indices.sort_by(|&a, &b| {
            let ordering = self.fitness_values[a]
                .partial_cmp(&self.fitness_values[b])
                .unwrap_or(std::cmp::Ordering::Equal);
            if min_direction {
                ordering
            } else {
                ordering.reverse()
            }
        });
        indices[rng.gen_range(0..p_num)]
    }

    /// Performs DE/current-to-pbest/1 mutation with archive.
    ///
    /// Returns the mutant vector aligned with `layout`, already snapped into every component's
    /// parameter domain. When the population cannot supply three distinct members the target
    /// vector is returned unchanged, so the operation stays total.
    fn mutate(
        &self,
        target_idx: usize,
        layout: &[(DeComponent, settings::ParamSpec)],
        rng: &mut impl rand::Rng,
    ) -> Vec<f64> {
        let pop_size = self.population.len();
        let target_vector = Self::parameter_vector(&self.population[target_idx], layout);

        // Select F from memory
        let ri = rng.gen_range(0..self.memory_f.len());
        let f = self.memory_f[ri];

        // Select pbest individual
        let pbest_idx = self.pbest_index(rng);

        // Select r1 from population (not target, not pbest)
        let r1 = match Self::pick_distinct_index(pop_size, &[target_idx, pbest_idx], rng) {
            Some(index) => index,
            None => return target_vector,
        };

        // Select r2 from population ∪ archive (not target, not pbest, not r1)
        let total_pool = pop_size + self.archive.len();
        let r2 = match Self::pick_distinct_index(total_pool, &[target_idx, pbest_idx, r1], rng) {
            Some(index) => index,
            None => return target_vector,
        };

        let pbest_vector = Self::parameter_vector(&self.population[pbest_idx], layout);
        let r1_vector = Self::parameter_vector(&self.population[r1], layout);
        let r2_vector = if r2 < pop_size {
            Self::parameter_vector(&self.population[r2], layout)
        } else {
            Self::parameter_vector(&self.archive[r2 - pop_size], layout)
        };

        // Create mutant: target + F*(pbest - target) + F*(r1 - r2)
        layout
            .iter()
            .enumerate()
            .map(|(j, (_, spec))| {
                let t = target_vector[j];
                let mutant_val = t + f * (pbest_vector[j] - t) + f * (r1_vector[j] - r2_vector[j]);
                // Snap to the allowed values (Range -> step grid, Discrete -> nearest entry)
                // before the value enters the trial vector.
                match snap_to_spec(spec, mutant_val) {
                    serde_json::Value::Number(number) => number.as_f64().unwrap_or(t),
                    // Non-numeric discrete values cannot take part in the arithmetic.
                    _ => t,
                }
            })
            .collect()
    }

    /// Binomial crossover between target and mutant to produce the trial vector.
    ///
    /// Works on the full DE vector (all strategy parameters, the position-sizer value, the
    /// slippage and the additional position-sizer parameters) and snaps every component into
    /// its parameter domain.
    fn crossover(
        &self,
        target_idx: usize,
        layout: &[(DeComponent, settings::ParamSpec)],
        mutant: &[f64],
        cr: f64,
        rng: &mut impl rand::Rng,
    ) -> ParameterSet {
        let target = &self.population[target_idx];
        let target_vector = Self::parameter_vector(target, layout);

        // At least one component must come from the mutant (j_rand); an empty layout simply
        // yields the target unchanged instead of panicking on `gen_range(0..0)`.
        let j_rand = if layout.is_empty() {
            None
        } else {
            Some(rng.gen_range(0..layout.len()))
        };

        let trial_vector: Vec<f64> = (0..layout.len())
            .map(|j| {
                let use_mutant = Some(j) == j_rand || rng.r#gen::<f64>() <= cr;
                if use_mutant {
                    mutant.get(j).copied().unwrap_or(target_vector[j])
                } else {
                    target_vector[j]
                }
            })
            .collect();

        Self::parameter_set_from_vector(layout, &trial_vector, &target.pos_sizer_name)
    }

    /// Linear Population Size Reduction: removes the worst individual.
    fn reduce_population(&mut self) {
        if self.population.len() <= 4 {
            return;
        }

        // Find index of worst fitness: the minimum for "max", the maximum for "min"
        let min_direction = self.config.get_fitness_direction().as_str() == "min";
        let comparator = |a: &f64, b: &f64| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal);
        let worst_idx = if min_direction {
            self.fitness_values
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| comparator(a, b))
        } else {
            self.fitness_values
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| comparator(a, b))
        }
        .map(|(i, _)| i);

        if let Some(idx) = worst_idx {
            // Move to archive before removing (if archive not full)
            let max_archive = (self.population.len() as f64 * self.config.archive_rate) as usize;
            if self.archive.len() < max_archive {
                self.archive.push(self.population[idx].clone());
            }
            self.population.remove(idx);
            self.fitness_values.remove(idx);
        }
    }

    /// Updates the historical memory with successful F and CR values.
    fn update_memory(&mut self, successful_cr: &[f64], successful_f: &[f64]) {
        if successful_cr.is_empty() || successful_f.is_empty() {
            return;
        }

        // Weighted Lehmer mean for CR
        let mean_cr = {
            let sum_sq: f64 = successful_cr.iter().map(|x| x * x).sum();
            let sum: f64 = successful_cr.iter().sum();
            if sum > 0.0 { sum_sq / sum } else { 0.5 }
        };

        // Weighted Lehmer mean for F
        let mean_f = {
            let sum_sq: f64 = successful_f.iter().map(|x| x * x).sum();
            let sum: f64 = successful_f.iter().sum();
            if sum > 0.0 { sum_sq / sum } else { 0.5 }
        };

        if !self.memory_cr.is_empty() {
            self.memory_cr[self.memory_index] = mean_cr.clamp(0.0, 1.0);
            self.memory_f[self.memory_index] = mean_f.clamp(0.0, 2.0);
            self.memory_index = (self.memory_index + 1) % self.memory_cr.len();
        }
    }

    /// Calculates the target population size based on LPSR.
    fn calculate_target_population_size(&self) -> usize {
        let n_init = self.config.population_size as f64;
        let n_min = 4.0;
        let max_evals = self.config.max_evaluations as f64;
        let current_evals = self.eval_count as f64;

        // Linear reduction: N = round(N_init - (N_init - N_min) * evals / max_evals)
        let new_n = n_init - (n_init - n_min) * (current_evals / max_evals);
        new_n.round() as usize
    }

    /// Runs the LSHADE-RSP optimization.
    ///
    /// The chromosome bank is cleared before the run starts and released again on every exit
    /// path. Statistics are appended to `lshade_optimization_results.csv` after each iteration
    /// (the file is recreated with its header at the start of the run) and iterations are
    /// numbered starting from 1. Statistics are written while the run executes, so the caller
    /// owns their fate: a `LshadeStatsCsvGuard` created before the call keeps the file only when
    /// the whole search (including every candidate backtest) is accepted, and removes it
    /// otherwise.
    ///
    /// # Arguments
    /// * `initial_strategy_settings` - The initial strategy settings.
    /// * `evaluate` - A function that takes a `ParameterSet` and returns a fitness score.
    /// # Returns
    /// * A vector of `LshadeRspIterationStats`.
    pub fn run<F>(
        &mut self,
        initial_strategy_settings: &settings::StrategySettings,
        evaluate: F,
    ) -> anyhow::Result<Vec<LshadeRspIterationStats>>
    where
        F: Fn(&ParameterSet) -> f64 + Send + Sync + Clone + 'static,
    {
        let threads = initial_strategy_settings.threads.unwrap_or(num_cpus::get());
        self.config.validate(&self.optimization_config)?;
        let pop_size = self.config.population_size;
        let max_evals = self.config.max_evaluations;
        let stall_patience = self.config.stall_patience;
        let mut stats = Vec::new();

        // The DE vector layout is fixed for the whole run.
        let layout = self.de_layout();

        // Initialize memory
        self.init_memory();

        // Reset the chromosome bank so results do not leak between runs, and release
        // it on every exit path (success, `?`, or unwind).
        self.chromosome_bank
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let _bank_guard = BankClearGuard {
            bank: self.chromosome_bank.clone(),
        };

        // Create the initial population, never evaluating more individuals than the budget
        // allows (`max_evaluations >= population_size` is enforced by the validation).
        let init_batch = pop_size.min(max_evals);
        self.create_initial_population(init_batch);

        self.initialize_stats_csv(initial_strategy_settings)?;

        let max_is_best = self.config.get_fitness_direction().as_str() != "min";

        // Evaluate initial population
        println!("Evaluation: #0");
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let batch_size = init_batch;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()?;
        let chromosome_bank = self.chromosome_bank.clone();
        self.fitness_values = pool.install(|| {
            self.population
                .par_iter()
                .map(|ps| {
                    let start_time = std::time::Instant::now();
                    let current_count =
                        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    println!(
                        "# {} from {} {}",
                        current_count,
                        batch_size,
                        ps.format_for_display()
                    );
                    let fitness = Self::evaluate_cached(ps, &chromosome_bank, &evaluate);
                    println!(
                        "# {} from {} is done in {:.3} seconds, fitnesss= {}",
                        current_count,
                        batch_size,
                        start_time.elapsed().as_secs_f64(),
                        fitness
                    );
                    fitness
                })
                .collect()
        });
        self.eval_count = self.fitness_values.len();

        let initial_stat = self.build_iteration_stats(1);
        self.print_iteration_summary(&initial_stat, max_evals);
        self.append_stats_csv(&initial_stat, initial_strategy_settings)?;
        stats.push(initial_stat);

        // Early-stopping (convergence detection) parameters.
        // Stop when the best fitness has not improved by more than a relative
        // RELATIVE_IMPROVEMENT_EPS for `stall_patience` consecutive iterations.
        // `stall_patience` comes from the LSHADE-RSP configuration
        // (`lshade_params.stall_patience`, serde-defaulted when omitted) and is echoed as the
        // iteration count in the "LSHADE-RSP converged" console message.
        // Relative threshold scales with the magnitude of the fitness value, so it
        // works across metrics of very different scale (e.g. -2000.0 .. +999.0).
        const RELATIVE_IMPROVEMENT_EPS: f64 = 1e-6;

        let mut best_so_far = self.direction_best(&self.fitness_values);
        let mut stall_counter: usize = 0;

        let mut iteration = 2;

        loop {
            if self.eval_count >= max_evals {
                break;
            }

            let mut successful_cr = Vec::new();
            let mut successful_f = Vec::new();

            let pop_size_before = self.population.len();
            // Never exceed the configured budget: evaluate at most the remaining evaluations.
            let remaining_budget = max_evals.saturating_sub(self.eval_count);
            let trial_count = pop_size_before.min(remaining_budget);
            if trial_count == 0 {
                break;
            }

            // Evaluate trials in parallel batches
            // Always count evaluations; track success for CR/F memory
            println!("Evaluation: #{}", iteration - 1);
            let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let batch_size = trial_count;
            let chromosome_bank = self.chromosome_bank.clone();
            let trial_results: Vec<(usize, ParameterSet, f64, f64, f64, bool)> =
                pool.install(|| {
                    (0..trial_count)
                        .into_par_iter()
                        .map(|i| {
                            let mut local_rng = rand::thread_rng();
                            let ri = local_rng.gen_range(0..self.memory_cr.len());
                            let mut cr_val = self.memory_cr[ri];
                            let mut f_val;

                            if local_rng.r#gen::<f64>() < 0.1 {
                                cr_val = local_rng.r#gen::<f64>();
                            } else {
                                let noise = (local_rng.r#gen::<f64>() - 0.5) * 0.2;
                                cr_val = (cr_val + noise).clamp(0.0, 1.0);
                            }

                            let ri = local_rng.gen_range(0..self.memory_f.len());
                            let mf = self.memory_f[ri];
                            loop {
                                f_val = mf + 0.1 * (local_rng.r#gen::<f64>() * 2.0 - 1.0).tan();
                                if f_val > 0.0 {
                                    break;
                                }
                            }
                            f_val = f_val.min(1.0);

                            let mutant = self.mutate(i, &layout, &mut local_rng);
                            let trial = self.crossover(i, &layout, &mutant, cr_val, &mut local_rng);
                            let start_time = std::time::Instant::now();
                            let current_count =
                                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                            println!(
                                "# {} from {} {}",
                                current_count,
                                batch_size,
                                trial.format_for_display()
                            );
                            let trial_fitness =
                                Self::evaluate_cached(&trial, &chromosome_bank, &evaluate);
                            println!(
                                "# {} from {} is done in {:.3} seconds, fitnesss= {}",
                                current_count,
                                batch_size,
                                start_time.elapsed().as_secs_f64(),
                                trial_fitness
                            );

                            let ordering = trial_fitness.partial_cmp(&self.fitness_values[i]);
                            let is_better = if max_is_best {
                                ordering == Some(std::cmp::Ordering::Greater)
                            } else {
                                ordering == Some(std::cmp::Ordering::Less)
                            };
                            (i, trial, trial_fitness, cr_val, f_val, is_better)
                        })
                        .collect()
                });

            // Count all evaluations and apply successful trials
            self.eval_count += trial_results.len();
            for (_orig_idx, trial, fitness, cr_v, f_v, is_better) in &trial_results {
                if *is_better {
                    successful_cr.push(*cr_v);
                    successful_f.push(*f_v);
                    self.population.push(trial.clone());
                    self.fitness_values.push(*fitness);
                }
            }

            // LPSR: reduce population to target size
            let target_size = self.calculate_target_population_size();
            while self.population.len() > target_size.max(4) {
                self.reduce_population();
            }

            // Update memory
            self.update_memory(&successful_cr, &successful_f);

            // Calculate stats
            let new_stat = self.build_iteration_stats(iteration);
            let best = new_stat.best_fitness;
            self.print_iteration_summary(&new_stat, max_evals);
            self.append_stats_csv(&new_stat, initial_strategy_settings)?;
            stats.push(new_stat);

            iteration += 1;

            // Convergence detection: update stall counter based on relative improvement
            // of the best fitness. Using a relative threshold keeps the stopping criterion
            // meaningful regardless of the absolute scale of the fitness metric.
            let scale = best_so_far.abs().max(best.abs()).max(1.0);
            let rel_improvement = if max_is_best {
                (best - best_so_far) / scale
            } else {
                (best_so_far - best) / scale
            };
            if rel_improvement > RELATIVE_IMPROVEMENT_EPS {
                best_so_far = best;
                stall_counter = 0;
            } else {
                stall_counter += 1;
            }

            if self.eval_count >= max_evals {
                break;
            }

            if stall_counter >= stall_patience {
                println!(
                    "LSHADE-RSP converged: no relative improvement > {:.6} for {} consecutive iterations. Stopping early at Evals={}/{} (Best={:.5}).",
                    RELATIVE_IMPROVEMENT_EPS, stall_patience, self.eval_count, max_evals, best,
                );
                break;
            }
        }

        anyhow::Ok(stats)
    }

    /// Prints the per-iteration LSHADE-RSP summary line.
    fn print_iteration_summary(&self, stat: &LshadeRspIterationStats, max_evals: usize) {
        println!(
            "LSHADE-RSP Iteration {}: Evals={}/{}, PopSize={}, Best={:.5}, Mean={:.5}, BestChromosome: {}",
            stat.iteration,
            stat.evaluations,
            max_evals,
            stat.population_size,
            stat.best_fitness,
            stat.mean_fitness,
            self.best_chromosome_display(),
        );
    }

    /// Creates (or truncates) the statistics CSV file and writes its header row.
    fn initialize_stats_csv(
        &self,
        strategy_settings: &settings::StrategySettings,
    ) -> anyhow::Result<()> {
        let path = lshade_stats_csv_path(strategy_settings);

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut wtr = csv::WriterBuilder::new().delimiter(b';').from_path(&path)?;

        wtr.write_record([
            "strategy_name",
            "iteration",
            "best_fitness",
            "worst_fitness",
            "mean_fitness",
            "population_size",
            "evaluations",
            "Best_Individual",
        ])?;

        wtr.flush()?;
        anyhow::Ok(())
    }

    /// Appends one iteration's statistics as a row to the statistics CSV file.
    fn append_stats_csv(
        &self,
        stat: &LshadeRspIterationStats,
        strategy_settings: &settings::StrategySettings,
    ) -> anyhow::Result<()> {
        let path = lshade_stats_csv_path(strategy_settings);

        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let mut wtr = csv::WriterBuilder::new().delimiter(b';').from_writer(file);

        let best_individual = self.best_chromosome_display();
        wtr.write_record([
            &strategy_settings.strategy_name,
            &stat.iteration.to_string(),
            &format!("{:.6}", stat.best_fitness),
            &format!("{:.6}", stat.worst_fitness),
            &format!("{:.6}", stat.mean_fitness),
            &stat.population_size.to_string(),
            &stat.evaluations.to_string(),
            &best_individual,
        ])?;

        wtr.flush()?;
        anyhow::Ok(())
    }
}

#[cfg(test)]
mod lshade_tests {
    use super::*;
    use crate::settings;
    use serde_json::Value;
    use std::collections::HashMap;

    fn make_test_opt_config() -> OptimizationConfig {
        let strategy_params_ranges: HashMap<String, settings::ParamSpec> = [
            (
                "param_a".to_string(),
                settings::ParamSpec::Range {
                    start: 0.0,
                    end: 10.0,
                    step: 1.0,
                },
            ),
            (
                "param_b".to_string(),
                settings::ParamSpec::Discrete(vec![
                    Value::Number(serde_json::Number::from(1)),
                    Value::Number(serde_json::Number::from(2)),
                    Value::Number(serde_json::Number::from(3)),
                ]),
            ),
        ]
        .into_iter()
        .collect();

        OptimizationConfig::new()
            .with_strategy_params_ranges(strategy_params_ranges)
            .with_pos_sizer_value_ranges(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(1.0).unwrap(),
            )]))
            .with_slippage_range(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(0.005).unwrap(),
            )]))
            .with_pos_sizer_name("mpr".to_string())
    }

    // ─── Test 1 ────────────────────────────────────────────────────────

    #[test]
    fn test_lshade_config_from_settings() {
        let lshade_params = settings::LshadeRspParams {
            population_size: 100,
            max_evaluations: 5000,
            p_best: 0.15,
            archive_rate: 1.2,
            memory_size: 8,
            fitness_params: settings::FitnessParams {
                fitness_direction: "max".to_string(),
                fitness_value: settings::FitnessValue::TotalReturn,
            },
            stall_patience: 777,
        };

        let config = LshadeRspConfig::from_settings(&lshade_params);

        assert_eq!(config.population_size, 100);
        assert_eq!(config.max_evaluations, 5000);
        assert_eq!(config.p_best, 0.15);
        assert_eq!(config.archive_rate, 1.2);
        assert_eq!(config.memory_size, 8);
        assert_eq!(*config.get_fitness_direction(), "max");
        assert_eq!(config.stall_patience, 777);
    }

    // ─── Test 2 ────────────────────────────────────────────────────────

    #[test]
    fn test_population_initialization() {
        let opt_config = make_test_opt_config();
        let mut optimizer = LshadeRspOptimizer::new().with_optimization_config(opt_config);

        optimizer.create_initial_population(20);

        assert_eq!(optimizer.population.len(), 20);

        for ps in &optimizer.population {
            let params = ps.get_strategy_params();

            // Both "param_a" and "param_b" must be present
            let param_a = params.iter().find(|(n, _)| n == "param_a").unwrap();
            let param_b = params.iter().find(|(n, _)| n == "param_b").unwrap();

            // "param_a" in range [0, 10]
            let a_val = param_a.1.as_f64().unwrap();
            assert!(
                (0.0..=10.0).contains(&a_val),
                "param_a value {} out of [0, 10]",
                a_val
            );

            // "param_b" in {1, 2, 3}
            let b_val = param_b.1.as_f64().unwrap();
            assert!(
                b_val == 1.0 || b_val == 2.0 || b_val == 3.0,
                "param_b value {} not in {{1, 2, 3}}",
                b_val
            );
        }
    }

    // ─── Test 3 ────────────────────────────────────────────────────────

    #[test]
    fn test_mutation_produces_valid_vector() {
        let opt_config = make_test_opt_config();
        let mut optimizer = LshadeRspOptimizer::new().with_optimization_config(opt_config);

        optimizer.create_initial_population(10);
        optimizer.fitness_values = vec![0.0; 10];
        optimizer.init_memory();

        let layout = optimizer.de_layout();
        let mut rng = rand::thread_rng();
        let mutant = optimizer.mutate(0, &layout, &mut rng);

        // The vector covers every DE component: strategy params, pos_sizer_value, slippage.
        assert_eq!(mutant.len(), layout.len());
        assert_eq!(mutant.len(), 2 + 2);

        for ((component, spec), value) in layout.iter().zip(mutant.iter()) {
            match spec {
                settings::ParamSpec::Range { start, end, .. } => {
                    assert!(
                        *value >= *start && *value <= *end,
                        "mutant {:?} value {} out of [{}, {}]",
                        component,
                        value,
                        start,
                        end
                    );
                }
                settings::ParamSpec::Discrete(values) => {
                    // Discrete components must stay inside their allowed domain.
                    let allowed: Vec<f64> = values.iter().filter_map(|v| v.as_f64()).collect();
                    assert!(
                        allowed.iter().any(|a| (a - value).abs() < 1e-12),
                        "mutant {:?} value {} not in {:?}",
                        component,
                        value,
                        allowed
                    );
                }
            }
        }
    }

    // ─── Test 4 ────────────────────────────────────────────────────────

    #[test]
    fn test_crossover_produces_valid_vector() {
        let opt_config = make_test_opt_config();
        let mut optimizer = LshadeRspOptimizer::new().with_optimization_config(opt_config);

        // Use a larger population so mutate() can find distinct r1 / r2.
        optimizer.create_initial_population(10);
        optimizer.fitness_values = vec![0.0; 10];
        optimizer.init_memory();

        let layout = optimizer.de_layout();
        let mut rng = rand::thread_rng();
        let mutant = optimizer.mutate(0, &layout, &mut rng);
        let trial = optimizer.crossover(0, &layout, &mutant, 0.9, &mut rng);

        // Trial must carry every strategy parameter.
        let trial_params = trial.get_strategy_params();
        assert_eq!(trial_params.len(), 2);

        for (name, val) in trial_params {
            let spec = optimizer
                .optimization_config
                .get_strategy_params_ranges()
                .get(name)
                .unwrap();
            assert!(
                val.is_number(),
                "crossover {} value {:?} is not a number",
                name,
                val
            );
            match spec {
                settings::ParamSpec::Range { start, end, .. } => {
                    let v = val.as_f64().unwrap();
                    assert!(v >= *start && v <= *end);
                }
                settings::ParamSpec::Discrete(values) => {
                    // Crossover snaps every component back into its allowed domain.
                    assert!(
                        values.contains(val),
                        "crossover {} value {:?} not in {:?}",
                        name,
                        val,
                        values
                    );
                }
            }
        }

        // The sizer value and slippage are part of the trial as well.
        assert_eq!(*trial.get_pos_sizer_value(), 1.0);
        assert_eq!(*trial.get_slippage(), 0.005);
    }

    // ─── Test 5 ────────────────────────────────────────────────────────

    #[test]
    fn test_lpsr_reduces_population() {
        let opt_config = make_test_opt_config();
        let mut optimizer = LshadeRspOptimizer::new()
            .with_optimization_config(opt_config)
            .with_config(LshadeRspConfig::new()); // archive_rate = 1.0

        optimizer.create_initial_population(10);
        optimizer.fitness_values = vec![0.0; 10];

        let len_before = optimizer.population.len();
        optimizer.reduce_population();
        let len_after = optimizer.population.len();

        assert_eq!(len_before, 10);
        assert_eq!(len_after, 9);
    }

    // ─── Test 6 ────────────────────────────────────────────────────────

    #[test]
    fn test_target_population_size_decreases() {
        let mut optimizer = LshadeRspOptimizer::new().with_config(LshadeRspConfig {
            population_size: 50,
            max_evaluations: 1000,
            p_best: 0.1,
            archive_rate: 1.0,
            memory_size: 5,
            fitness_metric: settings::FitnessValue::default(),
            fitness_direction: "max".to_string(),
            stall_patience: 100,
        });

        optimizer.eval_count = 0;
        let size_start = optimizer.calculate_target_population_size();

        optimizer.eval_count = 500;
        let size_mid = optimizer.calculate_target_population_size();

        optimizer.eval_count = 1000;
        let size_end = optimizer.calculate_target_population_size();

        assert!(
            size_mid < size_start,
            "size_mid={} should be < size_start={}",
            size_mid,
            size_start
        );
        assert!(
            size_end < size_mid,
            "size_end={} should be < size_mid={}",
            size_end,
            size_mid
        );
        assert!(
            size_end >= 4,
            "size_end={} should be >= min size 4",
            size_end
        );
    }

    // ─── Test 7 ────────────────────────────────────────────────────────

    #[test]
    fn test_memory_initialization() {
        let mut optimizer = LshadeRspOptimizer::new().with_config(LshadeRspConfig {
            population_size: 50,
            max_evaluations: 1000,
            p_best: 0.1,
            archive_rate: 1.0,
            memory_size: 5,
            fitness_metric: settings::FitnessValue::default(),
            fitness_direction: "max".to_string(),
            stall_patience: 100,
        });

        optimizer.init_memory();

        assert_eq!(optimizer.memory_cr.len(), 5);
        assert_eq!(optimizer.memory_f.len(), 5);

        for &val in &optimizer.memory_cr {
            assert!((val - 0.5).abs() < 1e-10, "memory_cr value {} != 0.5", val);
        }
        for &val in &optimizer.memory_f {
            assert!((val - 0.5).abs() < 1e-10, "memory_f value {} != 0.5", val);
        }
    }

    // ─── Test 8 ────────────────────────────────────────────────────────

    #[test]
    fn test_best_index_respects_fitness_direction() {
        for (direction, expected_idx) in [("max", 2), ("min", 1)] {
            let mut optimizer = LshadeRspOptimizer::new()
                .with_optimization_config(make_test_opt_config())
                .with_config(LshadeRspConfig {
                    population_size: 4,
                    max_evaluations: 8,
                    p_best: 0.1,
                    archive_rate: 1.0,
                    memory_size: 5,
                    fitness_metric: settings::FitnessValue::default(),
                    fitness_direction: direction.to_string(),
                    stall_patience: 100,
                });

            optimizer.create_initial_population(3);
            optimizer.fitness_values = vec![1.0, -5.0, 10.0];

            assert_eq!(
                optimizer.best_index(),
                expected_idx,
                "direction={}",
                direction
            );
            assert_eq!(
                optimizer.best_chromosome_display(),
                optimizer.population[expected_idx].format_for_display()
            );
        }
    }

    // ─── Test 9 ────────────────────────────────────────────────────────

    #[test]
    fn test_evaluate_cached_reuses_cached_fitness() {
        let opt_config = make_test_opt_config();
        let optimizer = LshadeRspOptimizer::new().with_optimization_config(opt_config);
        let bank = optimizer.chromosome_bank.clone();

        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter_clone = counter.clone();
        let evaluate = move |params: &ParameterSet| -> f64 {
            counter_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            params
                .get_strategy_params()
                .iter()
                .find(|(n, _)| n == "param_a")
                .and_then(|(_, v)| v.as_f64())
                .unwrap_or(0.0)
        };

        let make_params = |param_a: i64| {
            ParameterSet::new()
                .with_strategy_params(vec![(
                    "param_a".to_string(),
                    serde_json::Value::Number(serde_json::Number::from(param_a)),
                )])
                .with_pos_sizer_name("mpr".to_string())
                .with_pos_sizer_value(1.0)
                .with_slippage(0.005)
        };
        let first = make_params(1);
        let second = make_params(2);

        let fitness_first = LshadeRspOptimizer::evaluate_cached(&first, &bank, &evaluate);
        let fitness_first_again = LshadeRspOptimizer::evaluate_cached(&first, &bank, &evaluate);
        assert_eq!(fitness_first, fitness_first_again);
        assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), 1);

        LshadeRspOptimizer::evaluate_cached(&second, &bank, &evaluate);
        assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(bank.lock().unwrap_or_else(|e| e.into_inner()).len(), 2);
    }

    /// Two candidates whose 64-bit digest collides must not share a fitness value: the cache stores
    /// the whole parameter set and compares it on lookup, so a collision is a cache miss.
    #[test]
    fn test_fitness_cache_rejects_a_colliding_candidate() {
        let make_params = |param_a: i64| {
            ParameterSet::new()
                .with_strategy_params(vec![(
                    "param_a".to_string(),
                    serde_json::Value::Number(serde_json::Number::from(param_a)),
                )])
                .with_pos_sizer_name("mpr".to_string())
                .with_pos_sizer_value(1.0)
                .with_slippage(0.005)
        };
        let candidate = make_params(1);
        let colliding = make_params(2);

        let bank = std::sync::Arc::new(std::sync::Mutex::new(FitnessCache::new()));
        // Simulate a collision: the other candidate's fitness sits in this candidate's digest bucket.
        bank.lock().unwrap_or_else(|e| e.into_inner()).insert(
            hash_parameter_set(&candidate),
            vec![(colliding.clone(), 999.0)],
        );

        {
            let bank = bank.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(
                cache_lookup(&bank, &candidate),
                None,
                "a colliding entry must not be returned as this candidate's fitness"
            );
            assert!(!cache_contains(&bank, &candidate));
        }

        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter_clone = counter.clone();
        let evaluate = move |_params: &ParameterSet| -> f64 {
            counter_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            1.0
        };

        assert_eq!(
            LshadeRspOptimizer::evaluate_cached(&candidate, &bank, &evaluate),
            1.0
        );
        assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), 1);

        // Both candidates now live side by side in the same bucket, each with its own fitness.
        let bank_guard = bank.lock().unwrap_or_else(|e| e.into_inner());
        let bucket = bank_guard
            .get(&hash_parameter_set(&candidate))
            .expect("the bucket must still be there");
        assert_eq!(bucket.len(), 2);
        assert_eq!(cache_lookup(&bank_guard, &candidate), Some(1.0));
        assert!(
            bucket
                .iter()
                .any(|(c, fitness)| *c == colliding && *fitness == 999.0),
            "the colliding entry must be preserved next to the real one"
        );
    }

    // ─── Test 10 ───────────────────────────────────────────────────────

    fn make_test_strategy_settings(exit_results_path: &str) -> settings::StrategySettings {
        let escaped_path = exit_results_path.replace('\\', "\\\\");
        let json = format!(
            r#"{{
                "threads": 2,
                "strategy_name": "Test_Strategy",
                "strategy_path": "unused.dylib",
                "exit_results_path": "{}",
                "strategy_weight": 1.0,
                "slippage": [0.005],
                "data": {{ "data_path": "unused", "timeframe": "1min" }},
                "symbols": ["Si-3.23"],
                "strategy_params": {{ "param_a": [0, 10, 1] }},
                "pos_sizer_params": {{
                    "pos_sizer_name": "mpr",
                    "pos_sizer_params": {{}},
                    "pos_sizer_value": [1.0]
                }},
                "margin_params": {{ "min_margin": 0.5, "margin_call_type": "close_deal" }},
                "portfolio_settings_for_strategy": {{ "metrics_calculation_mode": "offline" }},
                "optimizer_type": "Grid_Search"
            }}"#,
            escaped_path
        );
        serde_json::from_str(&json).unwrap()
    }

    #[test]
    fn test_run_writes_stats_csv_per_iteration_and_clears_bank() {
        let temp_dir =
            std::env::temp_dir().join(format!("farukon_lshade_stats_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let strategy_settings = make_test_strategy_settings(&temp_dir.to_string_lossy());

        let mut optimizer = LshadeRspOptimizer::new()
            .with_optimization_config(make_test_opt_config())
            .with_config(LshadeRspConfig {
                population_size: 4,
                max_evaluations: 8,
                p_best: 0.1,
                archive_rate: 1.0,
                memory_size: 5,
                fitness_metric: settings::FitnessValue::default(),
                fitness_direction: "max".to_string(),
                stall_patience: 100,
            });

        let evaluate = |params: &ParameterSet| -> f64 {
            params
                .get_strategy_params()
                .iter()
                .find(|(n, _)| n == "param_a")
                .and_then(|(_, v)| v.as_f64())
                .unwrap_or(0.0)
        };

        let stats = optimizer.run(&strategy_settings, evaluate).unwrap();
        assert!(!stats.is_empty());
        assert_eq!(stats[0].iteration, 1);

        let csv_path = temp_dir.join("lshade_optimization_results.csv");
        let content = std::fs::read_to_string(&csv_path).unwrap();
        let rows: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            rows.len(),
            stats.len() + 1,
            "expected one header row plus one row per iteration, got {:?}",
            rows
        );
        assert!(rows[0].starts_with("strategy_name;iteration;"));
        assert!(
            rows[0].ends_with(";Best_Individual"),
            "header must carry the best-individual column, got {:?}",
            rows[0]
        );
        assert!(rows[1].starts_with("Test_Strategy;1;"));
        for (i, row) in rows[1..].iter().enumerate() {
            assert_eq!(stats[i].iteration, i + 1);
            assert!(row.starts_with(&format!("Test_Strategy;{};", i + 1)));
            // The last column holds the best individual of the iteration.
            let best_individual = row.rsplit(';').next().unwrap_or_default();
            assert!(
                best_individual.contains("pos_sizer_type") && best_individual.contains("slippage"),
                "row {} has no best-individual column: {:?}",
                i + 1,
                row
            );
            assert!(
                best_individual.starts_with('{'),
                "row {} best individual is not a parameter set: {:?}",
                i + 1,
                best_individual
            );
        }

        assert!(
            optimizer
                .chromosome_bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty(),
            "chromosome bank must be released after run"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    // ─── Test 10b ──────────────────────────────────────────────────────

    /// Regression (finding C8): a run that is reported as failed must leave no statistics CSV.
    ///
    /// The statistics file is created and appended while the run executes, so a candidate failure
    /// detected after `run` returns would otherwise leave plausible but partial per-iteration
    /// history behind. The caller keeps the file through `LshadeStatsCsvGuard` only when the whole
    /// search is accepted.
    #[test]
    fn test_failed_run_leaves_no_stats_csv() {
        let temp_dir = std::env::temp_dir().join(format!(
            "farukon_lshade_failed_run_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let strategy_settings = make_test_strategy_settings(&temp_dir.to_string_lossy());
        let make_optimizer = || {
            LshadeRspOptimizer::new()
                .with_optimization_config(make_test_opt_config())
                .with_config(LshadeRspConfig {
                    population_size: 4,
                    max_evaluations: 8,
                    p_best: 0.1,
                    archive_rate: 1.0,
                    memory_size: 5,
                    fitness_metric: settings::FitnessValue::default(),
                    fitness_direction: "max".to_string(),
                    stall_patience: 100,
                })
        };
        let evaluate = |params: &ParameterSet| -> f64 {
            params
                .get_strategy_params()
                .iter()
                .find(|(n, _)| n == "param_a")
                .and_then(|(_, v)| v.as_f64())
                .unwrap_or(0.0)
        };
        let stats_path = lshade_stats_csv_path(&strategy_settings);

        // An accepted run commits the guard and keeps its statistics.
        {
            let mut optimizer = make_optimizer();
            let guard = LshadeStatsCsvGuard::new(&strategy_settings);
            assert_eq!(guard.path(), stats_path.as_path());
            optimizer.run(&strategy_settings, evaluate).unwrap();
            guard.commit();
        }
        assert!(
            stats_path.exists(),
            "an accepted run must keep its statistics CSV"
        );

        // A run the caller reports as failed drops the guard uncommitted, exactly like the
        // candidate-failure path in `optimizers.rs`, and takes the statistics CSV with it.
        {
            let mut optimizer = make_optimizer();
            let guard = LshadeStatsCsvGuard::new(&strategy_settings);
            let stats = optimizer.run(&strategy_settings, evaluate).unwrap();
            assert!(!stats.is_empty());
            assert!(
                stats_path.exists(),
                "the run writes statistics while it executes"
            );
            drop(guard);
        }
        assert!(
            !stats_path.exists(),
            "a failed run must leave no LSHADE statistics CSV behind"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    // ─── Test 11 ───────────────────────────────────────────────────────

    #[test]
    fn test_reduce_population_removes_worst_per_direction() {
        // fitness_values: index 2 is the max (9.0), index 3 is the min (-2.0)
        for (direction, worst_idx) in [("max", 3usize), ("min", 2usize)] {
            let mut optimizer = LshadeRspOptimizer::new()
                .with_optimization_config(make_test_opt_config())
                .with_config(LshadeRspConfig {
                    population_size: 6,
                    max_evaluations: 12,
                    p_best: 0.1,
                    archive_rate: 1.0,
                    memory_size: 5,
                    fitness_metric: settings::FitnessValue::default(),
                    fitness_direction: direction.to_string(),
                    stall_patience: 100,
                });

            optimizer.create_initial_population(6);
            optimizer.fitness_values = vec![3.0, 1.0, 9.0, -2.0, 5.0, 0.5];

            let mut expected_fitness = optimizer.fitness_values.clone();
            expected_fitness.remove(worst_idx);
            let mut expected_population = optimizer.population.clone();
            expected_population.remove(worst_idx);

            optimizer.reduce_population();

            assert_eq!(
                optimizer.fitness_values, expected_fitness,
                "direction={} removed the wrong fitness value",
                direction
            );
            assert_eq!(
                optimizer.population, expected_population,
                "direction={} removed the wrong individual",
                direction
            );
        }
    }

    // ─── Test 12 ───────────────────────────────────────────────────────

    #[test]
    fn test_pbest_index_respects_fitness_direction() {
        let mut rng = rand::thread_rng();
        // p_best = 0.05 with a population of 3 yields p_num = 1, so the pbest index
        // is deterministically the fittest individual for the configured direction.
        for (direction, expected_idx) in [("max", 2usize), ("min", 1usize)] {
            let mut optimizer = LshadeRspOptimizer::new()
                .with_optimization_config(make_test_opt_config())
                .with_config(LshadeRspConfig {
                    population_size: 3,
                    max_evaluations: 6,
                    p_best: 0.05,
                    archive_rate: 1.0,
                    memory_size: 5,
                    fitness_metric: settings::FitnessValue::default(),
                    fitness_direction: direction.to_string(),
                    stall_patience: 100,
                });

            optimizer.create_initial_population(3);
            optimizer.fitness_values = vec![1.0, -5.0, 10.0];

            for _ in 0..20 {
                assert_eq!(
                    optimizer.pbest_index(&mut rng),
                    expected_idx,
                    "direction={}",
                    direction
                );
            }
        }
    }

    // ─── Test 13 ───────────────────────────────────────────────────────

    #[test]
    fn test_run_stats_best_worst_respect_fitness_direction() {
        for direction in ["max", "min"] {
            let temp_dir = std::env::temp_dir().join(format!(
                "farukon_lshade_direction_test_{}_{}",
                direction,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&temp_dir);
            let strategy_settings = make_test_strategy_settings(&temp_dir.to_string_lossy());

            let mut optimizer = LshadeRspOptimizer::new()
                .with_optimization_config(make_test_opt_config())
                .with_config(LshadeRspConfig {
                    population_size: 4,
                    max_evaluations: 8,
                    p_best: 0.1,
                    archive_rate: 1.0,
                    memory_size: 5,
                    fitness_metric: settings::FitnessValue::default(),
                    fitness_direction: direction.to_string(),
                    stall_patience: 100,
                });

            let evaluate = |params: &ParameterSet| -> f64 {
                params
                    .get_strategy_params()
                    .iter()
                    .find(|(n, _)| n == "param_a")
                    .and_then(|(_, v)| v.as_f64())
                    .unwrap_or(0.0)
            };

            let stats = optimizer.run(&strategy_settings, evaluate).unwrap();
            assert!(!stats.is_empty());

            for stat in &stats {
                if direction == "min" {
                    assert!(
                        stat.best_fitness <= stat.worst_fitness,
                        "min direction: best {} > worst {}",
                        stat.best_fitness,
                        stat.worst_fitness
                    );
                } else {
                    assert!(
                        stat.best_fitness >= stat.worst_fitness,
                        "max direction: best {} < worst {}",
                        stat.best_fitness,
                        stat.worst_fitness
                    );
                }
            }

            let _ = std::fs::remove_dir_all(&temp_dir);
        }
    }

    // ─── Test 14 ───────────────────────────────────────────────────────

    #[test]
    fn test_snap_to_spec_respects_range_grid_and_discrete_domain() {
        let range_spec = settings::ParamSpec::Range {
            start: 0.0,
            end: 10.0,
            step: 2.0,
        };
        // Off-grid values land on the step grid, out-of-range values on the bounds.
        assert_eq!(snap_to_spec(&range_spec, 3.1).as_f64().unwrap(), 4.0);
        assert_eq!(snap_to_spec(&range_spec, 2.9).as_f64().unwrap(), 2.0);
        assert_eq!(snap_to_spec(&range_spec, -5.0).as_f64().unwrap(), 0.0);
        assert_eq!(snap_to_spec(&range_spec, 99.0).as_f64().unwrap(), 10.0);
        assert_eq!(snap_to_spec(&range_spec, f64::NAN).as_f64().unwrap(), 0.0);

        // The step grid is anchored at `start`, not at zero: with start=1, step=2 the
        // allowed values are {1, 3, 5, 7, 9}. The old zero-anchored formula produced 2 or 4.
        let offset_range_spec = settings::ParamSpec::Range {
            start: 1.0,
            end: 9.0,
            step: 2.0,
        };
        let allowed = [1.0, 3.0, 5.0, 7.0, 9.0];
        for raw in [-7.5, 1.0, 1.4, 2.0, 2.6, 3.5, 4.0, 6.1, 8.9, 9.0, 42.0] {
            let snapped = snap_to_spec(&offset_range_spec, raw).as_f64().unwrap();
            assert!(
                allowed.contains(&snapped),
                "raw {} snapped to {}, which is not one of {:?}",
                raw,
                snapped,
                allowed
            );
        }
        // Spot-check that the nearest grid point inside the offset domain is chosen.
        // An exact half-step (raw 2.0) resolves upward, like `f64::round`.
        assert_eq!(snap_to_spec(&offset_range_spec, 2.0).as_f64().unwrap(), 3.0);
        assert_eq!(snap_to_spec(&offset_range_spec, 2.6).as_f64().unwrap(), 3.0);
        assert_eq!(snap_to_spec(&offset_range_spec, 1.0).as_f64().unwrap(), 1.0);
        assert_eq!(snap_to_spec(&offset_range_spec, 9.0).as_f64().unwrap(), 9.0);
        // NaN falls back to the domain start.
        assert_eq!(
            snap_to_spec(&offset_range_spec, f64::NAN).as_f64().unwrap(),
            1.0
        );

        let discrete_spec = settings::ParamSpec::Discrete(vec![
            Value::Number(serde_json::Number::from(1)),
            Value::Number(serde_json::Number::from(5)),
            Value::Number(serde_json::Number::from(9)),
        ]);
        // Discrete values snap to the nearest allowed entry.
        assert_eq!(
            snap_to_spec(&discrete_spec, 4.4),
            Value::Number(serde_json::Number::from(5))
        );
        assert_eq!(
            snap_to_spec(&discrete_spec, 7.6),
            Value::Number(serde_json::Number::from(9))
        );
        assert_eq!(
            snap_to_spec(&discrete_spec, 0.0),
            Value::Number(serde_json::Number::from(1))
        );
    }

    // ─── Test 15 ───────────────────────────────────────────────────────

    #[test]
    fn test_lshade_config_validation_rejects_impossible_settings() {
        let opt_config = make_test_opt_config();

        let valid = LshadeRspConfig {
            population_size: 4,
            max_evaluations: 8,
            p_best: 0.1,
            archive_rate: 1.0,
            memory_size: 5,
            fitness_metric: settings::FitnessValue::default(),
            fitness_direction: "max".to_string(),
            stall_patience: 100,
        };
        assert!(valid.validate(&opt_config).is_ok());

        // A population below 4 cannot supply three distinct DE members.
        for population_size in 0..4 {
            let config = LshadeRspConfig {
                population_size,
                ..valid.clone()
            };
            assert!(
                config.validate(&opt_config).is_err(),
                "population_size {} must be rejected",
                population_size
            );
        }

        // The initial population must fit into the evaluation budget.
        let config = LshadeRspConfig {
            population_size: 10,
            max_evaluations: 9,
            ..valid.clone()
        };
        assert!(config.validate(&opt_config).is_err());

        // An empty F/CR memory cannot be sampled.
        let config = LshadeRspConfig {
            memory_size: 0,
            ..valid.clone()
        };
        assert!(config.validate(&opt_config).is_err());

        // No optimizable strategy parameter means nothing to evolve.
        let empty_config = OptimizationConfig::new()
            .with_pos_sizer_value_ranges(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(1.0).unwrap(),
            )]))
            .with_slippage_range(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(0.005).unwrap(),
            )]))
            .with_pos_sizer_name("mpr".to_string());
        assert!(valid.validate(&empty_config).is_err());
    }

    // ─── Test 16 ───────────────────────────────────────────────────────

    /// Builds an optimization config whose position sizer contributes an additional
    /// parameter, so the DE vector has to cover it too.
    fn make_test_opt_config_with_additional_param() -> OptimizationConfig {
        let strategy_params_ranges: HashMap<String, settings::ParamSpec> = [(
            "param_a".to_string(),
            settings::ParamSpec::Range {
                start: 0.0,
                end: 6.0,
                step: 1.0,
            },
        )]
        .into_iter()
        .collect();
        let additional: HashMap<String, settings::ParamSpec> = [(
            "extra".to_string(),
            settings::ParamSpec::Discrete(vec![
                Value::Number(serde_json::Number::from(2)),
                Value::Number(serde_json::Number::from(4)),
            ]),
        )]
        .into_iter()
        .collect();

        OptimizationConfig::new()
            .with_strategy_params_ranges(strategy_params_ranges)
            .with_pos_sizer_additional_params(additional)
            .with_pos_sizer_value_ranges(settings::ParamSpec::Discrete(vec![
                Value::Number(serde_json::Number::from(1)),
                Value::Number(serde_json::Number::from(2)),
            ]))
            .with_slippage_range(settings::ParamSpec::Range {
                start: 0.001,
                end: 0.01,
                step: 0.001,
            })
            .with_pos_sizer_name("mpr".to_string())
    }

    #[test]
    fn test_initial_population_and_trials_cover_all_components() {
        let mut optimizer = LshadeRspOptimizer::new()
            .with_optimization_config(make_test_opt_config_with_additional_param());

        optimizer.create_initial_population(10);
        optimizer.fitness_values = vec![0.0; 10];
        optimizer.init_memory();

        let layout = optimizer.de_layout();
        // param_a + pos_sizer_value + slippage + extra
        assert_eq!(layout.len(), 4);

        for ps in &optimizer.population {
            let additional = ps
                .get_pos_sizer_additional_params()
                .iter()
                .find(|(n, _)| n == "extra")
                .map(|(_, v)| v.as_f64().unwrap());
            assert!(
                matches!(additional, Some(v) if v == 2.0 || v == 4.0),
                "initial individual lacks a valid 'extra' parameter: {:?}",
                ps.get_pos_sizer_additional_params()
            );
            assert!(
                matches!(*ps.get_pos_sizer_value(), 1.0 | 2.0),
                "pos_sizer_value {} outside its discrete spec",
                ps.get_pos_sizer_value()
            );
            let slippage = *ps.get_slippage();
            assert!(
                (0.001..=0.01).contains(&slippage),
                "slippage {} outside its range",
                slippage
            );
        }

        let mut rng = rand::thread_rng();
        let mutant = optimizer.mutate(0, &layout, &mut rng);
        let trial = optimizer.crossover(0, &layout, &mutant, 1.0, &mut rng);

        assert_eq!(mutant.len(), layout.len());
        let trial_additional = trial
            .get_pos_sizer_additional_params()
            .iter()
            .find(|(n, _)| n == "extra")
            .map(|(_, v)| v.as_f64().unwrap());
        assert!(
            matches!(trial_additional, Some(v) if v == 2.0 || v == 4.0),
            "trial 'extra' parameter left its discrete spec: {:?}",
            trial.get_pos_sizer_additional_params()
        );
        assert!(matches!(*trial.get_pos_sizer_value(), 1.0 | 2.0));
    }

    // ─── Test 17 ───────────────────────────────────────────────────────

    #[test]
    fn test_run_respects_max_evaluations_budget() {
        let temp_dir =
            std::env::temp_dir().join(format!("farukon_lshade_budget_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let strategy_settings = make_test_strategy_settings(&temp_dir.to_string_lossy());

        let mut optimizer = LshadeRspOptimizer::new()
            .with_optimization_config(make_test_opt_config())
            .with_config(LshadeRspConfig {
                population_size: 4,
                max_evaluations: 5,
                p_best: 0.1,
                archive_rate: 1.0,
                memory_size: 5,
                fitness_metric: settings::FitnessValue::default(),
                fitness_direction: "max".to_string(),
                stall_patience: 100,
            });

        let evaluations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = evaluations.clone();
        let evaluate = move |params: &ParameterSet| -> f64 {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            params
                .get_strategy_params()
                .iter()
                .find(|(n, _)| n == "param_a")
                .and_then(|(_, v)| v.as_f64())
                .unwrap_or(0.0)
        };

        let stats = optimizer.run(&strategy_settings, evaluate).unwrap();
        assert!(!stats.is_empty());
        assert!(
            optimizer.eval_count <= 5,
            "eval_count {} exceeded the budget of 5",
            optimizer.eval_count
        );
        assert!(
            evaluations.load(std::sync::atomic::Ordering::Relaxed) <= 5,
            "the fitness function was called more often than the budget allows"
        );
        for stat in &stats {
            assert!(
                stat.evaluations <= 5,
                "iteration {} reports {} evaluations",
                stat.iteration,
                stat.evaluations
            );
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    // ─── Test 18 ───────────────────────────────────────────────────────

    #[test]
    fn test_run_rejects_population_below_four() {
        let temp_dir = std::env::temp_dir().join(format!(
            "farukon_lshade_invalid_pop_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let strategy_settings = make_test_strategy_settings(&temp_dir.to_string_lossy());

        for population_size in [1usize, 2, 3] {
            let mut optimizer = LshadeRspOptimizer::new()
                .with_optimization_config(make_test_opt_config())
                .with_config(LshadeRspConfig {
                    population_size,
                    max_evaluations: 100,
                    p_best: 0.1,
                    archive_rate: 1.0,
                    memory_size: 5,
                    fitness_metric: settings::FitnessValue::default(),
                    fitness_direction: "max".to_string(),
                    stall_patience: 100,
                });
            let evaluate = |_params: &ParameterSet| -> f64 { 0.0 };
            assert!(
                optimizer.run(&strategy_settings, evaluate).is_err(),
                "population_size {} must be rejected before the run starts",
                population_size
            );
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

#[cfg(test)]
mod ga_tests {
    use super::*;
    use crate::settings;
    use serde_json::Value;
    use std::collections::HashMap;

    fn make_test_ga_config(population_size: usize, elite_size: usize) -> GAConfig {
        GAConfig {
            population_size,
            elite_size,
            max_generations: 2,
            p_crossover: 0.8,
            p_mutation: 0.2,
            fitness_metric: settings::FitnessValue::default(),
            fitness_direction: "max".to_string(),
            std_stop: 0.0,
        }
    }

    fn make_test_opt_config() -> OptimizationConfig {
        let strategy_params_ranges: HashMap<String, settings::ParamSpec> = [(
            "param_a".to_string(),
            settings::ParamSpec::Discrete(vec![
                Value::Number(serde_json::Number::from(1)),
                Value::Number(serde_json::Number::from(2)),
            ]),
        )]
        .into_iter()
        .collect();

        OptimizationConfig::new()
            .with_strategy_params_ranges(strategy_params_ranges)
            .with_pos_sizer_value_ranges(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(1.0).unwrap(),
            )]))
            .with_slippage_range(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(0.005).unwrap(),
            )]))
            .with_pos_sizer_name("mpr".to_string())
    }

    fn make_individ(param_a: i64) -> ParameterSet {
        ParameterSet::new()
            .with_strategy_params(vec![(
                "param_a".to_string(),
                Value::Number(serde_json::Number::from(param_a)),
            )])
            .with_pos_sizer_name("mpr".to_string())
            .with_pos_sizer_value(1.0)
            .with_slippage(0.005)
    }

    #[test]
    fn test_ga_config_validation_rejects_invalid_combinations() {
        assert!(make_test_ga_config(10, 2).validate().is_ok());
        // An empty elite pool has no first parent.
        assert!(make_test_ga_config(10, 0).validate().is_err());
        // A population of one cannot be split into parents.
        assert!(make_test_ga_config(1, 1).validate().is_err());
        assert!(make_test_ga_config(0, 0).validate().is_err());
        // The elite pool must leave at least one non-elite individual.
        assert!(make_test_ga_config(5, 5).validate().is_err());
    }

    #[test]
    fn test_tournament_selection_keeps_population_size() {
        // Small elite/population combinations used to underflow or index an empty elite pool.
        for (population_size, elite_size) in [(2usize, 1usize), (3, 1), (3, 2), (4, 3), (10, 2)] {
            let config = make_test_ga_config(population_size, elite_size);
            config.validate().unwrap();
            let ga = GeneticAlgorythm::new()
                .with_ga_config(config)
                .with_optimization_config(make_test_opt_config());

            let results: Vec<(ParameterSet, f64)> = (0..population_size)
                .map(|i| (make_individ(i as i64), i as f64))
                .collect();

            let next_gen = ga.tournament_selection(&results);
            assert_eq!(
                next_gen.len(),
                population_size,
                "population_size={} elite_size={}",
                population_size,
                elite_size
            );
        }
    }

    #[test]
    fn test_tournament_selection_is_total_with_empty_elite_results() {
        // Defensive case: results shorter than the configured elite pool must not panic.
        let ga = GeneticAlgorythm::new()
            .with_ga_config(make_test_ga_config(5, 2))
            .with_optimization_config(make_test_opt_config());

        let next_gen = ga.tournament_selection(&[(make_individ(1), 1.0)]);
        assert_eq!(next_gen.len(), 5);
    }

    /// A 64-bit digest collision must not hand one candidate another candidate's fitness: the GA
    /// cache stores the whole parameter set next to the digest and compares it on lookup.
    #[test]
    fn test_evaluate_population_ignores_a_colliding_cached_candidate() {
        let ga = GeneticAlgorythm::new()
            .with_ga_config(make_test_ga_config(2, 1))
            .with_optimization_config(make_test_opt_config());

        let candidate = make_individ(1);
        let colliding = make_individ(2);
        {
            // Simulate a collision: a different candidate sits in this candidate's digest bucket
            // with a fitness of its own.
            let mut bank = ga.chromosome_bank.lock().unwrap();
            bank.insert(hash_parameter_set(&candidate), vec![(colliding, 999.0)]);
        }

        let results = ga
            .evaluate_population(1, std::slice::from_ref(&candidate), |params| {
                params.get_strategy_params()[0].1.as_f64().unwrap()
            })
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0].1, 1.0,
            "the colliding candidate's cached fitness must not be reused"
        );

        let bank = ga.chromosome_bank.lock().unwrap();
        assert_eq!(cache_lookup(&bank, &candidate), Some(1.0));
    }
}

#[cfg(test)]
mod grid_search_tests {
    use super::*;
    use crate::settings;
    use serde_json::Value;
    use std::collections::HashMap;

    fn make_config() -> OptimizationConfig {
        let strategy_params_ranges: HashMap<String, settings::ParamSpec> = [(
            "window".to_string(),
            settings::ParamSpec::Discrete(vec![
                Value::Number(serde_json::Number::from(10)),
                Value::Number(serde_json::Number::from(20)),
            ]),
        )]
        .into_iter()
        .collect();
        let additional: HashMap<String, settings::ParamSpec> = [(
            "extra".to_string(),
            settings::ParamSpec::Discrete(vec![
                Value::Number(serde_json::Number::from(1)),
                Value::Number(serde_json::Number::from(2)),
                Value::Number(serde_json::Number::from(3)),
            ]),
        )]
        .into_iter()
        .collect();

        OptimizationConfig::new()
            .with_strategy_params_ranges(strategy_params_ranges)
            .with_pos_sizer_additional_params(additional)
            .with_pos_sizer_value_ranges(settings::ParamSpec::Discrete(vec![
                Value::Number(serde_json::Number::from_f64(1.0).unwrap()),
                Value::Number(serde_json::Number::from_f64(2.0).unwrap()),
            ]))
            .with_slippage_range(settings::ParamSpec::Discrete(vec![Value::Number(
                serde_json::Number::from_f64(0.005).unwrap(),
            )]))
            .with_pos_sizer_name("mpr".to_string())
    }

    #[test]
    fn test_grid_search_covers_all_additional_sizer_parameter_values() {
        let config = make_config();
        let optimizer = GridSearchOptimizer::new().with_optimization_config(config.clone());

        // window (2) * extra (3) * pos_sizer_value (2) * slippage (1)
        let expected = 2 * 3 * 2;
        let total = optimizer.calculate_total_combinations().unwrap();
        assert_eq!(total, expected as u128);

        let combinations: Vec<ParameterSet> = config.generate_all_combinations_iter().collect();
        assert_eq!(
            combinations.len(),
            expected,
            "generated combinations must match the reported total"
        );

        // Every additional-parameter value appears, not just the first one.
        let mut extra_values: Vec<f64> = combinations
            .iter()
            .map(|ps| {
                ps.get_pos_sizer_additional_params()
                    .iter()
                    .find(|(name, _)| name == "extra")
                    .and_then(|(_, v)| v.as_f64())
                    .expect("every set must carry the additional parameter")
            })
            .collect();
        extra_values.sort_by(|a, b| a.partial_cmp(b).unwrap());
        extra_values.dedup();
        assert_eq!(extra_values, vec![1.0, 2.0, 3.0]);

        // Every combination is unique.
        let unique_count = combinations
            .iter()
            .map(|ps| ps.format_for_display())
            .collect::<std::collections::HashSet<_>>()
            .len();
        assert_eq!(unique_count, expected);
    }

    /// A Cartesian product that does not fit in `u128` must be reported as an error naming an axis
    /// instead of wrapping (release) or panicking (overflow-checked builds) while generating.
    #[test]
    fn test_combination_count_overflow_is_reported() {
        // Four axes of 10^12 values each: 10^48 combinations, far beyond `u128::MAX` (~3.4e38).
        let ranges: HashMap<String, settings::ParamSpec> = (0..4)
            .map(|i| {
                (
                    format!("axis_{i}"),
                    settings::ParamSpec::Range {
                        start: 0.0,
                        end: 1e12 - 1.0,
                        step: 1.0,
                    },
                )
            })
            .collect();
        let config = OptimizationConfig::new().with_strategy_params_ranges(ranges);
        let optimizer = GridSearchOptimizer::new().with_optimization_config(config);

        let error = optimizer
            .calculate_total_combinations()
            .expect_err("an overflowing combination count must not wrap");
        let message = format!("{error}");
        assert!(
            message.contains("axis_"),
            "the error must name the overflowing axis, got: {message}"
        );
    }

    /// `sysinfo` reports `available_memory()` in bytes; the OOM guard must compare bytes with bytes.
    /// The former `* 1024` conversion inflated the threshold 1024x and let oversized grids through.
    #[test]
    fn test_memory_guard_compares_bytes_with_bytes() {
        // 1_000 sets * 1_024 bytes = 1_024_000 bytes; 1_000_000 available bytes put the 80% limit
        // at 800_000 bytes, so the guard must reject it (the 1024x-inflated limit would not).
        let rejected = GridSearchOptimizer::check_estimated_memory(1_000, 1_024, 1_000_000);
        assert!(
            rejected.is_err(),
            "1_024_000 estimated bytes must not fit into an 800_000-byte limit"
        );
        let message = format!("{}", rejected.unwrap_err());
        assert!(
            message.contains("1024000") && message.contains("800000"),
            "the error must state both the estimate and the byte limit, got: {message}"
        );

        // The same request fits once the machine really has 10 MB available.
        assert!(GridSearchOptimizer::check_estimated_memory(1_000, 1_024, 10_000_000).is_ok());
    }

    /// The estimate itself must not wrap when the combination count times the set size overflows.
    #[test]
    fn test_memory_estimate_overflow_is_reported() {
        assert!(
            GridSearchOptimizer::check_estimated_memory(u64::MAX as u128, 1_024, u64::MAX).is_err()
        );
        assert!(GridSearchOptimizer::check_estimated_memory(u128::MAX, 1_024, u64::MAX).is_err());
    }
}
