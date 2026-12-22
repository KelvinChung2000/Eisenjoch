use crate::names::NameIndex;
use crate::{
    Constant, DeviceError, LoadError, NameKind, Origin, PinDirection, PipKind, PipName, SetFeature,
    SiteFeature, SitePin, Target, Unsupported,
};
use himbaechel_chipdb::chipdb::{ChipDb, ChipDbError, PipId, WireId};
use himbaechel_chipdb::fasm_section::{self, FasmSection, Lut, Setting, SettingKind};
use std::iter;
use std::path::Path;

/// A tile, by its place in the chip database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileId(pub u32);

/// A site. IDs sort by tile, then by the site's place in its tile type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SiteId(pub u32);

/// A node, named by its canonical wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub WireId);

#[derive(Clone, Copy)]
struct SitePlace {
    tile: u32,
    index: u32,
}

struct WirePin {
    wire: u32,
    site: u32,
    pin: u32,
}

/// What a FASM tile type of the section does not answer directly.
struct TileTypeIndex {
    features: NameIndex,
    pip_of_feature: Vec<Option<i32>>,
    pins_by_wire: Vec<WirePin>,
}

impl TileTypeIndex {
    fn new(tile_type: &fasm_section::TileType) -> Self {
        let mut pip_of_feature = vec![None; tile_type.features.len()];
        for (index, pip) in (0..).zip(&tile_type.pips) {
            if let Some(feature) = pip.as_ref().and_then(|pip| pip.feature) {
                pip_of_feature[feature as usize] = Some(index);
            }
        }
        let mut pins_by_wire: Vec<_> = (0..)
            .zip(&tile_type.sites)
            .flat_map(|(site, data)| {
                (0..).zip(&data.pins).map(move |(pin, data)| WirePin {
                    wire: data.wire,
                    site,
                    pin,
                })
            })
            .collect();
        pins_by_wire.sort_by_key(|pin| pin.wire);
        Self {
            features: NameIndex::new(tile_type.features.len(), |feature| {
                &tile_type.features[feature as usize].name
            }),
            pip_of_feature,
            pins_by_wire,
        }
    }

    fn pins_at(&self, wire: u32) -> &[WirePin] {
        let start = self.pins_by_wire.partition_point(|pin| pin.wire < wire);
        let pins = &self.pins_by_wire[start..];
        &pins[..pins.partition_point(|pin| pin.wire == wire)]
    }
}

/// An FPGA read from a chip database that has a FASM section.
///
/// Wires, PIPs and nodes come from the chip data. The names of tiles, sites, pins and
/// features come only from the section.
pub struct Device {
    chipdb: ChipDb,
    tiles: NameIndex,
    wires: Vec<NameIndex>,
    tile_types: Vec<TileTypeIndex>,
    first_sites: Vec<u32>,
    site_places: Vec<SitePlace>,
    sites: NameIndex,
}

fn wire_tile(wire: WireId) -> TileId {
    TileId(wire.tile() as u32)
}

fn pip_tile(pip: PipId) -> TileId {
    TileId(pip.tile() as u32)
}

fn chip_wire_name(chipdb: &ChipDb, chip_type: u32, wire: u32) -> &str {
    let wires = chipdb.tile_type_by_index(chip_type as i32).wires.get();
    chipdb
        .constid_str(wires[wire as usize].name)
        .expect("the chip database reader checks that every wire has a name")
}

fn section_site_name(section: &FasmSection, place: SitePlace) -> &str {
    &section.tiles[place.tile as usize].sites[place.index as usize]
}

fn lut_names(lut: &Lut) -> impl Iterator<Item = (NameKind, &str)> {
    let outputs = lut.outputs.iter();
    iter::once((NameKind::Lut, &*lut.name))
        .chain(outputs.map(|output| (NameKind::LutOutput, &*output.name)))
}

fn setting_names(setting: &Setting) -> impl Iterator<Item = (NameKind, &str)> {
    let options = match &setting.value {
        SettingKind::Options(options) => options.as_slice(),
        SettingKind::Word(_) => &[],
    };
    iter::once((NameKind::Setting, &*setting.name))
        .chain(options.iter().map(|(name, _)| (NameKind::Option, &**name)))
}

fn unwritable_name<'d>(
    chipdb: &'d ChipDb,
    section: &'d FasmSection,
) -> Option<(NameKind, &'d str)> {
    let of_tiles = section.tiles.iter().flat_map(|tile| {
        let sites = tile.sites.iter().map(|site| (NameKind::Site, &**site));
        iter::once((NameKind::Tile, &*tile.name)).chain(sites)
    });
    let of_sites = section
        .tile_types
        .iter()
        .flat_map(|tile_type| &tile_type.sites)
        .flat_map(|site| {
            let pins = site.pins.iter().map(|pin| (NameKind::Pin, &*pin.name));
            iter::once((NameKind::SiteType, &*site.site_type))
                .chain(pins)
                .chain(site.luts.iter().flat_map(lut_names))
                .chain(site.settings.iter().flat_map(setting_names))
        });
    let of_pips = section.tile_types.iter().flat_map(|tile_type| {
        let chip_type = tile_type.chip_type;
        let chip_pips = chipdb.tile_type_by_index(chip_type as i32).pips.get();
        iter::zip(&tile_type.pips, chip_pips)
            .filter(|(pip, _)| pip.is_some())
            .flat_map(|(_, chip_pip)| [chip_pip.src_wire, chip_pip.dst_wire])
            .map(move |wire| {
                (
                    NameKind::Wire,
                    chip_wire_name(chipdb, chip_type, wire as u32),
                )
            })
    });
    of_tiles
        .chain(of_sites)
        .chain(of_pips)
        .find(|(kind, name)| !kind.accepts(name))
}

impl Device {
    /// Reads the chip database at `path`.
    pub fn open(path: &Path) -> Result<Self, LoadError> {
        Self::new(ChipDb::load(path), Origin::File(path.to_owned()))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, LoadError> {
        Self::new(ChipDb::from_bytes(bytes), Origin::Bytes)
    }

    /// The parts that the device serves, such as `xc7a35tcsg324-1`. There is at least one.
    pub fn parts(&self) -> &[String] {
        &self.section().parts
    }

    fn new(loaded: Result<ChipDb, ChipDbError>, origin: Origin) -> Result<Self, LoadError> {
        let chipdb = match loaded {
            Ok(chipdb) => chipdb,
            Err(ChipDbError::KnownConstidMismatch {
                has_fasm_section: false,
                ..
            }) => return Err(LoadError::NoFasmSection { origin }),
            Err(source) => return Err(LoadError::ChipDb { origin, source }),
        };
        let Some(section) = chipdb.fasm() else {
            return Err(LoadError::NoFasmSection { origin });
        };
        if let Some((kind, name)) = unwritable_name(&chipdb, section) {
            return Err(LoadError::UnwritableName {
                origin,
                kind,
                name: name.to_owned(),
            });
        }

        let mut first_sites = Vec::with_capacity(section.tiles.len());
        let mut site_places = Vec::new();
        for (tile, data) in (0..).zip(&section.tiles) {
            first_sites.push(u32::try_from(site_places.len()).expect("fewer than 2^32 sites"));
            let sites = (0..).take(data.sites.len());
            site_places.extend(sites.map(|index| SitePlace { tile, index }));
        }
        let tiles = NameIndex::new(section.tiles.len(), |tile| {
            &section.tiles[tile as usize].name
        });
        let sites = NameIndex::new(site_places.len(), |site| {
            section_site_name(section, site_places[site as usize])
        });
        let wires = (0..chipdb.num_tile_types() as u32)
            .map(|chip_type| {
                let count = chipdb.tile_type_by_index(chip_type as i32).wires.len();
                NameIndex::new(count, |wire| chip_wire_name(&chipdb, chip_type, wire))
            })
            .collect();
        let tile_types = section.tile_types.iter().map(TileTypeIndex::new).collect();
        Ok(Self {
            tiles,
            wires,
            tile_types,
            first_sites,
            site_places,
            sites,
            chipdb,
        })
    }

    fn section(&self) -> &FasmSection {
        self.chipdb
            .fasm()
            .expect("a device has a chip database with a FASM section")
    }

    fn tile_data(&self, tile: TileId) -> &fasm_section::Tile {
        &self.section().tiles[tile.0 as usize]
    }

    fn tile_type(&self, tile: TileId) -> &fasm_section::TileType {
        &self.section().tile_types[self.tile_data(tile).tile_type as usize]
    }

    fn tile_type_index(&self, tile: TileId) -> &TileTypeIndex {
        &self.tile_types[self.tile_data(tile).tile_type as usize]
    }

    /// `None` for a PIP inside a site, which FASM cannot name.
    fn nameable(&self, pip: PipId) -> Option<&fasm_section::Pip> {
        self.tile_type(pip_tile(pip)).pips[pip.index() as usize].as_ref()
    }

    fn pip_data(&self, pip: PipId) -> &fasm_section::Pip {
        self.nameable(pip)
            .expect("no query gives a PIP that is inside a site")
    }

    fn sorted_nameable(&self, mut pips: Vec<PipId>) -> Vec<PipId> {
        pips.retain(|&pip| self.nameable(pip).is_some());
        pips.sort_unstable();
        pips
    }

    fn wire_path(&self, wire: WireId) -> String {
        format!(
            "{}/{}",
            self.tile_data(wire_tile(wire)).name,
            self.chipdb.wire_name(wire)
        )
    }

    fn full_name(&self, tile: TileId, feature: u32) -> String {
        let name = &self.tile_type(tile).features[feature as usize].name;
        format!("{}.{name}", self.tile_data(tile).name)
    }

    fn site_data(&self, site: SiteId) -> (TileId, &fasm_section::Site) {
        let place = self.site_places[site.0 as usize];
        let tile = TileId(place.tile);
        (tile, &self.tile_type(tile).sites[place.index as usize])
    }

    fn site_at(&self, tile: TileId, index: u32) -> SiteId {
        SiteId(self.first_sites[tile.0 as usize] + index)
    }

    fn pins_on(&self, wire: WireId) -> impl Iterator<Item = (SiteId, &fasm_section::Pin)> {
        let tile = wire_tile(wire);
        let sites = &self.tile_type(tile).sites;
        self.tile_type_index(tile)
            .pins_at(wire.index() as u32)
            .iter()
            .map(move |place| {
                let pin = &sites[place.site as usize].pins[place.pin as usize];
                (self.site_at(tile, place.site), pin)
            })
    }

    fn undocumented(&self, pip: PipId, through: Option<u32>) -> Unsupported {
        let Some(site) = through.map(|index| self.site_at(pip_tile(pip), index)) else {
            return Unsupported::UndocumentedPip {
                name: self.pip_name(pip).to_string(),
            };
        };
        let (source, destination) = self.endpoints(pip);
        let pin_name = |wire| {
            self.pins_on(wire)
                .find(|(owner, _)| *owner == site)
                .map(|(_, pin)| pin.name.clone())
                .expect("the chip database reader checks that the site has pins on both wires")
        };
        Unsupported::UnknownRouteThrough {
            site_type: self.site_type(site).to_owned(),
            site: self.site_name(site).to_owned(),
            entry: pin_name(source),
            exit: pin_name(destination),
        }
    }
}

impl From<fasm_section::PipKind> for PipKind {
    fn from(kind: fasm_section::PipKind) -> Self {
        match kind {
            fasm_section::PipKind::Programmable => Self::Programmable,
            fasm_section::PipKind::Always => Self::Always,
            fasm_section::PipKind::Default => Self::Default,
            fasm_section::PipKind::Hint => Self::Hint,
            fasm_section::PipKind::Undocumented => Self::Undocumented,
        }
    }
}

impl From<fasm_section::PinDirection> for PinDirection {
    fn from(direction: fasm_section::PinDirection) -> Self {
        match direction {
            fasm_section::PinDirection::Input => Self::Input,
            fasm_section::PinDirection::Output => Self::Output,
        }
    }
}

fn constant(constant: fasm_section::Constant) -> Constant {
    match constant {
        fasm_section::Constant::Gnd => Constant::Gnd,
        fasm_section::Constant::Vcc => Constant::Vcc,
    }
}

impl Device {
    pub fn tile(&self, name: &str) -> Result<TileId, DeviceError> {
        let tiles = &self.section().tiles;
        self.tiles
            .find(name, |tile| &tiles[tile as usize].name)
            .map(TileId)
            .ok_or_else(|| DeviceError::UnknownTile {
                name: name.to_owned(),
            })
    }

    pub fn wire(&self, tile: TileId, name: &str) -> Result<WireId, DeviceError> {
        let chip_type = self.tile_type(tile).chip_type;
        self.wires[chip_type as usize]
            .find(name, |wire| chip_wire_name(&self.chipdb, chip_type, wire))
            .map(|wire| WireId::new(tile.0 as i32, wire as i32))
            .ok_or_else(|| DeviceError::UnknownWire {
                tile: self.tile_data(tile).name.clone(),
                name: name.to_owned(),
            })
    }

    /// Each direction of a bidirectional PIP has its own ID.
    pub fn pip(&self, source: WireId, destination: WireId) -> Result<PipId, DeviceError> {
        let downhill = self.chipdb.wire_info(source).pips_downhill.get();
        downhill
            .iter()
            .map(|&index| PipId::new(source.tile(), index))
            .find(|&pip| {
                self.chipdb.pip_dst_tile_wire(pip) == destination && self.nameable(pip).is_some()
            })
            .ok_or_else(|| DeviceError::UnknownPip {
                from: self.wire_path(source),
                to: self.wire_path(destination),
            })
    }

    pub fn kind(&self, pip: PipId) -> PipKind {
        self.pip_data(pip).kind.into()
    }

    /// What `feature` configures. Fails unless every addressed bit exists.
    pub fn resolve(&self, feature: &SetFeature) -> Result<Target, DeviceError> {
        let full = feature.feature();
        let (tile_name, name) = full.split_once('.').unwrap_or((full, ""));
        let tile = self.tile(tile_name)?;
        let features = &self.tile_type(tile).features;
        let types = self.tile_type_index(tile);
        let index = types
            .features
            .find(name, |feature| &features[feature as usize].name)
            .ok_or_else(|| DeviceError::UnknownFeature {
                tile_type: self.chipdb.tile_type_name(tile.0 as i32).to_owned(),
                name: name.to_owned(),
                feature: full.to_owned(),
            })?;
        let first = u64::from(feature.address().map_or(0, |address| address.low()));
        let width = u64::from(features[index as usize].width);
        if first + feature.width() > width {
            return Err(DeviceError::UnknownBit {
                feature: full.to_owned(),
                bit: first.max(width),
            });
        }
        Ok(match types.pip_of_feature[index as usize] {
            Some(pip) => Target::Pip(PipId::new(tile.0 as i32, pip)),
            None => Target::TileFeature {
                tile,
                name: name.to_owned(),
            },
        })
    }

    /// The source and destination of `pip`.
    pub fn endpoints(&self, pip: PipId) -> (WireId, WireId) {
        (
            self.chipdb.pip_src_tile_wire(pip),
            self.chipdb.pip_dst_tile_wire(pip),
        )
    }

    /// The node of `wire`. Wires joined across tiles share a node.
    pub fn node(&self, wire: WireId) -> NodeId {
        NodeId(self.chipdb.canonical_wire(wire))
    }

    /// The PIPs that `node` can drive, in every tile it crosses.
    pub fn downhill(&self, node: NodeId) -> Vec<PipId> {
        let mut pips = Vec::new();
        self.chipdb.pips_downhill_cb(node.0, |pip| pips.push(pip));
        self.sorted_nameable(pips)
    }

    /// The PIPs that can drive `node`, in every tile it crosses.
    pub fn uphill(&self, node: NodeId) -> Vec<PipId> {
        let mut pips = Vec::new();
        self.chipdb.pips_uphill_cb(node.0, |pip| pips.push(pip));
        self.sorted_nameable(pips)
    }

    pub fn pip_name(&self, pip: PipId) -> PipName {
        let (source, destination) = self.endpoints(pip);
        PipName {
            tile: self.tile_data(pip_tile(pip)).name.clone(),
            source: self.chipdb.wire_name(source).to_owned(),
            destination: self.chipdb.wire_name(destination).to_owned(),
        }
    }

    /// Whether `pip` may need more than its [`Device::configuration`], because it also
    /// needs features in other tiles.
    pub fn needs_other_tiles(&self, pip: PipId) -> bool {
        self.pip_data(pip).elsewhere
    }

    /// The features that switch `pip` on. A feature that names `pip` comes first.
    /// Fails for a [`PipKind::Undocumented`] PIP.
    pub fn configuration(&self, pip: PipId) -> Result<Vec<SetFeature>, Unsupported> {
        let data = self.pip_data(pip);
        if data.kind == fasm_section::PipKind::Undocumented {
            return Err(self.undocumented(pip, data.through));
        }
        let tile = pip_tile(pip);
        Ok(data
            .feature
            .iter()
            .chain(&data.needs)
            .map(|&feature| SetFeature::enabled(self.full_name(tile, feature), None))
            .collect())
    }

    /// The site called `name`, such as `SLICE_X64Y50`.
    pub fn site(&self, name: &str) -> Result<SiteId, DeviceError> {
        self.sites
            .find(name, |site| self.site_name(SiteId(site)))
            .map(SiteId)
            .ok_or_else(|| DeviceError::UnknownSite {
                name: name.to_owned(),
            })
    }

    pub fn site_name(&self, site: SiteId) -> &str {
        section_site_name(self.section(), self.site_places[site.0 as usize])
    }

    /// The type of `site`, such as `SLICEM`.
    pub fn site_type(&self, site: SiteId) -> &str {
        &self.site_data(site).1.site_type
    }

    /// The wire at the pin called `name` of `site`.
    pub fn pin(&self, site: SiteId, name: &str) -> Result<WireId, DeviceError> {
        let (tile, data) = self.site_data(site);
        data.pins
            .iter()
            .find(|pin| pin.name == name)
            .map(|pin| WireId::new(tile.0 as i32, pin.wire as i32))
            .ok_or_else(|| DeviceError::UnknownPin {
                site: self.site_name(site).to_owned(),
                name: name.to_owned(),
            })
    }

    pub fn luts(&self, site: SiteId) -> &[Lut] {
        &self.site_data(site).1.luts
    }

    pub fn lut(&self, site: SiteId, name: &str) -> Result<&Lut, DeviceError> {
        self.luts(site)
            .iter()
            .find(|lut| lut.name == name)
            .ok_or_else(|| DeviceError::UnknownLut {
                site: self.site_name(site).to_owned(),
                name: name.to_owned(),
            })
    }

    pub fn settings(&self, site: SiteId) -> &[Setting] {
        &self.site_data(site).1.settings
    }

    pub fn setting(&self, site: SiteId, name: &str) -> Result<&Setting, DeviceError> {
        self.settings(site)
            .iter()
            .find(|setting| setting.name == name)
            .ok_or_else(|| DeviceError::UnknownSetting {
                site: self.site_name(site).to_owned(),
                name: name.to_owned(),
            })
    }

    /// The full name of `feature`, which a [`Lut`] or a [`Setting`] of `site` refers to.
    pub fn feature_name(&self, site: SiteId, feature: u32) -> String {
        self.full_name(self.site_data(site).0, feature)
    }

    /// The site pins on `node`.
    pub fn pins(&self, node: NodeId) -> Vec<SitePin> {
        let mut wires = Vec::new();
        self.chipdb.node_members_cb(node.0, |wire| wires.push(wire));
        wires.sort_unstable();
        wires
            .into_iter()
            .flat_map(|wire| self.pins_on(wire))
            .map(|(site, pin)| SitePin {
                site,
                name: pin.name.clone(),
                direction: pin.direction.into(),
            })
            .collect()
    }

    /// The constant that a tie-off site drives onto `wire`, if any.
    pub fn tie_off(&self, wire: WireId) -> Option<Constant> {
        self.pins_on(wire)
            .find_map(|(_, pin)| pin.constant)
            .map(constant)
    }

    /// The full name of the feature that `site` calls `name`. Fails for a site type
    /// whose prefix is not known.
    pub fn site_feature(&self, site: SiteId, name: &str) -> Result<String, Unsupported> {
        let (tile, data) = self.site_data(site);
        match &data.prefix {
            Some(prefix) => Ok(format!("{}.{prefix}.{name}", self.tile_data(tile).name)),
            None => Err(Unsupported::UnknownSitePrefix {
                site_type: data.site_type.clone(),
                site: self.site_name(site).to_owned(),
            }),
        }
    }

    /// The site feature with the full name `name`, if a site has it.
    pub fn find_site_feature(&self, name: &str) -> Option<SiteFeature> {
        let (tile_name, feature) = name.split_once('.')?;
        let tile = self.tile(tile_name).ok()?;
        (0..)
            .zip(&self.tile_type(tile).sites)
            .filter_map(|(index, site)| {
                let rest = feature.strip_prefix(site.prefix.as_deref()?)?;
                Some((index, rest.strip_prefix('.')?))
            })
            .min_by_key(|(_, rest)| rest.len())
            .map(|(index, rest)| SiteFeature {
                site: self.site_at(tile, index),
                name: rest.to_owned(),
            })
    }

    /// The site that `pip` passes through, if any.
    pub fn site_through(&self, pip: PipId) -> Option<SiteId> {
        let site = self.pip_data(pip).through?;
        Some(self.site_at(pip_tile(pip), site))
    }
}
