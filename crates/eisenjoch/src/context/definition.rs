//! Context struct definition and constructor.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use rustc_hash::{FxHashMap, FxHashSet};

use super::device::Device;
use super::storage::TileSlotMap;
use super::{DeterministicRng, SiteRouter};
use crate::chipdb::{BelId, ChipDb, DeviceMap, DeviceSet, PackageSites, PipId, WireId};
use crate::common::{DelayT, IdString, IdStringPool, PlaceStrength};
use crate::live::Live;
use crate::netlist::{CellId, Design, NetId, Property};
use crate::sta::{ClockSkewTable, SearchedDelays};

/// Owns the string pool, chip database, netlist, and all placement and routing state.
pub struct Context {
    pub id_pool: IdStringPool,
    pub(crate) chipdb: ChipDb,
    pub(super) device: Arc<Device>,
    pub design: Design,

    pub(super) bel_to_cell: TileSlotMap<Option<CellId>>,
    /// Only bound wires are stored; a dense per-slot table would be gigabytes on a large device.
    pub(super) wire_to_net: DeviceMap<WireId, (NetId, PlaceStrength)>,
    /// Sparse, like `wire_to_net`.
    pub(super) pip_to_net: DeviceMap<PipId, (NetId, PlaceStrength)>,

    /// Shared so placers index these lists instead of copying them.
    pub(super) bucket_bels: FxHashMap<IdString, Arc<[BelId]>>,
    /// Netlist cell type to BEL bucket, for devices whose names differ.
    pub(super) cell_type_aliases: FxHashMap<IdString, IdString>,
    /// `None` keeps every pad site placeable.
    pub(super) package: Option<PackageSites>,
    /// BELs no placer may choose, from PCF `prohibit_bel`.
    pub(super) prohibited_bels: FxHashSet<BelId>,
    /// Canonical nodes no net may bind, from PCF `prohibit_wire`.
    pub(super) prohibited_wires: DeviceSet<WireId>,
    /// Pips no router may take: those PCF `prohibit_pip` names and those touching a prohibited node.
    pub(super) prohibited_pips: DeviceSet<PipId>,

    pub(super) settings: FxHashMap<IdString, Property>,
    pub(super) speed_grade_idx: usize,
    /// `None` times every clock as ideal.
    pub(super) clock_skew: Option<Arc<ClockSkewTable>>,
    /// See [`Context::class_max_delays`]. Reset with the speed grade.
    pub(super) class_max_delays: OnceLock<Box<[DelayT]>>,
    /// See [`Context::searched_delays`]. Reset with the speed grade.
    pub(super) searched_delays: Arc<SearchedDelays>,
    pub(super) rng: DeterministicRng,
    /// The `isBelLocationValid` rule of a device; `None` is `BaseArch`'s always-valid default.
    pub(super) validity_check: Option<ArchValidityCheck>,
    /// The `checkPipAvail` rule of a device with sites; `None` makes every pip available.
    pub(super) site_router: Option<Arc<SiteRouter>>,
    /// The state shared with a viewer in the same process, once `attach_live` shares it.
    pub(crate) live: Option<Arc<Live>>,
}

/// Takes the whole context because validity depends on what else is bound in the tile.
pub type ArchValidityCheck = Arc<dyn Fn(&Context, BelId) -> bool + Send + Sync>;

impl Context {
    pub fn new(chipdb: ChipDb) -> Self {
        let bels_per_tile: Vec<usize> = (0..chipdb.num_tiles())
            .map(|tile| chipdb.num_bels_in_tile(tile))
            .collect();
        let bel_to_cell = TileSlotMap::with_fill(&bels_per_tile, None);
        let id_pool = chipdb_id_pool(&chipdb);
        let device = Arc::new(Device::new(&chipdb, &id_pool));

        Self {
            id_pool,
            chipdb,
            device,
            design: Design::new(),
            bel_to_cell,
            wire_to_net: DeviceMap::default(),
            pip_to_net: DeviceMap::default(),
            bucket_bels: FxHashMap::default(),
            cell_type_aliases: FxHashMap::default(),
            package: None,
            prohibited_bels: FxHashSet::default(),
            prohibited_wires: DeviceSet::default(),
            prohibited_pips: DeviceSet::default(),
            settings: FxHashMap::default(),
            speed_grade_idx: 0,
            clock_skew: None,
            class_max_delays: OnceLock::new(),
            searched_delays: Arc::default(),
            rng: DeterministicRng::new(1),
            validity_check: None,
            site_router: None,
            live: None,
        }
    }
}

/// Interns the chipdb's names in file order, so an id stored in the database, such as a timing
/// `type_variant` or a pin name, is the pool's id. An unnamed entry takes a placeholder.
fn chipdb_id_pool(chipdb: &ChipDb) -> IdStringPool {
    let count = chipdb.num_constids();
    let id_pool = IdStringPool::with_capacity(count, count.saturating_mul(16));
    for i in 1..count as i32 {
        let name = chipdb.constid_str(i).map_or_else(
            || Cow::Owned(format!("$unnamed_constid_{i}$")),
            Cow::Borrowed,
        );
        let id = id_pool.intern(&name).index();
        assert_eq!(
            id, i,
            "chipdb constid table is not a dense ordered list: entry {i} ({name:?}) interned as \
             {id}, so pool ids no longer match database ids"
        );
    }
    id_pool
}
