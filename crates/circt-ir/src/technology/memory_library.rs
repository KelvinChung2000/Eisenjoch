mod parser;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use super::TechnologyError;
use parser::{CellProperty, Choices, Parser, PortDefinition, PortProperty, PortWidths, Property};

/// The memory cells of a technology in the format of Yosys `memory_libmap`. Each
/// combination of the options of a cell is an entry.
#[derive(Clone, Debug)]
pub(crate) struct MemoryLibrary {
    pub(crate) cells: Vec<MemoryCell>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OptionValue {
    Integer(u32),
    Text(String),
}

pub(crate) type Options = BTreeMap<String, OptionValue>;

/// A generic memory cell that the map files turn into cells of the technology.
#[derive(Clone, Debug)]
pub(crate) struct MemoryCell {
    pub(crate) name: String,
    pub(crate) options: Options,
    pub(crate) address_bits: u32,
    pub(crate) widths: Widths,
    /// The width of the part of a word that a write enable covers.
    pub(crate) byte: Option<u32>,
    /// Whether the cell has a parameter with the contents that it starts with.
    pub(crate) has_contents: bool,
    pub(crate) cost: f64,
    /// The part of the cost that scales with the used data bits.
    pub(crate) scaled_cost: f64,
    pub(crate) shared_clocks: Vec<SharedClock>,
    pub(crate) port_groups: Vec<PortGroup>,
}

/// The data widths that a cell can take, from an address with all bits to one with
/// the fewest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Widths {
    pub(crate) steps: Vec<u32>,
    pub(crate) mode: WidthMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WidthMode {
    Fixed,
    Global,
    PerPort,
}

/// A clock pin that several ports use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedClock {
    pub(crate) name: String,
    pub(crate) any_edge: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortKind {
    AsyncRead,
    SyncRead,
    SyncWrite,
    AsyncReadSyncWrite,
    SyncReadSyncWrite,
}

impl PortKind {
    pub(crate) fn reads(self) -> bool {
        self != Self::SyncWrite
    }

    pub(crate) fn writes(self) -> bool {
        !matches!(self, Self::AsyncRead | Self::SyncRead)
    }

    pub(crate) fn reads_synchronously(self) -> bool {
        matches!(self, Self::SyncRead | Self::SyncReadSyncWrite)
    }

    pub(crate) fn is_clocked(self) -> bool {
        self != Self::AsyncRead
    }
}

/// Ports with the same properties.
#[derive(Clone, Debug)]
pub(crate) struct PortGroup {
    pub(crate) kind: PortKind,
    pub(crate) names: Vec<String>,
    /// Whether the map files take a cell on which a port of the group is unused.
    pub(crate) optional: bool,
    /// Whether they also take one that only reads or only writes.
    pub(crate) optional_write: bool,
    pub(crate) variants: Vec<PortVariant>,
}

/// What a port does for one combination of its options.
#[derive(Clone, Debug)]
pub(crate) struct PortVariant {
    pub(crate) options: Options,
    pub(crate) clock: Option<ClockPin>,
    pub(crate) width: PortWidth,
    pub(crate) separate_byte_enables: bool,
    pub(crate) read_enable: bool,
    pub(crate) read_during_write: ReadDuringWrite,
    pub(crate) initial_read: ResetValue,
    pub(crate) async_reset: ResetValue,
    pub(crate) sync_reset: Option<SyncReset>,
    /// The groups whose writes lose against a write of this port.
    pub(crate) priority: Vec<usize>,
    pub(crate) transparency: Vec<Transparency<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockPin {
    pub(crate) edge: ClockEdge,
    /// The shared clock that drives the port.
    pub(crate) shared: Option<usize>,
    pub(crate) has_enable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockEdge {
    Any,
    Rising,
    Falling,
}

/// The steps of [`Widths`] that a port can take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortWidth {
    /// Whether the port reads and writes with one width.
    pub(crate) tied: bool,
    pub(crate) write: RangeInclusive<usize>,
    pub(crate) read: RangeInclusive<usize>,
}

/// What a read returns when the same port writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadDuringWrite {
    Undefined,
    NoChange,
    New,
    Old,
    /// The new value where every byte is written, and an undefined one elsewhere.
    NewOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetValue {
    None,
    Zero,
    Any,
    Initial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetGate {
    None,
    ClockEnable,
    ReadEnable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncReset {
    pub(crate) value: ResetValue,
    pub(crate) gate: ResetGate,
    /// Whether the port does not write while it resets its output.
    pub(crate) blocks_write: bool,
}

/// What another port reads from an address that this port writes at the same time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Transparency<G> {
    pub(crate) target: TransparencyTarget<G>,
    pub(crate) reads_new: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransparencyTarget<G> {
    All,
    Group(G),
}

impl fmt::Display for OptionValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(value) => write!(formatter, "{value}"),
            Self::Text(value) => write!(formatter, "{value}"),
        }
    }
}

impl MemoryLibrary {
    /// Reads the files with the `ifdef` conditions that hold.
    pub(crate) fn read(
        files: &[PathBuf],
        conditions: &BTreeSet<String>,
    ) -> Result<Self, TechnologyError> {
        let mut tested = BTreeSet::new();
        let mut cells = Vec::new();
        for path in files {
            let text = std::fs::read_to_string(path).map_err(|source| TechnologyError::Read {
                path: path.clone(),
                source,
            })?;
            cells.extend(Parser::new(path, &text, conditions, &mut tested).cells()?);
        }
        match conditions.difference(&tested).next() {
            Some(condition) => Err(TechnologyError::UnusedCondition {
                condition: condition.clone(),
            }),
            None => Ok(Self { cells }),
        }
    }
}

/// A cell as the file defines it, for all of its options.
struct Definition<'d> {
    path: &'d Path,
    line: usize,
    name: &'d str,
    properties: &'d [Property<CellProperty>],
}

impl Definition<'_> {
    fn error(&self, line: usize, complaint: String) -> TechnologyError {
        TechnologyError::MemoryLibrary {
            path: self.path.to_owned(),
            line,
            complaint,
        }
    }

    fn missing(&self, line: usize, property: &str) -> TechnologyError {
        self.error(
            line,
            format!("`{property}` is missing for a combination of the options. Add it."),
        )
    }

    fn set<T>(
        &self,
        slot: &mut Option<T>,
        value: T,
        line: usize,
        property: &str,
    ) -> Result<(), TechnologyError> {
        match slot.replace(value) {
            None => Ok(()),
            Some(_) => Err(self.error(
                line,
                format!("`{property}` is set twice for a combination of the options. Remove one."),
            )),
        }
    }

    /// The cells with all combinations of the options. One that the file forbids or
    /// gives no size does not exist.
    fn cells(&self, choices: &Choices) -> Result<Vec<MemoryCell>, TechnologyError> {
        let mut cells = Vec::new();
        for options in choices.combinations() {
            cells.extend(self.compile(options)?);
        }
        match cells.is_empty() {
            true => Err(self.error(
                self.line,
                format!(
                    "No option of `{}` has a size. Add `abits` and `widths`, or allow an option.",
                    self.name
                ),
            )),
            false => Ok(cells),
        }
    }

    fn compile(&self, options: Options) -> Result<Option<MemoryCell>, TechnologyError> {
        let mut address_bits = None;
        let mut widths = None;
        let mut byte = None;
        let mut contents = None;
        let mut width_scale = None;
        let mut cost = 0.0;
        let mut ports = Vec::new();
        for property in self.properties.iter().filter(|known| known.holds(&options)) {
            let line = property.line;
            match property.value.clone() {
                CellProperty::Forbid => return Ok(None),
                CellProperty::AddressBits(bits) => {
                    self.set(&mut address_bits, bits, line, "abits")?;
                }
                CellProperty::Widths(value) => {
                    self.set(&mut widths, (value, line), line, "widths")?;
                }
                CellProperty::Cost(value) => cost += value,
                CellProperty::WidthScale(value) => {
                    self.set(&mut width_scale, value, line, "widthscale")?;
                }
                CellProperty::Byte(value) => self.set(&mut byte, (value, line), line, "byte")?,
                CellProperty::Contents(value) => self.set(&mut contents, value, line, "init")?,
                CellProperty::Port(port) => ports.push((port, line)),
            }
        }
        let (Some(address_bits), Some((widths, line))) = (address_bits, widths) else {
            return Ok(None);
        };
        if ports.is_empty() {
            return Err(self.missing(self.line, "port"));
        }
        if widths.steps.len() > address_bits as usize + 1 {
            let complaint = "`widths` has more steps than the address has bits. Remove a width or raise `abits`.";
            return Err(self.error(line, complaint.to_owned()));
        }
        if let Some((byte, line)) = byte {
            self.check_byte(&widths.steps, byte, line)?;
        }
        let mut cell = MemoryCell {
            name: self.name.to_owned(),
            address_bits,
            widths,
            byte: byte.map(|(byte, _)| byte),
            has_contents: contents.unwrap_or(false),
            cost,
            scaled_cost: width_scale.map_or(0.0, |scale| scale.unwrap_or(cost)),
            shared_clocks: Vec::new(),
            port_groups: Vec::new(),
            options,
        };
        let names: Vec<&[String]> = ports.iter().map(|(port, _)| &port.names[..]).collect();
        for (port, line) in &ports {
            let group = self.port_group(&mut cell, port, &names, *line)?;
            cell.port_groups.push(group);
        }
        Ok(Some(cell))
    }

    /// A word has to be a part of a byte or a number of whole bytes in every width.
    fn check_byte(&self, widths: &[u32], byte: u32, line: usize) -> Result<(), TechnologyError> {
        let first_whole = widths.iter().position(|width| width % byte == 0);
        let fits = match first_whole {
            Some(0) => widths.iter().all(|width| width % byte == 0),
            Some(first) => {
                widths[first] == byte && widths[first..].iter().all(|width| width % byte == 0)
            }
            None => widths.iter().all(|width| *width < byte),
        };
        match fits {
            true => Ok(()),
            false => Err(self.error(
                line,
                format!("`byte` {byte} does not divide the widths. Use a width of the cell, whose larger widths are multiples of it."),
            )),
        }
    }

    fn port_group(
        &self,
        cell: &mut MemoryCell,
        port: &PortDefinition,
        names: &[&[String]],
        line: usize,
    ) -> Result<PortGroup, TechnologyError> {
        let has = |wanted: fn(&PortProperty) -> bool| {
            let mut properties = port.properties.iter();
            properties.any(|known| wanted(&known.value) && known.holds(&cell.options))
        };
        let optional = has(|property| matches!(property, PortProperty::Optional));
        let optional_write = has(|property| matches!(property, PortProperty::OptionalWrite));
        let mut variants = Vec::new();
        for options in port.choices.combinations() {
            variants.extend(self.port_variant(cell, port, options, names, line)?);
        }
        match variants.is_empty() {
            true => Err(self.error(
                line,
                "`forbid` excludes every option of the port. Forbid the option of the cell instead."
                    .to_owned(),
            )),
            false => Ok(PortGroup {
                kind: port.kind,
                names: port.names.clone(),
                optional,
                optional_write,
                variants,
            }),
        }
    }

    fn port_variant(
        &self,
        cell: &mut MemoryCell,
        port: &PortDefinition,
        options: Options,
        names: &[&[String]],
        port_line: usize,
    ) -> Result<Option<PortVariant>, TechnologyError> {
        let chosen: Options = (cell.options.iter().chain(&options))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let mut clock = None;
        let mut has_clock_enable = None;
        let mut width = None;
        let mut separate_byte_enables = None;
        let mut read_enable = None;
        let mut read_during_write = None;
        let mut initial_read = None;
        let mut async_reset = None;
        let mut sync_reset = None;
        let mut priority = Vec::new();
        let mut transparency = Vec::new();
        for property in port.properties.iter().filter(|known| known.holds(&chosen)) {
            let line = property.line;
            match property.value.clone() {
                PortProperty::Forbid => return Ok(None),
                PortProperty::Clock { edge, name } => {
                    let shared = name.map(|name| self.shared_clock(cell, name, edge, line));
                    self.set(&mut clock, (edge, shared.transpose()?), line, "clock")?;
                }
                PortProperty::ClockEnable => {
                    self.set(&mut has_clock_enable, (), line, "clken")?;
                }
                PortProperty::SeparateByteEnables => {
                    if cell.byte.is_none() {
                        let complaint = "`wrbe_separate` needs `byte`. Add `byte` to the cell.";
                        return Err(self.error(line, complaint.to_owned()));
                    }
                    self.set(&mut separate_byte_enables, (), line, "wrbe_separate")?;
                }
                PortProperty::Width(widths) => {
                    let range = self.port_width(&cell.widths, &widths, line)?;
                    self.set(&mut width, range, line, "width")?;
                }
                PortProperty::ReadEnable => self.set(&mut read_enable, (), line, "rden")?,
                PortProperty::ReadDuringWrite(value) => {
                    self.set(&mut read_during_write, value, line, "rdwr")?;
                }
                PortProperty::InitialRead(value) => {
                    self.set(&mut initial_read, value, line, "rdinit")?;
                }
                PortProperty::AsyncReset(value) => {
                    self.set(&mut async_reset, (value, line), line, "rdarst")?;
                }
                PortProperty::SyncReset(value) => {
                    self.set(&mut sync_reset, (value, line), line, "rdsrst")?;
                }
                PortProperty::Priority(groups) => {
                    for name in groups {
                        priority.push(self.group(names, &name, line, "wrprio")?);
                    }
                }
                PortProperty::Transparency(value) => transparency.push(Transparency {
                    target: match value.target {
                        TransparencyTarget::All => TransparencyTarget::All,
                        TransparencyTarget::Group(name) => {
                            TransparencyTarget::Group(self.group(names, &name, line, "wrtrans")?)
                        }
                    },
                    reads_new: value.reads_new,
                }),
                PortProperty::Optional | PortProperty::OptionalWrite => {}
            }
        }
        if port.kind.is_clocked() && clock.is_none() {
            return Err(self.missing(port_line, "clock"));
        }
        let initial_read = initial_read.unwrap_or(ResetValue::None);
        let resets = [
            async_reset.map(|(value, line)| (value, line, "rdarst")),
            sync_reset.and_then(|(reset, line)| Some((reset?.value, line, "rdsrst"))),
        ];
        for (value, line, property) in resets.into_iter().flatten() {
            if value == ResetValue::Initial && initial_read != ResetValue::Any {
                return Err(self.error(
                    line,
                    format!(
                        "`{property} init` needs an initial value that is free. Add `rdinit any`."
                    ),
                ));
            }
        }
        if let Some((Some(reset), line)) = sync_reset {
            let missing = match reset.gate {
                ResetGate::ClockEnable if has_clock_enable.is_none() => Some("clken"),
                ResetGate::ReadEnable if read_enable.is_none() => Some("rden"),
                _ => None,
            };
            if let Some(missing) = missing {
                return Err(self.error(
                    line,
                    format!("`rdsrst` is gated with an enable that the port does not have. Add `{missing}`."),
                ));
            }
        }
        let all = 0..=cell.widths.steps.len() - 1;
        Ok(Some(PortVariant {
            options,
            clock: clock.map(|(edge, shared)| ClockPin {
                edge,
                shared,
                has_enable: has_clock_enable.is_some(),
            }),
            width: width.unwrap_or(PortWidth {
                tied: true,
                write: all.clone(),
                read: all,
            }),
            separate_byte_enables: separate_byte_enables.is_some(),
            read_enable: read_enable.is_some(),
            read_during_write: read_during_write.unwrap_or(ReadDuringWrite::Undefined),
            initial_read,
            async_reset: async_reset.map_or(ResetValue::None, |(value, _)| value),
            sync_reset: sync_reset.and_then(|(reset, _)| reset),
            priority,
            transparency,
        }))
    }

    fn shared_clock(
        &self,
        cell: &mut MemoryCell,
        name: String,
        edge: ClockEdge,
        line: usize,
    ) -> Result<usize, TechnologyError> {
        let any_edge = edge == ClockEdge::Any;
        let known = cell
            .shared_clocks
            .iter()
            .position(|clock| clock.name == name);
        match known {
            Some(known) if cell.shared_clocks[known].any_edge != any_edge => Err(self.error(
                line,
                format!(
                    "`clock` uses \"{name}\" with `anyedge` and with one edge. Use one of them."
                ),
            )),
            Some(known) => Ok(known),
            None => {
                cell.shared_clocks.push(SharedClock { name, any_edge });
                Ok(cell.shared_clocks.len() - 1)
            }
        }
    }

    fn group(
        &self,
        names: &[&[String]],
        name: &String,
        line: usize,
        property: &str,
    ) -> Result<usize, TechnologyError> {
        let group = names.iter().position(|names| names.contains(name));
        group.ok_or_else(|| {
            self.error(
                line,
                format!("`{property}` names the port \"{name}\", which the cell does not have. Name one of its ports."),
            )
        })
    }

    fn port_width(
        &self,
        cell: &Widths,
        port: &PortWidths,
        line: usize,
    ) -> Result<PortWidth, TechnologyError> {
        if cell.mode != WidthMode::PerPort {
            let complaint = "`width` of a port needs widths that differ per port. Use `per_port` in `widths` of the cell.";
            return Err(self.error(line, complaint.to_owned()));
        }
        let range = |widths: &[u32]| {
            let first = match widths {
                [] => return Ok(0..=cell.steps.len() - 1),
                [first, ..] => cell.steps.iter().position(|width| width == first),
            };
            let steps = first.map(|first| first..=first + widths.len() - 1);
            let steps = steps.filter(|steps| cell.steps.get(steps.clone()) == Some(widths));
            steps.ok_or_else(|| {
                self.error(
                    line,
                    format!("`width` {widths:?} is not a run of the widths {:?} of the cell. List neighbours.", cell.steps),
                )
            })
        };
        Ok(PortWidth {
            tied: port.tied,
            write: range(&port.write)?,
            read: range(&port.read)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const PORTS: &str = r#"
        ram block $__RAM_ {
            abits 4;
            widths 1 2 4 per_port;
            cost 3;
            option "MODE" "FAST" cost 2;
            option "MODE" "WIDE" {
                widthscale;
            }
            port srsw "A" "B" {
                clock anyedge "C";
                width rd 1 2 wr 4;
                portoption "KEEP" 0 rdwr old;
                portoption "KEEP" 1 {
                    rdwr no_change;
                    option "MODE" "WIDE" forbid;
                }
                wrtrans "R" new;
            }
            ifdef SLOW {
                port ar "R" { }
            } else {
                port sr "R" {
                    clock posedge;
                }
            }
        }
    "#;

    fn read(text: &str, conditions: &[&str]) -> Result<MemoryLibrary, TechnologyError> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ram.txt");
        std::fs::write(&path, text).unwrap();
        let conditions = conditions.iter().map(|&name| name.to_owned()).collect();
        MemoryLibrary::read(&[path], &conditions)
    }

    #[test]
    fn each_option_is_a_cell_and_each_port_option_a_variant() {
        let cells = read(PORTS, &[]).unwrap().cells;
        let summary: Vec<_> = (cells.iter())
            .map(|cell| {
                (
                    cell.cost,
                    cell.scaled_cost,
                    cell.port_groups[0].variants.len(),
                )
            })
            .collect();
        assert_eq!(summary, [(5.0, 0.0, 2), (3.0, 3.0, 1)]);
        let port = &cells[1].port_groups[0].variants[0];
        assert_eq!(port.options["KEEP"], OptionValue::Integer(0));
        assert_eq!(port.read_during_write, ReadDuringWrite::Old);
        assert_eq!((&port.width.read, &port.width.write), (&(0..=1), &(2..=2)));
        assert_eq!(port.transparency[0].target, TransparencyTarget::Group(1));
        assert_eq!(cells[1].shared_clocks.len(), 1);
    }

    #[rstest]
    #[case::unset(&[], PortKind::SyncRead)]
    #[case::set(&["SLOW"], PortKind::AsyncRead)]
    fn a_condition_selects_a_block(#[case] conditions: &[&str], #[case] kind: PortKind) {
        let library = read(PORTS, conditions).unwrap();
        assert_eq!(library.cells[0].port_groups[1].kind, kind);
    }

    #[test]
    fn a_condition_that_no_library_tests_is_an_error() {
        let error = read(PORTS, &["FAST"]).unwrap_err().to_string();
        assert!(error.contains("tests the condition `FAST`"), "{error}");
    }
}
