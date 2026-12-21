//! Context struct definition and constructor.

use super::storage::TileSlotMap;
use super::DeterministicRng;
use crate::chipdb::{BelId, ChipDb, PipId, WireId};
use crate::common::{IdString, IdStringPool, PlaceStrength};
use crate::netlist::{CellId, Design, NetId, Property};
use rustc_hash::FxHashMap;

/// Owns the string pool, chip database, netlist, and all placement and routing state.
pub struct Context {
    pub id_pool: IdStringPool,
    pub(crate) chipdb: ChipDb,
    pub design: Design,

    pub(super) bel_to_cell: TileSlotMap<Option<CellId>>,
    /// Only bound wires are stored; a dense per-slot table would be gigabytes on XC7.
    pub(super) wire_to_net: FxHashMap<(u32, u32), (NetId, PlaceStrength)>,
    /// Sparse, like `wire_to_net`.
    pub(super) pip_to_net: FxHashMap<(u32, u32), (NetId, PlaceStrength)>,

    /// Shared so placers index these lists instead of copying them.
    pub(super) bucket_bels: FxHashMap<IdString, std::sync::Arc<[BelId]>>,
    /// Netlist cell type to BEL bucket (e.g. "FDRE" → "AFF"), for archs whose names differ.
    pub(super) cell_type_aliases: FxHashMap<IdString, IdString>,
    /// `None` keeps every pad site placeable.
    pub(super) package: Option<crate::chipdb::PackageSites>,
    /// BELs no placer may choose, from PCF `prohibit_bel`.
    pub(super) prohibited_bels: rustc_hash::FxHashSet<BelId>,
    /// Canonical nodes no net may bind, from PCF `prohibit_wire`.
    pub(super) prohibited_wires: rustc_hash::FxHashSet<WireId>,
    /// Pips no router may take: those PCF `prohibit_pip` names and those touching a prohibited node.
    pub(super) prohibited_pips: rustc_hash::FxHashSet<PipId>,

    pub(super) settings: FxHashMap<IdString, Property>,
    pub(super) speed_grade_idx: usize,
    /// `None` times every clock as ideal.
    pub(super) clock_skew: Option<std::sync::Arc<crate::sta::ClockSkewTable>>,
    /// See [`Context::pip_max_delay`]. Reset with the speed grade.
    pub(super) pip_max_delays: std::sync::OnceLock<Box<[crate::common::DelayT]>>,
    /// See [`Context::searched_delays`]. Reset with the speed grade.
    pub(super) searched_delays: std::sync::Arc<crate::sta::SearchedDelays>,
    /// See [`Context::reverse_arcs`]. Reset with the speed grade.
    pub(super) reverse_arcs: std::sync::OnceLock<crate::router::nroute::reverse_arcs::ReverseArcs>,
    /// See [`Context::downhill_arcs`]. Reset with the speed grade.
    pub(super) downhill_arcs:
        std::sync::OnceLock<crate::router::nroute::downhill_arcs::DownhillArcs>,
    pub(super) rng: DeterministicRng,
    /// nextpnr's uarch `isBelLocationValid` rule; `None` is `BaseArch`'s always-valid default.
    pub(super) validity_check: Option<ArchValidityCheck>,
    /// The Himbächel xilinx `checkPipAvail` rule; `None` makes every pip available.
    pub(super) site_router: Option<std::sync::Arc<super::SiteRouter>>,
    /// The state shared with a viewer in the same process, once `attach_live` shares it.
    pub(crate) live: Option<std::sync::Arc<crate::live::Live>>,
}

/// Takes the whole context because validity depends on what else is bound in the tile.
pub type ArchValidityCheck = std::sync::Arc<dyn Fn(&Context, BelId) -> bool + Send + Sync>;

impl Context {
    pub fn new(chipdb: ChipDb) -> Self {
        let mut bel_lengths = Vec::with_capacity(chipdb.num_tiles() as usize);
        for tile in 0..chipdb.num_tiles() {
            let tt = chipdb.tile_type(tile);
            bel_lengths.push(tt.bels.get().len());
        }

        let bel_to_cell = TileSlotMap::with_fill(&bel_lengths, None);

        // Seed the pool in chipdb file order: ids stored inside the database (timing
        // `type_variant`, pin names) index that space and must resolve directly.
        let id_pool = IdStringPool::new();
        for i in 1..chipdb.num_constids() {
            // A null entry still consumes an id; give it a placeholder so the
            // rest of the table does not shift.
            let name = chipdb
                .constid_str(i as i32)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("$unnamed_constid_{i}$"));
            let id = id_pool.intern(&name);
            assert_eq!(
                id.index(),
                i as i32,
                "chipdb constid table is not a dense ordered list: entry {i} ({name:?}) \
                 interned as {}, so pool ids no longer match database ids",
                id.index(),
            );
        }

        Self {
            id_pool,
            chipdb,
            design: Design::new(),
            bel_to_cell,
            wire_to_net: FxHashMap::default(),
            pip_to_net: FxHashMap::default(),
            bucket_bels: FxHashMap::default(),
            cell_type_aliases: FxHashMap::default(),
            package: None,
            prohibited_bels: rustc_hash::FxHashSet::default(),
            prohibited_wires: rustc_hash::FxHashSet::default(),
            prohibited_pips: rustc_hash::FxHashSet::default(),
            settings: FxHashMap::default(),
            speed_grade_idx: 0,
            clock_skew: None,
            pip_max_delays: std::sync::OnceLock::new(),
            searched_delays: std::sync::Arc::default(),
            reverse_arcs: std::sync::OnceLock::new(),
            downhill_arcs: std::sync::OnceLock::new(),
            rng: DeterministicRng::new(1),
            validity_check: None,
            site_router: None,
            live: None,
        }
    }
}
