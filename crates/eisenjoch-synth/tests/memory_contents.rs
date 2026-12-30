mod common;

use common::{context_in, XC7};
use num_bigint::{BigInt, BigUint};
use rstest::rstest;

const REGISTER: &str = "%q = seq.firreg %0 clock %clk : ";
const ADDRESS: &str = "%b = seq.firreg %a clock %clk preset 3 : ";

/// A bit of a table without order, or `None` for a bit that may have any value.
fn bit(at: u64) -> Option<bool> {
    let mixed = (at + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mixed = (mixed ^ mixed >> 29).wrapping_mul(0x94d0_49bb_1331_11eb);
    (mixed >> 60 != 0).then_some(mixed >> 40 & 1 == 1)
}

/// A parameter as MLIR prints it, with a sign.
fn parameter(name: &str, width: u64, value: &BigUint) -> String {
    let sign = BigInt::from(value >> (width - 1));
    let value = BigInt::from(value.clone()) - (sign << width);
    format!("{name}: i{width} = {value}")
}

struct Shape {
    address: u32,
    width: u64,
}

impl Shape {
    fn bits(&self) -> u64 {
        self.width << self.address
    }

    /// The contents as a cell gets them.
    fn value(&self) -> BigUint {
        (0..self.bits()).fold(BigUint::ZERO, |mut value, at| {
            value.set_bit(at, bit(at) == Some(true));
            value
        })
    }

    fn design(&self, register: &str, write: bool) -> String {
        let Self { address, width } = self;
        let digits = (0..self.bits()).rev().map(|at| match bit(at) {
            Some(true) => '1',
            Some(false) => '0',
            None => 'x',
        });
        let digits: String = digits.collect();
        let ty = format!("<{} x {width}>", 1_u64 << address);
        let has_address_register = register == ADDRESS;
        let read = if has_address_register { "%b" } else { "%a" };
        let shown = if register == REGISTER { "%q" } else { "%0" };
        let register = match register {
            "" => String::new(),
            _ if has_address_register => format!("{register}i{address}"),
            _ => format!("{register}i{width}"),
        };
        let write = match write {
            true => format!("seq.firmem.write_port %m[%a] = %d, clock %clk enable %we : {ty}"),
            false => String::new(),
        };
        format!(
            "hw.module @top(in %clk : !seq.clock, in %a : i{address}, in %d : i{width}, in %we : i1, out q : i{width}) {{
                %m = seq.firmem 0, 1, old, port_order {{
                    init = #seq.firmem.init<\"eisenjoch_contents\", true, true>,
                    eisenjoch.contents = \"{digits}\"
                }} : {ty}
                %0 = seq.firmem.read_port %m[{read}], clock %clk : {ty}
                {register}
                {write}
                hw.output {shown} : i{width}
            }}"
        )
    }
}

const BLOCK_ROM: Shape = Shape {
    address: 10,
    width: 18,
};
const SMALL_ROM: Shape = Shape {
    address: 6,
    width: 4,
};

#[rstest]
#[case::block(BLOCK_ROM, REGISTER, false, Some("$block_ram"))]
#[case::address_register(BLOCK_ROM, ADDRESS, false, Some("$block_ram"))]
#[case::written_block(BLOCK_ROM, REGISTER, true, Some("$block_ram"))]
#[case::written_luts(SMALL_ROM, "", true, Some("$lut_ram_single"))]
#[case::cheaper_in_luts(SMALL_ROM, REGISTER, false, None)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn contents_choose_the_cell(
    #[case] shape: Shape,
    #[case] register: &str,
    #[case] write: bool,
    #[case] cell: Option<&str>,
) {
    let text = mapped(XC7, &shape.design(register, write));
    match cell {
        Some(cell) => assert!(text.contains(&format!("@\"{cell}")), "{text}"),
        None => assert!(!text.contains("hw.instance"), "{text}"),
    }
    if matches!(cell, Some("$block_ram")) {
        let contents = parameter("CONTENTS", shape.bits(), &shape.value());
        assert!(text.contains(&contents), "{text}");
        assert!(!text.contains("seq.firreg"), "{text}");
    }
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_read_without_a_clock_takes_no_clocked_cell() {
    let text = mapped(XC7, &BLOCK_ROM.design("", false));
    assert!(!text.contains("$block_ram"), "{text}");
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn an_address_register_starts_the_output_with_its_word() {
    let width = BLOCK_ROM.width;
    let word = (BLOCK_ROM.value() >> (3 * width)) % (BigUint::from(1_u32) << width);
    let text = mapped(XC7, &BLOCK_ROM.design(ADDRESS, false));
    assert!(text.contains(&parameter("START_A", width, &word)), "{text}");
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_technology_without_memory_cells_keeps_contents_for_logic() {
    let text = mapped(
        "tests/technologies/logic-only",
        &SMALL_ROM.design(REGISTER, false),
    );
    assert!(text.contains("seq.firmem"), "{text}");
}

fn mapped(technology: &str, design: &str) -> String {
    let context = context_in(technology);
    let mut module = context.parse(design).expect("the design parses");
    let result = module.run_passes("map-memories,canonicalize");
    result.expect("the memory has a place");
    module.to_text()
}
