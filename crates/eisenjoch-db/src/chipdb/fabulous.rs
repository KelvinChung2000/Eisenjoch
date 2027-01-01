//! The device section of the chip databases that FABulous writes. The exporter gives the context
//! of a BEL and the place of a PIP in a chain as numbers, and nothing of the logic cell.

use himbaechel_chipdb::chipdb::{ChipDb, ChipDbError, RawRecords, TileTypePod};
use himbaechel_chipdb::device_section::{
    with_device_section, ConfiguredCell, Contexts, DeviceSection, LogicCell, OptionalPin,
    PipChains, RegisterCell, TableCell, TileType,
};
use thiserror::Error;

use super::compiled_constids;

pub(super) const FABULOUS_UARCH: &str = "FABulous";
const NEXT_CONTEXT_WIRES: &str = "NEXT_CYCLE";
const LOGIC_CELL: &str = "FABULOUS_LC";
const REGISTER: &str = "FF";
const CARRY_INPUT: &str = "I0mux";

#[derive(Debug, Error)]
pub enum FabulousSectionError {
    #[error(transparent)]
    ChipDb(#[from] ChipDbError),
    #[error(
        "The chip database is of the architecture {uarch}. Give one of the architecture \
         {FABULOUS_UARCH}."
    )]
    AnotherArchitecture { uarch: String },
    #[error(
        "The chip database does not give its number of contexts. Generate it with FABulous's \
         himbaechel_db exporter."
    )]
    NoContextCount,
    #[error(
        "BEL {bel} of tile type {tile_type} does not give its context. Generate the chip database \
         again."
    )]
    NoBelContext { bel: String, tile_type: String },
    #[error(
        "BEL {bel} of tile type {tile_type} is in context {context}, and its z {z} belongs to \
         context {expected}. Generate the chip database again."
    )]
    BelContext {
        bel: String,
        tile_type: String,
        context: i32,
        z: i32,
        expected: i32,
    },
    #[error(
        "PIP {pip} of tile type {tile_type} has flags {flags}, and the flags are 0 to 3. Generate \
         the chip database again."
    )]
    ChainPlace {
        pip: u32,
        tile_type: String,
        flags: u32,
    },
}

/// The bytes of a `FABulous` chip database with the facts that its wires do not show: the logic
/// cell with the netlist cells that become one, the contexts and the chains of PIPs.
pub fn with_fabulous_device_section(chip_data: &[u8]) -> Result<Vec<u8>, FabulousSectionError> {
    let chip = ChipDb::from_bytes_with_uarch_constids(chip_data, compiled_constids)?;
    if chip.uarch() != FABULOUS_UARCH {
        return Err(FabulousSectionError::AnotherArchitecture {
            uarch: chip.uarch().to_owned(),
        });
    }
    let contexts = context_count(&chip)?;
    let tile_types = chip.chip_info().tile_types.get();
    let mut chains = Vec::new();
    for (chip_type, tile_type) in (0..).zip(tile_types) {
        check_contexts(&chip, tile_type, contexts)?;
        let places = pip_chains(&chip, tile_type)?;
        if !places.ends.is_empty() {
            chains.push(TileType {
                chip_type,
                chains: places,
                ..TileType::default()
            });
        }
    }
    let mut bels = tile_types.iter().flat_map(|tile_type| tile_type.bels.get());
    let has_logic_cells = bels.any(|bel| chip.constid_str(bel.bel_type()) == Some(LOGIC_CELL));
    let section = DeviceSection {
        logic_cells: has_logic_cells.then(logic_cell).into_iter().collect(),
        sparse_switches: true,
        contexts: (contexts > 1).then(|| Contexts {
            count: contexts.unsigned_abs(),
            crossing_wire_type: NEXT_CONTEXT_WIRES.into(),
        }),
        tile_types: chains,
        ..DeviceSection::default()
    };
    Ok(with_device_section(&chip, &section)?)
}

fn context_count(chip: &ChipDb) -> Result<i32, FabulousSectionError> {
    let words = chip.extra_words("chip.extra_data", &chip.chip_info_tail().extra_data, 1)?;
    words
        .first()
        .copied()
        .filter(|&count| count > 0)
        .ok_or(FabulousSectionError::NoContextCount)
}

/// The BELs of each context are at the z that the context gives them.
fn check_contexts(
    chip: &ChipDb,
    tile_type: &TileTypePod,
    contexts: i32,
) -> Result<(), FabulousSectionError> {
    let bels = || tile_type.bels.get().iter().filter(|bel| bel.z() >= 0);
    let per_context = (bels().count() as i32 / contexts).max(1);
    for bel in bels() {
        let (name, tile_type) = (
            || name(chip, bel.name()),
            || name(chip, tile_type.type_name),
        );
        let words = chip.extra_words("bel.extra_data", &bel.extra_data, 1)?;
        let Some(&context) = words.first() else {
            return Err(FabulousSectionError::NoBelContext {
                bel: name(),
                tile_type: tile_type(),
            });
        };
        let z = i32::from(bel.z());
        let expected = z / per_context;
        if context != expected {
            return Err(FabulousSectionError::BelContext {
                bel: name(),
                tile_type: tile_type(),
                context,
                z,
                expected,
            });
        }
    }
    Ok(())
}

/// The flags of a PIP are its place in a chain that one feature configures.
fn pip_chains(chip: &ChipDb, tile_type: &TileTypePod) -> Result<PipChains, FabulousSectionError> {
    let mut chains = PipChains::default();
    for (index, pip) in (0..).zip(tile_type.pips.get()) {
        match pip.flags {
            0 => {}
            1 => chains.starts.push(index),
            2 => chains.middles.push(index),
            3 => chains.ends.push(index),
            flags => {
                return Err(FabulousSectionError::ChainPlace {
                    pip: index,
                    tile_type: name(chip, tile_type.type_name),
                    flags,
                })
            }
        }
    }
    Ok(chains)
}

fn name(chip: &ChipDb, constid: i32) -> String {
    chip.constid_str(constid)
        .expect("the chip database reader checks that every record has a name")
        .to_owned()
}

/// The LUT4 with a register and a carry, and the cells of FABulous's Yosys flow.
fn logic_cell() -> LogicCell {
    let registered = |pin: &str| optional_pin(pin, REGISTER, true);
    LogicCell {
        bel_type: LOGIC_CELL.into(),
        table: "INIT".into(),
        inputs: ["I0", "I1", "I2", "I3"].map(String::from).into(),
        output: "O".into(),
        register: REGISTER.into(),
        optional_pins: vec![
            registered("CLK"),
            registered("EN"),
            registered("SR"),
            optional_pin("I0", CARRY_INPUT, false),
            OptionalPin {
                output: Some("Co".into()),
                ..optional_pin("Ci", CARRY_INPUT, true)
            },
        ],
        timing_suffixes: pairs(&[(REGISTER, "_FF"), (CARRY_INPUT, "_I0MUX")]),
        tables: (1..=4)
            .map(|inputs| TableCell {
                cell_type: format!("LUT{inputs}"),
                inputs,
                ..TableCell::default()
            })
            .chain([TableCell {
                cell_type: "LUT4_HA".into(),
                inputs: 4,
                settings: vec![(CARRY_INPUT.into(), true)],
                parameters: pairs(&[("I0MUX", CARRY_INPUT)]),
            }])
            .collect(),
        registers: [
            ("LUTFF", false, SyncControl::Unused),
            ("LUTFF_E", true, SyncControl::Unused),
            ("LUTFF_SR", false, SyncControl::Reset),
            ("LUTFF_SS", false, SyncControl::Set),
            ("LUTFF_ESR", true, SyncControl::Reset),
            ("LUTFF_ESS", true, SyncControl::Set),
        ]
        .map(|(cell_type, has_enable, sync)| register_cell(cell_type, has_enable, sync))
        .into(),
        configured: ["LUT4c_frame_config", "LUT4c_frame_config_dffesr"]
            .map(|cell_type| ConfiguredCell {
                cell_type: cell_type.into(),
                ports: pairs(&[("UserCLK", "CLK")]),
            })
            .into(),
        reserved_prefix: Some("LUT".into()),
    }
}

fn optional_pin(pin: &str, parameter: &str, set: bool) -> OptionalPin {
    OptionalPin {
        pin: pin.into(),
        parameter: parameter.into(),
        set,
        output: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncControl {
    Unused,
    Reset,
    Set,
}

fn register_cell(cell_type: &str, has_enable: bool, sync: SyncControl) -> RegisterCell {
    let mut ports = pairs(&[("CLK", "CLK"), ("O", "O")]);
    let mut ties = Vec::new();
    if has_enable {
        ports.push(("E".into(), "EN".into()));
    } else {
        ties.push(("EN".into(), true));
    }
    match sync {
        SyncControl::Unused => ties.push(("SR".into(), false)),
        SyncControl::Reset => ports.push(("R".into(), "SR".into())),
        SyncControl::Set => ports.push(("S".into(), "SR".into())),
    }
    let settings = match sync {
        SyncControl::Set => vec![("SET_NORESET".into(), true)],
        SyncControl::Unused | SyncControl::Reset => Vec::new(),
    };
    RegisterCell {
        cell_type: cell_type.into(),
        data: "D".into(),
        ports,
        ties,
        settings,
    }
}

fn pairs(names: &[(&str, &str)]) -> Vec<(String, String)> {
    names
        .iter()
        .map(|&(from, to)| (from.into(), to.into()))
        .collect()
}
