//! Measures of a placed and routed design: wirelength, congestion, density and
//! utilization.

pub mod bbox;
pub mod congestion;
pub mod density;
pub mod utilization;
pub mod wirelength;

pub use bbox::{compute_bbox, BoundingBox};
pub use congestion::{
    add_edge_crossings, bresenham_line, compute_net_demand, compute_tile_capacities,
    congestion_report, estimate_congestion, Axis, CongestionReport, EdgeGrids,
};
pub use density::{compute_sliding_window_density, placement_density, DensityReport};
pub use utilization::{utilization_report, ResourceRow, UtilizationReport};
pub use wirelength::{
    net_hpwl, net_line_estimate, total_congestion_cost, total_hpwl, total_hpwl_locked_only,
    total_line_estimate, total_routed_wirelength,
};
