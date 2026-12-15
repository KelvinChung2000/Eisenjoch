//! nextpnr's Arch API calls (`getBelLocation` and friends) on `Context`, under nextpnr's
//! names so the ported placers and routers stay diffable against upstream. Arch-specific
//! behaviour follows `BaseArch`'s defaults, as a himbaechel arch without a uarch hook gets.

use crate::chipdb::{BelId, Loc, PipId, WireId};
use crate::common::IdString;
use crate::common::{DelayT, TimingPortClass};
use crate::netlist::{CellId, CellPin, NetId, Property};

use super::{BelPin, Context};

/// Why [`Context::cell_pin_wire`] found no wire for a cell port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PinWireFault {
    #[error("is not placed")]
    Unplaced,
    #[error("has no wire for the port")]
    NoWire,
}

/// A setting [`Context::setting_bool`] cannot read as a boolean.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("setting {name} is \"{value}\", which is not a boolean. Set it to an integer, or to true, yes, false or no.")]
pub struct BoolSettingError {
    pub name: Box<str>,
    pub value: Property,
}

impl Context {
    /// `getGridDimX`.
    #[inline]
    pub fn grid_dim_x(&self) -> i32 {
        self.chipdb().width()
    }

    /// `getGridDimY`.
    #[inline]
    pub fn grid_dim_y(&self) -> i32 {
        self.chipdb().height()
    }

    /// `getBelsByTile`. Out-of-range coordinates give an empty vector, not a panic: the
    /// placers probe past the grid edge.
    pub fn bels_by_tile(&self, x: i32, y: i32) -> Vec<BelId> {
        if x < 0 || y < 0 || x >= self.grid_dim_x() || y >= self.grid_dim_y() {
            return Vec::new();
        }
        let tile = self.chipdb().tile_by_xy(x, y);
        if tile < 0 {
            return Vec::new();
        }
        let count = self.chipdb().tile_type(tile).bels.get().len();
        (0..count).map(|i| BelId::new(tile, i as i32)).collect()
    }

    /// `getTileBelDimZ`.
    #[inline]
    pub fn tile_bel_dim_z(&self, x: i32, y: i32) -> i32 {
        self.bels_by_tile(x, y).len() as i32
    }

    /// `getBelByLocation`.
    pub fn bel_by_location(&self, loc: Loc) -> Option<BelId> {
        self.bels_by_tile(loc.x, loc.y)
            .into_iter()
            .find(|&bel| self.chipdb().bel_loc(bel).z == loc.z)
    }

    /// The wire `pin` connects to: its region plug's port wire, else its cell's BEL pin wire.
    #[inline]
    pub fn cell_pin_wire(&self, pin: CellPin) -> Result<WireId, PinWireFault> {
        let cell = self.design.cell(pin.cell);
        if let Some(plug) = cell.plug() {
            return plug
                .port_wires
                .get(&pin.port)
                .copied()
                .ok_or(PinWireFault::NoWire);
        }
        let bel = cell.bel.ok_or(PinWireFault::Unplaced)?;
        self.bel_pin_wire(BelPin::new(bel, pin.port))
            .map(|wire| wire.id())
            .ok_or(PinWireFault::NoWire)
    }

    /// `CellInfo::getLocation`: a region plug's notional location, else its BEL's location.
    /// `None` when unplaced.
    #[inline]
    pub fn cell_loc(&self, cell: CellId) -> Option<Loc> {
        let cell = self.design.cell(cell);
        match cell.plug() {
            Some(plug) => Some(plug.loc),
            None => cell.bel.map(|bel| self.chipdb.bel_loc(bel)),
        }
    }

    /// `getBelGlobalBuf`, read from the chipdb's `BEL_FLAG_GLOBAL` as himbaechel does.
    #[inline]
    pub fn bel_global_buf(&self, bel: BelId) -> bool {
        self.chipdb.bel_is_global(bel)
    }

    /// `getConflictingBelCell`.
    #[inline]
    pub fn conflicting_bel_cell(&self, bel: BelId) -> Option<CellId> {
        self.bel(bel).bound_cell().map(|c| c.id())
    }

    /// `isBelLocationValid`: the rule installed by [`Self::set_validity_check`], or always
    /// valid as for a plain himbaechel arch.
    #[inline]
    pub fn is_bel_location_valid(&self, bel: BelId) -> bool {
        match &self.validity_check {
            Some(check) => check(self, bel),
            None => true,
        }
    }

    /// Install the arch's `isBelLocationValid` rule.
    pub fn set_validity_check(&mut self, check: crate::context::ArchValidityCheck) {
        self.validity_check = Some(check);
    }

    /// `checkPipAvail`: whether a router may use `pip` given the BELs bound now. A prohibited
    /// pip is never available. Otherwise every pip is available until [`Self::set_site_router`]
    /// installs the Himbächel xilinx rule.
    #[inline]
    pub fn check_pip_avail(&self, pip: PipId) -> bool {
        !self.prohibited_pips.contains(&pip)
            && self
                .site_router
                .as_ref()
                .is_none_or(|router| router.check_pip_avail(self, pip))
    }

    /// Keep every net off the node of `wire`, by prohibiting each pip into or out of it.
    pub fn prohibit_wire(&mut self, wire: WireId) {
        let node = self.chipdb.canonical_wire(wire);
        self.prohibited_wires.insert(node);
        let pips = &mut self.prohibited_pips;
        self.chipdb.pips_uphill_cb(node, |pip| {
            pips.insert(pip);
        });
        self.chipdb.pips_downhill_cb(node, |pip| {
            pips.insert(pip);
        });
    }

    pub fn is_wire_prohibited(&self, wire: WireId) -> bool {
        self.prohibited_wires.contains(&wire)
    }

    /// Make `pip` unavailable to every router.
    pub fn prohibit_pip(&mut self, pip: PipId) {
        self.prohibited_pips.insert(pip);
    }

    /// Install the Himbächel xilinx site rule that [`Self::check_pip_avail`] consults.
    pub fn set_site_router(&mut self, router: std::sync::Arc<crate::context::SiteRouter>) {
        self.site_router = Some(router);
    }

    /// `isBelLocationValid`, consulting a placer plugin as himbaechel consults
    /// its uarch.
    #[inline]
    pub fn is_bel_location_valid_with(
        &self,
        bel: BelId,
        check: &dyn Fn(&Context, BelId) -> bool,
    ) -> bool {
        check(self, bel)
    }

    /// `getDelayNS`. Stays `f64` like nextpnr's `double`, since the placers feed it into `exp`.
    #[inline]
    pub fn delay_ns(&self, delay: DelayT) -> f64 {
        delay as f64 / 1000.0
    }

    /// `predictArcDelay`; 0 when either end is unplaced, as in nextpnr.
    pub fn predict_arc_delay(&self, net: NetId, user: CellPin) -> DelayT {
        let net_info = self.design.net(net);
        let Some(driver) = net_info.driver() else {
            return 0;
        };
        let Some(driver_loc) = self.cell_loc(driver.cell) else {
            return 0;
        };
        let Some(user_loc) = self.cell_loc(user.cell) else {
            return 0;
        };
        super::timing::manhattan_delay((driver_loc.x, driver_loc.y), (user_loc.x, user_loc.y))
    }

    /// `getPortTimingClass` without the clock count. Untimed ports, or no speed grade, give
    /// `Ignore` so `get_net_metric` skips the net instead of costing it at zero slack.
    pub fn port_timing_class(&self, cell: CellId, port: IdString) -> TimingPortClass {
        let Some(speed_grade) = self.speed_grade() else {
            return TimingPortClass::Ignore;
        };
        let info = self.design.cell(cell);
        let Some(port_info) = info.ports().get(&port) else {
            return TimingPortClass::Ignore;
        };
        let type_idx = info.timing_index.map(|ti| ti.0 as usize).or_else(|| {
            self.chipdb()
                .cell_timing_index(speed_grade, info.cell_type.index())
        });
        let Some(type_idx) = type_idx else {
            return TimingPortClass::Ignore;
        };
        self.chipdb()
            .port_timing_class(speed_grade, type_idx, port.index(), port_info.port_type())
    }

    /// `setting<bool>`, default false. Integers are true when non-zero; strings may be an
    /// integer, "true", "yes", "false" or "no" in any case. Fails on any other value.
    pub fn setting_bool(&self, name: &str) -> Result<bool, BoolSettingError> {
        self.setting_bool_or(name, false)
    }

    /// nextpnr seeds some settings in `command.cc`; mirrors of those must pass the seeded
    /// value as `default` (see [`Self::timing_driven`]).
    pub fn setting_bool_or(&self, name: &str, default: bool) -> Result<bool, BoolSettingError> {
        let key = self.id(name);
        let Some(value) = self.settings().get(&key) else {
            return Ok(default);
        };
        parse_bool(value).ok_or_else(|| BoolSettingError {
            name: name.into(),
            value: value.clone(),
        })
    }

    /// Defaults to true, as nextpnr's `command.cc` seeds it unless `--no-tmdriv` is passed.
    #[inline]
    pub fn timing_driven(&self) -> Result<bool, BoolSettingError> {
        self.setting_bool_or("timing_driven", true)
    }

    /// `getRouteBoundingBox`: the endpoints' tight box. Routers widen it themselves.
    pub fn route_bounding_box(&self, src: WireId, dst: WireId) -> BoundingBox {
        let (sx, sy) = self.chipdb().tile_xy(src.tile());
        let (dx, dy) = self.chipdb().tile_xy(dst.tile());
        BoundingBox {
            x0: sx.min(dx),
            y0: sy.min(dy),
            x1: sx.max(dx),
            y1: sy.max(dy),
        }
    }

    /// `getClusterOffset`, read from the cell's `constr_*` fields so it holds before
    /// placement and mid-move. Zero for a cell that is not a constrained child.
    pub fn cluster_offset(&self, cell: CellId) -> Loc {
        let info = self.design.cell(cell);
        match info.cluster {
            Some(root) if root != cell => Loc::new(info.constr_x, info.constr_y, info.constr_z),
            _ => Loc::new(0, 0, 0),
        }
    }

    /// `getClusterRootCell`.
    #[inline]
    pub fn cluster_root_cell(&self, cluster: CellId) -> CellId {
        self.design.cell(cluster).cluster.unwrap_or(cluster)
    }

    /// `BaseArch::getClusterPlacement`: where every member lands with its root on `root_bel`.
    /// `None` if a member's BEL is missing or cannot host its cell type; the legaliser relies
    /// on this to reject a root without binding. `constr_abs_z` makes z absolute, root included.
    pub fn cluster_placement(
        &self,
        cluster: CellId,
        root_bel: BelId,
    ) -> Option<Vec<(CellId, BelId)>> {
        self.resolve_cluster_placement(cluster, root_bel).ok()
    }

    /// [`Self::cluster_placement`], naming the first member that has no BEL
    /// at its constrained location or whose BEL cannot host its cell type.
    pub(crate) fn resolve_cluster_placement(
        &self,
        cluster: CellId,
        root_bel: BelId,
    ) -> Result<Vec<(CellId, BelId)>, ClusterPlacementMiss> {
        let root = self.cluster_root_cell(cluster);
        let root_info = self.design.cell(root);
        let mut root_bel = root_bel;
        let mut root_loc = self.chipdb().bel_loc(root_bel);

        if root_info.constr_abs_z {
            root_loc.z = root_info.constr_z;
            root_bel = self.member_bel(root, root_loc)?;
        }

        let mut placement = vec![(root, root_bel)];

        let Some(cluster_data) = self.design.clusters.get(&root) else {
            return Ok(placement);
        };

        for &child in &cluster_data.constr_children {
            let info = self.design.cell(child);
            let want = Loc::new(
                root_loc.x + info.constr_x,
                root_loc.y + info.constr_y,
                if info.constr_abs_z {
                    info.constr_z
                } else {
                    root_loc.z + info.constr_z
                },
            );
            placement.push((child, self.member_bel(child, want)?));
        }

        Ok(placement)
    }

    fn member_bel(&self, cell: CellId, loc: Loc) -> Result<BelId, ClusterPlacementMiss> {
        let bel = self
            .bel_by_location(loc)
            .ok_or(ClusterPlacementMiss::NoBel { cell, loc })?;
        match self
            .bel(bel)
            .is_valid_for_cell_type(self.design.cell(cell).cell_type)
        {
            true => Ok(bel),
            false => Err(ClusterPlacementMiss::WrongType { cell, bel }),
        }
    }
}

/// The cluster member [`Context::resolve_cluster_placement`] could not place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClusterPlacementMiss {
    NoBel { cell: CellId, loc: Loc },
    WrongType { cell: CellId, bel: BelId },
}

/// nextpnr's `BoundingBox` -- inclusive on all four edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundingBox {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl BoundingBox {
    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    #[inline]
    pub fn expand(&self, d: i32) -> Self {
        Self {
            x0: self.x0 - d,
            y0: self.y0 - d,
            x1: self.x1 + d,
            y1: self.y1 + d,
        }
    }
}

fn parse_bool(value: &Property) -> Option<bool> {
    match value {
        Property::Int(v) => Some(*v != 0),
        Property::BitVector(bits) => {
            let defined = !bits.is_empty() && bits.chars().all(|bit| matches!(bit, '0' | '1'));
            defined.then(|| bits.contains('1'))
        }
        Property::String(text) => match text.to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true),
            "false" | "no" => Some(false),
            number => number.parse::<i64>().ok().map(|v| v != 0),
        },
    }
}
