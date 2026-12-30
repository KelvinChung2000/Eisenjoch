mod common;

use common::repo_file;
use eisenjoch::chipdb::{parse_constids_inc, BelId, ChipDb, Loc};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{fixup_lut_pairs, Context};
use eisenjoch::netlist::{CellId, NetId, PortType, Property};
use eisenjoch::packer;
use eisenjoch::packer::helpers::{connect_port, disconnect_port};
use eisenjoch::placer::lone_luts::{move_lone_luts, LoneLutStats};
use eisenjoch::placer::refine::ExitDelays;
use rstest::rstest;

const LUT_INPUTS: [&str; 6] = ["A1", "A2", "A3", "A4", "A5", "A6"];
const EIGHTHS: i32 = 8;

fn xc7a200t() -> Context {
    let constids = repo_file("third_party/nextpnr/himbaechel/uarch/xilinx/constids.inc");
    let known = parse_constids_inc(&std::fs::read_to_string(constids).expect("read constids"));
    let db =
        ChipDb::load_with_known_constids(&repo_file("chip_database/chipdb-xc7a200t.bin"), &known)
            .expect("load the xc7a200t chipdb");
    Context::new(db)
}

fn add_lut(ctx: &mut Context, name: &str, inputs: &[NetId]) -> CellId {
    let (name_id, lut_type, o6, init) = (
        ctx.id(name),
        ctx.id("SLICE_LUTX"),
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
    let sink_name = ctx.id(format!("{name}_sink").as_str());
    let a1 = ctx.id("A1");
    let sink = ctx.design.add_cell(sink_name, lut_type);
    ctx.design.cell_edit(sink).add_port(a1, PortType::In);
    connect_port(ctx, sink, a1, out);
    let bits: String = (0..1usize << inputs.len())
        .map(|i| if i.count_ones() % 2 == 1 { '1' } else { '0' })
        .collect();
    ctx.design
        .cell_edit(cell)
        .set_param(init, Property::bit_vector(bits));
    cell
}

fn eighth_inputs(eighth: i32) -> (Option<&'static [usize]>, &'static [usize]) {
    match eighth % 4 {
        0 => (Some(&[0, 1, 2]), &[3, 4]),
        1 => (Some(&[0, 1, 2, 3]), &[2, 0, 4]),
        2 => (Some(&[0, 1, 2, 3, 4]), &[4, 3]),
        _ => (None, &[1, 0]),
    }
}

#[rstest]
#[case::slicem_and_slicel("CLBLM_L")]
#[case::slicem_and_slicel_right("CLBLM_R")]
#[case::two_slicels("CLBLL_L")]
#[ignore = "needs chip_database/chipdb-xc7a200t.bin built from the pinned upstream"]
fn every_bound_bel_stays_valid_through_the_fixup(#[case] tile_type: &str) {
    let mut ctx = xc7a200t();
    let inputs: Vec<NetId> = (0..5)
        .map(|i| {
            let name = ctx.id(format!("in{i}").as_str());
            ctx.design.add_net(name)
        })
        .collect();
    let pick = |ids: &[usize]| ids.iter().map(|&i| inputs[i]).collect::<Vec<NetId>>();
    let mut cells: Vec<(i32, CellId)> = Vec::new();
    for eighth in 0..EIGHTHS {
        let (six, five) = eighth_inputs(eighth);
        if let Some(six) = six {
            cells.push((
                eighth << 4,
                add_lut(&mut ctx, &format!("six{eighth}"), &pick(six)),
            ));
        }
        cells.push((
            eighth << 4 | 1,
            add_lut(&mut ctx, &format!("five{eighth}"), &pick(five)),
        ));
    }
    packer::pack_default(&mut ctx).expect("pack");
    let tile = (0..ctx.chipdb().num_tiles())
        .find(|&tile| ctx.chipdb().tile_type_name(tile) == tile_type)
        .unwrap_or_else(|| panic!("the xc7a200t has no {tile_type} tile"));
    let (x, y) = ctx.chipdb().tile_xy(tile);
    let lut = ctx.id("SLICE_LUTX");
    let bound: Vec<BelId> = cells
        .iter()
        .map(|&(z, cell)| {
            let bel = ctx
                .bucket_bel_at(lut, Loc::new(x, y, z))
                .unwrap_or_else(|| panic!("{tile_type} has no LUT BEL at z {z}"));
            assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer), "bind z {z}");
            bel
        })
        .collect();
    let invalid = |ctx: &Context| -> Vec<String> {
        bound
            .iter()
            .filter(|&&bel| !ctx.is_bel_location_valid(bel))
            .map(|&bel| ctx.chipdb().bel_name(bel).to_owned())
            .collect()
    };

    assert_eq!(invalid(&ctx), Vec::<String>::new(), "before the fixup");
    assert_eq!(fixup_lut_pairs(&mut ctx), EIGHTHS as usize);
    assert_eq!(invalid(&ctx), Vec::<String>::new(), "after the fixup");
    assert_eq!(fixup_lut_pairs(&mut ctx), 0);
}

fn add_ff_on(ctx: &mut Context, net: &str) -> CellId {
    let (name, ff_type, d, net) = (ctx.id("ff"), ctx.id("SLICE_FFX"), ctx.id("D"), ctx.id(net));
    let net = ctx.design.net_by_name(net).expect("the net exists");
    let ff = ctx.design.add_cell(name, ff_type);
    ctx.design.cell_edit(ff).add_port(d, PortType::In);
    connect_port(ctx, ff, d, net);
    ff
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Beside {
    Nothing,
    LutOnSix,
    PackedFf,
    UnpackedFf,
    DisconnectedFf,
}

#[rstest]
#[case::empty_six(Beside::Nothing, 0, LoneLutStats { moved: 1, ..LoneLutStats::default() })]
#[case::pair(Beside::LutOnSix, 1, LoneLutStats::default())]
#[case::packed_ff(Beside::PackedFf, 0, LoneLutStats { moved: 1, ..LoneLutStats::default() })]
#[case::unpacked_ff(Beside::UnpackedFf, 1, LoneLutStats { feeds_own_register: 1, ..LoneLutStats::default() })]
#[case::disconnected_ff(Beside::DisconnectedFf, 0, LoneLutStats { moved: 1, ..LoneLutStats::default() })]
#[ignore = "needs chip_database/chipdb-xc7a200t.bin built from the pinned upstream"]
fn a_lut_leaves_the_five_position_only_when_it_is_alone(
    #[case] beside: Beside,
    #[case] final_z: i32,
    #[case] expected: LoneLutStats,
) {
    let mut ctx = xc7a200t();
    let input = ctx.id("in");
    let input = ctx.design.add_net(input);
    let lone = add_lut(&mut ctx, "lone", &[input]);
    let six = (beside == Beside::LutOnSix).then(|| add_lut(&mut ctx, "six", &[input]));
    let packed_ff = (beside == Beside::PackedFf).then(|| add_ff_on(&mut ctx, "lone_out"));
    packer::pack(&mut ctx, None).expect("pack");
    let ff = match beside {
        Beside::UnpackedFf => Some(add_ff_on(&mut ctx, "lone_out")),
        Beside::DisconnectedFf => {
            let ff = add_ff_on(&mut ctx, "lone_out");
            let d = ctx.id("D");
            disconnect_port(&mut ctx, ff, d);
            None
        }
        Beside::Nothing | Beside::LutOnSix | Beside::PackedFf => packed_ff,
    };
    let tile = (0..ctx.chipdb().num_tiles())
        .find(|&tile| ctx.chipdb().tile_type_name(tile) == "CLBLL_L")
        .expect("the xc7a200t has a CLBLL_L tile");
    let (x, y) = ctx.chipdb().tile_xy(tile);
    for (cell, z) in [(six, 0), (Some(lone), 1), (ff, 3)]
        .into_iter()
        .filter_map(|(cell, z)| Some((cell?, z)))
    {
        let bel = ctx.bel_by_location(Loc::new(x, y, z)).expect("slice BEL");
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Weak), "bind z {z}");
    }

    assert_eq!(move_lone_luts(&mut ctx), expected);
    let bel = ctx.design.cell(lone).bel.expect("the LUT stays placed");
    assert_eq!(ctx.chipdb().bel_loc(bel).z, final_z);
    if let Some(ff) = ff {
        let ff_bel = ctx.design.cell(ff).bel.expect("the FF stays placed");
        assert_eq!(ctx.chipdb().bel_loc(ff_bel).z, final_z + 2);
    }
}

#[derive(Clone, Copy)]
enum Sink {
    OtherTile,
    FfOfTheEighth,
}

#[rstest]
#[case::six_lut_pays_one_notional_site_pip("CLBLL_L", 0, Sink::OtherTile, 20)]
#[case::six_lut_to_its_ff("CLBLL_L", 0, Sink::FfOfTheEighth, 0)]
#[case::five_lut_of_a_slicel("CLBLL_L", 1, Sink::OtherTile, 202)]
#[case::five_lut_of_a_slicem("CLBLM_L", 0x31, Sink::OtherTile, 231)]
#[case::five_lut_to_the_ff_of_its_eighth("CLBLL_L", 1, Sink::FfOfTheEighth, 0)]
#[ignore = "needs chip_database/chipdb-xc7a200t.bin built with real site delays"]
fn a_lut_pays_the_output_mux_only_outside_its_site(
    #[case] tile_type: &str,
    #[case] lut_z: i32,
    #[case] sink: Sink,
    #[case] expected_ps: i32,
) {
    let mut ctx = xc7a200t();
    let input = ctx.id("in");
    let input = ctx.design.add_net(input);
    let lut = add_lut(&mut ctx, "lut", &[input]);
    let ff = add_ff_on(&mut ctx, "lut_out");
    let tiles: Vec<i32> = (0..ctx.chipdb().num_tiles())
        .filter(|&tile| ctx.chipdb().tile_type_name(tile) == tile_type)
        .collect();
    let (ff_tile, ff_z) = match sink {
        Sink::OtherTile => (tiles[1], 2),
        Sink::FfOfTheEighth => (tiles[0], lut_z + 2),
    };
    for (cell, tile, z) in [(lut, tiles[0], lut_z), (ff, ff_tile, ff_z)] {
        let (x, y) = ctx.chipdb().tile_xy(tile);
        let bel = ctx.bel_by_location(Loc::new(x, y, z)).expect("slice BEL");
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Weak), "bind z {z}");
    }
    let net = ctx.id("lut_out");
    let net = ctx.design.net_by_name(net).expect("the net exists");
    let user = *ctx
        .design
        .net(net)
        .users()
        .iter()
        .find(|user| user.cell == ff)
        .expect("the FF reads the LUT");
    let exits = ExitDelays::build(&ctx).expect("real site delays");
    assert_eq!(exits.arc_delay(&ctx, net, user), expected_ps);
}
