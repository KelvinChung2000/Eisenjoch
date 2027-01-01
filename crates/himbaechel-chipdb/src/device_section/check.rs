use rustc_hash::{FxHashMap, FxHashSet};

use super::model::{DeviceSection, LogicCell, LutType, Site, TileType};
use super::DeviceSectionError;
use crate::chipdb::{BelDataPod, ChipDb, RawRecords, TileTypePod};
use crate::netlist::PortType;

pub(super) fn check(section: &DeviceSection, chipdb: &ChipDb) -> Result<(), DeviceSectionError> {
    let mut luts = FxHashMap::default();
    for lut in &section.luts {
        check_roles(lut)?;
        if luts.insert(lut.bel_type.as_str(), lut).is_some() {
            return Err(DeviceSectionError::RepeatedLut {
                bel_type: lut.bel_type.clone(),
            });
        }
    }
    for chip_type in 0..chipdb.num_tile_types() {
        CheckedType::new(chipdb, chip_type).check_luts(&luts)?;
    }
    check_logic_cells(&section.logic_cells, chipdb)?;
    for bel_type in &section.clock_buffers {
        if pins_of_bels(chipdb, bel_type).next().is_none() {
            return Err(no_bel(bel_type));
        }
    }
    if let Some(contexts) = section.contexts.as_ref().filter(|c| c.count < 2) {
        return Err(DeviceSectionError::FewContexts {
            count: contexts.count,
        });
    }
    let mut described = FxHashSet::default();
    for tile_type in &section.tile_types {
        let checked = CheckedType::new(chipdb, tile_type.chip_type as usize);
        if !described.insert(tile_type.chip_type) {
            return Err(DeviceSectionError::RepeatedTileType {
                tile_type: checked.name(),
            });
        }
        checked.check(tile_type, &section.luts)?;
    }
    Ok(())
}

fn no_bel(bel_type: &str) -> DeviceSectionError {
    DeviceSectionError::NoBel {
        bel_type: bel_type.to_owned(),
    }
}

/// The pin names of each BEL of `bel_type` in the tile types.
fn pins_of_bels<'a>(
    chipdb: &'a ChipDb,
    bel_type: &'a str,
) -> impl Iterator<Item = FxHashSet<&'a str>> {
    let tile_types = 0..chipdb.num_tile_types() as i32;
    let bels = tile_types.flat_map(|index| chipdb.tile_type_by_index(index).bels.get());
    let text = |constid| chipdb.constid_str(constid).unwrap_or_default();
    bels.filter(move |bel| text(bel.bel_type()) == bel_type)
        .map(move |bel| bel.pins.get().iter().map(|pin| text(pin.name())).collect())
}

fn check_logic_cells(cells: &[LogicCell], chipdb: &ChipDb) -> Result<(), DeviceSectionError> {
    let mut taken = FxHashSet::default();
    for cell in cells {
        let mut bels = pins_of_bels(chipdb, &cell.bel_type).peekable();
        if bels.peek().is_none() {
            return Err(no_bel(&cell.bel_type));
        }
        let registers = &cell.registers;
        let needed: Vec<&String> = (cell.inputs.iter())
            .chain([&cell.output])
            .chain(cell.optional_pins.iter().map(|optional| &optional.pin))
            .chain(cell.optional_pins.iter().flat_map(|pin| &pin.output))
            .chain(
                registers
                    .iter()
                    .flat_map(|cell| &cell.ports)
                    .map(|pair| &pair.1),
            )
            .chain(
                registers
                    .iter()
                    .flat_map(|cell| &cell.ties)
                    .map(|tie| &tie.0),
            )
            .collect();
        for pins in bels {
            if let Some(pin) = needed.iter().find(|pin| !pins.contains(pin.as_str())) {
                return Err(DeviceSectionError::NoLogicPin {
                    bel_type: cell.bel_type.clone(),
                    pin: (*pin).clone(),
                });
            }
        }
        let bel_inputs = cell.inputs.len();
        if let Some(wide) = cell.tables.iter().find(|t| t.inputs as usize > bel_inputs) {
            return Err(DeviceSectionError::WideTable {
                cell_type: wide.cell_type.clone(),
                inputs: wide.inputs,
                bel_inputs,
            });
        }
        let mut types = [&cell.bel_type]
            .into_iter()
            .chain(cell.tables.iter().map(|cell| &cell.cell_type))
            .chain(cell.registers.iter().map(|cell| &cell.cell_type))
            .chain(cell.configured.iter().map(|cell| &cell.cell_type));
        if let Some(cell_type) = types.find(|cell_type| !taken.insert(*cell_type)) {
            return Err(DeviceSectionError::RepeatedCell {
                cell_type: cell_type.clone(),
            });
        }
    }
    Ok(())
}

fn check_roles(lut: &LutType) -> Result<(), DeviceSectionError> {
    let mut pins = FxHashSet::default();
    let repeated = (lut.inputs.iter())
        .chain([&lut.output])
        .chain(&lut.lower_output)
        .chain(&lut.write_port)
        .chain(&lut.write_data)
        .find(|pin| !pins.insert(pin.as_str()));
    match repeated {
        Some(pin) => Err(DeviceSectionError::RepeatedPin {
            bel_type: lut.bel_type.clone(),
            pin: pin.clone(),
        }),
        None => Ok(()),
    }
}

/// The site of each wire of a tile type that is in one.
type SiteOfWire = FxHashMap<i32, usize>;

struct CheckedType<'a> {
    chipdb: &'a ChipDb,
    chip: &'a TileTypePod,
}

impl<'a> CheckedType<'a> {
    fn new(chipdb: &'a ChipDb, chip_type: usize) -> Self {
        let chip = chipdb.tile_type_by_index(chip_type as i32);
        Self { chipdb, chip }
    }

    fn text(&self, constid: i32) -> String {
        let text = self.chipdb.constid_str(constid);
        text.unwrap_or("<unknown>").to_owned()
    }

    fn name(&self) -> String {
        self.text(self.chip.type_name)
    }

    fn check_luts(&self, luts: &FxHashMap<&str, &LutType>) -> Result<(), DeviceSectionError> {
        for bel in self.chip.bels.get() {
            let bel_type = self.chipdb.constid_str(bel.bel_type());
            if let Some(lut) = bel_type.and_then(|bel_type| luts.get(bel_type)) {
                self.check_lut(bel, lut)?;
            }
        }
        Ok(())
    }

    fn check_lut(&self, bel: &BelDataPod, lut: &LutType) -> Result<(), DeviceSectionError> {
        let mut inputs = vec![false; lut.inputs.len()];
        let mut has_output = false;
        for pin in bel.pins.get() {
            let name = self.text(pin.name());
            if pin.dir == PortType::Out as i32 {
                has_output |= name == lut.output || Some(&name) == lut.lower_output.as_ref();
            } else if let Some(input) = lut.inputs.iter().position(|input| *input == name) {
                inputs[input] = true;
            } else if !lut.write_port.contains(&name) && !lut.write_data.contains(&name) {
                return Err(DeviceSectionError::PinWithoutRole {
                    tile_type: self.name(),
                    bel: self.text(bel.name),
                    pin: name,
                });
            }
        }
        let without_gap = inputs.is_sorted_by(|earlier, later| earlier >= later);
        if inputs.first() == Some(&true) && without_gap && has_output {
            return Ok(());
        }
        Err(DeviceSectionError::IncompleteLut {
            tile_type: self.name(),
            bel: self.text(bel.name),
        })
    }

    fn check(&self, tile_type: &TileType, luts: &[LutType]) -> Result<(), DeviceSectionError> {
        let site_of = self.site_of_wire(tile_type)?;
        for bel in self.chip.bels.get() {
            let mut sites = bel.pins.get().iter().map(|pin| site_of.get(&pin.wire()));
            let first = sites.next().flatten();
            if sites.any(|site| site != first) {
                return Err(DeviceSectionError::SplitBel {
                    tile_type: self.name(),
                    bel: self.text(bel.name),
                });
            }
        }
        for (pip, data) in (0..).zip(self.chip.pips.get()) {
            let ends = [data.src_wire, data.dst_wire].map(|wire| site_of.get(&wire));
            if matches!(ends, [Some(from), Some(to)] if from != to) {
                return Err(DeviceSectionError::SplitPip {
                    tile_type: self.name(),
                    pip,
                });
            }
        }
        let chains = &tile_type.chains;
        let mut placed = FxHashSet::default();
        if let Some(&pip) = [&chains.starts, &chains.middles, &chains.ends]
            .into_iter()
            .flatten()
            .find(|pip| !placed.insert(**pip))
        {
            return Err(DeviceSectionError::RepeatedChainPip {
                tile_type: self.name(),
                pip,
            });
        }
        for (index, site) in tile_type.sites.iter().enumerate() {
            self.check_variants(index, site, &site_of)?;
        }
        for (slot, wires) in tile_type.lut_inputs.iter().enumerate() {
            if !luts.iter().any(|lut| lut.inputs.len() == wires.len()) {
                return Err(DeviceSectionError::SlotWidth {
                    tile_type: self.name(),
                    slot,
                    wires: wires.len(),
                });
            }
        }
        Ok(())
    }

    fn site_of_wire(&self, tile_type: &TileType) -> Result<SiteOfWire, DeviceSectionError> {
        let mut used = FxHashSet::default();
        let sites = tile_type.sites.iter().map(|site| &site.wires);
        if let Some(&wire) = sites
            .chain(&tile_type.lut_inputs)
            .flatten()
            .find(|&&wire| !used.insert(wire))
        {
            return Err(DeviceSectionError::RepeatedWire {
                tile_type: self.name(),
                wire: self.text(self.chip.wires.get()[wire as usize].name),
            });
        }
        let sites = tile_type.sites.iter().enumerate();
        Ok(sites
            .flat_map(|(site, data)| data.wires.iter().map(move |&wire| (wire as i32, site)))
            .collect())
    }

    fn check_variants(
        &self,
        index: usize,
        site: &Site,
        site_of: &SiteOfWire,
    ) -> Result<(), DeviceSectionError> {
        let here = |wire: i32| site_of.get(&wire) == Some(&index);
        let bels = self.chip.bels.get();
        let pips = self.chip.pips.get();
        let mut used = FxHashSet::default();
        for &bel in site.variants.iter().flat_map(|variant| &variant.bels) {
            let data = &bels[bel as usize];
            let in_site = data.pins.get().iter().any(|pin| here(pin.wire()));
            if !in_site || !used.insert(bel) {
                return Err(DeviceSectionError::VariantBel {
                    tile_type: self.name(),
                    site: index,
                    bel: self.text(data.name),
                });
            }
        }
        let mut used = FxHashSet::default();
        for &pip in site.variants.iter().flat_map(|variant| &variant.pips) {
            let data = &pips[pip as usize];
            if !here(data.src_wire) || !here(data.dst_wire) || !used.insert(pip) {
                return Err(DeviceSectionError::VariantPip {
                    tile_type: self.name(),
                    site: index,
                    pip,
                });
            }
        }
        Ok(())
    }
}
