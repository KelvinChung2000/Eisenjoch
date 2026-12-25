//! Configuration for the Beckmann optimal transport placer.

use std::fmt::Display;
use std::ops::RangeInclusive;
use std::str::FromStr;

use rustc_hash::FxHashMap;

use super::network::DIST_SCALE;
use super::report::Diagnostics;
use super::resistance::ResistanceModel;
use crate::context::Context;
use crate::env;
use crate::netlist::NetId;
use crate::placer::analytic::NetFilter;
use crate::placer::{init, LegalizerKind, PlacerError};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
pub enum SweepMode {
    /// Route from a shared terminal meeting point and move both ends against
    /// the resulting congestion-priced distance field.
    #[default]
    #[strum(serialize = "hub")]
    JacobiHub,
    /// Every cell scans the full grid against a frozen dist_cache; winning moves
    /// apply together, damped by `jacobi_alpha`.
    #[strum(serialize = "jacobi")]
    JacobiFullscan,
    /// Cells in topo order bisect x then y, commit immediately, and refresh
    /// dist_cache for the nets they drive.
    #[strum(serialize = "seq")]
    SequentialBisection,
    /// Every cell runs the 2D quadtree with a K×K seed against a frozen
    /// dist_cache in parallel; winning moves apply together.
    #[strum(serialize = "jacobi_bisect")]
    JacobiBisection,
    /// Best-first branch-and-bound over a per-net region-min pyramid; returns
    /// the same argmin as fullscan under the frozen `dist_cache`.
    #[strum(serialize = "jacobi_bb")]
    JacobiBB,
    /// Cells greedy-colored by net adjacency (high-fanout nets excluded); each
    /// color argmins in parallel against a field holding earlier colors' moves,
    /// then refreshes only the touched nets' dist_cache rows.
    #[strum(serialize = "colored_gs")]
    ColoredGs,
    /// Diagnostic: each cell jumps to the weighted median of its nets' other
    /// pins, ignoring the dist_cache objective, to separate objective fidelity
    /// from local-descent limits.
    #[strum(serialize = "median")]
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
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
pub enum GraphModel {
    /// Flat per-pipe cost arrays.
    #[default]
    #[strum(serialize = "flat")]
    FlatPipe,
    /// Cache costs by source tile type, span delta, usage, and capacity/base
    /// buckets over the existing pipe graph.
    #[strum(serialize = "span")]
    TwoLevelSpan,
    /// `TwoLevelSpan` plus a per-tile-type switch-matrix cost from chipdb PIPs.
    #[strum(serialize = "pip")]
    TwoLevelPip,
    /// Uniform (src, sink) pairs read a shift-invariant displacement table in
    /// O(1); others fall back to per-net bucket-Dial. No congestion correction.
    #[strum(serialize = "disp")]
    DisplacementPure,
    /// `DisplacementPure` plus a sparse correction for nets whose bounding box
    /// touches a pipe with R_eff > 1.2 * base.
    #[strum(serialize = "disp_sparse")]
    DisplacementSparse,
    /// Limit per-net bucket-Dial to the (src, sinks) bounding box plus a margin,
    /// stopping once every sink is reached.
    #[strum(serialize = "corridor")]
    CorridorPrune,
    /// `CorridorPrune` plus D_ref as a priority upper bound to prune the frontier.
    #[strum(serialize = "corridor_warm")]
    CorridorWarmstart,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[strum(serialize_all = "snake_case")]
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
    /// Binds every cell, boundary cells included, to a BEL; there is no
    /// post-patching step.
    pub fn initial_placement(self, ctx: &mut Context) -> Result<(), PlacerError> {
        match self {
            Self::RandomBel | Self::Uniform => init::initial_placement(ctx),
            Self::Centroid => {
                init::initial_placement(ctx)?;
                init::centroid_place_boundary_cells(ctx)
            }
            Self::Topological => init::initial_placement_topological(ctx),
        }
    }
}

/// How the Jacobi sweeps apply their moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitOrder {
    /// A contested slot goes to whichever thread wins the race.
    #[default]
    Racing,
    /// Cells probe in chunks against frozen occupancy and commit in cell order.
    /// Smaller chunks let later cells see earlier commits.
    ByCell { chunk: usize },
}

/// Region a net's path solve may enter: tiles whose detour stays within
/// `stretch * direct + halo`, where the halo grows with the pin span.
#[derive(Debug, Clone, Copy)]
pub struct CorridorCfg {
    /// Narrows the stretch and the halo growth.
    pub tight: bool,
    /// Cap on the halo. It does not bound the settle count, since the
    /// `stretch * direct` term still scales with span.
    pub max_halo: i32,
}

pub(super) struct CorridorShape {
    pub(super) stretch: f64,
    pub(super) min_halo: i32,
    /// Pin span in tiles that adds one tile of halo.
    pub(super) span_per_halo: i32,
}

impl CorridorCfg {
    pub(super) fn shape(&self) -> CorridorShape {
        if self.tight {
            CorridorShape {
                stretch: 1.10,
                min_halo: 4,
                span_per_halo: 8,
            }
        } else {
            CorridorShape {
                stretch: 1.35,
                min_halo: 12,
                span_per_halo: 4,
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PathSolverCfg {
    /// Books a net's usage as one unit per edge of its shortest-path tree
    /// instead of the Dial-logit split. Conserved flow cannot price a broadcast:
    /// it under-counts the branches or over-prices the trunk.
    pub union_usage: bool,
    /// Labels nodes by fast sweeping instead of Dijkstra.
    pub fast_sweeping: bool,
    /// Path cost, in `1 / DIST_SCALE` units, that Dijkstra spends past the
    /// farthest sink so DCD can query distances near pins.
    pub cache_slack: u32,
    pub corridor: CorridorCfg,
}

impl Default for PathSolverCfg {
    fn default() -> Self {
        Self {
            union_usage: false,
            fast_sweeping: false,
            cache_slack: 8 * DIST_SCALE as u32,
            corridor: CorridorCfg {
                tight: false,
                max_halo: 12,
            },
        }
    }
}

/// Serves distances as `rate * manhattan(driver, node)` instead of stored labels.
/// Only meaningful under a bounded BPR cap.
#[derive(Debug, Clone, Copy)]
pub struct AnalyticCfg {
    /// Uses the field in every iteration, with rates fitted to the solved labels.
    pub always: bool,
    /// Leading outer iterations that use the field and skip the per-net solve.
    /// They are the costliest and the ones the analytic field wins.
    pub until: usize,
    /// Manhattan radius beyond which the field reports INFINITY, which gives the
    /// sweep the pruning that stored labels give.
    pub radius: i32,
    /// Cost per tile before any solve has labels to fit.
    pub seed_rate: f32,
}

/// Exponential anneal of the softmin stiffness over the outer iterations.
#[derive(Debug, Clone, Copy)]
pub struct SoftminCfg {
    /// Commit a softmin-weighted expected position over the probe set, weighted
    /// by `exp(-theta * cost)`, instead of the hard argmin.
    pub enabled: bool,
    /// Low is broad.
    pub theta_start: f64,
    /// High is argmin-like.
    pub theta_end: f64,
}

/// Lagrangian multiplier on tile capacity, built from `MuxSlotTracker` commit
/// rejections.
#[derive(Debug, Clone, Copy)]
pub struct TilePressureCfg {
    /// 0.0 disables the term.
    pub weight: f64,
    /// Per-iteration decay: 1.0 keeps history, 0.0 forgets.
    pub decay: f64,
    /// Pressure added to a tile per rejected commit.
    pub step: f64,
}

/// Short random-start descents, of which the lowest-energy one seeds the full
/// run; the energy landscape has several basins.
#[derive(Debug, Clone, Copy)]
pub struct WarmupCfg {
    /// Fewer than two starts skips the warm-up.
    pub starts: usize,
    pub iters: usize,
}

/// Stops once the mean per-cell displacement stays below `displacement` tiles
/// for `stalls` iterations.
#[derive(Debug, Clone, Copy)]
pub struct ConvergenceCfg {
    pub displacement: f64,
    pub stalls: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ColoringCfg {
    /// Nets with more movable cells stay out of the conflict graph.
    pub max_fanout: usize,
    /// Per-sweep move limit in tiles. Small steps let the outer congestion
    /// refresh keep pace.
    pub move_cap: Option<i32>,
}

/// Reuses netlist-derived tables across iterations. A cached run must reproduce
/// the uncached one bit for bit.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetCacheCfg {
    pub cell_net_map: bool,
    pub net_infos: bool,
}

#[derive(Debug, Clone)]
pub struct OptTransPlacerCfg {
    pub seed: u64,
    /// Lower bound on the per-net solve chunk (`EISENJOCH_OT_BATCH`). Raising it
    /// decouples chunk size from thread count when testing determinism.
    pub net_parallel_batch_size: usize,
    /// Weight for timing-critical nets in the attractive flux objective.
    pub timing_weight: f64,
    /// Per-net criticality in 0.0..1.0.
    pub timing_criticality: FxHashMap<NetId, f32>,
    pub init_strategy: InitStrategy,
    /// Rayon workers for per-net solves (`EISENJOCH_OT_THREADS`). Chunking
    /// depends on it, so changing it shifts float summation order.
    pub num_threads: usize,
    /// The default `pin_access` ranks same-tile BELs by local routing
    /// connectivity before the sorted legalizer's checks.
    pub legalization: LegalizerKind,

    /// Maximum freeze-and-refresh DCD outer iterations.
    pub max_outer_iters: usize,
    /// Quadtree depth of the bisection sweeps.
    pub dcd_iters_per_cell: usize,
    /// Jacobi damping: 1.0 jumps fully to each cell's optimum (overshoots under
    /// conflicts), 0.0 does not move.
    pub jacobi_alpha: f64,
    pub sweep_mode: SweepMode,
    pub commit_order: CommitOrder,
    pub path_model: PathModel,
    pub graph_model: GraphModel,
    pub path_solver: PathSolverCfg,
    pub analytic: AnalyticCfg,
    pub coloring: ColoringCfg,
    pub warmup: WarmupCfg,
    pub convergence: ConvergenceCfg,
    pub net_cache: NetCacheCfg,

    pub resistance: ResistanceModel,
    /// Base pipe cost is `span^pipe_cost_exp`: 0.5 prices long lines as a delay
    /// proxy, 1.0 makes distance track routed wirelength.
    pub pipe_cost_exp: f64,
    /// Skips pipe enumeration. Sound only when nothing reads the pipe graph,
    /// i.e. when `analytic.until` covers every outer iteration.
    pub skip_pipes: bool,
    /// Manhattan radius around each pin within which distance labels are kept;
    /// DCD never queries farther nodes.
    pub cache_radius: i32,

    /// EMA blend for fractional pipe usage between outer iterations:
    /// `net_count = α * net_count + (1-α) * new_usage`.
    pub blend_alpha: f64,
    /// PathFinder-style history: each outer iteration an over-capacity pipe
    /// accrues `base_resistance * step * (usage - eff_capacity) / eff_capacity`,
    /// which never decays. Unlike the `blend_alpha` EMA, permanence stops
    /// flipping between mirror-image congestion patterns. 0.0 disables it.
    pub hardening_step: f64,

    /// Net cost multiplier when a pin is locked (typically IO), pulling movable
    /// cells toward the fixed endpoint. `1.0` disables it.
    pub locked_pin_weight: f64,
    /// MST-edge pull `λ · Σ |p_i − p_j|` over each net's rectilinear MST,
    /// recomputed per outer iteration. Unlike `steiner_weight` there is no
    /// central attractor, so perimeter pins stay on the perimeter.
    pub mst_edge_weight: f64,
    /// 1-Steiner pull `λ · manhattan(cand, centroid[net])` per (cell, net),
    /// giving the sink-sink coupling the driver-anchored star model lacks.
    pub steiner_weight: f64,
    pub softmin: SoftminCfg,
    /// Which nets the solve set leaves out.
    pub net_filter: NetFilter,
    pub tile_pressure: TilePressureCfg,
    /// Proximal weight `mu` on `|x - x_k|`. The frozen distances are only locally
    /// trustworthy, and this damps the Jacobi swap where two cells trade places;
    /// unlike `jacobi_alpha` it prices distance rather than shrinking every move.
    pub proximal_weight: f64,
    /// Lets the branch-and-bound sweep swap a cell with an occupant of its best
    /// tile when that lowers the frozen-field cost.
    pub swap_moves: bool,

    pub diagnostics: Diagnostics,
}

impl Default for OptTransPlacerCfg {
    fn default() -> Self {
        let mut cfg = Self {
            seed: 1,
            net_parallel_batch_size: 4,
            timing_weight: 0.0,
            timing_criticality: FxHashMap::default(),
            init_strategy: InitStrategy::Topological,
            num_threads: 8,
            legalization: LegalizerKind::PinAccess,
            max_outer_iters: 50,
            dcd_iters_per_cell: 8,
            jacobi_alpha: 1.0,
            sweep_mode: SweepMode::JacobiHub,
            commit_order: CommitOrder::Racing,
            path_model: PathModel::DialLogit,
            graph_model: GraphModel::TwoLevelPip,
            path_solver: PathSolverCfg::default(),
            analytic: AnalyticCfg {
                always: false,
                until: 0,
                radius: i32::MAX,
                seed_rate: 0.33,
            },
            coloring: ColoringCfg {
                max_fanout: 16,
                move_cap: None,
            },
            warmup: WarmupCfg {
                starts: 0,
                iters: 5,
            },
            convergence: ConvergenceCfg {
                displacement: 0.5,
                stalls: 3,
            },
            net_cache: NetCacheCfg::default(),
            resistance: ResistanceModel::default(),
            pipe_cost_exp: 0.5,
            skip_pipes: false,
            cache_radius: 12,
            blend_alpha: 0.5,
            hardening_step: 0.0,
            locked_pin_weight: 1.5,
            mst_edge_weight: 0.0,
            steiner_weight: 0.0,
            softmin: SoftminCfg {
                enabled: true,
                theta_start: 0.25,
                theta_end: 5.0,
            },
            net_filter: NetFilter::default(),
            tile_pressure: TilePressureCfg {
                weight: 0.0,
                decay: 0.8,
                step: 0.1,
            },
            proximal_weight: 0.0,
            swap_moves: false,
            diagnostics: Diagnostics::default(),
        };
        override_positive(&mut cfg.num_threads, "EISENJOCH_OT_THREADS");
        override_positive(&mut cfg.net_parallel_batch_size, "EISENJOCH_OT_BATCH");
        cfg
    }
}

const NON_NEGATIVE: RangeInclusive<f64> = 0.0..=f64::INFINITY;
const FRACTION: RangeInclusive<f64> = 0.0..=1.0;

fn override_var<T: FromStr<Err: Display>>(slot: &mut T, name: &str) {
    if let Some(value) = env::var(name) {
        *slot = value;
    }
}

fn override_clamped(slot: &mut f64, name: &str, range: RangeInclusive<f64>) {
    if let Some(value) = env::var::<f64>(name) {
        *slot = value.clamp(*range.start(), *range.end());
    }
}

fn override_positive(slot: &mut usize, name: &str) {
    if let Some(value) = env::var(name) {
        assert!(
            value > 0,
            "{name} is 0. Set it to at least 1, or unset it to take the default."
        );
        *slot = value;
    }
}

fn override_choice<T: FromStr + strum::VariantNames>(slot: &mut T, name: &str) {
    if let Some(value) = env::choice(name) {
        *slot = value;
    }
}

fn override_switch(slot: &mut bool, name: &str) {
    if let Some(value) = env::switch(name) {
        *slot = value;
    }
}

impl OptTransPlacerCfg {
    /// Reads every `EISENJOCH_OT_*` flag once, at placer entry.
    pub fn apply_env_overrides(&mut self) {
        override_var(&mut self.seed, "EISENJOCH_OT_SEED");
        override_choice(&mut self.init_strategy, "EISENJOCH_OT_INIT");
        override_var(&mut self.warmup.starts, "EISENJOCH_OT_WARMUP_STARTS");
        override_var(&mut self.warmup.iters, "EISENJOCH_OT_WARMUP_ITERS");
        self.net_filter.apply_env_overrides();
        self.apply_sweep_overrides();
        self.apply_path_overrides();
        self.apply_cost_overrides();
        self.diagnostics = Diagnostics::from_env();
    }

    fn apply_sweep_overrides(&mut self) {
        override_choice(&mut self.sweep_mode, "EISENJOCH_OT_SWEEP");
        override_var(&mut self.max_outer_iters, "EISENJOCH_OT_MAX_ITERS");
        override_positive(&mut self.dcd_iters_per_cell, "EISENJOCH_OT_DCD_ITERS");
        override_clamped(
            &mut self.jacobi_alpha,
            "EISENJOCH_OT_JACOBI_ALPHA",
            FRACTION,
        );
        if env::flag("EISENJOCH_OT_DET_SWEEP") {
            let mut chunk = usize::MAX;
            override_positive(&mut chunk, "EISENJOCH_OT_DET_CHUNK");
            self.commit_order = CommitOrder::ByCell { chunk };
        }
        override_switch(&mut self.swap_moves, "EISENJOCH_OT_SWAP_MOVES");
        override_var(&mut self.coloring.max_fanout, "EISENJOCH_OT_COLOR_FANOUT");
        if let Some(tiles) = env::var("EISENJOCH_OT_COLOR_MOVE_CAP") {
            self.coloring.move_cap = Some(tiles);
        }
        let softmin = &mut self.softmin;
        let theta = 1e-6..=f64::INFINITY;
        override_switch(&mut softmin.enabled, "EISENJOCH_OT_SOFTMIN");
        override_clamped(
            &mut softmin.theta_start,
            "EISENJOCH_OT_SOFTMIN_THETA_START",
            theta.clone(),
        );
        override_clamped(
            &mut softmin.theta_end,
            "EISENJOCH_OT_SOFTMIN_THETA_END",
            theta,
        );
        let convergence = &mut self.convergence;
        override_clamped(
            &mut convergence.displacement,
            "EISENJOCH_OT_DISP_TOL",
            NON_NEGATIVE,
        );
        override_var(&mut convergence.stalls, "EISENJOCH_OT_DISP_STALL");
        override_switch(
            &mut self.net_cache.cell_net_map,
            "EISENJOCH_OT_CACHE_NETMAP",
        );
        override_switch(&mut self.net_cache.net_infos, "EISENJOCH_OT_CACHE_NETINFO");
    }

    fn apply_path_overrides(&mut self) {
        if env::flag("EISENJOCH_OT_BRESENHAM_LOGIT") {
            self.path_model = PathModel::BresenhamLogit;
        }
        override_choice(&mut self.graph_model, "EISENJOCH_OT_GRAPH_MODEL");
        let solver = &mut self.path_solver;
        override_switch(&mut solver.union_usage, "EISENJOCH_OT_UNION_USAGE");
        override_switch(&mut solver.fast_sweeping, "EISENJOCH_OT_USE_FSM");
        if let Some(span1_pipes) = env::var::<u32>("EISENJOCH_OT_CACHE_SLACK_COST") {
            solver.cache_slack = span1_pipes.saturating_mul(DIST_SCALE as u32);
        }
        override_switch(&mut solver.corridor.tight, "EISENJOCH_OT_CORRIDOR_TIGHT");
        if let Some(tiles) = env::var::<i32>("EISENJOCH_OT_CORRIDOR_HALO_MAX") {
            solver.corridor.max_halo = tiles.max(1);
        }
        if let Some(tiles) = env::var::<i32>("EISENJOCH_OT_CACHE_RADIUS") {
            self.cache_radius = tiles.max(0);
        }
        let analytic = &mut self.analytic;
        override_switch(&mut analytic.always, "EISENJOCH_OT_ANALYTIC_DIST");
        override_var(&mut analytic.until, "EISENJOCH_OT_ANALYTIC_UNTIL");
        override_var(&mut analytic.radius, "EISENJOCH_OT_ANALYTIC_RADIUS");
        override_var(&mut analytic.seed_rate, "EISENJOCH_OT_ANALYTIC_K");
        override_var(&mut self.pipe_cost_exp, "EISENJOCH_OT_PIPE_COST_EXP");
        override_switch(&mut self.skip_pipes, "EISENJOCH_OT_SKIP_PIPES");
    }

    fn apply_cost_overrides(&mut self) {
        let multiplier = 1.0..=f64::INFINITY;
        let resistance = &mut self.resistance;
        let pressure = &mut self.tile_pressure;
        for (slot, name, range) in [
            (
                &mut resistance.alpha,
                "EISENJOCH_OT_BPR_ALPHA",
                NON_NEGATIVE,
            ),
            (
                &mut resistance.beta,
                "EISENJOCH_OT_BPR_BETA",
                multiplier.clone(),
            ),
            (&mut resistance.cap, "EISENJOCH_OT_BPR_CAP", multiplier),
            (&mut self.blend_alpha, "EISENJOCH_OT_BLEND_ALPHA", FRACTION),
            (
                &mut self.hardening_step,
                "EISENJOCH_OT_HARDEN_STEP",
                NON_NEGATIVE,
            ),
            (
                &mut self.locked_pin_weight,
                "EISENJOCH_OT_LOCKED_PIN_WEIGHT",
                NON_NEGATIVE,
            ),
            (
                &mut self.mst_edge_weight,
                "EISENJOCH_OT_MST_EDGE",
                NON_NEGATIVE,
            ),
            (
                &mut self.steiner_weight,
                "EISENJOCH_OT_STEINER",
                NON_NEGATIVE,
            ),
            (
                &mut self.proximal_weight,
                "EISENJOCH_OT_PROXIMAL",
                NON_NEGATIVE,
            ),
            (
                &mut pressure.weight,
                "EISENJOCH_OT_TPRESS_WEIGHT",
                NON_NEGATIVE,
            ),
            (&mut pressure.decay, "EISENJOCH_OT_TPRESS_DECAY", FRACTION),
            (&mut pressure.step, "EISENJOCH_OT_TPRESS_STEP", NON_NEGATIVE),
        ] {
            override_clamped(slot, name, range);
        }
    }

    /// A shared meeting point supplies the labels for drivers and sinks alike.
    /// Analytic labels and Bresenham templates are driver-relative instead.
    pub(super) fn uses_hub_labels(&self) -> bool {
        self.sweep_mode == SweepMode::JacobiHub
            && self.path_model == PathModel::DialLogit
            && !self.analytic.always
            && self.analytic.until == 0
    }
}
