//! The search layer every router shares: the A* kernel over the routing-node
//! graph, the driver-class lookahead that guides it, and the one-sink query
//! Router1, the raster router and the post-route diagnosis build on it.

pub mod astar;
pub mod lookahead;
pub mod query;
