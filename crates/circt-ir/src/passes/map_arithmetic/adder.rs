use std::collections::HashMap;
use std::rc::Rc;

use super::chain::Chain;
use super::net::word;
use crate::cell::Declarations;
use crate::context::Context;
use crate::passes::match_cells::{Pattern, PrototypeBit, Template, NEXT, PREVIOUS, ZERO};
use crate::passes::nets::Nets;
use crate::rewrite::Rewriter;
use crate::target::Device;
use crate::wiring::Bit;

/// What a cell adds to its operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Start {
    Nothing,
    /// A carry that any net can bring.
    Carry,
    /// The carry of the cell before.
    Previous,
}

/// What a cell shows besides the sum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum End {
    Nothing,
    /// The carry out, as the bit above the sum.
    Carry,
    /// The carry out, to the next cell alone.
    Next,
}

/// Neighbouring places of a chain in one cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Part {
    start: Start,
    places: usize,
    end: End,
}

/// The cells for the parts of a chain, each found once.
struct Parts<'t> {
    context: &'t Context<'t>,
    patterns: &'t [Pattern<'t>],
    known: HashMap<Part, Option<Rc<Template>>>,
}

impl Parts<'_> {
    fn find(&mut self, part: Part) -> Option<Rc<Template>> {
        let found = self.known.entry(part).or_insert_with(|| {
            let template = Template::find(self.context, self.patterns, &prototype(part));
            template.map(Rc::new)
        });
        found.clone()
    }
}

/// The bits of a sum, and the carry out of the highest one if it is needed.
pub(super) struct Sum<'m> {
    pub(super) bits: Vec<Bit<'m>>,
    pub(super) carry: Option<Bit<'m>>,
}

/// A described cell that adds, and whose copies pass a carry on to each other.
pub(super) struct Adder<'t> {
    parts: Parts<'t>,
    /// The places in one cell.
    width: usize,
    /// The number of cells in the longest chain.
    length: usize,
    /// How the first cell takes a carry in. With `Nothing`, the operands of an extra
    /// place make the carry.
    start: Start,
    /// The LUT areas that a place takes besides the logic in front of it.
    pub(super) area_of_place: f64,
}

/// What a module gives to the cells of its chains.
pub(super) struct Site<'a, 'd, 'm> {
    pub(super) rewriter: &'a Rewriter<'m>,
    pub(super) declarations: &'d mut Declarations<'m>,
    pub(super) nets: &'d mut Nets<'m>,
}

impl<'t> Adder<'t> {
    /// The cell with the least area for a place, and the widest one of those.
    pub(super) fn find(
        context: &'t Context<'t>,
        patterns: &'t [Pattern<'t>],
        device: &Device,
    ) -> Option<Self> {
        let cells =
            patterns.chunk_by(|one, other| std::ptr::eq(one.description, other.description));
        let adders = cells.filter_map(|patterns| Self::of(context, patterns, device));
        adders.min_by(|one, other| {
            let areas = one.area_of_place.total_cmp(&other.area_of_place);
            areas.then_with(|| other.width.cmp(&one.width))
        })
    }

    fn of(context: &'t Context<'t>, patterns: &'t [Pattern<'t>], device: &Device) -> Option<Self> {
        let cell = &patterns.first()?.description.name;
        let length = device.chain_length(cell)?;
        let widths = patterns.iter();
        let widths = widths.map(|pattern| pattern.datapath.width(pattern.start().node) as usize);
        let mut parts = Parts {
            context,
            patterns,
            known: HashMap::new(),
        };
        let mut inside = |start, places| {
            let end = End::Next;
            parts.find(Part { start, places, end })
        };
        let mut widths = (1..=widths.max()?).rev();
        let (width, area) = widths.find_map(|places| {
            let template = inside(Start::Previous, places)?;
            Some((places, template.area))
        })?;
        let mut starts = [Start::Carry, Start::Nothing].into_iter();
        let start = starts.find(|start| inside(*start, width).is_some())?;
        Some(Self {
            parts,
            width,
            length,
            start,
            area_of_place: area / width as f64,
        })
    }

    /// Adds the operands of a chain. A chain that is too long for the device continues in
    /// another one, which takes the carry from a net.
    pub(super) fn add<'m>(
        &mut self,
        site: &mut Site<'_, '_, 'm>,
        name: &str,
        chain: &Chain<'m>,
        needs_carry: bool,
    ) -> Sum<'m> {
        let api = site.rewriter.api();
        let [one, other] = [0, 1].map(|index| {
            let nets = chain.pairs.iter().map(|pair| pair[index]);
            word(site.rewriter, &nets.collect::<Vec<_>>())
        });
        let pairs = Bit::all(api, one).zip(Bit::all(api, other));
        let pairs: Vec<_> = pairs.map(|(one, other)| [one, other]).collect();
        let mut carry = Bit::of(api, word(site.rewriter, &[chain.carry]), 0);
        let extra_places = 2;
        let longest = (self.length * self.width).saturating_sub(extra_places);
        let runs = pairs.chunks(longest.max(1));
        let last = runs.len() - 1;
        let mut bits = Vec::with_capacity(pairs.len());
        for (at, pairs) in runs.enumerate() {
            let name = match last {
                0 => name.to_owned(),
                _ => format!("{name}_{at}"),
            };
            let sum = self.join(site, &name, pairs, carry, needs_carry || at < last);
            bits.extend(sum.bits);
            match sum.carry {
                Some(next) => carry = next,
                None => return Sum { bits, carry: None },
            }
        }
        Sum {
            bits,
            carry: Some(carry),
        }
    }

    /// Makes one chain of cells. A carry that the cell cannot show comes out as the sum of
    /// an extra place.
    fn join<'m>(
        &mut self,
        site: &mut Site<'_, '_, 'm>,
        name: &str,
        pairs: &[[Bit<'m>; 2]],
        carry: Bit<'m>,
        needs_carry: bool,
    ) -> Sum<'m> {
        let api = site.rewriter.api();
        let first = (self.start == Start::Nothing).then_some([carry; 2]);
        let mut places: Vec<_> = first.into_iter().chain(pairs.iter().copied()).collect();
        let count = places.len().div_ceil(self.width);
        let start_of = |cell: usize| match cell {
            0 => self.start,
            _ => Start::Previous,
        };
        let last = Part {
            start: start_of(count - 1),
            places: places.len() - (count - 1) * self.width,
            end: End::Carry,
        };
        let shows_carry = needs_carry && self.parts.find(last).is_some();
        if needs_carry && !shows_carry {
            places.push([ZERO; 2]);
        }
        let count = places.len().div_ceil(self.width);
        let mut bits = Vec::with_capacity(places.len() + 1);
        let mut link = carry;
        for (cell, pairs) in places.chunks(self.width).enumerate() {
            let end = match cell + 1 == count {
                false => End::Next,
                true if shows_carry => End::Carry,
                true => End::Nothing,
            };
            let part = Part {
                start: start_of(cell),
                places: pairs.len(),
                end,
            };
            let template = self.parts.find(part);
            let template = template.expect("a cell that adds more places also adds fewer");
            let name = format!("{name}[{cell}]");
            let results = template.place(
                site.rewriter,
                site.declarations,
                site.nets,
                &name,
                |_, _, bits, _| match bits {
                    [PrototypeBit { input: 2, .. }] => link,
                    [PrototypeBit { input, index }] => pairs[*index as usize][*input],
                    _ => unreachable!("a cell that adds has no control"),
                },
            );
            let shown = pairs.len() + usize::from(end == End::Carry);
            bits.extend(Bit::all(api, results[0]).take(shown));
            if let Some(next) = results.get(1) {
                link = Bit::of(api, *next, 0);
            }
        }
        let carry = needs_carry.then(|| bits.pop().expect("the highest bit is the carry"));
        bits.drain(..usize::from(first.is_some()));
        Sum { bits, carry }
    }
}

/// A module that adds two words and a carry.
fn prototype(Part { start, places, end }: Part) -> String {
    let width = places + 1;
    let (carry, addend) = match start {
        Start::Nothing => (String::new(), ""),
        Start::Carry => (", in %carry : i1".to_owned(), ", %c"),
        Start::Previous => (format!(", in %{PREVIOUS} : i1"), ", %c"),
    };
    let extend = match start {
        Start::Nothing => String::new(),
        Start::Carry => format!("%c = comb.concat %zeros, %carry : i{places}, i1"),
        Start::Previous => format!("%c = comb.concat %zeros, %{PREVIOUS} : i{places}, i1"),
    };
    let shown = places + usize::from(end == End::Carry);
    let (port, output, ty) = match end {
        End::Next => (format!(", out {NEXT} : i1"), ", %next", ", i1"),
        End::Nothing | End::Carry => (String::new(), "", ""),
    };
    format!(
        "hw.module @prototype(in %a : i{places}, in %b : i{places}{carry}, out sum : i{shown}{port}) {{
           %zero = hw.constant 0 : i1
           %zeros = hw.constant 0 : i{places}
           %one = comb.concat %zero, %a : i1, i{places}
           %other = comb.concat %zero, %b : i1, i{places}
           {extend}
           %all = comb.add %one, %other{addend} : i{width}
           %sum = comb.extract %all from 0 : (i{width}) -> i{shown}
           %next = comb.extract %all from {places} : (i{width}) -> i1
           hw.output %sum{output} : i{shown}{ty}
         }}"
    )
}
