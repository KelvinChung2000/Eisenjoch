mod common;

use common::{add_cell, add_net, drive, make_example_context};

use eisenjoch::chipdb::{BelId, PipId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, Property};
use eisenjoch::output::fasm::{fasm_features, FasmError, FasmFeature, FeatureSetting};
use eisenjoch::router::net::bind_net_tree;
use rstest::rstest;

const LOGIC_TILE: (i32, i32) = (3, 3);

fn bel_at(ctx: &Context, name: &str) -> BelId {
    let tile = ctx.chipdb().tile_by_xy(LOGIC_TILE.0, LOGIC_TILE.1);
    ctx.chipdb()
        .bels()
        .find(|&bel| bel.tile() == tile && ctx.chipdb().bel_name(bel) == name)
        .unwrap_or_else(|| panic!("logic tile has BEL {name}"))
}

fn pip_at(ctx: &Context, src: &str, dst: &str) -> PipId {
    let chipdb = ctx.chipdb();
    let tile = chipdb.tile_by_xy(LOGIC_TILE.0, LOGIC_TILE.1);
    chipdb
        .pips()
        .find(|&pip| {
            pip.tile() == tile
                && chipdb.wire_name(chipdb.pip_src_tile_wire(pip)) == src
                && chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)) == dst
        })
        .unwrap_or_else(|| panic!("logic tile has pip {src} -> {dst}"))
}

fn routed_lut(ctx: &mut Context, param: Option<(&str, Property)>) -> CellId {
    let lut = add_cell(ctx, "lut", "LUT6");
    if let Some((key, value)) = param {
        let key = ctx.id(key);
        ctx.design.cell_edit(lut).set_param(key, value);
    }
    assert!(ctx.bind_bel(bel_at(ctx, "L0_LUT"), lut, PlaceStrength::Placer));
    let net = add_net(ctx, "o");
    drive(ctx, net, lut, "O");
    let pip = pip_at(ctx, "L0_O", "L0_D");
    let source = ctx.chipdb().pip_src_wire(pip);
    bind_net_tree(ctx, net, source, [pip]).expect("wires are free");
    lut
}

fn logic_feature(ctx: &Context, feature: &str, setting: FeatureSetting) -> FasmFeature {
    FasmFeature {
        tile: ctx
            .chipdb()
            .tile_name(ctx.chipdb().tile_by_xy(LOGIC_TILE.0, LOGIC_TILE.1)),
        feature: feature.to_owned(),
        setting,
    }
}

#[rstest]
#[case::no_param(None, None)]
#[case::vector(
    Some(("INIT", Property::bit_vector("0110"))),
    Some(("L0_LUT.INIT", FeatureSetting::Bits { lsb_first: vec![false, true, true, false] }))
)]
#[case::set_bit(Some(("FLAG", Property::bit_vector("1"))), Some(("L0_LUT.FLAG", FeatureSetting::Enabled)))]
#[case::clear_bit(Some(("FLAG", Property::bit_vector("0"))), None)]
#[case::enum_value(Some(("MODE", Property::string("FAST"))), Some(("L0_LUT.MODE.FAST", FeatureSetting::Enabled)))]
fn features_name_the_pip_and_bel_from_the_chipdb(
    #[case] param: Option<(&str, Property)>,
    #[case] cell_feature: Option<(&str, FeatureSetting)>,
) {
    let mut ctx = make_example_context();
    routed_lut(&mut ctx, param);
    let mut expected: Vec<FasmFeature> = cell_feature
        .into_iter()
        .map(|(feature, setting)| logic_feature(&ctx, feature, setting))
        .collect();
    expected.push(logic_feature(&ctx, "L0_D.L0_O", FeatureSetting::Enabled));
    expected.sort_by(|a, b| a.feature.cmp(&b.feature));
    assert_eq!(fasm_features(&ctx), Ok(expected));
}

#[rstest]
#[case::integer(
    Property::int(5),
    FasmError::UnsizedParameter { cell: "lut".into(), param: "INIT".into() }
)]
#[case::undefined_bits(
    Property::string("01x0"),
    FasmError::UndefinedBits { cell: "lut".into(), param: "INIT".into(), bits: "01x0".into() }
)]
#[case::undefined_vector_bits(
    Property::bit_vector("01x0"),
    FasmError::UndefinedBits { cell: "lut".into(), param: "INIT".into(), bits: "01x0".into() }
)]
#[case::empty_vector(
    Property::bit_vector(""),
    FasmError::UnsizedParameter { cell: "lut".into(), param: "INIT".into() }
)]
fn parameters_without_exact_bits_are_rejected(#[case] value: Property, #[case] error: FasmError) {
    let mut ctx = make_example_context();
    routed_lut(&mut ctx, Some(("INIT", value)));
    assert_eq!(fasm_features(&ctx), Err(error));
}

#[test]
fn unplaced_cell_is_rejected() {
    let mut ctx = make_example_context();
    add_cell(&mut ctx, "floating", "LUT6");
    assert_eq!(
        fasm_features(&ctx),
        Err(FasmError::UnplacedCell {
            cell: "floating".into()
        })
    );
}

#[rstest]
#[case::pip_is_src_dot_dst("LC_O.N1BEG0")]
#[case::bel_prefix_is_bel_name("C.FF")]
fn fabulous_features_follow_the_bitstream_spec_names(#[case] feature: &str) {
    let (src, dst) = ("LC_O", "N1BEG0");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    let mut ctx =
        Context::new(eisenjoch::chipdb::ChipDb::load(&path).expect("FABulous chipdb loads"));
    let lc = add_cell(&mut ctx, "lc", "FABULOUS_LC");
    let ff = ctx.id("FF");
    ctx.design
        .cell_edit(lc)
        .set_param(ff, Property::bit_vector("1"));
    let chipdb = ctx.chipdb();
    let tile = chipdb.tile_by_xy(1, 1);
    let bel = chipdb
        .bels()
        .find(|&bel| bel.tile() == tile && chipdb.bel_name(bel) == "C")
        .expect("X1Y1 has LC C");
    let pip = chipdb
        .pips()
        .find(|&pip| {
            pip.tile() == tile
                && chipdb.wire_name(chipdb.pip_src_tile_wire(pip)) == src
                && chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)) == dst
        })
        .expect("X1Y1 has the pip");
    assert!(ctx.bind_bel(bel, lc, PlaceStrength::Placer));
    let net = add_net(&mut ctx, "o");
    drive(&mut ctx, net, lc, "O");
    let source = ctx.chipdb().pip_src_wire(pip);
    bind_net_tree(&mut ctx, net, source, [pip]).expect("wires are free");
    let features = fasm_features(&ctx).expect("features");
    assert!(
        features
            .iter()
            .any(|f| f.tile == "X1Y1" && f.feature == feature),
        "{feature} in {features:?}"
    );
}

const CGRA_IO_TILE: (i32, i32) = (1, 0);
const CONTEXT_0_TO_PORT: [(&str, &str); 2] = [
    ("c0.S_to_fabric[0]", "c0.out0[0]_internal"),
    ("c0.out0[0]_internal", "c0.out0[0]"),
];
const CONTEXT_0_TO_1: [(&str, &str); 3] = [
    ("c0.S_to_fabric[0]", "c0.out0[0]_internal"),
    ("c0.out0[0]_internal", "out0_0_to_1_NextCycle[0]"),
    ("out0_0_to_1_NextCycle[0]", "c1.out0[0]"),
];

fn cgra_chain(chain: &[(&str, &str)]) -> Context {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous_cgra.bin");
    let mut ctx = Context::new(eisenjoch::chipdb::ChipDb::load(&path).expect("CGRA chipdb loads"));
    let chipdb = ctx.chipdb();
    let tile = chipdb.tile_by_xy(CGRA_IO_TILE.0, CGRA_IO_TILE.1);
    let pips: Vec<PipId> = chain
        .iter()
        .map(|&(src, dst)| {
            chipdb
                .pips()
                .find(|&pip| {
                    pip.tile() == tile
                        && chipdb.wire_name(chipdb.pip_src_tile_wire(pip)) == src
                        && chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)) == dst
                })
                .unwrap_or_else(|| panic!("X1Y0 has pip {src} -> {dst}"))
        })
        .collect();
    let source = chipdb.pip_src_wire(pips[0]);
    let net = add_net(&mut ctx, "o");
    bind_net_tree(&mut ctx, net, source, pips).expect("wires are free");
    ctx
}

#[rstest]
#[case::within_context(&CONTEXT_0_TO_PORT, "c0.out0__0.c0.S_to_fabric__0")]
#[case::next_cycle_crossing(&CONTEXT_0_TO_1, "c1.out0__0.c0.out0__0_internal")]
fn pseudo_pip_chain_is_one_feature_from_end_dst_to_start_src(
    #[case] chain: &[(&str, &str)],
    #[case] feature: &str,
) {
    let ctx = cgra_chain(chain);
    assert_eq!(
        fasm_features(&ctx),
        Ok(vec![FasmFeature {
            tile: "X1Y0".into(),
            feature: feature.into(),
            setting: FeatureSetting::Enabled,
        }])
    );
}

#[test]
fn pseudo_pip_chain_end_without_start_is_rejected() {
    let ctx = cgra_chain(&CONTEXT_0_TO_1[2..]);
    assert_eq!(
        fasm_features(&ctx),
        Err(FasmError::PseudoPipWithoutStart {
            pip: "X1Y0/out0_0_to_1_NextCycle[0]->c1.out0[0]".into(),
            net: "o".into(),
        })
    );
}

fn feature(tile: &str, name: &str, bits: Option<&[bool]>) -> eisenjoch::output::fasm::FasmFeature {
    eisenjoch::output::fasm::FasmFeature {
        tile: tile.into(),
        feature: name.into(),
        setting: match bits {
            None => eisenjoch::output::fasm::FeatureSetting::Enabled,
            Some(bits) => eisenjoch::output::fasm::FeatureSetting::Bits {
                lsb_first: bits.to_vec(),
            },
        },
    }
}

// The expected text is what fasm_toolkit's FasmBuilder writes for the same features, so
// files from the Rust writer read back with fasm_toolkit.
#[rstest]
#[case::enabled(feature("X1Y1", "LC_O.N1BEG0", None), "X1Y1.LC_O.N1BEG0\n")]
#[case::value(feature("X1Y1", "C.INIT", Some(&[true, false, true, false])), "X1Y1.C.INIT[3:0] = 4'b101\n")]
#[case::one_bit(feature("X2Y1", "C.FF", Some(&[true])), "X2Y1.C.FF[0:0] = 1'b1\n")]
#[case::zero(feature("X2Y1", "C.ZERO", Some(&[false, false, false])), "X2Y1.C.ZERO[2:0] = 3'b0\n")]
#[case::high_bit(feature("X3Y1", "C.HIGH", Some(&[false, false, false, true])), "X3Y1.C.HIGH[3:0] = 4'b1000\n")]
fn fasm_text_matches_fasm_toolkit(
    #[case] feature: eisenjoch::output::fasm::FasmFeature,
    #[case] text: &str,
) {
    assert_eq!(
        eisenjoch::output::fasm::fasm_text(&[feature]).unwrap(),
        text
    );
}

#[test]
fn fasm_text_of_no_features_is_one_newline() {
    assert_eq!(eisenjoch::output::fasm::fasm_text(&[]).unwrap(), "\n");
}

#[test]
fn fasm_text_rejects_a_value_of_no_bits() {
    assert_eq!(
        eisenjoch::output::fasm::fasm_text(&[feature("X1Y1", "C.INIT", Some(&[]))]),
        Err(FasmError::EmptyValue {
            tile: "X1Y1".into(),
            feature: "C.INIT".into()
        })
    );
}
