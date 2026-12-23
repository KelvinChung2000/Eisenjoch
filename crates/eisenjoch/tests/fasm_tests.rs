mod common;

use common::{add_cell, add_net, context_with_fasm_names, drive, fasm_feature};

use eisenjoch::chipdb::fasm_section::{FasmSection, Pip, PipKind, TileType};
use eisenjoch::chipdb::{BelId, ChipDb, PipId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, Property};
use eisenjoch::output::fasm::{fasm_features, FasmError, FasmFeature, FeatureSetting};
use eisenjoch::router::net::bind_net_tree;
use rstest::rstest;

const LOGIC_TILE: (i32, i32) = (3, 3);
const LUT_FEATURES: [(&str, u32); 3] = [
    ("L0_LUT.INIT", 4),
    ("L0_LUT.FLAG", 1),
    ("L0_LUT.MODE.FAST", 1),
];

/// The FASM tile type of the logic tile.
fn logic(section: &mut FasmSection) -> &mut TileType {
    let tile = section.tiles.iter().find(|tile| tile.name == "T3_3");
    let tile_type = tile.expect("the grid has T3_3").tile_type;
    &mut section.tile_types[tile_type as usize]
}

/// The names of the pip from `L0_O` to `L0_D`.
fn routed_pip(section: &mut FasmSection) -> &mut Option<Pip> {
    let logic = logic(section);
    let mut features = logic.features.iter();
    let pip = features.position(|feature| feature.name == "L0_O.L0_D");
    &mut logic.pips[pip.expect("the logic tile has the pip")]
}

fn example(change: impl FnOnce(&mut FasmSection)) -> Context {
    context_with_fasm_names("example.bin", |section| {
        let features = LUT_FEATURES.map(|(name, width)| fasm_feature(name, width));
        logic(section).features.extend(features);
        change(section);
    })
}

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

fn logic_feature(feature: &str, setting: FeatureSetting) -> FasmFeature {
    FasmFeature {
        tile: "T3_3".to_owned(),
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
fn features_name_the_tile_pip_and_bel_from_the_fasm_section(
    #[case] param: Option<(&str, Property)>,
    #[case] cell_feature: Option<(&str, FeatureSetting)>,
) {
    let mut ctx = example(|_| {});
    routed_lut(&mut ctx, param);
    let mut expected: Vec<FasmFeature> = cell_feature
        .into_iter()
        .map(|(feature, setting)| logic_feature(feature, setting))
        .collect();
    expected.push(logic_feature("L0_O.L0_D", FeatureSetting::Enabled));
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
    let mut ctx = example(|_| {});
    routed_lut(&mut ctx, Some(("INIT", value)));
    assert_eq!(fasm_features(&ctx), Err(error));
}

#[rstest]
#[case::pip_without_bits(|pip: &mut Pip| pip.kind = PipKind::Always, &["L0_O.L0_D"])]
#[case::pip_with_needs(|pip: &mut Pip| pip.needs = vec![1], &["L0_I5.L0_D", "L0_O.L0_D"])]
#[case::pip_with_only_needs(|pip: &mut Pip| { pip.feature = None; pip.needs = vec![1] }, &["L0_I5.L0_D"])]
fn a_pip_writes_each_feature_that_switches_it_on(
    #[case] change: fn(&mut Pip),
    #[case] expected: &[&str],
) {
    let mut ctx = example(|section| {
        change(routed_pip(section).as_mut().expect("the pip has names"));
    });
    routed_lut(&mut ctx, None);
    let expected = (expected.iter()).map(|name| logic_feature(name, FeatureSetting::Enabled));
    assert_eq!(fasm_features(&ctx), Ok(expected.collect()));
}

#[rstest]
#[case::inside_a_site(|pip: &mut Option<Pip>| *pip = None, |pip, net| FasmError::PipInsideSite { pip, net })]
#[case::undocumented(
    |pip: &mut Option<Pip>| *pip = Some(Pip { kind: PipKind::Undocumented, elsewhere: false, through: None, feature: None, needs: vec![] }),
    |pip, net| FasmError::UndocumentedPip { pip, net }
)]
#[case::needs_other_tiles(
    |pip: &mut Option<Pip>| pip.as_mut().expect("the pip has names").elsewhere = true,
    |pip, net| FasmError::PipNeedsOtherTiles { pip, net }
)]
fn a_pip_that_the_section_does_not_configure_is_rejected(
    #[case] change: fn(&mut Option<Pip>),
    #[case] error: fn(String, String) -> FasmError,
) {
    let mut ctx = example(|section| change(routed_pip(section)));
    routed_lut(&mut ctx, None);
    let error = error("X3Y3/L0_O->L0_D".into(), "o".into());
    assert_eq!(fasm_features(&ctx), Err(error));
}

#[rstest]
#[case::no_prefix(
    "FLAG",
    |section: &mut FasmSection| logic(section).sites[0].prefix = None,
    FasmError::BelWithoutPrefix { bel: "X3Y3/L0_LUT".into(), cell: "lut".into() }
)]
#[case::no_such_feature(
    "K",
    |_: &mut FasmSection| {},
    FasmError::UnknownFeature { cell: "lut".into(), param: "K".into(), feature: "T3_3.L0_LUT.K".into() }
)]
fn a_parameter_that_names_no_feature_is_rejected(
    #[case] param: &str,
    #[case] change: fn(&mut FasmSection),
    #[case] error: FasmError,
) {
    let mut ctx = example(change);
    routed_lut(&mut ctx, Some((param, Property::bit_vector("1"))));
    assert_eq!(fasm_features(&ctx), Err(error));
}

#[test]
fn a_chipdb_without_fasm_names_is_rejected() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb().name().to_owned();
    assert_eq!(
        fasm_features(&ctx),
        Err(FasmError::NoFasmSection { chipdb })
    );
}

#[test]
fn unplaced_cell_is_rejected() {
    let mut ctx = example(|_| {});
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
    let mut ctx = Context::new(ChipDb::load(&path).expect("FABulous chipdb loads"));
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
    let mut ctx = context_with_fasm_names("fabulous_cgra.bin", |_| {});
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
            tile: "T1_0".into(),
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
