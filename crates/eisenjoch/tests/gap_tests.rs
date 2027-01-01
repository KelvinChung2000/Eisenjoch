mod common;

use eisenjoch::chipdb::testutil::{Neighbours, RawRecords};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use common::{add_net, context_with_fasm_names, fasm_section_for, make_context};
use eisenjoch::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
use eisenjoch::chipdb::fasm_section::{with_fasm_section, Bit, FasmSection, PipKind};
use eisenjoch::chipdb::{ChipDb, DeviceMap, FormatVersion, PipId, WireId};
use eisenjoch::context::{Context, DeterministicRng};
use eisenjoch::netlist::NetId;
use eisenjoch::router::gaps::{
    route_gaps, ConfigBit, ConfigurationError, Contested, DesignBits, Gap, GapFailure, GapStarts,
    NoStart, Obstacle, PipConfiguration,
};
use eisenjoch::router::net::bind_net_tree;
use rstest::rstest;
use rustc_hash::{FxHashMap, FxHashSet};

type Outcome = Result<Vec<PipId>, GapFailure>;

/// One tile whose pips are `a>b` in a text, and the nets `n0`, `n1` and so on.
struct Tile {
    ctx: Context,
    nets: Vec<NetId>,
}

/// A gap as its net, its start wires and its end.
type NamedGap<'a> = (usize, &'a str, &'a str);

/// A bit as the pip that needs it, its number and its value.
type NamedBit<'a> = (&'a str, u32, bool);

impl Tile {
    fn new(pips: &str, change: impl FnOnce(&Self, &mut FasmSection)) -> Self {
        let mut wires: Vec<String> = Vec::new();
        let mut wire = |name: &str| {
            let known = wires.iter().position(|wire| wire == name);
            known.unwrap_or_else(|| {
                wires.push(name.to_owned());
                wires.len() - 1
            })
        };
        let pips = pips
            .split_whitespace()
            .map(|pip| {
                let (source, destination) = pip.split_once('>').expect("a pip is `a>b`");
                FabricPip {
                    source: wire(source),
                    destination: wire(destination),
                }
            })
            .collect();
        let tile_type = FabricTileType {
            name: "T".to_owned(),
            pips,
            wires,
            bels: vec![],
        };
        let fabric = Fabric {
            tile_types: vec![tile_type],
            grid: vec![vec![0]],
            ..Fabric::default()
        };
        let bytes = fabric.to_bytes(FormatVersion::V6);
        let load = |bytes: &[u8]| ChipDb::from_bytes(bytes).expect("the fabric loads");
        let bare = Self {
            ctx: Context::new(load(&bytes)),
            nets: vec![],
        };
        let mut section = fasm_section_for(bare.ctx.chipdb());
        change(&bare, &mut section);
        let named = with_fasm_section(&bytes, &section).expect("the section fits the fabric");
        let mut ctx = Context::new(load(&named));
        let nets = (0..4)
            .map(|n| add_net(&mut ctx, &format!("n{n}")))
            .collect();
        Self { ctx, nets }
    }

    fn with_bits(pips: &str, bits: &[NamedBit]) -> Self {
        Self::new(pips, |tile, section| {
            for &(pip, number, value) in bits {
                let feature = &mut section.tile_types[0].features[tile.pip(pip).index() as usize];
                let address = 0;
                feature.bits.push(Bit {
                    address,
                    number,
                    value,
                });
            }
        })
    }

    fn wire(&self, name: &str) -> WireId {
        let chipdb = self.ctx.chipdb();
        (0..chipdb.tile_type(0).wires.get().len() as i32)
            .map(|index| WireId::new(0, index))
            .find(|&wire| chipdb.wire_name(wire) == name)
            .unwrap_or_else(|| panic!("no wire {name}"))
    }

    fn pip(&self, name: &str) -> PipId {
        let (source, destination) = name.split_once('>').expect("a pip is `a>b`");
        let ends = (self.wire(source), self.wire(destination));
        let chipdb = self.ctx.chipdb();
        (0..chipdb.tile_type(0).pips.get().len() as i32)
            .map(|index| PipId::new(0, index))
            .find(|&pip| (chipdb.pip_src_wire(pip), chipdb.pip_dst_wire(pip)) == ends)
            .unwrap_or_else(|| panic!("no pip {name}"))
    }

    /// Binds the paths `a>b>c` of `written` to net `n`.
    fn write(&mut self, n: usize, written: &str) {
        for path in written.split_whitespace() {
            let wires: Vec<&str> = path.split('>').collect();
            let pips: Vec<PipId> = wires
                .windows(2)
                .map(|ends| self.pip(&format!("{}>{}", ends[0], ends[1])))
                .collect();
            let source = self.wire(wires[0]);
            bind_net_tree(&mut self.ctx, self.nets[n], source, pips).expect("the path is free");
        }
    }

    fn gap(&self, (n, starts, end): NamedGap) -> Gap {
        let starts: Vec<WireId> = (starts.split_whitespace())
            .map(|start| self.wire(start))
            .collect();
        Gap {
            net: self.nets[n],
            starts: starts.try_into().expect("a gap has a start"),
            end: self.wire(end),
        }
    }

    fn route(&self, gaps: &[NamedGap]) -> Vec<Outcome> {
        let bits = DesignBits::of_bound_pips(&self.ctx).expect("the written paths agree");
        self.route_beside(gaps, bits)
    }

    fn route_beside(&self, gaps: &[NamedGap], bits: DesignBits) -> Vec<Outcome> {
        let gaps: Vec<Gap> = gaps.iter().map(|&gap| self.gap(gap)).collect();
        route_gaps(&self.ctx, &gaps, &PipConfiguration::Known(bits))
    }

    fn path_text(&self, path: &[PipId]) -> String {
        let chipdb = self.ctx.chipdb();
        let Some(&first) = path.first() else {
            return String::new();
        };
        let ends = path.iter().map(|&pip| chipdb.pip_dst_wire(pip));
        std::iter::once(chipdb.pip_src_wire(first))
            .chain(ends)
            .map(|wire| chipdb.wire_name(wire))
            .collect::<Vec<_>>()
            .join(">")
    }

    /// `outcomes` has a path for each gap, and they are the paths `expected`.
    fn assert_paths(&self, outcomes: &[Outcome], expected: &[&str]) {
        let paths: Vec<String> = (outcomes.iter())
            .map(|outcome| match outcome {
                Ok(path) => self.path_text(path),
                Err(failure) => panic!("{failure}"),
            })
            .collect();
        assert_eq!(paths, expected);
    }
}

const RING: &str = "S>a a>b b>c c>E S>E a>x x>y y>E";

#[rstest]
#[case::middle_of_a_written_path(RING, "S>a c>E", &[(0, "a", "c")], &["a>b>c"])]
#[case::from_a_wire_below_the_driver(RING, "S>a", &[(0, "a", "E")], &["a>b>c>E"])]
#[case::to_the_node_of_the_start(RING, "", &[(0, "a", "a")], &[""])]
#[case::twice_in_one_path(RING, "", &[(0, "S", "b"), (0, "b", "E")], &["S>a>b", "b>c>E"])]
#[case::along_what_the_net_has(
    "S>a a>b b>E S>x x>E",
    "S>a>b",
    &[(0, "S", "E")],
    &["S>a>b>E"]
)]
#[case::share_a_trunk(
    "S>a a>b b>E b>F S>x x>F",
    "",
    &[(0, "S", "E"), (0, "S", "F")],
    &["S>a>b>E", "S>a>b>F"]
)]
#[case::share_a_trunk_that_is_found_later(
    "S>x x>F S>a a>b b>E b>F",
    "",
    &[(0, "S", "F"), (0, "S", "E")],
    &["S>a>b>F", "S>a>b>E"]
)]
#[case::from_the_nearest_start(RING, "", &[(0, "S a b", "E")], &["S>E"])]
#[case::from_a_start_of_several("p>q q>E r>E", "", &[(0, "p r", "E")], &["r>E"])]
#[case::never_back_into_the_driver(
    "a>S S>a S>q q>E a>b b>c c>d d>E",
    "S>a S>q",
    &[(0, "a", "E")],
    &["a>b>c>d>E"]
)]
#[case::never_back_through_another_gap(
    "S>m m>S S>q q>E m>b b>c c>d d>e e>E",
    "",
    &[(0, "m", "E"), (0, "S", "m")],
    &["m>b>c>d>e>E", "S>m"]
)]
fn gap_gets_a_shortest_path(
    #[case] pips: &str,
    #[case] written: &str,
    #[case] gaps: &[NamedGap],
    #[case] expected: &[&str],
) {
    let mut tile = Tile::new(pips, |_, _| {});
    tile.write(0, written);
    tile.assert_paths(&tile.route(gaps), expected);
}

/// Either gap alone would take `m`, or the pips that need bit 0 at different values.
#[rstest]
#[case::node_of_two_nets("S>m R>m m>E m>F R>x x>y y>F", &[], &[(0, "S", "E"), (1, "R", "F")], &["S>m>E", "R>x>y>F"])]
#[case::node_of_two_nets_the_other_way("S>m R>m m>E m>F S>x x>y y>E", &[], &[(0, "S", "E"), (1, "R", "F")], &["S>x>y>E", "R>m>F"])]
#[case::two_pips_into_a_node_of_one_net("S>m R>m m>E m>F R>x x>y y>F", &[], &[(0, "S", "E"), (0, "R", "F")], &["S>m>E", "R>x>y>F"])]
#[case::start_that_the_other_has("R>p p>E q>r r>E p>F", &[], &[(0, "p q", "E"), (1, "R", "F")], &["q>r>E", "R>p>F"])]
#[case::bit("S>E R>F R>x x>F", &[("S>E", 0, true), ("R>F", 0, false)], &[(0, "S", "E"), (1, "R", "F")], &["S>E", "R>x>F"])]
#[case::node_that_costs_the_other_a_detour(
    "S>f T>f f>x x>E f>H S>g R>g g>E g>F R>a a>b b>c c>F",
    &[("S>g", 0, true), ("R>g", 0, false), ("S>g", 1, false), ("R>g", 1, true)],
    &[(1, "R", "F"), (2, "T", "H"), (0, "S", "E")],
    &["R>a>b>c>F", "T>f>H", "S>g>E"]
)]
#[case::node_that_a_later_gap_gives_back(
    "S>m m>E S>a a>b b>E R>k k>F R>m m>r r>F T>k k>n n>H T>p p>q q>u u>v v>w w>H U>n n>G",
    &[],
    &[(0, "S", "E"), (1, "R", "F"), (2, "T", "H"), (3, "U", "G")],
    &["S>m>E", "R>k>F", "T>p>q>u>v>w>H", "U>n>G"]
)]
#[case::bit_with_one_value("S>E R>F R>x x>F", &[("S>E", 0, true), ("R>F", 0, true)], &[(0, "S", "E"), (1, "R", "F")], &["S>E", "R>F"])]
fn gaps_make_room_for_each_other(
    #[case] pips: &str,
    #[case] bits: &[NamedBit],
    #[case] gaps: &[NamedGap],
    #[case] expected: &[&str],
    #[values(false, true)] is_reversed: bool,
) {
    let mut gaps = gaps.to_vec();
    let mut expected = expected.to_vec();
    if is_reversed {
        gaps.reverse();
        expected.reverse();
    }
    let tile = Tile::with_bits(pips, bits);
    tile.assert_paths(&tile.route(&gaps), &expected);
}

#[rstest]
#[case::prohibited_wire(|tile: &mut Tile| tile.ctx.prohibit_wire(tile.wire("a")))]
#[case::prohibited_pip(|tile: &mut Tile| tile.ctx.prohibit_pip(tile.pip("a>E")))]
#[case::bound_node(|tile: &mut Tile| tile.write(1, "R>a"))]
fn path_goes_around_what_is_fixed(#[case] fix: fn(&mut Tile)) {
    let mut tile = Tile::new("S>a R>a a>E S>x x>y y>E", |_, _| {});
    fix(&mut tile);
    tile.assert_paths(&tile.route(&[(0, "S", "E")]), &["S>x>y>E"]);
}

#[rstest]
#[case::a_set_bit("", Some((0, false)), "S>x>y>E")]
#[case::a_set_bit_of_the_same_value("", Some((0, true)), "S>a>E")]
#[case::a_bound_pip("R>b", None, "S>x>y>E")]
#[case::itself("", None, "S>a>E")]
fn path_agrees_with_the_bits_of(
    #[case] written: &str,
    #[case] set: Option<(u32, bool)>,
    #[case] expected: &str,
) {
    let mut tile = Tile::with_bits(
        "S>a a>E S>x x>y y>E R>b",
        &[("a>E", 0, true), ("R>b", 0, false)],
    );
    tile.write(1, written);
    let mut bits = DesignBits::of_bound_pips(&tile.ctx).unwrap();
    if let Some((number, value)) = set {
        bits.set(ConfigBit { tile: 0, number }, value).unwrap();
    }
    tile.assert_paths(&tile.route_beside(&[(0, "S", "E")], bits), &[expected]);
}

/// `S>a>E` and `S>b>E` need both values of a bit.
#[test]
fn path_that_disagrees_with_itself_gives_way_to_the_next() {
    let tile = Tile::with_bits(
        "S>a a>E S>b b>E S>x x>y y>E",
        &[
            ("S>a", 0, true),
            ("a>E", 0, false),
            ("S>b", 1, false),
            ("b>E", 1, true),
        ],
    );
    tile.assert_paths(&tile.route(&[(0, "S", "E")]), &["S>x>y>E"]);
}

#[rstest]
#[case::inside_a_site(|section: &mut FasmSection, pip: usize| section.tile_types[0].pips[pip] = None)]
#[case::undocumented(|section: &mut FasmSection, pip: usize| {
    section.tile_types[0].pips[pip].as_mut().unwrap().kind = PipKind::Undocumented;
})]
#[case::needs_other_tiles(|section: &mut FasmSection, pip: usize| {
    section.tile_types[0].pips[pip].as_mut().unwrap().elsewhere = true;
})]
fn pip_without_all_its_names_is_only_used_without_a_configuration(
    #[case] change: fn(&mut FasmSection, usize),
) {
    let tile = Tile::new("S>a a>E S>x x>y y>E", |tile, section| {
        change(section, tile.pip("a>E").index() as usize);
    });
    tile.assert_paths(&tile.route(&[(0, "S", "E")]), &["S>x>y>E"]);
    let gap = tile.gap((0, "S", "E"));
    let unknown = route_gaps(&tile.ctx, &[gap], &PipConfiguration::Unknown);
    tile.assert_paths(&unknown, &["S>a>E"]);
}

const BIT: ConfigBit = ConfigBit { tile: 0, number: 0 };

/// Net 1 has `o` and `R>h`, net 0 has `S>w`, `P>d` is prohibited, `g>E` needs bit 0, which `R>h`
/// clears, and `u>v` needs both values of bit 1. The last gap always has a path.
#[rstest]
#[case::no_pip("S>a b>E", (0, "S", "E"), |_: &Tile| GapFailure::NoPath)]
#[case::end_of_another_net("S>o", (0, "S", "o"), |tile: &Tile| blocked_node(tile, "o", 1))]
#[case::node_of_another_net("S>o o>E", (0, "S", "E"), |tile: &Tile| blocked_node(tile, "o", 1))]
#[case::start_of_another_net("o>E", (0, "o", "E"), |tile: &Tile| blocked_node(tile, "o", 1))]
#[case::end_of_another_gap("S>K K>E", (0, "S", "E"), |tile: &Tile| blocked_node(tile, "K", 2))]
#[case::other_driver_in_the_own_net("P>w", (0, "P", "w"), |tile: &Tile| blocked_node(tile, "w", 0))]
#[case::the_own_driver("w>S", (0, "w", "S"), |tile: &Tile| blocked_node(tile, "S", 0))]
#[case::prohibited_pip("d>E", (0, "P", "E"), |tile: &Tile| GapFailure::Blocked { by: Obstacle::Pip(tile.pip("P>d")) })]
#[case::set_bit("S>g", (0, "S", "E"), |_: &Tile| GapFailure::Blocked { by: Obstacle::Bit(BIT) })]
#[case::both_values_of_a_bit("S>u v>E", (0, "S", "E"), |_: &Tile| GapFailure::NoPath)]
fn gap_without_a_path_names_the_obstacle(
    #[case] pips: &str,
    #[case] gap: NamedGap,
    #[case] expected: fn(&Tile) -> GapFailure,
) {
    let pips = format!("{pips} S>w R>h Q>o P>d g>E u>v J>j j>K");
    let bits = [
        ("g>E", 0, true),
        ("R>h", 0, false),
        ("u>v", 1, true),
        ("u>v", 1, false),
    ];
    let mut tile = Tile::with_bits(&pips, &bits);
    tile.write(0, "S>w");
    tile.write(1, "R>h Q>o");
    tile.ctx.prohibit_pip(tile.pip("P>d"));
    let outcomes = tile.route(&[gap, (2, "J", "K")]);
    assert_eq!(outcomes[0], Err(expected(&tile)));
    tile.assert_paths(&outcomes[1..], &["J>j>K"]);
}

fn blocked_node(tile: &Tile, wire: &str, n: usize) -> GapFailure {
    let (wire, net) = (tile.wire(wire), tile.nets[n]);
    let by = Obstacle::Node { wire, net };
    GapFailure::Blocked { by }
}

/// Gaps 1 and 2 have one way each, and it is the same. Gap 0 is not in conflict.
#[rstest]
#[case::node("P>Q S>m R>m m>E m>F", &[], |tile: &Tile| Contested::Node(tile.wire("m")))]
#[case::bit("P>Q S>E R>F", &[("S>E", 0, true), ("R>F", 0, false)], |_: &Tile| Contested::Bit(BIT))]
fn last_gap_in_a_conflict_gives_up(
    #[case] pips: &str,
    #[case] bits: &[NamedBit],
    #[case] at: fn(&Tile) -> Contested,
) {
    let tile = Tile::with_bits(pips, bits);
    let outcomes = tile.route(&[(2, "P", "Q"), (0, "S", "E"), (1, "R", "F")]);
    let outbid = GapFailure::Outbid {
        gap: 1,
        net: tile.nets[0],
        at: at(&tile),
    };
    assert_eq!(outcomes[2], Err(outbid));
    assert!(outcomes[..2].iter().all(Result::is_ok));
}

/// Each of the 144 paths needs both values of bit 0.
#[test]
fn search_over_paths_that_disagree_with_themselves_has_a_limit() {
    let ways = 0..12;
    let pips: Vec<String> = (ways.clone())
        .flat_map(|i| [format!("S>a{i} a{i}>m"), format!("m>b{i} b{i}>E")])
        .collect();
    let names: Vec<(String, bool)> = ways
        .flat_map(|i| [(format!("S>a{i}"), true), (format!("b{i}>E"), false)])
        .collect();
    let bits: Vec<NamedBit> = (names.iter())
        .map(|(pip, value)| (pip.as_str(), 0, *value))
        .collect();
    let tile = Tile::with_bits(&format!("{} P>Q", pips.join(" ")), &bits);
    let outcomes = tile.route(&[(0, "S", "E"), (1, "P", "Q")]);
    assert_eq!(outcomes[0], Err(GapFailure::SelfConflict { bit: BIT }));
    tile.assert_paths(&outcomes[1..], &["P>Q"]);
}

#[test]
fn design_bits_reject_what_disagrees() {
    let bits = [("S>a", 0, true), ("R>b", 0, false)];
    let mut tile = Tile::with_bits("S>a R>b", &bits);
    tile.write(0, "S>a");
    let mut design = DesignBits::of_bound_pips(&tile.ctx).unwrap();
    assert_eq!(design.set(BIT, true), Ok(()));
    let conflict = ConfigurationError::BitConflict {
        bit: BIT,
        held: true,
    };
    assert_eq!(design.set(BIT, false), Err(conflict));
    drop(design);
    tile.write(1, "R>b");
    let conflict = ConfigurationError::BoundPipConflict {
        pip: tile.pip("R>b"),
        bit: BIT,
    };
    assert_eq!(DesignBits::of_bound_pips(&tile.ctx).unwrap_err(), conflict);
}

#[test]
fn design_bits_need_a_fasm_section() {
    let ctx = make_context();
    let chipdb = ctx.chipdb().name().to_owned();
    assert_eq!(
        DesignBits::of_bound_pips(&ctx).unwrap_err(),
        ConfigurationError::NoFasmSection { chipdb }
    );
}

#[test]
fn gap_needs_a_start() {
    assert_eq!(GapStarts::try_from(vec![]), Err(NoStart));
}

/// What the design and the outcomes other than one ask of nodes and bits.
struct Others<'a> {
    ctx: &'a Context,
    owners: DeviceMap<WireId, NetId>,
    drivers: DeviceMap<WireId, PipId>,
    bits: FxHashMap<(i32, u32), bool>,
}

/// The value of each bit by its tile and number.
type PathBits = BTreeMap<(i32, u32), bool>;

fn bits_of(ctx: &Context, pip: PipId) -> Vec<((i32, u32), bool)> {
    let section = ctx.chipdb().fasm().expect("the database has names");
    let tile_type = &section.tile_types[section.tiles[pip.tile() as usize].tile_type as usize];
    let names = tile_type.pips[pip.index() as usize]
        .as_ref()
        .expect("the pip has names");
    (names.feature.iter().chain(&names.needs))
        .flat_map(|&feature| &tile_type.features[feature as usize].bits)
        .map(|bit| ((pip.tile(), bit.number), bit.value))
        .collect()
}

impl<'a> Others<'a> {
    /// Panics when two paths disagree on a node or a bit.
    fn new(ctx: &'a Context, gaps: &[Gap], outcomes: &[Outcome], without: Option<usize>) -> Self {
        let chipdb = ctx.chipdb();
        let mut others = Self {
            ctx,
            owners: DeviceMap::default(),
            drivers: DeviceMap::default(),
            bits: FxHashMap::default(),
        };
        for gap in gaps {
            others.own(gap.end, gap.net);
            others.own(
                gap.starts.iter().next().expect("a gap has a start"),
                gap.net,
            );
        }
        let bound: Vec<_> = ctx.bound_pips().map(|(pip, net, _)| (pip, net)).collect();
        for (pip, net) in bound {
            others.drive(pip, net);
        }
        for (index, (gap, outcome)) in gaps.iter().zip(outcomes).enumerate() {
            for &pip in outcome.iter().flatten().filter(|_| Some(index) != without) {
                assert!(ctx.check_pip_avail(pip));
                others.own(chipdb.pip_src_wire(pip), gap.net);
                others.drive(pip, gap.net);
            }
        }
        others
    }

    fn own(&mut self, wire: WireId, net: NetId) {
        let wire = self.ctx.chipdb().canonical_wire(wire);
        assert_eq!(*self.owners.entry(wire).or_insert(net), net);
    }

    fn drive(&mut self, pip: PipId, net: NetId) {
        let wire = self.ctx.chipdb().pip_dst_wire(pip);
        self.own(wire, net);
        assert_eq!(*self.drivers.entry(wire).or_insert(pip), pip);
        for (bit, value) in bits_of(self.ctx, pip) {
            assert_eq!(*self.bits.entry(bit).or_insert(value), value);
        }
    }

    fn may_enter(&self, pip: PipId, net: NetId) -> bool {
        let wire = self.ctx.chipdb().pip_dst_wire(pip);
        let bits = bits_of(self.ctx, pip);
        let is_root = |net: NetId| {
            let binding = self.ctx.net(net).wires().get(&wire);
            binding.is_some_and(|binding| binding.pip.is_none())
        };
        !is_root(net)
            && (self.ctx.wire_binding(wire)).is_none_or(|(owner, _)| owner == net)
            && self.owners.get(&wire).is_none_or(|&owner| owner == net)
            && self.drivers.get(&wire).is_none_or(|&driver| driver == pip)
            && self.ctx.check_pip_avail(pip)
            && (bits.iter()).all(|(bit, value)| self.bits.get(bit).is_none_or(|held| held == value))
    }

    fn new_pips(&self, path: &[PipId]) -> usize {
        let is_new = |pip: &&PipId| {
            let wire = self.ctx.chipdb().pip_dst_wire(**pip);
            self.drivers.get(&wire) != Some(*pip)
        };
        path.iter().filter(is_new).count()
    }

    /// The fewest new pips of a path for `gap`, from a breadth-first search downhill that takes
    /// the pips of the net first. A state is a wire with the bits of the path to it.
    fn fewest_new_pips(&self, gap: &Gap) -> Option<usize> {
        let chipdb = self.ctx.chipdb();
        let graph = chipdb.routing_graph();
        let end = chipdb.canonical_wire(gap.end);
        let mut done = FxHashSet::default();
        let mut waiting: VecDeque<(WireId, PathBits, usize)> = (gap.starts.iter())
            .map(|start| (chipdb.canonical_wire(start), PathBits::new(), 0))
            .collect();
        while let Some((wire, bits, count)) = waiting.pop_front() {
            if wire == end {
                return Some(count);
            }
            if !done.insert((wire, bits.clone())) {
                continue;
            }
            for arc in graph.downhill_of(wire) {
                let mut bits = bits.clone();
                let is_consistent = (bits_of(self.ctx, arc.pip).into_iter())
                    .all(|(bit, value)| *bits.entry(bit).or_insert(value) == value);
                if !is_consistent || !self.may_enter(arc.pip, gap.net) {
                    continue;
                }
                let next = graph.wire(arc.node);
                match self.new_pips(&[arc.pip]) {
                    0 => waiting.push_front((next, bits, count)),
                    _ => waiting.push_back((next, bits, count + 1)),
                }
            }
        }
        None
    }
}

/// A walk of at most `steps` free pips from `from`, as the pips in order.
fn walk(ctx: &Context, rng: &mut DeterministicRng, from: WireId, steps: i32) -> Vec<PipId> {
    let graph = ctx.chipdb().routing_graph();
    let mut at = graph.wire(graph.node(from));
    let mut seen = FxHashSet::from_iter([at]);
    let mut pips = Vec::new();
    for _ in 0..=rng.rng_n(steps) {
        let arcs: Vec<_> = (graph.downhill_of(at))
            .filter(|arc| ctx.wire_binding(graph.wire(arc.node)).is_none())
            .filter(|arc| !seen.contains(&graph.wire(arc.node)))
            .collect();
        if arcs.is_empty() {
            break;
        }
        let arc = arcs[rng.rng_n(arcs.len() as i32) as usize];
        at = graph.wire(arc.node);
        seen.insert(at);
        pips.push(arc.pip);
    }
    pips
}

const NETS: usize = 5;

/// Nets with one written path each in a few tiles, and up to `most_gaps` gaps from wires on
/// those paths.
fn random_design(ctx: &mut Context, seed: u64, most_gaps: usize) -> Vec<Gap> {
    let mut rng = DeterministicRng::new(seed);
    let (width, height) = (ctx.grid_dim_x().min(3), ctx.grid_dim_y().min(3));
    let x = rng.rng_n(ctx.grid_dim_x() - width + 1);
    let y = rng.rng_n(ctx.grid_dim_y() - height + 1);
    let mut trees: Vec<(NetId, Vec<WireId>)> = Vec::new();
    while trees.len() < NETS {
        let (dx, dy) = (rng.rng_n(width), rng.rng_n(height));
        let tile = ctx.chipdb().tile_by_xy(x + dx, y + dy);
        let wires = ctx.chipdb().tile_type(tile).wires.get().len() as i32;
        if wires == 0 {
            continue;
        }
        let wire = WireId::new(tile, rng.rng_n(wires));
        let root = ctx.chipdb().canonical_wire(wire);
        if ctx.wire_binding(root).is_some() {
            continue;
        }
        let pips = walk(ctx, &mut rng, root, 3);
        let net = add_net(ctx, &format!("random{}", trees.len()));
        bind_net_tree(ctx, net, root, pips.iter().copied()).expect("the walk is free");
        let ends = pips.iter().map(|&pip| ctx.chipdb().pip_dst_wire(pip));
        trees.push((net, std::iter::once(root).chain(ends).collect()));
    }
    let mut ends = FxHashSet::default();
    let mut gaps = Vec::new();
    for _ in 0..most_gaps {
        let (net, tree) = &trees[rng.rng_n(NETS as i32) as usize];
        let start = tree[rng.rng_n(tree.len() as i32) as usize];
        let Some(&last) = walk(ctx, &mut rng, start, 6).last() else {
            continue;
        };
        let end = ctx.chipdb().pip_dst_wire(last);
        if ends.insert(end) {
            gaps.push(Gap {
                net: *net,
                starts: start.into(),
                end,
            });
        }
    }
    gaps
}

/// Routes `gaps`, compares each outcome with the reference search beside the other paths, and
/// binds the paths. Returns how many gaps have a path, or `None` when the written paths need
/// both values of a bit.
fn check_gaps(ctx: &mut Context, gaps: &[Gap]) -> Option<usize> {
    let bits = DesignBits::of_bound_pips(ctx).ok()?;
    let outcomes = route_gaps(ctx, gaps, &PipConfiguration::Known(bits));
    for (index, (gap, outcome)) in gaps.iter().zip(&outcomes).enumerate() {
        let others = Others::new(ctx, gaps, &outcomes, Some(index));
        let new_pips = outcome.as_ref().ok().map(|path| others.new_pips(path));
        let fewest = others.fewest_new_pips(gap);
        assert_eq!(new_pips, fewest, "gap {index}: {outcome:?}");
    }
    Others::new(ctx, gaps, &outcomes, None);
    for (gap, path) in gaps.iter().zip(&outcomes) {
        if let Ok(path) = path {
            let start = gap.starts.iter().next().expect("a gap has a start");
            assert_chain(ctx, path, start, gap.end);
            bind_net_tree(ctx, gap.net, start, path.iter().copied()).expect("the path binds");
        }
    }
    Some(outcomes.iter().flatten().count())
}

#[rstest]
fn no_gap_of_a_random_design_can_get_a_shorter_path(
    #[values("example.bin", "fabulous.bin", "fabulous_cgra.bin")] fixture: &str,
) {
    let routed: usize = (1..=60)
        .map(|seed| {
            let mut ctx = context_with_fasm_names(fixture, |_| {});
            let gaps = random_design(&mut ctx, seed, 16);
            check_gaps(&mut ctx, &gaps).expect("the fixture has no shared bits")
        })
        .sum();
    assert!(routed > 300, "routed {routed}");
}

/// Few wires, many pips and three bits, so that conflicts on nodes, conflicts on bits and paths
/// that need both values of a bit are common.
#[test]
fn no_gap_of_a_random_tile_with_shared_bits_can_get_a_shorter_path() {
    let (mut routed, mut failed) = (0, 0);
    for seed in 1..=400 {
        let mut rng = DeterministicRng::new(seed);
        let mut pips = BTreeSet::new();
        while pips.len() < 60 {
            let (source, destination) = (rng.rng_n(24), rng.rng_n(24));
            if source != destination {
                pips.insert(format!("w{source}>w{destination}"));
            }
        }
        let mut bits: Vec<NamedBit> = Vec::new();
        for pip in &pips {
            if rng.rng_n(3) == 0 {
                bits.push((pip, rng.rng_n(3) as u32, rng.rng_n(2) == 0));
            }
        }
        let text: Vec<&str> = pips.iter().map(String::as_str).collect();
        let mut tile = Tile::with_bits(&text.join(" "), &bits);
        let gaps = random_design(&mut tile.ctx, seed, 8);
        if let Some(paths) = check_gaps(&mut tile.ctx, &gaps) {
            routed += paths;
            failed += gaps.len() - paths;
        }
    }
    assert!(
        routed > 300 && failed > 30,
        "routed {routed}, failed {failed}"
    );
}

fn assert_chain(ctx: &Context, path: &[PipId], start: WireId, end: WireId) {
    let chipdb = ctx.chipdb();
    let last = path.iter().fold(chipdb.canonical_wire(start), |at, &pip| {
        assert_eq!(chipdb.pip_src_wire(pip), at);
        chipdb.pip_dst_wire(pip)
    });
    assert_eq!(last, chipdb.canonical_wire(end));
}
