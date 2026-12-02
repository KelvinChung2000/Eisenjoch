//! Configuration for the Beckmann optimal transport placer.

use crate::netlist::NetId;
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SweepMode {
    /// Route from a shared terminal meeting point and move both ends against
    /// the resulting congestion-priced distance field.
    #[default]
    JacobiHub,
    /// Every cell scans the full grid against a frozen dist_cache; winning moves
    /// apply together, damped by `jacobi_alpha`.
    JacobiFullscan,
    /// Cells in topo order bisect x then y, commit immediately, and refresh
    /// dist_cache for the nets they drive.
    SequentialBisection,
    /// Every cell runs the 2D quadtree with a K×K seed against a frozen
    /// dist_cache in parallel; winning moves apply together.
    JacobiBisection,
    /// Best-first branch-and-bound over a per-net region-min pyramid; returns
    /// the same argmin as fullscan under the frozen `dist_cache`.
    JacobiBB,
    /// Cells greedy-colored by net adjacency (high-fanout nets excluded); each
    /// color argmins in parallel against a field holding earlier colors' moves,
    /// then refreshes only the touched nets' dist_cache rows.
    ColoredGs,
    /// Diagnostic: each cell jumps to the weighted median of its nets' other
    /// pins, ignoring the dist_cache objective, to separate objective fidelity
    /// from local-descent limits.
    MedianDiag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathModel {
    /// Shortest-label Dial-logit assignment over the pipe graph.
    #[default]
    DialLogit,
    /// Sparse Bresenham/dogleg route-template logit assignment.
    BresenhamLogit,
}

/// Graph/cost representation used by the path solvers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphModel {
    /// Flat per-pipe cost arrays.
    #[default]
    FlatPipe,
    /// Cache costs by source tile type, span delta, usage, and capacity/base
    /// buckets over the existing pipe graph.
    TwoLevelSpan,
    /// `TwoLevelSpan` plus a per-tile-type switch-matrix cost from chipdb PIPs.
    TwoLevelPip,
    /// Uniform (src, sink) pairs read a shift-invariant displacement table in
    /// O(1); others fall back to per-net bucket-Dial. No congestion correction.
    DisplacementPure,
    /// `DisplacementPure` plus a sparse correction for nets whose bounding box
    /// touches a pipe with R_eff > 1.2 * base.
    DisplacementSparse,
    /// Limit per-net bucket-Dial to the (src, sinks) bounding box plus a margin,
    /// stopping once every sink is reached.
    CorridorPrune,
    /// `CorridorPrune` plus D_ref as a priority upper bound to prune the frontier.
    CorridorWarmstart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InitStrategy {
    #[default]
    RandomBel,
    /// Centroid of connected fixed cells.
    Centroid,
    Uniform,
    /// Sugiyama-style layered DAG layout; deterministic, no seed dependence.
    Topological,
}

impl InitStrategy {
    /// Parses `EISENJOCH_OT_INIT`, falling back to `default` when unset; an
    /// unrecognized value panics.
    pub fn from_env_or(default: Self) -> Self {
        match crate::env::var::<String>("EISENJOCH_OT_INIT").as_deref() {
            None => default,
            Some("random") | Some("RandomBel") | Some("RANDOM") => Self::RandomBel,
            Some("centroid") | Some("Centroid") | Some("CENTROID") => Self::Centroid,
            Some("uniform") | Some("Uniform") | Some("UNIFORM") => Self::Uniform,
            Some("topo") | Some("topological") | Some("Topological") | Some("TOPO") => {
                Self::Topological
            }
            Some(other) => panic!(
                "EISENJOCH_OT_INIT={other:?} is not an init strategy: use random, centroid, uniform or topo"
            ),
        }
    }

    /// Binds every cell, boundary cells included, to a BEL; there is no
    /// post-patching step.
    pub fn initial_placement(
        self,
        ctx: &mut crate::context::Context,
    ) -> Result<(), super::super::PlacerError> {
        match self {
            Self::RandomBel | Self::Uniform => crate::placer::init::initial_placement(ctx),
            Self::Centroid => {
                crate::placer::init::initial_placement(ctx)?;
                crate::placer::init::centroid_place_boundary_cells(ctx);
                Ok(())
            }
            Self::Topological => crate::placer::init::initial_placement_topological(ctx),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OptTransPlacerCfg {
    pub seed: u64,
    /// Nets solved together in the per-net path solver.
    pub net_parallel_batch_size: usize,
    /// Weight for timing-critical nets in the attractive flux objective.
    pub timing_weight: f64,
    /// Per-net criticality in 0.0..1.0.
    pub timing_criticality: FxHashMap<NetId, f32>,
    pub report_interval: usize,
    /// Maximum cells for legalization.
    pub lap_max_cells: usize,
    pub init_strategy: InitStrategy,
    /// Rayon workers for per-net solves (`EISENJOCH_OT_THREADS`). Chunking
    /// depends on it, so changing it shifts float summation order.
    pub num_threads: usize,
    /// The default `pin_access` ranks same-tile BELs by local routing
    /// connectivity before the sorted legalizer's checks.
    pub legalization: String,

    /// Maximum freeze-and-refresh DCD outer iterations.
    pub max_outer_iters: usize,
    /// Trisection depth per coordinate per cell per outer iteration.
    pub dcd_iters_per_cell: usize,
    /// Jacobi damping: 1.0 jumps fully to each cell's optimum (overshoots under
    /// conflicts), 0.0 does not move.
    pub jacobi_alpha: f64,
    pub sweep_mode: SweepMode,
    pub path_model: PathModel,
    pub graph_model: GraphModel,
    /// Uniform seed samples per axis before bisection, to pick the right basin
    /// of a multi-modal cost surface.
    pub bisect_seed_k: usize,
    /// Region size in tiles: a sequential-bisection move that keeps `(gx/R, gy/R)`
    /// reuses cached distances instead of refreshing. `1` always refreshes.
    pub bisect_refresh_region: i32,

    /// EMA blend for fractional `pipe.net_count` between outer iterations:
    /// `net_count = α * net_count + (1-α) * new_usage`.
    pub blend_alpha: f64,

    /// Net cost multiplier when a pin is locked (typically IO), pulling movable
    /// cells toward the fixed endpoint. `1.0` disables it.
    pub locked_pin_weight: f64,

    /// MST-edge pull `λ · Σ |p_i − p_j|` over each net's rectilinear MST,
    /// recomputed per outer iteration. Unlike `steiner_weight` there is no
    /// central attractor, so perimeter pins stay on the perimeter.
    pub mst_edge_weight: f64,

    /// 1-Steiner pull `λ · manhattan(cand, centroid[net])` per (cell, net) in
    /// `evaluate_cell_at`, giving the sink-sink coupling the driver-anchored
    /// star model lacks.
    pub steiner_weight: f64,

    /// Jacobi commit takes a softmin-weighted expected position over the probe
    /// set, weighted by `exp(-theta * cost)`, instead of the hard argmin.
    pub softmin_enabled: bool,
    /// Starting softmin stiffness (low is broad).
    pub softmin_theta_start: f64,
    /// Ending softmin stiffness (high is argmin-like).
    pub softmin_theta_end: f64,
    /// Exclude constant (GND/VCC) nets from the solve set.
    pub skip_constants: bool,
    /// Exclude nets whose name contains "clk"/"clock".
    pub skip_clocks: bool,
    /// Sets both `skip_constants` and `skip_clocks`.
    pub exclude_globals: bool,

    /// Weight of the per-tile rejection-pressure term in `evaluate_cell_at`: a
    /// Lagrangian multiplier on tile capacity, built from `MuxSlotTracker`
    /// commit rejections. 0.0 disables it.
    pub tile_pressure_weight: f64,
    /// Per-iteration decay of the pressure field: 1.0 keeps history, 0.0 forgets.
    pub tile_pressure_decay: f64,
    /// Pressure added to a tile per rejected commit.
    pub tile_pressure_step: f64,

    /// PathFinder-style history: each outer iteration an over-capacity pipe
    /// accrues `base_resistance * step * (usage - eff_capacity) / eff_capacity`
    /// in `PipeNetwork::pipe_history`, which never decays. Unlike the
    /// `blend_alpha` EMA, permanence stops flipping between mirror-image
    /// congestion patterns. 0.0 disables it.
    pub hardening_step: f64,

    /// Proximal weight `mu` on `|x - x_k|` in `evaluate_cell_at`. The frozen
    /// dist_cache is only locally trustworthy, and this damps the Jacobi swap
    /// where two cells trade places; unlike `jacobi_alpha` it prices distance
    /// rather than shrinking every move. 0.0 disables it.
    pub proximal_weight: f64,
}

/// Rayon worker count for per-net solves, overridable via `EISENJOCH_OT_THREADS`.
/// A non-numeric or zero value panics.
fn solve_threads_default() -> usize {
    let n = crate::env::var::<usize>("EISENJOCH_OT_THREADS").unwrap_or(8);
    assert!(n > 0, "EISENJOCH_OT_THREADS must be > 0, got {n}");
    n
}

/// Lower bound on the per-net solve chunk, overridable via `EISENJOCH_OT_BATCH`.
/// Raising it decouples chunk size from thread count when testing determinism.
/// A non-numeric or zero value panics.
fn batch_min_default() -> usize {
    let n = crate::env::var::<usize>("EISENJOCH_OT_BATCH").unwrap_or(4);
    assert!(n > 0, "EISENJOCH_OT_BATCH must be > 0, got {n}");
    n
}

impl Default for OptTransPlacerCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            net_parallel_batch_size: batch_min_default(),
            timing_weight: 0.0,
            timing_criticality: FxHashMap::default(),
            report_interval: 5,
            lap_max_cells: 10000,
            init_strategy: InitStrategy::Topological,
            num_threads: solve_threads_default(),
            legalization: "pin_access".to_string(),
            max_outer_iters: 50,
            dcd_iters_per_cell: 8,
            jacobi_alpha: 1.0,
            sweep_mode: SweepMode::JacobiHub,
            path_model: PathModel::DialLogit,
            graph_model: GraphModel::TwoLevelPip,
            bisect_seed_k: 8,
            bisect_refresh_region: 1,
            blend_alpha: 0.5,
            steiner_weight: 0.0,
            mst_edge_weight: 0.0,
            locked_pin_weight: 1.5,
            skip_constants: true,
            skip_clocks: false,
            exclude_globals: false,
            softmin_enabled: true,
            softmin_theta_start: 0.25,
            softmin_theta_end: 5.0,
            tile_pressure_weight: 0.0,
            tile_pressure_decay: 0.8,
            tile_pressure_step: 0.1,
            hardening_step: 0.0,
            proximal_weight: 0.0,
        }
    }
}

impl OptTransPlacerCfg {
    /// Reads every `EISENJOCH_OT_*` behavioural flag once, at placer entry.
    pub fn apply_env_overrides(&mut self) {
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_BLEND_ALPHA") {
            self.blend_alpha = v.clamp(0.0, 1.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_STEINER") {
            self.steiner_weight = v.max(0.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_LOCKED_PIN_WEIGHT") {
            self.locked_pin_weight = v.max(0.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_MST_EDGE") {
            self.mst_edge_weight = v.max(0.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_JACOBI_ALPHA") {
            self.jacobi_alpha = v.clamp(0.0, 1.0);
        }
        if let Some(v) = crate::env::var::<u64>("EISENJOCH_OT_SEED") {
            self.seed = v;
        }
        if let Some(v) = crate::env::var::<usize>("EISENJOCH_OT_DCD_ITERS") {
            assert!(v > 0, "EISENJOCH_OT_DCD_ITERS must be > 0, got {v}");
            self.dcd_iters_per_cell = v;
        }
        if let Some(v) = crate::env::var::<usize>("EISENJOCH_OT_MAX_ITERS") {
            self.max_outer_iters = v;
        }
        if let Some(v) = crate::env::var::<String>("EISENJOCH_OT_SWEEP") {
            self.sweep_mode = match v.as_str() {
                "hub" | "JacobiHub" => SweepMode::JacobiHub,
                "jacobi" | "JacobiFullscan" => SweepMode::JacobiFullscan,
                "seq" | "SequentialBisection" => SweepMode::SequentialBisection,
                "jacobi_bb" | "JacobiBB" => SweepMode::JacobiBB,
                "jacobi_bisect" | "JacobiBisection" => SweepMode::JacobiBisection,
                "median" | "MedianDiag" => SweepMode::MedianDiag,
                "colored_gs" | "colored" | "ColoredGs" => SweepMode::ColoredGs,
                other => panic!(
                    "EISENJOCH_OT_SWEEP={other:?} is not a sweep mode: use hub, jacobi, seq, jacobi_bb, jacobi_bisect, median or colored_gs"
                ),
            };
        }
        // EISENJOCH_OT_INCLUDE_CONSTANTS=1 disables the default skip_constants.
        if crate::env::flag("EISENJOCH_OT_INCLUDE_CONSTANTS") {
            self.skip_constants = false;
        }
        if crate::env::flag("EISENJOCH_OT_EXCLUDE_CLOCKS") {
            self.skip_clocks = true;
        }
        if crate::env::flag("EISENJOCH_OT_EXCLUDE_GLOBALS") {
            self.exclude_globals = true;
            self.skip_clocks = true;
        }
        if crate::env::flag("EISENJOCH_OT_BRESENHAM_LOGIT") {
            self.path_model = PathModel::BresenhamLogit;
        }
        self.init_strategy = InitStrategy::from_env_or(self.init_strategy);
        if let Some(v) = crate::env::var::<String>("EISENJOCH_OT_GRAPH_MODEL") {
            self.graph_model = match v.as_str() {
                "flat" | "FlatPipe" | "FLAT" => GraphModel::FlatPipe,
                "span" | "twolevel_span" | "TwoLevelSpan" | "TWOLEVEL_SPAN" => {
                    GraphModel::TwoLevelSpan
                }
                "pip" | "twolevel_pip" | "TwoLevelPip" | "TWOLEVEL_PIP" => GraphModel::TwoLevelPip,
                "disp" | "disp_pure" | "DisplacementPure" | "DISP_PURE" => {
                    GraphModel::DisplacementPure
                }
                "disp_sparse" | "DisplacementSparse" | "DISP_SPARSE" => {
                    GraphModel::DisplacementSparse
                }
                "corridor" | "corridor_prune" | "CorridorPrune" | "CORRIDOR" => {
                    GraphModel::CorridorPrune
                }
                "corridor_warm" | "CorridorWarmstart" | "CORRIDOR_WARM" => {
                    GraphModel::CorridorWarmstart
                }
                other => panic!(
                    "EISENJOCH_OT_GRAPH_MODEL={other:?} is not a graph model: use flat, span, pip, disp, disp_sparse, corridor or corridor_warm"
                ),
            };
        }
        if let Some(two_level) = crate::env::switch("EISENJOCH_OT_TWOLEVEL") {
            self.graph_model = if two_level {
                GraphModel::TwoLevelSpan
            } else {
                GraphModel::FlatPipe
            };
        }
        if let Some(softmin) = crate::env::switch("EISENJOCH_OT_SOFTMIN") {
            self.softmin_enabled = softmin;
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_SOFTMIN_THETA_START") {
            self.softmin_theta_start = v.max(1e-6);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_SOFTMIN_THETA_END") {
            self.softmin_theta_end = v.max(1e-6);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_TPRESS_WEIGHT") {
            self.tile_pressure_weight = v.max(0.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_TPRESS_DECAY") {
            self.tile_pressure_decay = v.clamp(0.0, 1.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_TPRESS_STEP") {
            self.tile_pressure_step = v.max(0.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_HARDEN_STEP") {
            self.hardening_step = v.max(0.0);
        }
        if let Some(v) = crate::env::var::<f64>("EISENJOCH_OT_PROXIMAL") {
            self.proximal_weight = v.max(0.0);
        }
    }
}
