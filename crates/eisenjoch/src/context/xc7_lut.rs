//! The xc7 slice LUT model of upstream `xilinx_place.cc`. Placement keeps LUTs logical:
//! a LUT on an xN5LUT still drives O6 and reads A1 upwards, and the pair rule of
//! `xc7_logic_tile_valid` decides which LUTs share an eighth. [`fixup_lut_pairs`] then gives
//! each pair the physical form upstream's `fixup_placement` writes, with INIT re-indexed.

use crate::common::IdString;
use crate::context::{Context, XILINX_UARCH};
use crate::netlist::{CellId, NetId, PortType, Property};
use crate::packer::helpers::{connect_port, disconnect_port};

pub(crate) const LUT_CELL_TYPE: &str = "SLICE_LUTX";
const LUT_INPUTS: [&str; 6] = ["A1", "A2", "A3", "A4", "A5", "A6"];
const LUT5_INPUTS: usize = 5;
const VCC_NET: &str = "$PACKER_VCC_NET";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LutPin {
    Input,
    WritePort,
    Output,
}

impl LutPin {
    pub(crate) fn of(name: &str) -> Self {
        match name {
            "A1" | "A2" | "A3" | "A4" | "A5" | "A6" => Self::Input,
            "CLK" | "WE" | "DI1" | "DI2" | "WA1" | "WA2" | "WA3" | "WA4" | "WA5" | "WA6"
            | "WA7" | "WA8" => Self::WritePort,
            "O6" | "O5" | "MC31" => Self::Output,
            other => panic!("{other} is not a pin of a Himbächel xilinx SLICE_LUTX BEL"),
        }
    }
}

/// Upstream's BEL_6LUT and BEL_5LUT: the low nibble of a slice LUT BEL's z.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LutBel {
    Six,
    Five,
}

impl LutBel {
    pub(crate) fn of_z(z: i32) -> Self {
        match z & 0xF {
            0 => Self::Six,
            1 => Self::Five,
            other => panic!("SLICE_LUTX BEL at z {z} has kind {other}, not BEL_6LUT or BEL_5LUT"),
        }
    }

    pub(crate) fn partner_z(self, z: i32) -> i32 {
        match self {
            Self::Six => z + 1,
            Self::Five => z - 1,
        }
    }
}

/// Upstream's `lut` cell tags: connected inputs in A1..A6 order, outputs, and mode.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct LutTags {
    pub inputs: Vec<NetId>,
    pub outputs: usize,
    pub memory: bool,
    pub srl: bool,
}

/// The per-eighth LUT checks of upstream `xc7_logic_tile_valid`. A pair also needs at
/// most five distinct input nets, which upstream's fixup assumes but its count can miss.
pub(crate) fn pair_is_valid(lut6: Option<&LutTags>, lut5: Option<&LutTags>, slicem: bool) -> bool {
    let fits_slice = |tags: &LutTags| slicem || !(tags.memory || tags.srl);
    let six_ok = lut6.is_none_or(|six| {
        fits_slice(six)
            && lut5.is_none_or(|five| {
                six.memory == five.memory
                    && six.srl == five.srl
                    && six.inputs.len() < 6
                    && six.outputs < 2
                    && shares_enough(&six.inputs, &five.inputs)
                    && pair_inputs(&six.inputs, &five.inputs).len() <= LUT5_INPUTS
            })
    });
    let five_ok = lut5.is_none_or(|five| {
        fits_slice(five) && five.inputs.len() <= LUT5_INPUTS && five.outputs < 2
    });
    six_ok && five_ok
}

fn shares_enough(six: &[NetId], five: &[NetId]) -> bool {
    let Some(need) = (six.len() + five.len()).checked_sub(LUT5_INPUTS + 1) else {
        return true;
    };
    let need = need + 1;
    let mut shared = 0;
    for a in six {
        for b in five {
            if a == b {
                shared += 1;
            }
            if shared >= need {
                break;
            }
        }
    }
    shared >= need
}

/// The physical input of a pair: distinct nets, 6LUT inputs first, on A1 upwards.
pub(crate) fn pair_inputs(six: &[NetId], five: &[NetId]) -> Vec<NetId> {
    let mut nets: Vec<NetId> = Vec::with_capacity(LUT5_INPUTS);
    for &net in six.iter().chain(five) {
        if !nets.contains(&net) {
            nets.push(net);
        }
    }
    nets
}

/// INIT over `physical` pins for a LUT whose logical input `i` reads `logical[i]`.
/// `init` and the result hold bit `k` for the input vector whose bit `j` drives input `j`.
pub(crate) fn reindex_init(
    init: &[bool],
    logical: &[NetId],
    physical: &[NetId],
    width: usize,
) -> Vec<bool> {
    assert_eq!(
        init.len(),
        1 << logical.len(),
        "INIT has {} bits for {} inputs",
        init.len(),
        logical.len()
    );
    let pin_of: Vec<usize> = logical
        .iter()
        .map(|net| {
            physical
                .iter()
                .position(|p| p == net)
                .expect("every logical input has a physical pin")
        })
        .collect();
    (0..1usize << width)
        .map(|vector| {
            let index = pin_of
                .iter()
                .enumerate()
                .fold(0, |acc, (i, &pin)| acc | (((vector >> pin) & 1) << i));
            init[index]
        })
        .collect()
}

fn parse_init(property: Option<&Property>, cell: &str) -> Vec<bool> {
    match property {
        Some(Property::BitVector(bits)) if bits.chars().all(|b| matches!(b, '0' | '1')) => {
            bits.chars().rev().map(|bit| bit == '1').collect()
        }
        other => panic!("LUT {cell} has INIT {other:?}, not a 0/1 bit vector"),
    }
}

fn format_init(bits: &[bool]) -> Property {
    Property::bit_vector(
        bits.iter()
            .rev()
            .map(|&bit| if bit { '1' } else { '0' })
            .collect::<String>(),
    )
}

/// Interned LUT port names and mode attributes of a Himbächel xilinx design.
pub(crate) struct LutPorts {
    cell_type: IdString,
    inputs: [IdString; 6],
    o6: IdString,
    o5: IdString,
    as_dram: IdString,
    as_srl: IdString,
}

impl LutPorts {
    pub(crate) fn new(ctx: &Context) -> Self {
        Self {
            cell_type: ctx.id(LUT_CELL_TYPE),
            inputs: LUT_INPUTS.map(|name| ctx.id(name)),
            o6: ctx.id("O6"),
            o5: ctx.id("O5"),
            as_dram: ctx.id("X_LUT_AS_DRAM"),
            as_srl: ctx.id("X_LUT_AS_SRL"),
        }
    }

    /// `None` for any uarch but xilinx, whose designs hold no `SLICE_LUTX`.
    pub(crate) fn of(ctx: &Context) -> Option<Self> {
        (ctx.chipdb().uarch() == XILINX_UARCH).then(|| Self::new(ctx))
    }

    pub(crate) fn inputs(&self) -> &[IdString; 6] {
        &self.inputs
    }

    pub(crate) fn o6(&self) -> IdString {
        self.o6
    }

    pub(crate) fn is_input(&self, cell_type: IdString, port: IdString) -> bool {
        cell_type == self.cell_type && self.inputs.contains(&port)
    }

    pub(crate) fn uses_write_port(&self, ctx: &Context, cell: CellId) -> bool {
        let attrs = &ctx.design.cell(cell).attrs;
        attrs.contains_key(&self.as_dram) || attrs.contains_key(&self.as_srl)
    }

    /// True once [`fixup_lut_pairs`] has moved a 5LUT's output from O6 to O5.
    pub(crate) fn is_fractured(&self, ctx: &Context, cell: CellId) -> bool {
        let ports = ctx.design.cell(cell).ports();
        ports.contains_key(&self.o5) && !ports.contains_key(&self.o6)
    }

    /// The port of `cell` that BEL pin `pin` carries: a 5LUT's O5 carries a logical O6.
    pub(crate) fn pin_port(&self, ctx: &Context, cell: CellId, pin: IdString) -> IdString {
        let logical_o5 = pin == self.o5
            && ctx.design.cell(cell).cell_type == self.cell_type
            && !self.is_fractured(ctx, cell);
        if logical_o5 {
            self.o6
        } else {
            pin
        }
    }

    fn connected_inputs(&self, ctx: &Context, cell: CellId) -> Vec<(usize, NetId)> {
        let cell = ctx.design.cell(cell);
        self.inputs
            .iter()
            .enumerate()
            .filter_map(|(i, &port)| cell.port_net(port).map(|net| (i, net)))
            .collect()
    }

    /// Tags of `cell`. `fractured_pair` drops the VCC that the fixup ties to a 6LUT's A6.
    pub(crate) fn tags(&self, ctx: &Context, cell: CellId, fractured_pair: bool) -> LutTags {
        let data = ctx.design.cell(cell);
        let inputs = self
            .connected_inputs(ctx, cell)
            .into_iter()
            .filter(|&(i, _)| !(fractured_pair && i == 5))
            .map(|(_, net)| net)
            .collect();
        LutTags {
            inputs,
            outputs: [self.o6, self.o5]
                .iter()
                .filter(|&&port| data.port_net(port).is_some())
                .count(),
            memory: data.attrs.contains_key(&self.as_dram),
            srl: data.attrs.contains_key(&self.as_srl),
        }
    }

    fn rewire(&self, ctx: &mut Context, cell: CellId, physical: &[NetId], width: usize) {
        let name = ctx.name_of(ctx.design.cell(cell).name).to_owned();
        let connected = self.connected_inputs(ctx, cell);
        assert!(
            connected.iter().enumerate().all(|(i, &(pin, _))| i == pin),
            "LUT {name} leaves an input below its highest one unconnected"
        );
        let logical: Vec<NetId> = connected.iter().map(|&(_, net)| net).collect();
        let init_key = ctx.id("INIT");
        let init = parse_init(ctx.design.cell(cell).params.get(&init_key), &name);
        let init = reindex_init(&init, &logical, physical, width);
        for port in self.inputs {
            disconnect_port(ctx, cell, port);
        }
        for (pin, &net) in physical.iter().enumerate() {
            if logical.contains(&net) {
                self.connect_input(ctx, cell, pin, net);
            }
        }
        ctx.design
            .cell_edit(cell)
            .set_param(init_key, format_init(&init));
    }

    fn connect_input(&self, ctx: &mut Context, cell: CellId, pin: usize, net: NetId) {
        let port = self.inputs[pin];
        if !ctx.design.cell(cell).ports().contains_key(&port) {
            ctx.design.cell_edit(cell).add_port(port, PortType::In);
        }
        connect_port(ctx, cell, port, net);
    }

    /// Give the logic LUT `five` on an xN5LUT, and the LUT `six` on its xN6LUT, the
    /// physical form of upstream's `fixup_placement`. Returns false for a pair already
    /// fractured. Panics on a DRAM or SRL, or on a pair that fails [`pair_is_valid`].
    pub(crate) fn fixup_pair(&self, ctx: &mut Context, five: CellId, six: Option<CellId>) -> bool {
        if self.is_fractured(ctx, five) {
            return false;
        }
        let name = ctx.name_of(ctx.design.cell(five).name).to_owned();
        let five_tags = self.tags(ctx, five, false);
        let six_tags = six.map(|six| self.tags(ctx, six, false));
        assert!(
            [Some(&five_tags), six_tags.as_ref()]
                .into_iter()
                .flatten()
                .all(|tags| !(tags.memory || tags.srl)),
            "LUT {name} pairs a DRAM or SRL, which the LUT pair fixup does not model"
        );
        assert!(
            pair_is_valid(six_tags.as_ref(), Some(&five_tags), false),
            "LUT {name} shares its eighth with a LUT the pair rule rejects"
        );
        let physical = pair_inputs(
            six_tags.as_ref().map_or(&[][..], |tags| &tags.inputs),
            &five_tags.inputs,
        );
        self.rewire(ctx, five, &physical, LUT5_INPUTS);
        let out = ctx.design.cell(five).port_net(self.o6);
        disconnect_port(ctx, five, self.o6);
        ctx.design.cell_edit(five).rename_port(self.o6, self.o5);
        if let Some(out) = out {
            connect_port(ctx, five, self.o5, out);
        }
        if let Some(six) = six {
            self.rewire(ctx, six, &physical, LUT_INPUTS.len());
            let vcc_name = ctx.id(VCC_NET);
            let vcc = ctx
                .design
                .net_by_name(vcc_name)
                .unwrap_or_else(|| panic!("{VCC_NET} is missing; pack the design first"));
            self.connect_input(ctx, six, LUT_INPUTS.len() - 1, vcc);
        }
        for (pin, &port) in self.inputs[..LUT5_INPUTS].iter().enumerate() {
            for cell in [Some(five), six].into_iter().flatten() {
                let net = ctx.design.cell(cell).port_net(port);
                assert!(
                    net.is_none() || net == physical.get(pin).copied(),
                    "LUT pair of {name} disagrees on A{}",
                    pin + 1
                );
            }
        }
        true
    }
}

/// Upstream's `fixup_placement` for LUT pairs: the pair's distinct input nets go on A1
/// upwards, the 5LUT drives O5 and the 6LUT's A6 is tied to VCC, with INIT re-indexed.
/// A second call changes nothing. Returns the number of pairs changed. Panics as
/// [`LutPorts::fixup_pair`] does.
pub fn fixup_lut_pairs(ctx: &mut Context) -> usize {
    let Some(ports) = LutPorts::of(ctx) else {
        return 0;
    };
    let pairs: Vec<(CellId, Option<CellId>)> = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.cell_type == ports.cell_type)
        .filter_map(|(id, cell)| {
            let loc = ctx.bel(cell.bel?).loc();
            (LutBel::of_z(loc.z) == LutBel::Five).then(|| {
                let six_loc = crate::chipdb::Loc::new(loc.x, loc.y, LutBel::Five.partner_z(loc.z));
                let six = ctx
                    .bucket_bel_at(ports.cell_type, six_loc)
                    .and_then(|six_bel| ctx.bel_slot(six_bel).copied().flatten());
                (id, six)
            })
        })
        .collect();
    pairs
        .into_iter()
        .filter(|&(five, six)| ports.fixup_pair(ctx, five, six))
        .count()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn nets(ids: &[usize]) -> Vec<NetId> {
        ids.iter().map(|&i| NetId::from_raw(i as u32)).collect()
    }

    fn logic(inputs: &[usize]) -> LutTags {
        LutTags {
            inputs: nets(inputs),
            outputs: 1,
            ..LutTags::default()
        }
    }

    #[rstest]
    #[case::lut5_alone(None, Some(logic(&[1, 2, 3, 4, 5])), false, true)]
    #[case::lut5_over_five_inputs(None, Some(logic(&[1, 2, 3, 4, 5, 6])), false, false)]
    #[case::six_input_lut6_with_lut5(Some(logic(&[1, 2, 3, 4, 5, 6])), Some(logic(&[1])), false, false)]
    #[case::six_input_lut6_alone(Some(logic(&[1, 2, 3, 4, 5, 6])), None, false, true)]
    #[case::two_output_lut6_with_lut5(Some(LutTags { outputs: 2, ..logic(&[1]) }), Some(logic(&[2])), false, false)]
    #[case::two_output_lut5(None, Some(LutTags { outputs: 2, ..logic(&[1]) }), false, false)]
    #[case::five_inputs_in_total(Some(logic(&[1, 2, 3])), Some(logic(&[4, 5])), false, true)]
    #[case::six_inputs_one_shared(Some(logic(&[1, 2, 3, 4])), Some(logic(&[1, 5])), false, true)]
    #[case::six_inputs_none_shared(Some(logic(&[1, 2, 3, 4])), Some(logic(&[5, 6])), false, false)]
    #[case::eight_inputs_three_shared(Some(logic(&[1, 2, 3, 4, 5])), Some(logic(&[1, 2, 3])), false, true)]
    #[case::eight_inputs_two_shared(Some(logic(&[1, 2, 3, 4, 5])), Some(logic(&[1, 2, 6])), false, false)]
    #[case::repeated_net_counts_as_two_inputs(Some(logic(&[1, 1, 2, 3])), Some(logic(&[4, 5])), false, false)]
    #[case::repeated_net_shares_twice(Some(logic(&[1, 1, 2, 3])), Some(logic(&[1, 4, 5])), false, true)]
    #[case::six_distinct_nets_pass_the_share_count(Some(logic(&[1, 1, 2, 3, 4])), Some(logic(&[1, 1, 5, 6])), false, false)]
    #[case::memory_in_slicel(Some(LutTags { memory: true, ..logic(&[1]) }), None, false, false)]
    #[case::memory_in_slicem(Some(LutTags { memory: true, ..logic(&[1]) }), None, true, true)]
    #[case::srl_lut5_in_slicel(None, Some(LutTags { srl: true, ..logic(&[1]) }), false, false)]
    #[case::memory_with_logic(Some(LutTags { memory: true, ..logic(&[1, 2]) }), Some(logic(&[1, 2])), true, false)]
    #[case::srl_with_logic(Some(logic(&[1, 2])), Some(LutTags { srl: true, ..logic(&[1, 2]) }), true, false)]
    #[case::memory_pair(Some(LutTags { memory: true, ..logic(&[1, 2]) }), Some(LutTags { memory: true, ..logic(&[1, 2]) }), true, true)]
    fn upstream_pair_rule(
        #[case] lut6: Option<LutTags>,
        #[case] lut5: Option<LutTags>,
        #[case] slicem: bool,
        #[case] valid: bool,
    ) {
        assert_eq!(pair_is_valid(lut6.as_ref(), lut5.as_ref(), slicem), valid);
    }

    #[rstest]
    #[case::disjoint(&[1, 2], &[3], &[1, 2, 3])]
    #[case::shared_kept_once(&[1, 2, 3], &[3, 4, 1], &[1, 2, 3, 4])]
    #[case::repeats_collapse(&[1, 1, 2], &[2, 2], &[1, 2])]
    #[case::lut5_alone(&[], &[4, 5], &[4, 5])]
    fn pair_input_order(#[case] six: &[usize], #[case] five: &[usize], #[case] physical: &[usize]) {
        assert_eq!(pair_inputs(&nets(six), &nets(five)), nets(physical));
    }

    fn eval(init: &[bool], inputs: &[NetId], values: &rustc_hash::FxHashMap<NetId, bool>) -> bool {
        let index = inputs
            .iter()
            .enumerate()
            .fold(0, |acc, (i, net)| acc | (usize::from(values[net]) << i));
        init[index]
    }

    #[rstest]
    #[case::identity_widened(&[1, 2], &[1, 2], 5)]
    #[case::permuted(&[3, 1, 2], &[1, 2, 3], 5)]
    #[case::scattered_pins(&[7, 9], &[1, 7, 2, 9], 5)]
    #[case::repeated_net(&[4, 4, 5], &[5, 4], 5)]
    #[case::lut6_with_unused_a6(&[1, 2, 3, 4, 5], &[5, 4, 3, 2, 1], 6)]
    fn reindexed_init_keeps_the_function(
        #[case] logical: &[usize],
        #[case] physical: &[usize],
        #[case] width: usize,
    ) {
        let (logical, physical) = (nets(logical), nets(physical));
        let mut rng = crate::context::DeterministicRng::new(7);
        for _ in 0..16 {
            let init: Vec<bool> = (0..1 << logical.len())
                .map(|_| rng.rng() & 1 == 1)
                .collect();
            let rewired = reindex_init(&init, &logical, &physical, width);
            assert_eq!(rewired.len(), 1 << width);
            for vector in 0..1usize << physical.len() {
                let unused = NetId::from_raw(u32::MAX);
                let mut values: rustc_hash::FxHashMap<NetId, bool> = physical
                    .iter()
                    .enumerate()
                    .map(|(pin, &net)| (net, (vector >> pin) & 1 == 1))
                    .collect();
                values.insert(unused, true);
                let mut pins = physical.clone();
                pins.resize(width, unused);
                assert_eq!(
                    eval(&rewired, &pins, &values),
                    eval(&init, &logical, &values)
                );
            }
        }
    }

    fn add_lut(
        ctx: &mut Context,
        name: &str,
        inputs: &[NetId],
        rng: &mut crate::context::DeterministicRng,
    ) -> (CellId, Vec<bool>) {
        let (name_id, lut_type, o6, init_key) = (
            ctx.id(name),
            ctx.id(LUT_CELL_TYPE),
            ctx.id("O6"),
            ctx.id("INIT"),
        );
        let out_name = ctx.id(format!("{name}_out").as_str());
        let cell = ctx.design.add_cell(name_id, lut_type);
        for (pin, &net) in inputs.iter().enumerate() {
            let port = ctx.id(LUT_INPUTS[pin]);
            ctx.design.cell_edit(cell).add_port(port, PortType::In);
            connect_port(ctx, cell, port, net);
        }
        let out = ctx.design.add_net(out_name);
        ctx.design.cell_edit(cell).add_port(o6, PortType::Out);
        connect_port(ctx, cell, o6, out);
        let init: Vec<bool> = (0..1 << inputs.len()).map(|_| rng.rng() & 1 == 1).collect();
        ctx.design
            .cell_edit(cell)
            .set_param(init_key, format_init(&init));
        (cell, init)
    }

    fn evaluate(
        ctx: &Context,
        ports: &LutPorts,
        cell: CellId,
        values: &rustc_hash::FxHashMap<NetId, bool>,
    ) -> bool {
        let data = ctx.design.cell(cell);
        let init = parse_init(data.params.get(&ctx.id("INIT")), "evaluated");
        let width = init.len().trailing_zeros() as usize;
        let index = ports.inputs[..width]
            .iter()
            .enumerate()
            .fold(0, |acc, (pin, &port)| {
                acc | usize::from(data.port_net(port).is_some_and(|net| values[&net])) << pin
            });
        init[index]
    }

    fn port_snapshot(ctx: &Context, cell: CellId) -> Vec<(String, Option<NetId>)> {
        let data = ctx.design.cell(cell);
        let mut ports: Vec<(String, Option<NetId>)> = data
            .ports()
            .iter()
            .map(|(&name, port)| (ctx.name_of(name).to_owned(), port.net()))
            .collect();
        ports.sort();
        ports.push((format!("{:?}", data.params.get(&ctx.id("INIT"))), None));
        ports
    }

    #[rstest]
    #[case::disjoint(Some(&[0, 1, 2][..]), &[3, 4])]
    #[case::shared_out_of_order(Some(&[0, 1, 2, 3][..]), &[2, 0, 4])]
    #[case::lut6_covers_the_lut5(Some(&[0, 1, 2, 3, 4][..]), &[4, 3, 2])]
    #[case::lut5_alone(None, &[1, 0])]
    fn fixup_pair_keeps_each_function_and_sink(
        #[case] six: Option<&[usize]>,
        #[case] five: &[usize],
    ) {
        let mut ctx = crate::context::buckets::example_context();
        let ports = LutPorts::new(&ctx);
        let mut rng = crate::context::DeterministicRng::new(11);
        let vcc_name = ctx.id(VCC_NET);
        let vcc = ctx.design.add_net(vcc_name);
        let inputs: Vec<NetId> = (0..LUT5_INPUTS)
            .map(|i| {
                let name = ctx.id(format!("n{i}").as_str());
                ctx.design.add_net(name)
            })
            .collect();
        let pick = |ids: &[usize]| ids.iter().map(|&i| inputs[i]).collect::<Vec<NetId>>();
        let (five_cell, five_init) = add_lut(&mut ctx, "five", &pick(five), &mut rng);
        let mut luts = vec![(five_cell, pick(five), five_init)];
        let six_cell = six.map(|ids| {
            let (cell, init) = add_lut(&mut ctx, "six", &pick(ids), &mut rng);
            luts.push((cell, pick(ids), init));
            cell
        });
        let sinks = |ctx: &Context| -> Vec<Vec<CellId>> {
            inputs
                .iter()
                .map(|&net| {
                    let mut cells: Vec<CellId> = ctx
                        .design
                        .net(net)
                        .users()
                        .iter()
                        .filter(|user| user.is_valid())
                        .map(|user| user.cell)
                        .collect();
                    cells.sort();
                    cells
                })
                .collect()
        };
        let before = sinks(&ctx);

        assert!(ports.fixup_pair(&mut ctx, five_cell, six_cell));

        assert_eq!(sinks(&ctx), before);
        assert!(ports.is_fractured(&ctx, five_cell));
        for vector in 0..1usize << inputs.len() {
            let mut values: rustc_hash::FxHashMap<NetId, bool> = inputs
                .iter()
                .enumerate()
                .map(|(i, &net)| (net, (vector >> i) & 1 == 1))
                .collect();
            values.insert(vcc, true);
            for (cell, logical, init) in &luts {
                assert_eq!(
                    evaluate(&ctx, &ports, *cell, &values),
                    eval(init, logical, &values),
                    "{vector:05b}"
                );
            }
        }
        let fixed: Vec<_> = luts
            .iter()
            .map(|(cell, ..)| port_snapshot(&ctx, *cell))
            .collect();
        assert!(!ports.fixup_pair(&mut ctx, five_cell, six_cell));
        let again: Vec<_> = luts
            .iter()
            .map(|(cell, ..)| port_snapshot(&ctx, *cell))
            .collect();
        assert_eq!(again, fixed);
    }

    #[rstest]
    #[case::input("A6", LutPin::Input)]
    #[case::write_address("WA8", LutPin::WritePort)]
    #[case::write_clock("CLK", LutPin::WritePort)]
    #[case::cascade("MC31", LutPin::Output)]
    #[case::fractured_output("O5", LutPin::Output)]
    fn lut_pin_roles(#[case] name: &str, #[case] role: LutPin) {
        assert_eq!(LutPin::of(name), role);
    }
}
