//! Himbächel xilinx `checkPipAvail` on xc7a50t: a site-internal pip of variant `v > 0` is usable
//! only while its site holds a BEL of variant `v`, and a pip of variant 0 in any site variant.
//! Each destination wire here is driven only by pips of one variant. Reads the chipdb and the
//! constids that `XC7A50T_CHIPDB` and `XILINX_CONSTIDS` name.

mod common;

use eisenjoch::chipdb::{BelId, ChipDb, PipArc, PipDataPod, PipId, WireId};
use eisenjoch::common::{DelayT, PlaceStrength};
use eisenjoch::context::{BelPin, Context, SiteRouter};
use eisenjoch::metrics::BoundingBox;
use eisenjoch::netlist::{NetId, Property};
use eisenjoch::router::nroute::cost_to_go::CostToGo;
use eisenjoch::router::nroute::{
    astar_route_nroute, floor_penalty, DelayWeight, NRouteCfg, NRouteState,
};
use eisenjoch::router::search::astar::{
    arc_cost, astar_search, uphill_search_to, AStarOptions, PathCost, PathCostModel, UphillGoal,
    VisitBudget,
};
use rstest::rstest;
use rustc_hash::FxHashSet;

const IOB33_OUSED: [&str; 2] = ["X0Y3/IOB_X0Y0.O", "X0Y3/IOB_X0Y0.OUSED_OUT"];
const RAMB18_REGCLK: [&str; 2] = [
    "X19Y5/RAMB18_X0Y0.REGCLKARDRCLK",
    "X19Y5/RAMB18_X0Y0.REGCLKARDRCLKINV_OUT",
];
const RAMB36_RSTRAM: [&str; 2] = [
    "X19Y5/RAMB36_X0Y0.RSTRAMARSTRAML",
    "X19Y5/RAMB36_X0Y0.RSTRAMARSTRAMLINV_OUT",
];
const ILOGIC_IDELMUX: [&str; 2] = ["X1Y3/ILOGIC_X0Y0.DDLY", "X1Y3/ILOGIC_X0Y0.IDELMUX_OUT"];
const IOB33_OINMUX: [&str; 2] = ["X0Y3/IOB_X0Y0.O", "X0Y3/IOB_X0Y0.OINMUX_OUT"];

struct PipDelay;

impl PathCostModel for PipDelay {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        arc_cost(ctx, arc)
    }

    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }
}

#[derive(Clone, Copy, Debug)]
enum Kernel {
    Downhill,
    Uphill,
    TwoHeap,
}

fn search(ctx: &Context, kernel: Kernel, src: WireId, dst: WireId) -> Option<Vec<PipId>> {
    match kernel {
        Kernel::Downhill => {
            let sources = FxHashSet::from_iter([src]);
            astar_search(ctx, &PipDelay, &sources, dst, &AStarOptions::default()).path
        }
        Kernel::Uphill => {
            let is_source = |_: &Context, wire: WireId| (wire == src).then_some(UphillGoal::Held);
            uphill_search_to(ctx, &PipDelay, dst, is_source, VisitBudget::Unbounded).path
        }
        Kernel::TwoHeap => {
            let state = NRouteState::new(NRouteCfg::default().negotiation);
            let device = BoundingBox {
                x0: 0,
                y0: 0,
                x1: ctx.chipdb().width() - 1,
                y1: ctx.chipdb().height() - 1,
            };
            let mut cost_to_go = CostToGo::new(ctx, dst, device, floor_penalty(&state.cfg));
            let sources = FxHashSet::from_iter([src]);
            let net = NetId::from_raw(0);
            astar_route_nroute(
                ctx,
                &sources,
                net,
                &state,
                &mut cost_to_go,
                DelayWeight::UNIT,
                None,
            )
        }
    }
}

#[rstest]
#[case::iob33_unbound(IOB33_OUSED, None, false)]
#[case::iob33_in_iob33s_variant(IOB33_OUSED, Some(("X0Y3/IOB_X0Y0.IOB33S.OUTBUF", "IOB33S_OUTBUF")), false)]
#[case::iob33_in_iob33_variant(IOB33_OUSED, Some(("X0Y3/IOB_X0Y0.IOB33.OUTBUF", "IOB33_OUTBUF")), true)]
#[case::ramb18_unbound(RAMB18_REGCLK, None, false)]
#[case::ramb18_in_fifo18_variant(RAMB18_REGCLK, Some(("X19Y5/RAMB18_X0Y0.FIFO18E1", "FIFO18E1_FIFO18E1")), false)]
#[case::ramb18_in_ramb18_variant(RAMB18_REGCLK, Some(("X19Y5/RAMB18_X0Y0.RAMB18E1", "RAMB18E1_RAMB18E1")), true)]
#[case::ramb36_in_rambfifo36_variant(RAMB36_RSTRAM, Some(("X19Y5/RAMB36_X0Y0.RAMBFIFO36E1", "RAMBFIFO36E1_RAMBFIFO36E1")), false)]
#[case::ramb36_in_ramb36_variant(RAMB36_RSTRAM, Some(("X19Y5/RAMB36_X0Y0.RAMB36E1", "RAMB36E1_RAMB36E1")), true)]
#[case::ilogic_in_ilogice3_variant(ILOGIC_IDELMUX, Some(("X1Y3/ILOGIC_X0Y0.IDELMUXE3", "ILOGICE3_IDELMUXE3")), false)]
#[case::ilogic_in_ilogice2_variant(ILOGIC_IDELMUX, Some(("X1Y3/ILOGIC_X0Y0.IDELMUX", "ILOGICE2_IDELMUX")), true)]
#[case::variant0_pip_in_iob33_variant(IOB33_OINMUX, Some(("X0Y3/IOB_X0Y0.IOB33.OUTBUF", "IOB33_OUTBUF")), true)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn variant_pip_routes_only_in_its_site_variant(
    #[values(Kernel::Downhill, Kernel::Uphill, Kernel::TwoHeap)] kernel: Kernel,
    #[case] wires: [&str; 2],
    #[case] bound: Option<(&str, &str)>,
    #[case] routable: bool,
) {
    let mut ctx = common::xc7a50t();
    if let Some((bel, cell_type)) = bound {
        let bel = ctx.chipdb().bel_by_name(bel).expect("BEL exists");
        let cell = common::add_cell(&mut ctx, "variant_cell", cell_type);
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
    }
    let wire = |name: &str| ctx.chipdb().wire_by_name(name).expect("wire exists");
    let [src, dst] = wires.map(wire);
    assert_eq!(search(&ctx, kernel, src, dst).is_some(), routable);
}

fn bel_pin(ctx: &Context, bel: BelId, pin: &str) -> Option<WireId> {
    let wire = ctx.bel_pin_wire(BelPin::new(bel, ctx.id(pin)));
    wire.map(|wire| wire.id())
}

/// The address pins of a memory LUT are the same for its reads and its writes, so only the pip
/// that keeps the pin may drive one.
#[rstest]
#[case::unbound(None, 5)]
#[case::logic(Some(&[][..]), 5)]
#[case::memory(Some(&["X_LUT_AS_DRAM"][..]), 1)]
#[case::shift_register(Some(&["X_LUT_AS_SRL"][..]), 1)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_memory_lut_keeps_its_address_pins(
    #[case] attributes: Option<&[&str]>,
    #[case] available: usize,
) {
    let mut ctx = common::xc7a50t();
    let luts = ctx.bels_valid_for_cell_type(ctx.id("SLICE_LUTX"));
    let mut memories = luts
        .iter()
        .filter(|&&bel| bel_pin(&ctx, bel, "WA1").is_some());
    let bel = *memories.next().expect("the device has memory LUTs");
    if let Some(attributes) = attributes {
        let cell = common::add_cell(&mut ctx, "lut", "SLICE_LUTX");
        for &attribute in attributes {
            let attribute = ctx.id(attribute);
            ctx.design
                .cell_edit(cell)
                .set_attr(attribute, Property::int(1));
        }
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
    }
    let address = bel_pin(&ctx, bel, "A1").expect("a LUT has an input A1");
    let mut open = 0;
    ctx.chipdb().pips_uphill_cb(address, |pip| {
        open += usize::from(ctx.check_pip_avail(pip));
    });
    assert_eq!(open, available);
}

/// The write address of a slice is the input of its last LUT, so a memory there reads what it
/// writes.
#[rstest]
#[case::last_lut_with_one_address("D6LUT", "read", true)]
#[case::last_lut_with_two_addresses("D6LUT", "write", false)]
#[case::other_lut_with_two_addresses("C6LUT", "write", true)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_memory_with_two_addresses_leaves_the_last_lut(
    #[case] place: &str,
    #[case] write_address: &str,
    #[case] is_valid: bool,
) {
    let mut ctx = common::xc7a50t();
    let luts = ctx.bels_valid_for_cell_type(ctx.id("SLICE_LUTX"));
    let mut places = luts.iter().filter(|&&bel| {
        let is_memory = bel_pin(&ctx, bel, "WA1").is_some();
        is_memory && ctx.bel(bel).name().ends_with(place)
    });
    let bel = *places.next().expect("the device has memory LUTs");
    let cell = common::add_cell(&mut ctx, "memory", "SLICE_LUTX");
    let memory = ctx.id("X_LUT_AS_DRAM");
    ctx.design
        .cell_edit(cell)
        .set_attr(memory, Property::int(1));
    let read = common::add_net(&mut ctx, "read");
    let write = common::add_net(&mut ctx, "write");
    common::sink(&mut ctx, read, cell, "A1");
    let write = if write_address == "read" { read } else { write };
    common::sink(&mut ctx, write, cell, "WA1");
    assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
    assert_eq!(ctx.is_bel_location_valid(bel), is_valid);
}

const PASS_THROUGH_B: [&str; 2] = ["CLBLM_M_B1", "CLBLM_M_B"];

#[rstest]
#[case::free(PASS_THROUGH_B, None, true)]
#[case::same_slot_lut6(PASS_THROUGH_B, Some("SLICE_X0Y0.B6LUT"), false)]
#[case::same_slot_lut5(PASS_THROUGH_B, Some("SLICE_X0Y0.B5LUT"), false)]
#[case::next_slot(PASS_THROUGH_B, Some("SLICE_X0Y0.C6LUT"), true)]
#[case::other_slice(PASS_THROUGH_B, Some("SLICE_X1Y0.B6LUT"), true)]
#[case::ground_slot(["CLBLM_M_A1", "CLBLM_M_A"], None, false)]
#[ignore = "needs XC7A50T_CHIPDB from chip_database.gen_xilinx and XILINX_CONSTIDS"]
fn a_lut_passes_a_net_through_only_while_its_slot_is_free(
    #[case] wires: [&str; 2],
    #[case] bound: Option<&str>,
    #[case] available: bool,
) {
    let mut ctx = common::xc7a50t();
    let in_tile = |name: &str| format!("X13Y10/{name}");
    if let Some(lut) = bound {
        let bel = ctx.chipdb().bel_by_name(&in_tile(lut)).expect("BEL exists");
        let cell = common::add_cell(&mut ctx, "slot_user", "SLICE_LUTX");
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
    }
    let [src, dst] = wires.map(|name| {
        let wire = ctx.chipdb().wire_by_name(&in_tile(name));
        wire.expect("wire exists")
    });
    let pip = ctx
        .chipdb()
        .pips()
        .find(|&pip| {
            (
                ctx.chipdb().pip_src_wire(pip),
                ctx.chipdb().pip_dst_wire(pip),
            ) == (src, dst)
        })
        .expect("the chipdb has LUT pass-through pips");
    assert_eq!(ctx.check_pip_avail(pip), available);
}

#[rstest]
#[case::output_mux("BOUTMUX", 8)]
#[case::carry_data_mux("ACY0", 2)]
#[case::carry_init_mux("PRECYINIT", 4)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_slice_mux_is_one_routing_bel_in_each_of_the_two_slices(
    #[case] name: &str,
    #[case] inputs: usize,
) {
    let ctx = common::xc7a50t();
    let bels = ctx.chipdb().bels();
    let slice = bels
        .into_iter()
        .find(|&bel| ctx.chipdb().bel_type(bel) == "CARRY4")
        .expect("the device has slices");
    let router = SiteRouter::new(&ctx);
    let model = router.model(&ctx, slice.tile()).expect("a slice has sites");
    let named = model.routing_bels().iter();
    let found: Vec<usize> = named
        .filter(|bel| ctx.name_of(bel.name) == name)
        .map(|bel| bel.inputs.len())
        .collect();
    assert_eq!(found, [inputs; 2]);
}

/// The example chipdb under the uarch name `xilinx`, with the PIP class `flags` on `pip`.
fn example_as_xilinx(pip: PipId, flags: u32) -> Context {
    let mut bytes = std::fs::read(common::example_chipdb_path()).expect("example chipdb");
    let plain = ChipDb::from_bytes(&bytes).expect("example chipdb loads");
    let root = i32::from_le_bytes(bytes[0..4].try_into().expect("four bytes")) as usize;
    let base = std::ptr::from_ref(plain.chip_info()).addr() - root;
    let flags_at = std::ptr::from_ref(plain.pip_info(pip)).addr() - base
        + std::mem::offset_of!(PipDataPod, flags);
    let uarch_at = plain.uarch().as_ptr().addr() - base;
    bytes[flags_at..flags_at + 4].copy_from_slice(&flags.to_le_bytes());
    bytes[uarch_at..uarch_at + 7].copy_from_slice(b"xilinx\0");
    let file = tempfile::NamedTempFile::new().expect("a temporary file");
    std::fs::write(file.path(), &bytes).expect("the temporary file takes the bytes");
    let chipdb = ChipDb::load_with_known_constids(file.path(), &[]).expect("patched chipdb loads");
    let mut ctx = Context::new(chipdb);
    let site_router = SiteRouter::new(&ctx);
    ctx.set_site_router(std::sync::Arc::new(site_router));
    ctx
}

#[rstest]
#[case::tile_routing(0, true)]
#[case::unroutable(7, false)]
fn an_unroutable_pip_is_never_available(#[case] flags: u32, #[case] available: bool) {
    let example = common::make_example_context();
    let pip = example.chipdb().pips().next().expect("example has a pip");
    assert_eq!(
        example_as_xilinx(pip, flags).check_pip_avail(pip),
        available
    );
}
