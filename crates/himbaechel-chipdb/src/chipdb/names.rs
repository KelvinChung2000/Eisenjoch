use std::borrow::Borrow;
use std::fmt;
use std::hash::Hash;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{BelId, ChipDb, PackageInfoPod, PipId, TileTypePod, WireId};
use crate::fasm_section::Site;
use crate::read_packed;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    Tile,
    Bel,
    Wire,
    Pip,
}

impl fmt::Display for NameKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tile => "tile",
            Self::Bel => "BEL",
            Self::Wire => "wire",
            Self::Pip => "pip",
        })
    }
}

/// The pad sites of one package. A BEL on a tile type that bonds a pad in some
/// package stays placeable only if its site is bonded here.
#[derive(Debug, Clone)]
pub struct PackageSites {
    pub name: String,
    pad_tile_types: FxHashSet<i32>,
    bonded: FxHashSet<(i32, i32)>,
}

impl PackageSites {
    pub fn admits(&self, chipdb: &ChipDb, bel: BelId) -> bool {
        !self
            .pad_tile_types
            .contains(&chipdb.tile_type_index(bel.tile()))
            || self.bonded.contains(&(bel.tile(), chipdb.bel_site(bel)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackageError {
    #[error("the chipdb has no package {name:?}; it has {available:?}")]
    Unknown {
        name: String,
        available: Vec<String>,
    },
    #[error(transparent)]
    Name(#[from] NameError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("{kind} name {name:?} has {found} '/'-separated segments, not {expected}")]
    SegmentCount {
        kind: NameKind,
        name: String,
        found: usize,
        expected: usize,
    },
    #[error("pip name {name:?} names an inverting pip, which the chipdb reader does not model")]
    InvertingPip { name: String },
    #[error("{kind} name {name:?}: the chipdb has no {segment_kind} {segment:?}")]
    Unknown {
        kind: NameKind,
        name: String,
        segment_kind: NameKind,
        segment: String,
    },
    #[error("{kind} name {name:?}: the chipdb has more than one {segment_kind} {segment:?}")]
    Ambiguous {
        kind: NameKind,
        name: String,
        segment_kind: NameKind,
        segment: String,
    },
}

#[derive(Clone, Copy)]
enum Slot {
    Unique(i32),
    Ambiguous,
}

struct NameMap<K>(FxHashMap<K, Slot>);

impl<K: Hash + Eq> NameMap<K> {
    fn from_entries(entries: impl IntoIterator<Item = (K, i32)>) -> Self {
        let mut map = FxHashMap::default();
        for (key, index) in entries {
            map.entry(key)
                .and_modify(|slot| *slot = Slot::Ambiguous)
                .or_insert(Slot::Unique(index));
        }
        Self(map)
    }
}

struct TileTypeNames {
    bels: NameMap<i32>,
    wires: NameMap<i32>,
    pips: NameMap<(i32, i32)>,
}

impl TileTypeNames {
    fn of(chipdb: &ChipDb, tile_type: &TileTypePod) -> Self {
        let canon = |name: i32| chipdb.constid_canon(name);
        Self {
            bels: NameMap::from_entries(
                tile_type
                    .bels
                    .get()
                    .iter()
                    .zip(0..)
                    .map(|(bel, index)| (canon(bel.name()), index)),
            ),
            wires: NameMap::from_entries(
                tile_type
                    .wires
                    .get()
                    .iter()
                    .zip(0..)
                    .map(|(wire, index)| (canon(unsafe { read_packed!(*wire, name) }), index)),
            ),
            pips: NameMap::from_entries(tile_type.pips.get().iter().zip(0..).map(
                |(pip, index)| {
                    let dst: i32 = unsafe { read_packed!(*pip, dst_wire) };
                    let src: i32 = unsafe { read_packed!(*pip, src_wire) };
                    ((dst, src), index)
                },
            )),
        }
    }
}

pub(super) struct NameIndex {
    tiles: NameMap<String>,
    tile_types: Vec<TileTypeNames>,
}

impl NameIndex {
    pub(super) fn of(chipdb: &ChipDb) -> Self {
        Self {
            tiles: NameMap::from_entries(
                (0..chipdb.num_tiles()).map(|tile| (chipdb.tile_name(tile), tile)),
            ),
            tile_types: (0..chipdb.num_tile_types())
                .map(|tile_type| {
                    TileTypeNames::of(chipdb, chipdb.tile_type_by_index(tile_type as i32))
                })
                .collect(),
        }
    }
}

struct Query<'a> {
    kind: NameKind,
    name: &'a str,
}

impl<'a> Query<'a> {
    fn segments<const N: usize>(&self) -> Result<[&'a str; N], NameError> {
        let segments: Vec<&'a str> = self.name.split('/').collect();
        let found = segments.len();
        segments.try_into().map_err(|_| NameError::SegmentCount {
            kind: self.kind,
            name: self.name.to_owned(),
            found,
            expected: N,
        })
    }

    fn find<K: Hash + Eq + Borrow<Q>, Q: Hash + Eq + ?Sized>(
        &self,
        map: &NameMap<K>,
        key: Option<&Q>,
        segment_kind: NameKind,
        segment: &str,
    ) -> Result<i32, NameError> {
        match key.and_then(|key| map.0.get(key)) {
            Some(Slot::Unique(index)) => Ok(*index),
            Some(Slot::Ambiguous) => Err(NameError::Ambiguous {
                kind: self.kind,
                name: self.name.to_owned(),
                segment_kind,
                segment: segment.to_owned(),
            }),
            None => Err(NameError::Unknown {
                kind: self.kind,
                name: self.name.to_owned(),
                segment_kind,
                segment: segment.to_owned(),
            }),
        }
    }
}

impl ChipDb {
    fn names(&self) -> &NameIndex {
        self.names.get_or_init(|| NameIndex::of(self))
    }

    fn named_tile(&self, query: &Query, segment: &str) -> Result<(i32, &TileTypeNames), NameError> {
        let tile = query.find(&self.names().tiles, Some(segment), NameKind::Tile, segment)?;
        let tile_type = &self.names().tile_types[self.tile_type_index(tile) as usize];
        Ok((tile, tile_type))
    }

    fn named_wire_index(
        &self,
        query: &Query,
        names: &TileTypeNames,
        segment: &str,
    ) -> Result<i32, NameError> {
        let constid = self.constid_for_name(segment);
        query.find(&names.wires, constid.as_ref(), NameKind::Wire, segment)
    }

    /// The BEL that upstream nextpnr names `<tile>/<bel>`.
    pub fn bel_by_name(&self, name: &str) -> Result<BelId, NameError> {
        let query = Query {
            kind: NameKind::Bel,
            name,
        };
        let [tile, bel] = query.segments()?;
        let (tile, names) = self.named_tile(&query, tile)?;
        let constid = self.constid_for_name(bel);
        let index = query.find(&names.bels, constid.as_ref(), NameKind::Bel, bel)?;
        Ok(BelId::new(tile, index))
    }

    /// BELs that any package bonds to a pad, resolved as upstream
    /// `get_package_pin_bel` does. A pad whose BEL the chipdb lacks bonds none;
    /// any other unresolved name is an error.
    pub fn package_pad_bels(&self) -> Result<FxHashSet<BelId>, NameError> {
        let mut bels = FxHashSet::default();
        for package in self.chip_info().packages.get() {
            bels.extend(self.resolve_pads(package)?);
        }
        Ok(bels)
    }

    /// The sites `package` bonds to a pad. Fails when the chipdb has no such
    /// package, naming the ones it has.
    pub fn package_sites(&self, package: &str) -> Result<PackageSites, PackageError> {
        let packages = self.chip_info().packages.get();
        let Some(selected) = packages
            .iter()
            .find(|p| self.constid_str(p.name) == Some(package))
        else {
            return Err(PackageError::Unknown {
                name: package.to_owned(),
                available: packages
                    .iter()
                    .map(|p| self.pad_name(p.name).to_owned())
                    .collect(),
            });
        };
        let mut pad_tile_types = FxHashSet::default();
        for package in packages {
            for bel in self.resolve_pads(package)? {
                pad_tile_types.insert(self.tile_type_index(bel.tile()));
            }
        }
        let bonded = self
            .resolve_pads(selected)?
            .into_iter()
            .map(|bel| (bel.tile(), self.bel_site(bel)))
            .collect();
        Ok(PackageSites {
            name: package.to_owned(),
            pad_tile_types,
            bonded,
        })
    }

    /// The site index above the variant byte of `BelDataPod::site`. A database that leaves the
    /// field 0 puts a tile in one site.
    pub fn bel_site(&self, bel: BelId) -> i32 {
        let site: i32 = unsafe { read_packed!(*self.bel_info(bel), site) };
        site >> 8
    }

    /// The FASM site of `bel`, as an index in the sites of its FASM tile type: the only site
    /// that has every pin of `bel`, by name and wire. `None` if there is no such site.
    pub fn bel_fasm_site(&self, bel: BelId) -> Option<u32> {
        let section = self.fasm()?;
        let tile = &section.tiles[bel.tile() as usize];
        let sites = &section.tile_types[tile.tile_type as usize].sites;
        let bel_pins = self.bel_info(bel).pins.get();
        let holds_bel = |site: &Site| {
            bel_pins.iter().all(|bel_pin| {
                let name = self.constid_str(bel_pin.name());
                (site.pins.iter())
                    .any(|pin| pin.wire == bel_pin.wire() as u32 && Some(&*pin.name) == name)
            })
        };
        let mut holders = (0..).zip(sites).filter(|(_, site)| holds_bel(site));
        match (holders.next(), holders.next()) {
            (Some((index, _)), None) => Some(index),
            _ => None,
        }
    }

    fn resolve_pads(&self, package: &PackageInfoPod) -> Result<Vec<BelId>, NameError> {
        let mut bels = Vec::new();
        for pad in package.pads.get() {
            let name = format!("{}/{}", self.pad_name(pad.tile), self.pad_name(pad.bel));
            match self.bel_by_name(&name) {
                Ok(bel) => bels.push(bel),
                Err(NameError::Unknown {
                    segment_kind: NameKind::Bel,
                    ..
                }) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(bels)
    }

    fn pad_name(&self, constid: i32) -> &str {
        self.constid_str(constid).unwrap_or_else(|| {
            panic!("package pad names constid {constid}, which the chipdb lacks")
        })
    }

    /// The node that upstream nextpnr names `<tile>/<wire>`, as its canonical wire.
    pub fn wire_by_name(&self, name: &str) -> Result<WireId, NameError> {
        let query = Query {
            kind: NameKind::Wire,
            name,
        };
        let [tile, wire] = query.segments()?;
        let (tile, names) = self.named_tile(&query, tile)?;
        let index = self.named_wire_index(&query, names, wire)?;
        Ok(self.canonical_wire(WireId::new(tile, index)))
    }

    /// The pip that upstream nextpnr names `<tile>/<dst wire>/<src wire>`.
    pub fn pip_by_name(&self, name: &str) -> Result<PipId, NameError> {
        let query = Query {
            kind: NameKind::Pip,
            name,
        };
        if let Ok([_, _, _, "INV"]) = query.segments::<4>() {
            return Err(NameError::InvertingPip {
                name: name.to_owned(),
            });
        }
        let [tile, dst, src] = query.segments()?;
        let (tile_index, names) = self.named_tile(&query, tile)?;
        let dst_index = self.named_wire_index(&query, names, dst)?;
        let src_index = self.named_wire_index(&query, names, src)?;
        let wires = &name[tile.len() + 1..];
        let index = query.find(
            &names.pips,
            Some(&(dst_index, src_index)),
            NameKind::Pip,
            wires,
        )?;
        Ok(PipId::new(tile_index, index))
    }
}
