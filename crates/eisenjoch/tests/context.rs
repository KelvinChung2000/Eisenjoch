//! Context tests on the minimal 2x2 testutil chipdb; the typed bind, swap and unbind
//! tests use the example arch chipdb in `tests/fixtures`.

mod common;

use eisenjoch::chipdb::testutil::Neighbours;
use eisenjoch::chipdb::{BelId, Loc, PipId, WireId, NOTIONAL_PIP_DELAY};
use eisenjoch::common::{DelayQuad, DelayT, IdString, PlaceStrength};
use eisenjoch::context::{BelBindError, BelLocation, BelPin, BoolSettingError, Context};
use eisenjoch::netlist::{CellId, NetId, Property};
use rstest::rstest;
use std::collections::HashSet;
use std::sync::Arc;

#[test]
fn a_context_has_the_grid_and_the_bels_of_its_chipdb() {
    let ctx = common::make_context();
    assert_eq!((ctx.chipdb().width(), ctx.chipdb().height()), (2, 2));
    assert_eq!(ctx.bels().count(), 4);
}

#[test]
fn equal_strings_intern_to_one_named_id() {
    let ctx = common::make_context();
    let id = ctx.id("hello");
    assert!(!id.is_empty());
    assert_eq!(ctx.name_of(id), "hello");
    assert_eq!(ctx.id("hello"), id);
    assert_eq!(ctx.name_of(IdString(9999)), "<unknown>");
}

#[rstest]
#[case::first(BelId::new(0, 0), (0, 0, 0))]
#[case::last(BelId::new(3, 0), (1, 1, 0))]
fn a_bel_view_reads_the_chipdb_and_starts_free(
    #[case] bel: BelId,
    #[case] (x, y, z): (i32, i32, i32),
) {
    let ctx = common::make_context();
    let view = ctx.bel(bel);
    assert_eq!((view.name(), view.bel_type()), ("LUT0", "LUT6"));
    assert_eq!(view.loc(), Loc::new(x, y, z));
    assert!(view.is_available());
    assert!(view.bound_cell().is_none());
}

#[test]
fn a_bel_takes_one_cell_until_it_is_unbound() {
    let mut ctx = common::make_context();
    let bel = BelId::new(2, 0);
    let first = common::add_cell(&mut ctx, "first", "LUT6");
    let second = common::add_cell(&mut ctx, "second", "LUT6");
    let binding = |ctx: &Context, cell: CellId| {
        let cell = ctx.cell(cell);
        (cell.bel_id(), cell.bel_strength())
    };

    ctx.unbind_bel(bel);
    assert!(ctx.bel(bel).is_available());

    assert!(ctx.bind_bel(bel, first, PlaceStrength::Placer));
    assert!(!ctx.bel(bel).is_available());
    assert_eq!(binding(&ctx, first), (Some(bel), PlaceStrength::Placer));

    assert!(!ctx.bind_bel(bel, second, PlaceStrength::Placer));
    assert_eq!(ctx.conflicting_bel_cell(bel), Some(first));

    ctx.unbind_bel(bel);
    assert!(ctx.bel(bel).is_available());
    assert!(ctx.bel(bel).bound_cell().is_none());
    assert_eq!(binding(&ctx, first), (None, PlaceStrength::None));

    assert!(ctx.bind_bel(bel, second, PlaceStrength::Strong));
    assert_eq!(ctx.conflicting_bel_cell(bel), Some(second));
}

#[test]
fn a_bel_pin_names_its_wire() {
    let ctx = common::make_context();
    let pin = BelPin::new(BelId::new(0, 0), ctx.id("I0"));
    let wire = ctx.bel_pin_wire(pin).expect("I0 has a wire");
    assert_eq!(wire.id(), WireId::new(0, 0));
}

#[test]
fn a_wire_holds_the_last_net_bound_until_it_is_unbound() {
    let mut ctx = common::make_context();
    let wire = WireId::new(1, 0);
    let nets = ["net_1", "net_2"].map(|name| common::add_net(&mut ctx, name));
    let bound = |ctx: &Context| -> Option<NetId> { ctx.wire(wire).bound_net().map(|net| net.id()) };

    assert!(ctx.wire(wire).is_available());
    assert_eq!(bound(&ctx), None);
    for (net, strength) in nets
        .into_iter()
        .zip([PlaceStrength::Placer, PlaceStrength::Strong])
    {
        ctx.bind_wire(wire, net, strength);
        assert!(!ctx.wire(wire).is_available());
        assert_eq!(bound(&ctx), Some(net));
    }
    ctx.unbind_wire(wire);
    assert!(ctx.wire(wire).is_available());
    assert_eq!(bound(&ctx), None);
}

#[test]
fn a_pip_joins_two_wires_and_is_taken_while_bound() {
    let mut ctx = common::make_context();
    let pip = PipId::new(0, 0);
    let net = common::add_net(&mut ctx, "net");
    assert_eq!(ctx.pip(pip).src_wire().id(), WireId::new(0, 0));
    assert_eq!(ctx.pip(pip).dst_wire().id(), WireId::new(0, 1));

    assert!(ctx.pip(pip).is_available());
    ctx.bind_pip(pip, net, PlaceStrength::Placer);
    assert!(!ctx.pip(pip).is_available());
    ctx.unbind_pip(pip);
    assert!(ctx.pip(pip).is_available());
}

#[rstest]
#[case::same_tile(WireId::new(0, 1), 0)]
#[case::adjacent(WireId::new(1, 0), 10)]
#[case::diagonal(WireId::new(3, 0), 20)]
fn estimate_delay_is_ten_per_manhattan_tile_either_way(
    #[case] other: WireId,
    #[case] expected: DelayT,
) {
    let ctx = common::make_context();
    let origin = WireId::new(0, 0);
    assert_eq!(ctx.estimate_delay(origin, other), expected);
    assert_eq!(ctx.estimate_delay(other, origin), expected);
}

/// The synthetic chipdb times every pip at 100 to 150 ps and every node at 50 to 75 ps.
#[test]
fn the_speed_grade_times_pips_and_wires() {
    let ctx = common::make_context();
    assert_ne!(ctx.pip(PipId::new(0, 0)).delay(), DelayQuad::default());
    assert_ne!(ctx.wire(WireId::new(0, 0)).delay(), DelayQuad::default());
}

#[rstest]
#[case::synthetic(common::make_context())]
#[case::example(common::make_example_context())]
fn a_pip_without_a_speed_grade_has_the_notional_delay(#[case] mut ctx: Context) {
    ctx.set_speed_grade(ctx.chipdb().num_speed_grades());
    assert!(ctx.speed_grade().is_none());
    let pip = ctx.chipdb().pips().next().expect("the chipdb has a pip");
    assert_eq!(ctx.pip(pip).delay(), DelayQuad::uniform(NOTIONAL_PIP_DELAY));
    assert_eq!(ctx.pip_max_delay(pip), NOTIONAL_PIP_DELAY);
}

#[rstest]
fn an_arc_has_the_delay_of_its_pip(
    #[values(common::make_context(), common::make_example_context())] mut ctx: Context,
    #[values(true, false)] with_speed_grade: bool,
) {
    assert!(!ctx.class_max_delays().is_empty());
    if !with_speed_grade {
        ctx.set_speed_grade(ctx.chipdb().num_speed_grades());
    }
    assert_eq!(ctx.speed_grade().is_some(), with_speed_grade);
    let graph = ctx.chipdb().routing_graph();
    let arcs = ctx.chipdb().pips().map(|pip| {
        graph
            .downhill_of(ctx.chipdb().pip_src_wire(pip))
            .find(|arc| arc.pip == pip)
            .expect("the graph holds every pip")
    });
    for arc in arcs {
        assert_eq!(ctx.arc_max_delay(&arc), ctx.pip_max_delay(arc.pip));
    }
}

#[rstest]
#[case::matching("LUT6", true)]
#[case::mismatched("FF", false)]
fn a_bel_is_valid_for_its_own_type(#[case] cell_type: &str, #[case] valid: bool) {
    let ctx = common::make_context();
    let bel = ctx.bel(BelId::new(0, 0));
    assert_eq!(bel.is_valid_for_cell_type(ctx.id(cell_type)), valid);
}

#[test]
fn bel_buckets_hold_each_bel_once_however_often_they_are_populated() {
    let mut ctx = common::make_context();
    let lut = ctx.id("LUT6");
    assert!(ctx.bel_buckets().is_empty());
    for _ in 0..2 {
        ctx.populate_bel_buckets();
        assert_eq!(ctx.bel_buckets(), [lut]);
        let bels: Vec<BelId> = ctx.bels_for_bucket(lut).map(|bel| bel.id()).collect();
        assert_eq!(bels.len(), 4);
        assert_eq!(bels.iter().collect::<HashSet<_>>().len(), 4);
        assert_eq!(ctx.bels_for_bucket(ctx.id("NONEXISTENT")).count(), 0);
    }
}

#[rstest]
#[case::unset(None, Ok(true))]
#[case::int_zero(Some(Property::int(0)), Ok(false))]
#[case::int_nonzero(Some(Property::int(2)), Ok(true))]
#[case::digit_zero(Some(Property::string("0")), Ok(false))]
#[case::digit_one(Some(Property::string("1")), Ok(true))]
#[case::word_true(Some(Property::string("True")), Ok(true))]
#[case::word_yes(Some(Property::string("yes")), Ok(true))]
#[case::word_false(Some(Property::string("FALSE")), Ok(false))]
#[case::word_no(Some(Property::string("no")), Ok(false))]
#[case::bits_zero(Some(Property::bit_vector("00")), Ok(false))]
#[case::bits_wider_than_i64(Some(Property::bit_vector("1".repeat(65))), Ok(true))]
#[case::misspelt(Some(Property::string("ture")), Err(Property::string("ture")))]
#[case::empty(Some(Property::string("")), Err(Property::string("")))]
#[case::undefined_bit(Some(Property::bit_vector("x")), Err(Property::bit_vector("x")))]
fn boolean_setting_is_read_or_rejected(
    #[case] value: Option<Property>,
    #[case] expected: Result<bool, Property>,
) {
    let mut ctx = common::make_context();
    let key = ctx.id("flag");
    if let Some(value) = value {
        ctx.settings_mut().insert(key, value);
    }
    let expected = expected.map_err(|value| BoolSettingError {
        name: "flag".into(),
        value,
    });
    assert_eq!(ctx.setting_bool_or("flag", true), expected);
}

fn example_bels(ctx: &Context, bel_type: &str) -> Vec<BelId> {
    ctx.chipdb()
        .bels()
        .filter(|&bel| ctx.chipdb().bel_type(bel) == bel_type)
        .collect()
}

fn location(ctx: &Context, bel: BelId) -> BelLocation {
    BelLocation {
        tile: ctx.chipdb().tile_name(bel.tile()).into(),
        bel: ctx.chipdb().bel_name(bel).into(),
    }
}

type Placement = (
    Vec<Option<CellId>>,
    Vec<(CellId, Option<BelId>, PlaceStrength)>,
);

fn placement(ctx: &Context) -> Placement {
    let bels = ctx
        .chipdb()
        .bels()
        .map(|bel| ctx.conflicting_bel_cell(bel))
        .collect();
    let cells = ctx
        .design
        .iter_alive_cells()
        .map(|(cell, info)| (cell, info.bel, info.bel_strength))
        .collect();
    (bels, cells)
}

enum Edit {
    Bind { cell: CellId, bel: BelId },
    Swap { first: CellId, second: CellId },
    Unbind { cell: CellId },
}

impl Edit {
    fn apply(&self, ctx: &mut Context) -> Result<(), BelBindError> {
        match *self {
            Self::Bind { cell, bel } => ctx.try_bind_bel(cell, bel, PlaceStrength::User),
            Self::Swap { first, second } => ctx.try_swap_cells(first, second),
            Self::Unbind { cell } => ctx.try_unbind_cell(cell),
        }
    }
}

struct Refusal {
    ctx: Context,
    edit: Edit,
    expected: BelBindError,
}

fn bind_to_missing_bel() -> Refusal {
    let mut ctx = common::make_example_context();
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    let bel = BelId::new(ctx.chipdb().num_tiles(), 0);
    Refusal {
        ctx,
        edit: Edit::Bind { cell, bel },
        expected: BelBindError::BelNotFound {
            cell: "lut".into(),
            bel,
        },
    }
}

fn bind_to_other_type() -> Refusal {
    let mut ctx = common::make_example_context();
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    let bel = example_bels(&ctx, "DFF")[0];
    let expected = BelBindError::TypeMismatch {
        cell: "lut".into(),
        bel: location(&ctx, bel),
        cell_type: "LUT6".into(),
        bel_type: "DFF".into(),
    };
    Refusal {
        ctx,
        edit: Edit::Bind { cell, bel },
        expected,
    }
}

fn bind_bound_cell() -> Refusal {
    let mut ctx = common::make_example_context();
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    let luts = example_bels(&ctx, "LUT6");
    ctx.try_bind_bel(cell, luts[0], PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    let expected = BelBindError::CellAlreadyBound {
        cell: "lut".into(),
        bel: location(&ctx, luts[1]),
        bound_to: location(&ctx, luts[0]),
    };
    Refusal {
        ctx,
        edit: Edit::Bind { cell, bel: luts[1] },
        expected,
    }
}

fn bind_to_occupied_bel() -> Refusal {
    let mut ctx = common::make_example_context();
    let occupant = common::add_cell(&mut ctx, "occupant", "LUT6");
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    let bel = example_bels(&ctx, "LUT6")[0];
    ctx.try_bind_bel(occupant, bel, PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    let expected = BelBindError::BelOccupied {
        cell: "lut".into(),
        bel: location(&ctx, bel),
        occupant: "occupant".into(),
    };
    Refusal {
        ctx,
        edit: Edit::Bind { cell, bel },
        expected,
    }
}

fn bind_to_invalid_location() -> Refusal {
    let mut ctx = common::make_example_context();
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    let bel = example_bels(&ctx, "LUT6")[0];
    ctx.set_validity_check(Arc::new(|_, _| false));
    let expected = BelBindError::InvalidLocation {
        cell: "lut".into(),
        bel: location(&ctx, bel),
    };
    Refusal {
        ctx,
        edit: Edit::Bind { cell, bel },
        expected,
    }
}

fn placed_luts() -> (Context, CellId, CellId, BelId, BelId) {
    let mut ctx = common::make_example_context();
    let first = common::add_cell(&mut ctx, "lut_a", "LUT6");
    let second = common::add_cell(&mut ctx, "lut_b", "LUT6");
    let luts = example_bels(&ctx, "LUT6");
    ctx.try_bind_bel(first, luts[0], PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    ctx.try_bind_bel(second, luts[1], PlaceStrength::User)
        .expect("the BEL takes the cell");
    (ctx, first, second, luts[0], luts[1])
}

fn swap_with_unplaced_cell() -> Refusal {
    let (mut ctx, first, _, _, _) = placed_luts();
    let unplaced = common::add_cell(&mut ctx, "unplaced", "LUT6");
    Refusal {
        ctx,
        edit: Edit::Swap {
            first,
            second: unplaced,
        },
        expected: BelBindError::CellNotPlaced {
            cell: "unplaced".into(),
        },
    }
}

fn swap_across_types() -> Refusal {
    let (mut ctx, first, _, _, _) = placed_luts();
    let dff = common::add_cell(&mut ctx, "dff", "DFF");
    let dff_bel = example_bels(&ctx, "DFF")[0];
    ctx.try_bind_bel(dff, dff_bel, PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    let expected = BelBindError::TypeMismatch {
        cell: "lut_a".into(),
        bel: location(&ctx, dff_bel),
        cell_type: "LUT6".into(),
        bel_type: "DFF".into(),
    };
    Refusal {
        ctx,
        edit: Edit::Swap { first, second: dff },
        expected,
    }
}

fn swap_into_invalid_location() -> Refusal {
    let (mut ctx, first, second, first_bel, _) = placed_luts();
    ctx.set_validity_check(Arc::new(move |_, bel| bel != first_bel));
    let expected = BelBindError::InvalidLocation {
        cell: "lut_b".into(),
        bel: location(&ctx, first_bel),
    };
    Refusal {
        ctx,
        edit: Edit::Swap { first, second },
        expected,
    }
}

struct ClusterFixture {
    ctx: Context,
    root: CellId,
    ff: CellId,
    lut_b: CellId,
    root_bel: BelId,
}

impl ClusterFixture {
    fn bel_at(&self, dx: i32, z: i32) -> BelId {
        let loc = self.ctx.chipdb().bel_loc(self.root_bel);
        self.ctx
            .bel_by_location(Loc::new(loc.x + dx, loc.y, z))
            .expect("the fixture tile row has this BEL")
    }

    fn expected_members(&self) -> [(CellId, BelLocation); 3] {
        let root_tile = self.ctx.chipdb().tile_name(self.root_bel.tile());
        let east_tile = self.ctx.chipdb().tile_name(self.bel_at(1, 0).tile());
        [
            (self.root, location(&self.ctx, self.root_bel)),
            (
                self.ff,
                BelLocation {
                    tile: root_tile.into(),
                    bel: "L0_FF".into(),
                },
            ),
            (
                self.lut_b,
                BelLocation {
                    tile: east_tile.into(),
                    bel: "L0_LUT".into(),
                },
            ),
        ]
    }
}

fn cluster() -> ClusterFixture {
    let mut ctx = common::make_example_context();
    let (root, ff) = common::add_lut_into_ff(&mut ctx, "lut", "ff");
    assert_eq!(common::cluster_lut_ff_pairs(&mut ctx), 1);
    let lut_b = common::add_cell(&mut ctx, "lut_b", "LUT6");
    ctx.design
        .cell_edit(lut_b)
        .set_cluster(Some(root))
        .set_constraints(1, 0, 0, false);
    let members = ctx
        .design
        .clusters
        .get_mut(&root)
        .expect("lut roots a cluster");
    members.members.push(lut_b);
    members.constr_children.push(lut_b);
    let root_bel = example_bels(&ctx, "LUT6")
        .into_iter()
        .find(|&bel| {
            let loc = ctx.chipdb().bel_loc(bel);
            ctx.chipdb().bel_name(bel) == "L0_LUT"
                && ctx
                    .bel_by_location(Loc::new(loc.x + 1, loc.y, 0))
                    .is_some_and(|east| ctx.chipdb().bel_name(east) == "L0_LUT")
        })
        .expect("a logic tile has a logic tile to its east");
    ClusterFixture {
        ctx,
        root,
        ff,
        lut_b,
        root_bel,
    }
}

fn placed_cluster() -> ClusterFixture {
    let mut fixture = cluster();
    fixture
        .ctx
        .try_bind_bel(fixture.root, fixture.root_bel, PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    fixture
}

fn bind_cluster_child() -> Refusal {
    let fixture = cluster();
    let bel = fixture.bel_at(0, 1);
    Refusal {
        edit: Edit::Bind {
            cell: fixture.ff,
            bel,
        },
        expected: BelBindError::ClusterChild {
            cell: "ff".into(),
            root: "lut".into(),
        },
        ctx: fixture.ctx,
    }
}

fn bind_cluster_with_member_off_chip() -> Refusal {
    let mut fixture = cluster();
    fixture
        .ctx
        .design
        .cell_edit(fixture.lut_b)
        .set_constraints(0, 0, 16, false);
    let root_loc = fixture.ctx.chipdb().bel_loc(fixture.root_bel);
    Refusal {
        edit: Edit::Bind {
            cell: fixture.root,
            bel: fixture.root_bel,
        },
        expected: BelBindError::NoBelAtClusterOffset {
            cell: "lut_b".into(),
            root: "lut".into(),
            location: Loc::new(root_loc.x, root_loc.y, 16),
        },
        ctx: fixture.ctx,
    }
}

fn bind_cluster_with_member_on_other_type() -> Refusal {
    let mut fixture = cluster();
    fixture
        .ctx
        .design
        .cell_edit(fixture.ff)
        .set_constraints(0, 0, 2, false);
    let expected = BelBindError::TypeMismatch {
        cell: "ff".into(),
        bel: location(&fixture.ctx, fixture.bel_at(0, 2)),
        cell_type: "DFF".into(),
        bel_type: "LUT6".into(),
    };
    Refusal {
        edit: Edit::Bind {
            cell: fixture.root,
            bel: fixture.root_bel,
        },
        expected,
        ctx: fixture.ctx,
    }
}

fn bind_cluster_with_bound_member() -> Refusal {
    let mut fixture = cluster();
    let elsewhere = fixture.bel_at(0, 4);
    assert!(fixture
        .ctx
        .bind_bel(elsewhere, fixture.lut_b, PlaceStrength::Placer));
    let expected = BelBindError::CellAlreadyBound {
        cell: "lut_b".into(),
        bel: location(&fixture.ctx, fixture.bel_at(1, 0)),
        bound_to: location(&fixture.ctx, elsewhere),
    };
    Refusal {
        edit: Edit::Bind {
            cell: fixture.root,
            bel: fixture.root_bel,
        },
        expected,
        ctx: fixture.ctx,
    }
}

fn bind_cluster_onto_occupied_member_bel() -> Refusal {
    let mut fixture = cluster();
    let occupant = common::add_cell(&mut fixture.ctx, "occupant", "DFF");
    let ff_bel = fixture.bel_at(0, 1);
    fixture
        .ctx
        .try_bind_bel(occupant, ff_bel, PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    let expected = BelBindError::BelOccupied {
        cell: "ff".into(),
        bel: location(&fixture.ctx, ff_bel),
        occupant: "occupant".into(),
    };
    Refusal {
        edit: Edit::Bind {
            cell: fixture.root,
            bel: fixture.root_bel,
        },
        expected,
        ctx: fixture.ctx,
    }
}

fn bind_cluster_into_invalid_tile() -> Refusal {
    let mut fixture = cluster();
    let east = fixture.bel_at(1, 0);
    fixture
        .ctx
        .set_validity_check(Arc::new(move |_, bel| bel != east));
    let expected = BelBindError::InvalidLocation {
        cell: "lut_b".into(),
        bel: location(&fixture.ctx, east),
    };
    Refusal {
        edit: Edit::Bind {
            cell: fixture.root,
            bel: fixture.root_bel,
        },
        expected,
        ctx: fixture.ctx,
    }
}

fn bind_cluster_root_off_its_absolute_z() -> Refusal {
    let mut fixture = cluster();
    fixture
        .ctx
        .design
        .cell_edit(fixture.root)
        .set_constraints(0, 0, 0, true);
    let bel = fixture.bel_at(0, 2);
    let expected = BelBindError::ClusterRootZ {
        cell: "lut".into(),
        bel: location(&fixture.ctx, bel),
        required: location(&fixture.ctx, fixture.root_bel),
    };
    Refusal {
        edit: Edit::Bind {
            cell: fixture.root,
            bel,
        },
        expected,
        ctx: fixture.ctx,
    }
}

fn placed_cluster_and_lone_lut() -> (ClusterFixture, CellId) {
    let mut fixture = placed_cluster();
    let lone = common::add_cell(&mut fixture.ctx, "lone", "LUT6");
    let bel = fixture.bel_at(0, 4);
    fixture
        .ctx
        .try_bind_bel(lone, bel, PlaceStrength::Placer)
        .expect("the BEL takes the cell");
    (fixture, lone)
}

fn swap_cluster_root() -> Refusal {
    let (fixture, lone) = placed_cluster_and_lone_lut();
    Refusal {
        edit: Edit::Swap {
            first: fixture.root,
            second: lone,
        },
        expected: BelBindError::ClusterSwap {
            cell: "lut".into(),
            root: "lut".into(),
        },
        ctx: fixture.ctx,
    }
}

fn swap_cluster_child() -> Refusal {
    let (fixture, lone) = placed_cluster_and_lone_lut();
    Refusal {
        edit: Edit::Swap {
            first: lone,
            second: fixture.ff,
        },
        expected: BelBindError::ClusterSwap {
            cell: "ff".into(),
            root: "lut".into(),
        },
        ctx: fixture.ctx,
    }
}

fn unbind_cluster_child() -> Refusal {
    let fixture = placed_cluster();
    Refusal {
        edit: Edit::Unbind { cell: fixture.ff },
        expected: BelBindError::ClusterChild {
            cell: "ff".into(),
            root: "lut".into(),
        },
        ctx: fixture.ctx,
    }
}

fn unbind_unplaced_cell() -> Refusal {
    let mut ctx = common::make_example_context();
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    Refusal {
        ctx,
        edit: Edit::Unbind { cell },
        expected: BelBindError::CellNotPlaced { cell: "lut".into() },
    }
}

#[test]
fn try_bind_bel_places_cluster_through_root() {
    let fixture = placed_cluster();
    for (cell, expected) in fixture.expected_members() {
        let info = fixture.ctx.design.cell(cell);
        let bel = info.bel.expect("every cluster member is placed");
        assert_eq!(location(&fixture.ctx, bel), expected);
        assert_eq!(info.bel_strength, PlaceStrength::Placer);
        assert_eq!(fixture.ctx.conflicting_bel_cell(bel), Some(cell));
    }
}

type PlacedMembers = (Context, CellId, Vec<(CellId, BelId)>);

fn unbind_lone_cell() -> PlacedMembers {
    let (ctx, first, _, first_bel, _) = placed_luts();
    (ctx, first, vec![(first, first_bel)])
}

fn unbind_cluster_root() -> PlacedMembers {
    let fixture = placed_cluster();
    let members = [fixture.root, fixture.ff, fixture.lut_b]
        .into_iter()
        .map(|cell| (cell, fixture.ctx.design.cell(cell).bel.expect("placed")))
        .collect();
    (fixture.ctx, fixture.root, members)
}

#[rstest]
#[case::lone_cell(unbind_lone_cell)]
#[case::cluster_root(unbind_cluster_root)]
fn try_unbind_cell_frees_every_member(#[case] setup: fn() -> PlacedMembers) {
    let (mut ctx, cell, members) = setup();
    ctx.try_unbind_cell(cell).unwrap();
    for (member, bel) in members {
        let info = ctx.design.cell(member);
        assert_eq!((info.bel, info.bel_strength), (None, PlaceStrength::None));
        assert_eq!(ctx.conflicting_bel_cell(bel), None);
    }
}

#[test]
fn try_bind_bel_binds_cell_with_strength() {
    let mut ctx = common::make_example_context();
    let cell = common::add_cell(&mut ctx, "lut", "LUT6");
    let bel = example_bels(&ctx, "LUT6")[0];
    ctx.try_bind_bel(cell, bel, PlaceStrength::User).unwrap();
    assert_eq!(ctx.conflicting_bel_cell(bel), Some(cell));
    assert_eq!(ctx.design.cell(cell).bel, Some(bel));
    assert_eq!(ctx.design.cell(cell).bel_strength, PlaceStrength::User);
}

#[test]
fn try_swap_cells_exchanges_bels_and_keeps_strengths() {
    let (mut ctx, first, second, first_bel, second_bel) = placed_luts();
    ctx.try_swap_cells(first, second).unwrap();
    assert_eq!(ctx.conflicting_bel_cell(first_bel), Some(second));
    assert_eq!(ctx.conflicting_bel_cell(second_bel), Some(first));
    assert_eq!(ctx.design.cell(first).bel, Some(second_bel));
    assert_eq!(ctx.design.cell(second).bel, Some(first_bel));
    assert_eq!(ctx.design.cell(first).bel_strength, PlaceStrength::Placer);
    assert_eq!(ctx.design.cell(second).bel_strength, PlaceStrength::User);
}

#[rstest]
#[case::bind_to_missing_bel(bind_to_missing_bel)]
#[case::bind_to_other_type(bind_to_other_type)]
#[case::bind_bound_cell(bind_bound_cell)]
#[case::bind_to_occupied_bel(bind_to_occupied_bel)]
#[case::bind_to_invalid_location(bind_to_invalid_location)]
#[case::swap_with_unplaced_cell(swap_with_unplaced_cell)]
#[case::swap_across_types(swap_across_types)]
#[case::swap_into_invalid_location(swap_into_invalid_location)]
#[case::bind_cluster_child(bind_cluster_child)]
#[case::bind_cluster_with_member_off_chip(bind_cluster_with_member_off_chip)]
#[case::bind_cluster_with_member_on_other_type(bind_cluster_with_member_on_other_type)]
#[case::bind_cluster_with_bound_member(bind_cluster_with_bound_member)]
#[case::bind_cluster_onto_occupied_member_bel(bind_cluster_onto_occupied_member_bel)]
#[case::bind_cluster_into_invalid_tile(bind_cluster_into_invalid_tile)]
#[case::bind_cluster_root_off_its_absolute_z(bind_cluster_root_off_its_absolute_z)]
#[case::swap_cluster_root(swap_cluster_root)]
#[case::swap_cluster_child(swap_cluster_child)]
#[case::unbind_cluster_child(unbind_cluster_child)]
#[case::unbind_unplaced_cell(unbind_unplaced_cell)]
fn a_refused_edit_returns_its_error_and_leaves_the_placement(#[case] setup: fn() -> Refusal) {
    let Refusal {
        mut ctx,
        edit,
        expected,
    } = setup();
    let before = placement(&ctx);
    assert_eq!(edit.apply(&mut ctx), Err(expected));
    assert_eq!(placement(&ctx), before);
}

#[rstest]
#[case::no_package(None, &[("TILE_1_0X1Y0", "LUT0")], vec![BelId::new(0, 0), BelId::new(1, 0), BelId::new(2, 0), BelId::new(3, 0)])]
#[case::one_bonded_site(Some("PKG"), &[("TILE_1_0X1Y0", "LUT0")], vec![BelId::new(1, 0)])]
#[case::two_bonded_sites(Some("PKG"), &[("TILE_0_0X0Y0", "LUT0"), ("TILE_1_1X1Y1", "LUT0")], vec![BelId::new(0, 0), BelId::new(3, 0)])]
fn package_keeps_only_bonded_pad_sites(
    #[case] package: Option<&str>,
    #[case] pads: &[(&str, &str)],
    #[case] expected: Vec<BelId>,
) {
    let mut ctx = Context::new(eisenjoch::chipdb::testutil::make_test_chipdb_with_pads(
        pads,
    ));
    match package {
        Some(package) => ctx.set_package(package).expect("package exists"),
        None => ctx.populate_bel_buckets(),
    }
    let mut bels: Vec<BelId> = ctx
        .bels_for_bucket(ctx.id("LUT6"))
        .map(|b| b.id())
        .collect();
    bels.sort_by_key(|b| (b.tile(), b.index()));
    assert_eq!(bels, expected);
}

#[test]
fn unknown_package_names_the_available_ones() {
    let mut ctx = Context::new(eisenjoch::chipdb::testutil::make_test_chipdb_with_pads(&[
        ("TILE_0_0X0Y0", "LUT0"),
    ]));
    let err = ctx.set_package("ffg1156").expect_err("no such package");
    assert_eq!(
        err.to_string(),
        "the chipdb has no package \"ffg1156\"; it has [\"PKG\"]"
    );
}
