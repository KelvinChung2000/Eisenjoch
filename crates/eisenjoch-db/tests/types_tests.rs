use std::collections::HashSet;
use std::fmt::Debug;
use std::hash::Hash;
use std::thread;

use eisenjoch_db::chipdb::{BelId, Loc, PipId, WireId};
use eisenjoch_db::common::{
    ClockEdge, DelayPair, DelayQuad, IdString, IdStringPool, PlaceStrength, TimingPortClass,
};
use eisenjoch_db::netlist::{PortType, Property};
use rstest::rstest;

macro_rules! packed_id_tests {
    ($($module:ident: $id:ident;)*) => {$(
        mod $module {
            use super::*;

            #[rstest]
            #[case::both(10, 20, true)]
            #[case::zero(0, 0, true)]
            #[case::negative(-5, -10, true)]
            #[case::highest(i32::MAX, i32::MAX, true)]
            #[case::lowest(i32::MIN, i32::MIN, true)]
            #[case::no_tile(-1, 42, false)]
            fn an_id_packs_its_tile_and_its_index(
                #[case] tile: i32,
                #[case] index: i32,
                #[case] valid: bool,
            ) {
                let id = $id::new(tile, index);
                assert_eq!((id.tile(), id.index(), id.is_valid()), (tile, index, valid));
                assert_eq!($id::from_raw(id.raw()), id);
            }

            #[test]
            fn the_default_is_zero_and_the_sentinel_has_no_tile() {
                assert_eq!($id::default(), $id::new(0, 0));
                assert_eq!($id::INVALID, $id::new(-1, 0));
            }

            #[test]
            fn an_id_shows_its_parts() {
                let (id, invalid) = ($id::new(1, 2), $id::INVALID);
                let name = stringify!($id);
                assert_eq!(format!("{id:?} {id}"), format!("{name}(tile=1, index=2) 1:2"));
                assert_eq!(format!("{invalid:?} {invalid}"), format!("{name}(INVALID) <invalid>"));
            }
        }
    )*};
}

packed_id_tests! {
    bel_id: BelId;
    wire_id: WireId;
    pip_id: PipId;
}

/// `value` and `same` are equal by `==` and by hash. `other` differs from them.
fn assert_compares_by_content<T: Clone + Eq + Hash + Debug>(value: T, same: T, other: T) {
    assert_eq!(value, same);
    assert_eq!(value.clone(), value);
    assert_ne!(value, other);
    assert_eq!(HashSet::from([value, other, same]).len(), 2);
}

#[test]
fn values_compare_and_hash_by_their_content() {
    assert_compares_by_content(BelId::new(1, 2), BelId::new(1, 2), BelId::new(1, 3));
    assert_compares_by_content(WireId::new(1, 2), WireId::new(1, 2), WireId::new(1, 3));
    assert_compares_by_content(PipId::new(1, 2), PipId::new(1, 2), PipId::new(1, 3));
    assert_compares_by_content(Loc::new(1, 2, 3), Loc::new(1, 2, 3), Loc::new(1, 2, 4));
    let pair = DelayPair::new(100, 200);
    assert_compares_by_content(pair, DelayPair::new(100, 200), DelayPair::new(100, 300));
    let quad = DelayQuad::uniform(42);
    assert_compares_by_content(quad, DelayQuad::uniform(42), DelayQuad::uniform(43));
    let strength = PlaceStrength::None;
    assert_compares_by_content(strength, PlaceStrength::None, PlaceStrength::Weak);
    assert_compares_by_content(PortType::Out, PortType::Out, PortType::InOut);
    assert_ne!(PortType::In, PortType::Out);
    let class = TimingPortClass::Combinational;
    assert_compares_by_content(class, class, TimingPortClass::RegisterInput);
    assert_ne!(class, TimingPortClass::Ignore);
    assert_compares_by_content(ClockEdge::Rising, ClockEdge::Rising, ClockEdge::Falling);
    assert_compares_by_content(IdString(1), IdString(1), IdString(2));
    assert_compares_by_content(Property::int(1), Property::int(1), Property::int(2));
    assert_ne!(Property::int(1), Property::string("1"));
    let text = Property::string("test");
    assert_compares_by_content(text, Property::string("test"), Property::string("other"));
}

#[test]
fn every_type_has_a_neutral_default() {
    assert_eq!(DelayPair::default(), DelayPair::new(0, 0));
    assert_eq!(DelayQuad::default(), DelayQuad::uniform(0));
    assert_eq!(Loc::default(), Loc::new(0, 0, 0));
    assert_eq!(PlaceStrength::default(), PlaceStrength::None);
    assert_eq!(PortType::default(), PortType::In);
    assert_eq!(TimingPortClass::default(), TimingPortClass::Combinational);
    assert_eq!(ClockEdge::default(), ClockEdge::Rising);
    assert_eq!(IdString::default(), IdString::EMPTY);
    assert_eq!(Property::default(), Property::string(""));
}

#[test]
fn values_show_their_content() {
    let loc = Loc::new(1, 2, 3);
    assert_eq!(format!("{loc:?} {loc}"), "Loc(1, 2, 3) (1, 2, 3)");
    let pair = DelayPair::new(100, 200);
    assert_eq!(format!("{pair:?}"), "DelayPair(min=100, max=200)");
    let quad = DelayQuad::new(pair, pair);
    let expected = format!("DelayQuad {{ rise: {pair:?}, fall: {pair:?} }}");
    assert_eq!(format!("{quad:?}"), expected);
    assert_eq!(format!("{:?}", PlaceStrength::Fixed), "Fixed");
    assert_eq!(format!("{:?}", PortType::In), "In");
    assert_eq!(format!("{:?}", IdString(42)), "IdString(42)");
}

#[test]
fn a_delay_pair_adds_and_subtracts_by_corner() {
    let (a, b) = (DelayPair::new(100, 200), DelayPair::new(-10, 20));
    assert_eq!(a + b, DelayPair::new(90, 220));
    assert_eq!(a - b, DelayPair::new(110, 180));
}

#[test]
fn a_delay_quad_spans_its_rise_and_fall() {
    let quad = DelayQuad::new(DelayPair::new(100, 200), DelayPair::new(50, 250));
    assert_eq!((quad.min_delay(), quad.max_delay()), (50, 250));
    assert_eq!(
        quad + DelayQuad::new(DelayPair::new(10, 20), DelayPair::new(15, 25)),
        DelayQuad::new(DelayPair::new(110, 220), DelayPair::new(65, 275))
    );
    let pair = DelayPair::new(100, 100);
    assert_eq!(DelayPair::uniform(100), pair);
    assert_eq!(DelayQuad::uniform(100), DelayQuad::new(pair, pair));
}

#[rstest]
#[case(PlaceStrength::None, "NONE", false)]
#[case(PlaceStrength::Weak, "WEAK", false)]
#[case(PlaceStrength::Strong, "STRONG", false)]
#[case(PlaceStrength::Placer, "PLACER", false)]
#[case(PlaceStrength::Fixed, "FIXED", true)]
#[case(PlaceStrength::Locked, "LOCKED", true)]
#[case(PlaceStrength::User, "USER", true)]
fn a_place_strength_has_a_name_and_a_lock(
    #[case] strength: PlaceStrength,
    #[case] name: &str,
    #[case] locked: bool,
) {
    assert_eq!(strength.to_string(), name);
    assert_eq!(strength.is_locked(), locked);
}

#[test]
fn a_pool_gives_each_string_one_id_in_order() {
    let pool = IdStringPool::new();
    assert_eq!(pool.intern(""), IdString::EMPTY);
    assert_eq!((pool.len(), pool.is_empty()), (1, true));
    for (index, text) in (1..).zip(["first", "second", "third"]) {
        let id = pool.intern(text);
        assert_eq!((id.index(), id.is_empty()), (index, false));
        assert_eq!(pool.lookup(id), Some(text));
    }
    assert_eq!(pool.intern("first"), IdString(1));
    assert_eq!((pool.len(), pool.is_empty()), (4, false));
    assert_eq!(format!("{pool:?}"), "IdStringPool { count: 4 }");
}

#[test]
fn a_pool_looks_up_only_its_own_ids() {
    let pool = IdStringPool::new();
    assert_eq!(IdString::EMPTY.index(), 0);
    assert!(IdString::EMPTY.is_empty());
    assert_eq!(pool.lookup(IdString::EMPTY), Some(""));
    assert_eq!(pool.lookup(IdString(999)), None);
}

#[rstest]
#[case::different_strings(|thread| format!("string_{thread}"), 10)]
#[case::one_string(|_| "shared".to_owned(), 1)]
fn threads_can_intern_at_the_same_time(#[case] text: fn(usize) -> String, #[case] distinct: usize) {
    let pool = IdStringPool::new();
    let ids: Vec<IdString> = thread::scope(|scope| {
        let pool = &pool;
        let threads = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9].map(|thread| {
            scope.spawn(move || {
                let text = text(thread);
                let id = pool.intern(&text);
                assert!(!id.is_empty());
                assert_eq!(pool.lookup(id), Some(text.as_str()));
                id
            })
        });
        threads.map(|thread| thread.join().unwrap()).to_vec()
    });
    assert_eq!(HashSet::<IdString>::from_iter(ids).len(), distinct);
    assert_eq!(pool.len(), distinct + 1);
}

#[rstest]
#[case::text(Property::string("hello"), "hello", None)]
#[case::number_in_a_text(Property::string("123"), "123", Some(123))]
#[case::int(Property::int(42), "42", Some(42))]
#[case::negative_int(Property::int(-100), "-100", Some(-100))]
#[case::bits(Property::bit_vector("1010"), "1010", Some(0b1010))]
#[case::unknown_bit(Property::bit_vector("10x1"), "10x1", None)]
#[case::no_bits(Property::bit_vector(""), "", Some(0))]
#[case::zeros(Property::bit_vector("0000"), "0000", Some(0))]
#[case::ones(Property::bit_vector("1111"), "1111", Some(0b1111))]
fn a_property_reads_as_a_text_and_as_a_number(
    #[case] property: Property,
    #[case] text: &str,
    #[case] number: Option<i64>,
) {
    assert_eq!(property.as_str(), text);
    assert_eq!(property.to_string(), text);
    assert_eq!(property.as_int(), number);
}

#[rstest]
#[case("hello".into(), Property::String("hello".to_owned()))]
#[case(String::from("hello").into(), Property::String("hello".to_owned()))]
#[case(42i64.into(), Property::Int(42))]
#[case(42i32.into(), Property::Int(42))]
#[case(true.into(), Property::Int(1))]
#[case(false.into(), Property::Int(0))]
#[case(Property::bit_vector("1010"), Property::BitVector("1010".to_owned()))]
fn a_property_keeps_the_kind_of_its_value(#[case] property: Property, #[case] expected: Property) {
    assert_eq!(property, expected);
}
