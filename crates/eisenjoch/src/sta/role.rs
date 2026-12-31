use rustc_hash::{FxHashMap, FxHashSet};
use rusteda_core::netlist::PortDir;

use super::StaBuildError;
use crate::chipdb::device_section::LogicCell;
use crate::chipdb::SpeedGradePod;
use crate::common::IdString;
use crate::context::{Constant, Context};
use crate::frontend::IO_CELL_PREFIX;
use crate::netlist::{CellId, CellInfo, CellPin, NetId, NetInfo, PortType};

const TOP_PORT_TYPES: [&str; 3] = ["$nextpnr_IBUF", "$nextpnr_OBUF", "$nextpnr_IOBUF"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    Low,
    High,
}

impl Level {
    pub(super) fn is_high(self) -> bool {
        self == Self::High
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pad {
    pub name: String,
    pub dir: PortDir,
    pub port: IdString,
    pub net: Option<NetId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CellTiming {
    /// The cell types that together time the cell, at least one.
    SpeedGrade {
        types: Vec<usize>,
    },
    Plug,
    BlackBox,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CellRole {
    Instance(CellTiming),
    Pad(Pad),
    Constant(Level),
    OffChip,
}

#[derive(Debug)]
pub(super) struct Roles {
    pub cells: FxHashMap<CellId, CellRole>,
    pub off_chip_nets: FxHashSet<NetId>,
}

impl Roles {
    /// The nets on chip that a cell drives, constants excepted, with the driver pin.
    pub(super) fn timed_nets<'a>(
        &'a self,
        ctx: &'a Context,
    ) -> impl Iterator<Item = (NetId, &'a NetInfo, CellPin)> {
        ctx.design.iter_alive_nets().filter_map(|(id, net)| {
            let driver = net.driver()?;
            let timed = !self.off_chip_nets.contains(&id)
                && !matches!(self.cells[&driver.cell], CellRole::Constant(_));
            timed.then_some((id, net, driver))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IoKind {
    TopPort,
    Buffer,
}

fn io_kind(ctx: &Context, cell: &CellInfo) -> Option<IoKind> {
    let type_name = ctx.name_of(cell.cell_type);
    if TOP_PORT_TYPES.contains(&type_name) {
        Some(IoKind::TopPort)
    } else if ctx.device().port_buffer() == Some(cell.cell_type) || is_on_port_buffer(ctx, cell) {
        Some(IoKind::Buffer)
    } else {
        None
    }
}

/// Whether `cell` sits on a port buffer of the device and its pad has a net.
fn is_on_port_buffer(ctx: &Context, cell: &CellInfo) -> bool {
    let Some(bel) = cell.bel.map(|bel| ctx.chipdb().bel_info(bel)) else {
        return false;
    };
    let buffer = ctx.device().port_buffer().map(IdString::index);
    let mut pads = bel.pins.get().iter();
    buffer == Some(bel.bel_type())
        && pads.any(|pin| {
            let port = IdString(pin.name());
            pin.dir() == PortType::InOut as i32 && cell.port_net(port).is_some()
        })
}

pub(super) fn roles(ctx: &Context, speed_grade: &SpeedGradePod) -> Result<Roles, StaBuildError> {
    let off_chip_nets = off_chip_nets(ctx);
    let cells = ctx
        .design
        .iter_alive_cells()
        .map(|(cell_id, cell)| Ok((cell_id, cell_role(ctx, speed_grade, &off_chip_nets, cell)?)))
        .collect::<Result<_, StaBuildError>>()?;
    Ok(Roles {
        cells,
        off_chip_nets,
    })
}

fn off_chip_nets(ctx: &Context) -> FxHashSet<NetId> {
    ctx.design
        .iter_alive_nets()
        .filter(|(_, info)| {
            let kinds: Vec<Option<IoKind>> = info
                .driver()
                .into_iter()
                .chain(info.users().iter().copied().filter(|pin| pin.is_valid()))
                .map(|pin| io_kind(ctx, ctx.design.cell(pin.cell)))
                .collect();
            let count = |of: IoKind| kinds.iter().filter(|&&kind| kind == Some(of)).count();
            count(IoKind::Buffer) == 1 && count(IoKind::TopPort) + 1 == kinds.len()
        })
        .map(|(net, _)| net)
        .collect()
}

fn cell_role(
    ctx: &Context,
    speed_grade: &SpeedGradePod,
    off_chip_nets: &FxHashSet<NetId>,
    cell: &CellInfo,
) -> Result<CellRole, StaBuildError> {
    if let Some(plug) = cell.plug() {
        return Ok(CellRole::Instance(match plug.arcs.is_empty() {
            true => CellTiming::BlackBox,
            false => CellTiming::Plug,
        }));
    }
    if let Some(constant) = ctx.device().constant(cell.cell_type) {
        return Ok(CellRole::Constant(match constant {
            Constant::Gnd => Level::Low,
            Constant::Vcc => Level::High,
        }));
    }
    match io_kind(ctx, cell) {
        Some(IoKind::TopPort) => top_port_role(ctx, off_chip_nets, cell),
        Some(IoKind::Buffer) => buffer_role(ctx, off_chip_nets, cell),
        None => match (ctx.name_of(cell.cell_type), ctx.logic_cell(cell.cell_type)) {
            ("GND", _) => Ok(CellRole::Constant(Level::Low)),
            ("VCC", _) => Ok(CellRole::Constant(Level::High)),
            (_, Some(logic)) => logic_cell_role(ctx, speed_grade, logic, cell),
            _ => {
                let types = ctx.cell_timing_types(speed_grade, cell)?;
                Ok(CellRole::Instance(match types.is_empty() {
                    true => CellTiming::BlackBox,
                    false => CellTiming::SpeedGrade { types },
                }))
            }
        },
    }
}

fn logic_cell_role(
    ctx: &Context,
    speed_grade: &SpeedGradePod,
    logic: &LogicCell,
    cell: &CellInfo,
) -> Result<CellRole, StaBuildError> {
    let variant = timing_variant(ctx, logic, cell)?;
    let chipdb = ctx.chipdb();
    let type_idx = chipdb
        .constid_for_name(&variant)
        .and_then(|type_variant| chipdb.cell_timing_index(speed_grade, type_variant))
        .ok_or_else(|| StaBuildError::MissingTimingVariant {
            cell: ctx.name_of(cell.name).to_owned(),
            variant: variant.clone(),
        })?;
    let types = vec![type_idx];
    Ok(CellRole::Instance(CellTiming::SpeedGrade { types }))
}

fn timing_variant(
    ctx: &Context,
    logic: &LogicCell,
    cell: &CellInfo,
) -> Result<String, StaBuildError> {
    let mut variant = logic.bel_type.clone();
    for (parameter, suffix) in &logic.timing_suffixes {
        if feature_enabled(ctx, cell, parameter)? {
            variant.push_str(suffix);
        }
    }
    Ok(variant)
}

fn feature_enabled(ctx: &Context, cell: &CellInfo, feature: &str) -> Result<bool, StaBuildError> {
    let Some(value) = cell.params.get(&ctx.id(feature)) else {
        return Ok(false);
    };
    match value.as_int() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(StaBuildError::InvalidFeature {
            cell: ctx.name_of(cell.name).to_owned(),
            feature: feature.to_owned(),
            value: value.as_str(),
        }),
    }
}

fn top_port_role(
    ctx: &Context,
    off_chip_nets: &FxHashSet<NetId>,
    cell: &CellInfo,
) -> Result<CellRole, StaBuildError> {
    let pad = pad(ctx, cell)?;
    match pad.net.is_some_and(|net| off_chip_nets.contains(&net)) {
        true => Ok(CellRole::OffChip),
        false => Ok(CellRole::Pad(pad)),
    }
}

fn buffer_role(
    ctx: &Context,
    off_chip_nets: &FxHashSet<NetId>,
    cell: &CellInfo,
) -> Result<CellRole, StaBuildError> {
    let (pad_side, fabric_side): (Vec<_>, Vec<_>) = cell
        .ports()
        .iter()
        .filter_map(|(&port, data)| Some((port, data.port_type(), data.net()?)))
        .partition(|&(_, _, net)| off_chip_nets.contains(&net));
    match (&pad_side[..], &fabric_side[..]) {
        ([], _) => pad(ctx, cell).map(CellRole::Pad),
        ([_], []) => Ok(CellRole::OffChip),
        ([(_, _, pad_net)], [(port, port_type, net)]) => Ok(CellRole::Pad(Pad {
            name: ctx.name_of(ctx.design.net(*pad_net).name).to_owned(),
            dir: pad_dir(*port_type),
            port: *port,
            net: Some(*net),
        })),
        _ => Err(StaBuildError::IoBufferSides {
            cell: ctx.name_of(cell.name).to_owned(),
            pad_side: pad_side.len(),
            fabric_side: fabric_side.len(),
        }),
    }
}

fn pad(ctx: &Context, cell: &CellInfo) -> Result<Pad, StaBuildError> {
    let cell_name = ctx.name_of(cell.name);
    let name = cell_name.strip_prefix(IO_CELL_PREFIX).ok_or_else(|| {
        StaBuildError::PadWithoutPortName {
            cell: cell_name.to_owned(),
        }
    })?;
    let [(&port, data)] = cell.ports().iter().collect::<Vec<_>>()[..] else {
        return Err(StaBuildError::PadPortCount {
            cell: cell_name.to_owned(),
            ports: cell.ports().len(),
        });
    };
    Ok(Pad {
        name: name.to_owned(),
        dir: pad_dir(data.port_type()),
        port,
        net: data.net(),
    })
}

fn pad_dir(fabric_port: PortType) -> PortDir {
    match fabric_port {
        PortType::Out => PortDir::Input,
        PortType::In => PortDir::Output,
        PortType::InOut => PortDir::Inout,
    }
}
