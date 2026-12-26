use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::rc::Rc;

use super::super::legalize_registers::{Demand, Plan};
use crate::context::Context;
use crate::description::{Node, Trigger};
use crate::pass::PassFailure;
use crate::passes::match_cells::{Pattern, PrototypeBit, Template};

const fn input(input: usize) -> PrototypeBit {
    PrototypeBit { input, index: 0 }
}

/// The inputs of the prototype.
pub(super) const CLOCK: PrototypeBit = input(0);
pub(super) const DATA: PrototypeBit = input(1);
pub(super) const ENABLE: PrototypeBit = input(2);
/// The number of the stage that the output shows.
pub(super) const TAP: usize = 3;

/// What the stages of a row have in common.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Control {
    pub(super) is_clock_inverted: bool,
    pub(super) has_enable: bool,
}

/// The value of each stage before the first clock edge, if the source gives one.
type Starts = Vec<Option<bool>>;

/// What the outputs of a cell show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum View {
    /// The last stage, for the next cell of a row.
    Last,
    /// The stage that the tap selects.
    Tap,
    /// The stage that the tap selects, and the last one.
    TapAndLast,
}

/// The stages that a cell has to hold.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Row {
    control: Control,
    starts: Starts,
    view: View,
}

/// A cell that holds a row, and what the logic around it adds.
#[derive(Clone, Debug)]
pub(super) struct RowCell {
    pub(super) template: Rc<Template>,
    pub(super) inverts_clock: bool,
}

/// Stages of a row that go into one cell.
#[derive(Clone, Debug)]
pub(super) struct Piece {
    pub(super) first: usize,
    pub(super) length: usize,
    pub(super) view: View,
    pub(super) cell: RowCell,
}

impl Piece {
    /// The LUT sites with a memory that the cell takes.
    pub(super) fn memory_sites(&self) -> f64 {
        self.cell.template.memory_area
    }
}

/// The cells of a technology that can hold rows of stages, each found once for all rows
/// of the same kind.
pub(super) struct Cells<'t> {
    context: &'t Context<'t>,
    patterns: &'t [Pattern<'t>],
    /// The numbers of stages that a cell can have, in ascending order.
    depths: BTreeSet<usize>,
    known: HashMap<Row, Option<RowCell>>,
    register_areas: HashMap<Control, f64>,
}

impl<'t> Cells<'t> {
    pub(super) fn new(context: &'t Context<'t>, patterns: &'t [Pattern<'t>]) -> Self {
        let depths = patterns.iter().map(register_bits);
        Self {
            context,
            patterns,
            depths: depths.filter(|depth| *depth > 1).collect(),
            known: HashMap::new(),
            register_areas: HashMap::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.depths.is_empty()
    }

    /// The area of a flip-flop for one stage.
    fn register_area(&mut self, control: Control) -> Result<f64, PassFailure> {
        if let Some(area) = self.register_areas.get(&control) {
            return Ok(*area);
        }
        let demand = Demand {
            trigger: Trigger::Edge,
            is_clock_inverted: control.is_clock_inverted,
            has_enable: control.has_enable,
            reset: None,
            start: None,
        };
        let plan = Plan::of(self.context, self.patterns, demand);
        let plan = plan.ok_or_else(|| PassFailure::NoRegisterCell {
            register: "a stage of a shift register".to_owned(),
            demand: demand.to_string(),
        })?;
        self.register_areas.insert(control, plan.cell.area);
        Ok(plan.cell.area)
    }

    /// The cell with `depth` stages that holds `starts` in the first of them.
    fn find(
        &mut self,
        control: Control,
        depth: usize,
        starts: &[Option<bool>],
        view: View,
    ) -> Option<RowCell> {
        let mut starts = starts.to_vec();
        starts.resize(depth, None);
        let row = Row {
            control,
            starts: settled(&starts),
            view,
        };
        if let Some(cell) = self.known.get(&row) {
            return cell.clone();
        }
        let cell = [false, true].into_iter().find_map(|inverts_clock| {
            let control = Control {
                is_clock_inverted: control.is_clock_inverted != inverts_clock,
                ..control
            };
            let text = prototype(&Row {
                control,
                ..row.clone()
            });
            let template = Template::find(self.context, self.patterns, &text)?;
            Some(RowCell {
                template: Rc::new(template),
                inverts_clock,
            })
        });
        self.known.insert(row, cell.clone());
        cell
    }

    /// The cell with `depth` stages that shows the last one of `starts` at an output,
    /// which only the next cell of the row reads if `is_inside` says so.
    fn at_the_end(
        &mut self,
        control: Control,
        depth: usize,
        starts: &[Option<bool>],
        is_inside: bool,
    ) -> Option<(View, RowCell)> {
        let views = match starts.len() == depth {
            true if is_inside => &[View::Last, View::Tap][..],
            true => &[View::Tap, View::Last],
            false => &[View::Tap],
        };
        let mut views = views.iter();
        views.find_map(|view| Some((*view, self.find(control, depth, starts, *view)?)))
    }

    /// The cells for a row whose last stage alone has a reader outside. The stages that
    /// are not in a piece stay in flip-flops, as do those for which `free_sites` are too
    /// few.
    pub(super) fn cover(
        &mut self,
        control: Control,
        starts: &[Option<bool>],
        free_sites: &mut f64,
    ) -> Result<Vec<Piece>, PassFailure> {
        let register = self.register_area(control)?;
        let depths = self.depths.clone();
        let mut pieces: Vec<(usize, usize, usize)> = Vec::new();
        let mut first = 0;
        while first < starts.len() {
            let rest = &starts[first..];
            let mut best: Option<(f64, usize, usize, f64)> = None;
            for depth in &depths {
                let longest = rest.len().min(*depth);
                let lengths = BTreeSet::from([longest, alike(&rest[..longest])]);
                let found = lengths.into_iter().rev().find_map(|length| {
                    let (_, cell) = self.at_the_end(control, *depth, &rest[..length], false)?;
                    Some((length, cell.template.area))
                });
                let Some((length, area)) = found else {
                    continue;
                };
                let ends = [false, true].map(|is_inside| {
                    let end = self.at_the_end(control, *depth, &rest[..length], is_inside);
                    end.map_or(0.0, |(_, cell)| cell.template.memory_area)
                });
                let sites = ends[0].max(ends[1]);
                if sites > *free_sites {
                    continue;
                }
                let saved = (length as f64 * register - area) / area;
                if saved > best.map_or(0.0, |(saved, ..)| saved) {
                    best = Some((saved, length, *depth, sites));
                }
                if length == rest.len() {
                    break;
                }
            }
            first += match best {
                Some((_, length, depth, sites)) => {
                    *free_sites -= sites;
                    pieces.push((first, length, depth));
                    length
                }
                None => 1,
            };
        }
        let next = pieces.iter().skip(1).map(|(first, ..)| Some(*first));
        let next: Vec<_> = next.chain([None]).collect();
        let pieces = pieces.iter().zip(next);
        let pieces = pieces.map(|((first, length, depth), next)| {
            let end = first + length;
            let is_inside = next == Some(end);
            let found = self.at_the_end(control, *depth, &starts[*first..end], is_inside);
            let (view, cell) = found.expect("a piece has a cell");
            Piece {
                first: *first,
                length: *length,
                view,
                cell,
            }
        });
        Ok(pieces.collect())
    }

    /// The cells for a row of which a tap selects a stage, or `None` if flip-flops take
    /// less area. The low bits of the tap select a stage of each cell. The cells of a
    /// longer row are equally deep but for the last one, and take at most `free_sites`.
    pub(super) fn select(
        &mut self,
        control: Control,
        starts: &[Option<bool>],
        free_sites: &mut f64,
    ) -> Result<Option<Vec<Piece>>, PassFailure> {
        let flip_flops = self.register_area(control)? * starts.len() as f64;
        let mut best: Option<(f64, Vec<Piece>)> = None;
        for depth in self.depths.clone() {
            if depth < starts.len() && !depth.is_power_of_two() {
                continue;
            }
            let Some(pieces) = self.split(control, starts, depth) else {
                continue;
            };
            let areas = pieces.iter().map(|piece| piece.cell.template.area);
            let area: f64 = areas.sum();
            let is_better = |best: &(f64, Vec<Piece>)| {
                area < best.0 || area == best.0 && pieces.len() < best.1.len()
            };
            let sites: f64 = pieces.iter().map(Piece::memory_sites).sum();
            if sites <= *free_sites && area < flip_flops && best.as_ref().is_none_or(is_better) {
                best = Some((area, pieces));
            }
            if depth >= starts.len() {
                break;
            }
        }
        let pieces = best.map(|(_, pieces)| pieces);
        *free_sites -= pieces
            .iter()
            .flatten()
            .map(Piece::memory_sites)
            .sum::<f64>();
        Ok(pieces)
    }

    fn split(
        &mut self,
        control: Control,
        starts: &[Option<bool>],
        depth: usize,
    ) -> Option<Vec<Piece>> {
        let count = starts.len().div_ceil(depth);
        let depths = self.depths.clone();
        let pieces = starts.chunks(depth).enumerate().map(|(at, starts)| {
            let view = match at + 1 == count {
                true => View::Tap,
                false => View::TapAndLast,
            };
            let mut depths = depths.range(starts.len()..=depth);
            let cell = depths.find_map(|depth| self.find(control, *depth, starts, view))?;
            Some(Piece {
                first: at * depth,
                length: starts.len(),
                view,
                cell,
            })
        });
        pieces.collect()
    }
}

/// The number of bits that the registers of a cell hold.
fn register_bits(pattern: &Pattern<'_>) -> usize {
    let nodes = pattern.datapath.nodes.iter();
    let registers = nodes.filter_map(|node| match node {
        Node::Register(register) => Some(register.data.len()),
        _ => None,
    });
    registers.sum()
}

/// A stage without a start value takes that of its neighbours, so that more rows are of
/// the same kind.
fn settled(starts: &[Option<bool>]) -> Starts {
    let mut last = starts.iter().copied().find_map(|start| start);
    let settled = starts.iter().map(|start| {
        last = start.or(last);
        last
    });
    settled.collect()
}

/// The number of stages at the front that can start with the same value.
fn alike(starts: &[Option<bool>]) -> usize {
    let first = starts.iter().copied().find_map(|start| start);
    let mut starts_alike = starts.iter();
    let end = starts_alike.position(|start| start.is_some() && *start != first);
    end.unwrap_or(starts.len())
}

fn prototype(row: &Row) -> String {
    let depth = row.starts.len();
    let edge = match row.control.is_clock_inverted {
        true => "%falling",
        false => "%rising",
    };
    let mut body =
        String::from("%rising = seq.to_clock %clock\n%falling = seq.clock_inv %rising\n");
    let mut data = "%data".to_owned();
    for (stage, start) in row.starts.iter().enumerate() {
        let held = format!("%s{stage}");
        if row.control.has_enable {
            writeln!(body, "%n{stage} = comb.mux %enable, {data}, {held} : i1")
                .expect("a String takes any text");
            data = format!("%n{stage}");
        }
        let start = start.map_or_else(String::new, |start| format!(" preset {}", u8::from(start)));
        writeln!(body, "{held} = seq.firreg {data} clock {edge}{start} : i1")
            .expect("a String takes any text");
        data = held;
    }
    let width = tap_width(depth);
    for bit in 0..width {
        writeln!(
            body,
            "%t{bit} = comb.extract %tap from {bit} : (i{width}) -> i1"
        )
        .expect("a String takes any text");
    }
    let mut tap = || choose(&mut body, 0..depth, width);
    let shown = match row.view {
        View::Last => vec![data],
        View::Tap => vec![tap()],
        View::TapAndLast => vec![tap(), data],
    };
    let ports: Vec<_> = (0..shown.len())
        .map(|at| format!("out q{at} : i1"))
        .collect();
    let types = vec!["i1"; shown.len()].join(", ");
    format!(
        "hw.module @prototype(in %clock : i1, in %data : i1, in %enable : i1, in %tap : i{width}, {}) {{
        {body}hw.output {} : {types}
        }}",
        ports.join(", "),
        shown.join(", "),
    )
}

/// The bits that a tap needs for `depth` stages.
fn tap_width(depth: usize) -> u32 {
    depth.next_power_of_two().ilog2()
}

/// Writes the muxes that show the stage with the number at the tap. Returns their
/// output.
fn choose(body: &mut String, stages: std::ops::Range<usize>, bits: u32) -> String {
    let Some(bit) = bits.checked_sub(1) else {
        return format!("%s{}", stages.start);
    };
    let half = 1 << bit;
    if stages.len() <= half {
        return choose(body, stages, bit);
    }
    let middle = stages.start + half;
    let low = choose(body, stages.start..middle, bit);
    let high = choose(body, middle..stages.end, bit);
    let output = format!("%m{bit}_{}", stages.start);
    writeln!(body, "{output} = comb.mux %t{bit}, {high}, {low} : i1")
        .expect("a String takes any text");
    output
}
