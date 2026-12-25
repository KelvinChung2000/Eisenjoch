use std::path::{Path, PathBuf};

use eisenjoch::chipdb::{parse_constids_inc, BelId, ChipDb, Loc};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{fixup_lut_pairs, Context};
use eisenjoch::netlist::{CellId, NetId, PortType, Property};
use eisenjoch::packer;
use eisenjoch::packer::helpers::connect_port;
use rstest::rstest;

const LUT_INPUTS: [&str; 6] = ["A1", "A2", "A3", "A4", "A5", "A6"];
const EIGHTHS: i32 = 8;

fn repo_file(relative: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    assert!(path.exists(), "{} is missing", path.display());
    path
}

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
