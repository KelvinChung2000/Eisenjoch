//! The LUTs of a device. Placement keeps the inputs of a fracturable LUT logical: a LUT on a narrow
//! half still drives the full output and reads the first inputs upwards, and the pair rule decides
//! which LUTs share a slot. [`fixup_lut_pairs`] then gives each pair the physical form, with the
//! table re-indexed. The rule and the form are those of upstream `xilinx_place.cc`.

use super::device::LutHalf;
use crate::chipdb::device_section::LutType;
use crate::chipdb::BelId;
use crate::common::{IdString, IdStringPool};
use crate::context::Context;
use crate::netlist::{CellId, CellInfo, NetId, PortType, Property};
use crate::packer::helpers::{connect_port, disconnect_port, rename_connected_port};
use crate::packer::VCC_NET;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LutRole {
    /// An input whose pin the pair fixup chooses.
    LogicalInput,
    WritePort,
    WriteData,
    /// An output, or an input of a LUT that is not fracturable.
    Fixed,
}

/// The connected inputs in table order, the number of outputs and the mode of a LUT cell.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct LutTags {
    pub inputs: Vec<NetId>,
    pub outputs: usize,
    /// Bit `i` is mode attribute `i`. A logic cell has none.
    pub modes: u32,
}

/// Whether a slot takes these LUTs on its halves, of which the narrow one has `narrow_inputs`. A
/// pair also needs at most that many distinct input nets, which upstream's fixup assumes but its
/// count can miss.
pub(crate) fn pair_is_valid(
    wide: Option<&LutTags>,
    narrow: Option<&LutTags>,
    narrow_inputs: usize,
    takes_memory: bool,
) -> bool {
    let fits_slot = |tags: &LutTags| takes_memory || tags.modes == 0;
    let wide_ok = wide.is_none_or(|wide| {
        fits_slot(wide)
            && narrow.is_none_or(|narrow| {
                wide.modes == narrow.modes
                    && wide.inputs.len() <= narrow_inputs
                    && wide.outputs < 2
                    && shares_enough(&wide.inputs, &narrow.inputs, narrow_inputs)
                    && pair_inputs(&wide.inputs, &narrow.inputs).len() <= narrow_inputs
            })
    });
    let narrow_ok = narrow.is_none_or(|narrow| {
        fits_slot(narrow) && narrow.inputs.len() <= narrow_inputs && narrow.outputs < 2
    });
    wide_ok && narrow_ok
}

fn shares_enough(wide: &[NetId], narrow: &[NetId], narrow_inputs: usize) -> bool {
    let Some(need) = (wide.len() + narrow.len()).checked_sub(narrow_inputs + 1) else {
        return true;
    };
    let need = need + 1;
    let mut shared = 0;
    for a in wide {
        for b in narrow {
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

/// The physical inputs of a pair from the first pin upwards: distinct nets, those of `wide` first.
pub(crate) fn pair_inputs(wide: &[NetId], narrow: &[NetId]) -> Vec<NetId> {
    let mut nets: Vec<NetId> = Vec::with_capacity(wide.len().max(narrow.len()));
    for &net in wide.iter().chain(narrow) {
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

/// The interned names of one [`LutType`].
pub(crate) struct LutPorts {
    cell_type: IdString,
    inputs: Box<[IdString]>,
    output: IdString,
    lower_output: Option<IdString>,
    table: IdString,
    write_port: Box<[IdString]>,
    write_data: Box<[IdString]>,
    mode_attributes: Box<[IdString]>,
}

impl LutPorts {
    pub(crate) fn new(id_pool: &IdStringPool, lut: &LutType) -> Self {
        let id = |name: &String| id_pool.intern(name);
        let ids = |names: &[String]| names.iter().map(id).collect::<Box<[_]>>();
        assert!(
            lut.mode_attributes.len() <= u32::BITS as usize,
            "LUT type {} has more than {} mode attributes",
            lut.bel_type,
            u32::BITS
        );
        Self {
            cell_type: id(&lut.bel_type),
            inputs: ids(&lut.inputs),
            output: id(&lut.output),
            lower_output: lut.lower_output.as_ref().map(id),
            table: id(&lut.table),
            write_port: ids(&lut.write_port),
            write_data: ids(&lut.write_data),
            mode_attributes: ids(&lut.mode_attributes),
        }
    }

    pub(crate) fn cell_type(&self) -> IdString {
        self.cell_type
    }

    pub(crate) fn inputs(&self) -> &[IdString] {
        &self.inputs
    }

    pub(crate) fn output(&self) -> IdString {
        self.output
    }

    pub(crate) fn lower_output(&self) -> Option<IdString> {
        self.lower_output
    }

    pub(crate) fn table(&self) -> IdString {
        self.table
    }

    /// Whether two cells can share a slot.
    pub(crate) fn is_fracturable(&self) -> bool {
        self.lower_output.is_some()
    }

    pub(crate) fn role(&self, pin: IdString) -> LutRole {
        if self.write_port.contains(&pin) {
            LutRole::WritePort
        } else if self.write_data.contains(&pin) {
            LutRole::WriteData
        } else if self.is_fracturable() && self.inputs.contains(&pin) {
            LutRole::LogicalInput
        } else {
            LutRole::Fixed
        }
    }

    /// The table of a cell that passes its first input to its output, most significant bit first.
    /// The table of a fracturable LUT covers the connected inputs, and any other covers them all.
    pub(crate) fn buffer_table(&self) -> Property {
        let covered = if self.is_fracturable() {
            1
        } else {
            self.inputs.len()
        };
        Property::bit_vector("10".repeat(1 << (covered - 1)))
    }

    /// Bit `i` is set for a cell with mode attribute `i`.
    pub(crate) fn modes(&self, cell: &CellInfo) -> u32 {
        (0..)
            .zip(&self.mode_attributes)
            .filter(|(_, attribute)| cell.attrs.contains_key(attribute))
            .fold(0, |modes, (bit, _): (u32, _)| modes | 1 << bit)
    }

    /// True once [`fixup_lut_pairs`] has moved the output of a cell to the lower output.
    pub(crate) fn is_fractured(&self, cell: &CellInfo) -> bool {
        let ports = cell.ports();
        self.lower_output
            .is_some_and(|lower| ports.contains_key(&lower) && !ports.contains_key(&self.output))
    }

    /// The port of `cell`, a LUT of this type, that BEL pin `pin` carries.
    pub(crate) fn pin_port(&self, cell: &CellInfo, pin: IdString) -> IdString {
        if Some(pin) == self.lower_output && !self.is_fractured(cell) {
            self.output
        } else {
            pin
        }
    }

    fn connected_inputs(&self, cell: &CellInfo) -> Vec<(usize, NetId)> {
        self.inputs
            .iter()
            .enumerate()
            .filter_map(|(i, &port)| cell.port_net(port).map(|net| (i, net)))
            .collect()
    }

    /// Tags of `cell`. `fractured_pair` drops the VCC that the fixup ties to the last input of
    /// the wide half.
    pub(crate) fn tags(&self, cell: &CellInfo, fractured_pair: bool) -> LutTags {
        let last = self.inputs.len() - 1;
        let inputs = self
            .connected_inputs(cell)
            .into_iter()
            .filter(|&(i, _)| !(fractured_pair && i == last))
            .map(|(_, net)| net)
            .collect();
        LutTags {
            inputs,
            outputs: [Some(self.output), self.lower_output]
                .into_iter()
                .flatten()
                .filter(|&port| cell.port_net(port).is_some())
                .count(),
            modes: self.modes(cell),
        }
    }

    fn rewire(&self, ctx: &mut Context, cell: CellId, physical: &[NetId], width: usize) {
        let name = ctx.cell(cell).name().to_owned();
        let connected = self.connected_inputs(ctx.design.cell(cell));
        assert!(
            connected.iter().enumerate().all(|(i, &(pin, _))| i == pin),
            "LUT {name} leaves an input below its highest one unconnected"
        );
        let logical: Vec<NetId> = connected.iter().map(|&(_, net)| net).collect();
        let init = parse_init(ctx.design.cell(cell).params.get(&self.table), &name);
        let init = reindex_init(&init, &logical, physical, width);
        for &port in &self.inputs {
            disconnect_port(ctx, cell, port);
        }
        for (pin, &net) in physical.iter().enumerate() {
            if logical.contains(&net) {
                self.connect_input(ctx, cell, pin, net);
            }
        }
        ctx.design
            .cell_edit(cell)
            .set_param(self.table, format_init(&init));
    }

    fn connect_input(&self, ctx: &mut Context, cell: CellId, pin: usize, net: NetId) {
        let port = self.inputs[pin];
        if !ctx.design.cell(cell).ports().contains_key(&port) {
            ctx.design.cell_edit(cell).add_port(port, PortType::In);
        }
        connect_port(ctx, cell, port, net);
    }

    /// Give the logic LUT `narrow`, and the LUT `wide` on the other half, the physical form of
    /// upstream's `fixup_placement`. Returns false for a pair already fractured. Panics on a
    /// memory or shift register, or on a pair that fails [`pair_is_valid`].
    pub(crate) fn fixup_pair(
        &self,
        ctx: &mut Context,
        narrow: CellId,
        wide: Option<CellId>,
    ) -> bool {
        let Some(lower_output) = self.lower_output else {
            return false;
        };
        if self.is_fractured(ctx.design.cell(narrow)) {
            return false;
        }
        let narrow_inputs = self.inputs.len() - 1;
        let name = ctx.cell(narrow).name().to_owned();
        let narrow_tags = self.tags(ctx.design.cell(narrow), false);
        let wide_tags = wide.map(|wide| self.tags(ctx.design.cell(wide), false));
        assert!(
            [Some(&narrow_tags), wide_tags.as_ref()]
                .into_iter()
                .flatten()
                .all(|tags| tags.modes == 0),
            "LUT {name} pairs a memory or shift register, which the LUT pair fixup does not model"
        );
        assert!(
            pair_is_valid(wide_tags.as_ref(), Some(&narrow_tags), narrow_inputs, false),
            "LUT {name} shares its slot with a LUT the pair rule rejects"
        );
        let physical = pair_inputs(
            wide_tags.as_ref().map_or(&[][..], |tags| &tags.inputs),
            &narrow_tags.inputs,
        );
        self.rewire(ctx, narrow, &physical, narrow_inputs);
        rename_connected_port(ctx, narrow, self.output, lower_output);
        if let Some(wide) = wide {
            self.rewire(ctx, wide, &physical, self.inputs.len());
            let vcc = ctx
                .design
                .net_by_name(ctx.id(VCC_NET))
                .unwrap_or_else(|| panic!("{VCC_NET} is missing. Pack the design first."));
            self.connect_input(ctx, wide, narrow_inputs, vcc);
        }
        for (pin, &port) in self.inputs[..narrow_inputs].iter().enumerate() {
            for cell in [Some(narrow), wide].into_iter().flatten() {
                let net = ctx.design.cell(cell).port_net(port);
                assert!(
                    net.is_none() || net == physical.get(pin).copied(),
                    "LUT pair of {name} disagrees on {}",
                    ctx.name_of(port)
                );
            }
        }
        true
    }
}

/// Upstream's `fixup_placement` for LUT pairs: the pair's distinct input nets go on the first
/// input upwards, the narrow half drives the lower output and the last input of the wide half is
/// tied to VCC, with the table re-indexed. A second call changes nothing. Returns the number of
/// pairs changed. Panics as [`LutPorts::fixup_pair`] does.
pub fn fixup_lut_pairs(ctx: &mut Context) -> usize {
    let device = ctx.device_handle();
    let mut changed = 0;
    for ports in device.luts() {
        let pairs: Vec<(CellId, Option<CellId>)> = ctx
            .design
            .iter_alive_cells()
            .filter(|(_, cell)| cell.cell_type == ports.cell_type)
            .filter_map(|(id, cell)| {
                let bel = cell.bel?;
                let pair = device.lut_bel(ctx.chipdb(), bel)?.pair.as_ref()?;
                (pair.half == LutHalf::Narrow).then(|| {
                    (
                        id,
                        ctx.conflicting_bel_cell(BelId::new(bel.tile(), pair.partner)),
                    )
                })
            })
            .collect();
        let pairs = pairs.into_iter();
        changed += pairs
            .filter(|&(narrow, wide)| ports.fixup_pair(ctx, narrow, wide))
            .count();
    }
    changed
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use rustc_hash::FxHashMap;

    use super::*;
    use crate::context::DeterministicRng;

    const MEMORY: u32 = 1;
    const SHIFT: u32 = 2;
    const LUT5_INPUTS: usize = 5;

    fn xc7_lut(ctx: &Context) -> LutPorts {
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        LutPorts::new(
            &ctx.id_pool,
            &LutType {
                bel_type: "SLICE_LUTX".to_owned(),
                inputs: names(&["A1", "A2", "A3", "A4", "A5", "A6"]),
                output: "O6".to_owned(),
                lower_output: Some("O5".to_owned()),
                table: "INIT".to_owned(),
                write_port: names(&["CLK", "WA8"]),
                write_data: names(&["DI1", "DI2"]),
                mode_attributes: names(&["X_LUT_AS_DRAM", "X_LUT_AS_SRL"]),
            },
        )
    }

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
    #[case::memory_in_slicel(Some(LutTags { modes: MEMORY, ..logic(&[1]) }), None, false, false)]
    #[case::memory_in_slicem(Some(LutTags { modes: MEMORY, ..logic(&[1]) }), None, true, true)]
    #[case::srl_lut5_in_slicel(None, Some(LutTags { modes: SHIFT, ..logic(&[1]) }), false, false)]
    #[case::memory_with_logic(Some(LutTags { modes: MEMORY, ..logic(&[1, 2]) }), Some(logic(&[1, 2])), true, false)]
    #[case::srl_with_logic(Some(logic(&[1, 2])), Some(LutTags { modes: SHIFT, ..logic(&[1, 2]) }), true, false)]
    #[case::memory_pair(Some(LutTags { modes: MEMORY, ..logic(&[1, 2]) }), Some(LutTags { modes: MEMORY, ..logic(&[1, 2]) }), true, true)]
    fn upstream_pair_rule(
        #[case] lut6: Option<LutTags>,
        #[case] lut5: Option<LutTags>,
        #[case] slicem: bool,
        #[case] valid: bool,
    ) {
        assert_eq!(
            pair_is_valid(lut6.as_ref(), lut5.as_ref(), LUT5_INPUTS, slicem),
            valid
        );
    }

    #[rstest]
    #[case::disjoint(&[1, 2], &[3], &[1, 2, 3])]
    #[case::shared_kept_once(&[1, 2, 3], &[3, 4, 1], &[1, 2, 3, 4])]
    #[case::repeats_collapse(&[1, 1, 2], &[2, 2], &[1, 2])]
    #[case::lut5_alone(&[], &[4, 5], &[4, 5])]
    fn pair_input_order(#[case] six: &[usize], #[case] five: &[usize], #[case] physical: &[usize]) {
        assert_eq!(pair_inputs(&nets(six), &nets(five)), nets(physical));
    }

    fn eval(init: &[bool], inputs: &[NetId], values: &FxHashMap<NetId, bool>) -> bool {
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
        let mut rng = DeterministicRng::new(7);
        for _ in 0..16 {
            let init: Vec<bool> = (0..1 << logical.len())
                .map(|_| rng.rng() & 1 == 1)
                .collect();
            let rewired = reindex_init(&init, &logical, &physical, width);
            assert_eq!(rewired.len(), 1 << width);
            for vector in 0..1usize << physical.len() {
                let unused = NetId::from_raw(u32::MAX);
                let mut values: FxHashMap<NetId, bool> = physical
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
        ports: &LutPorts,
        name: &str,
        inputs: &[NetId],
        rng: &mut DeterministicRng,
    ) -> (CellId, Vec<bool>) {
        let name_id = ctx.id(name);
        let out_name = ctx.id(format!("{name}_out").as_str());
        let cell = ctx.design.add_cell(name_id, ports.cell_type);
        for (&port, &net) in ports.inputs.iter().zip(inputs) {
            ctx.design.cell_edit(cell).add_port(port, PortType::In);
            connect_port(ctx, cell, port, net);
        }
        let out = ctx.design.add_net(out_name);
        ctx.design
            .cell_edit(cell)
            .add_port(ports.output, PortType::Out);
        connect_port(ctx, cell, ports.output, out);
        let init: Vec<bool> = (0..1 << inputs.len()).map(|_| rng.rng() & 1 == 1).collect();
        ctx.design
            .cell_edit(cell)
            .set_param(ports.table, format_init(&init));
        (cell, init)
    }

    fn evaluate(
        ctx: &Context,
        ports: &LutPorts,
        cell: CellId,
        values: &FxHashMap<NetId, bool>,
    ) -> bool {
        let data = ctx.design.cell(cell);
        let init = parse_init(data.params.get(&ports.table), "evaluated");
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
        let ports = xc7_lut(&ctx);
        let mut rng = DeterministicRng::new(11);
        let vcc_name = ctx.id(VCC_NET);
        let vcc = ctx.design.add_net(vcc_name);
        let inputs: Vec<NetId> = (0..LUT5_INPUTS)
            .map(|i| {
                let name = ctx.id(format!("n{i}").as_str());
                ctx.design.add_net(name)
            })
            .collect();
        let pick = |ids: &[usize]| ids.iter().map(|&i| inputs[i]).collect::<Vec<NetId>>();
        let (five_cell, five_init) = add_lut(&mut ctx, &ports, "five", &pick(five), &mut rng);
        let mut luts = vec![(five_cell, pick(five), five_init)];
        let six_cell = six.map(|ids| {
            let (cell, init) = add_lut(&mut ctx, &ports, "six", &pick(ids), &mut rng);
            luts.push((cell, pick(ids), init));
            cell
        });
        let sinks = |ctx: &Context| -> Vec<Vec<CellId>> {
            inputs
                .iter()
                .map(|&net| {
                    let users = ctx.net(net).connected_users();
                    let mut cells: Vec<CellId> = users.map(|user| user.cell).collect();
                    cells.sort();
                    cells
                })
                .collect()
        };
        let before = sinks(&ctx);

        assert!(ports.fixup_pair(&mut ctx, five_cell, six_cell));

        assert_eq!(sinks(&ctx), before);
        assert!(ports.is_fractured(ctx.design.cell(five_cell)));
        for vector in 0..1usize << inputs.len() {
            let mut values: FxHashMap<NetId, bool> = inputs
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
    #[case::input("A6", LutRole::LogicalInput)]
    #[case::write_address("WA8", LutRole::WritePort)]
    #[case::write_clock("CLK", LutRole::WritePort)]
    #[case::write_data("DI2", LutRole::WriteData)]
    #[case::cascade("MC31", LutRole::Fixed)]
    #[case::fractured_output("O5", LutRole::Fixed)]
    fn lut_pin_roles(#[case] name: &str, #[case] role: LutRole) {
        let ctx = crate::context::buckets::example_context();
        assert_eq!(xc7_lut(&ctx).role(ctx.id(name)), role);
    }
}
