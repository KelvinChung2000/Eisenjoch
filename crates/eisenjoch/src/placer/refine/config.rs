use crate::sta::CritNorm;

/// Interconnect delays behind the criticalities refinement re-times each outer iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefineDelays {
    /// Shortest pip-graph delay per connection.
    ExactSearch,
    /// [`crate::context::Context::predict_arc_delay`], as upstream `placer1` times with `predictArcDelay`.
    Predicted,
}

/// Upstream `Placer1Cfg` with its defaults, restricted to what refinement reads.
/// `net_share_weight` is omitted: upstream defaults it to 0, which zeroes the
/// whole `nets_by_tile` term.
#[derive(Clone, Debug)]
pub struct RefineCfg {
    /// Penalty on cluster-constraint distance, scaled by `1/temp`.
    pub constraint_weight: f64,
    /// Exponent applied to criticality, so near-critical arcs dominate.
    pub crit_exp: f64,
    pub crit_norm: CritNorm,
    pub delays: RefineDelays,
    /// Blend between timing (`lambda`) and wirelength (`1 - lambda`).
    pub lambda: f64,
    pub hpwl_scale_x: i32,
    pub hpwl_scale_y: i32,
    /// Below this many bels of a type, pick from the whole fabric instead of a
    /// window around the cell.
    pub min_bels_for_grid_pick: i32,
    pub timing_driven: bool,
    /// Nets at or above this fanout carry no timing cost.
    pub timing_fanout_thresh: usize,
    /// Starting search radius.
    pub diameter: i32,
    /// Starting temperature. Near-zero makes acceptance almost downhill-only;
    /// the loop's exit test keys on this same value.
    pub temp: f64,
    /// Passes over every movable cell per outer iteration.
    pub inner_iters: usize,
    /// Once an iteration accepts under a fifth of the peak accepted moves, stop at the first
    /// iteration whose wirelength gain over the best so far is below this fraction.
    /// `None` keeps upstream's stop rule alone.
    pub tail_gain: Option<f64>,
}

impl Default for RefineCfg {
    fn default() -> Self {
        Self {
            constraint_weight: 10.0,
            crit_exp: 8.0,
            crit_norm: CritNorm::RequiredTime,
            delays: RefineDelays::ExactSearch,
            lambda: 0.5,
            hpwl_scale_x: 1,
            hpwl_scale_y: 1,
            min_bels_for_grid_pick: 64,
            timing_driven: true,
            timing_fanout_thresh: usize::MAX,
            diameter: 3,
            temp: 1e-7,
            inner_iters: 15,
            tail_gain: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RefineStats {
    pub timing: RefineTiming,
    /// Unclustered movable cells the pass was allowed to move.
    pub autoplaced: usize,
    /// Cluster roots the pass was allowed to move as chains.
    pub chain_basis: usize,
    pub iterations: usize,
    pub moves_tried: u64,
    pub moves_accepted: u64,
    pub wirelen_before: i64,
    pub wirelen_after: i64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RefineTiming {
    pub cost_before: f64,
    pub cost_after: f64,
    /// Arcs with nonzero criticality at setup. Zero means the timing term is
    /// inert and the run is not timing-driven, whatever the config says.
    pub critical_arcs: usize,
}
