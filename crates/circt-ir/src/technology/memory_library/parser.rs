use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;

use super::{
    ClockEdge, MemoryCell, OptionValue, Options, PortKind, ReadDuringWrite, ResetGate, ResetValue,
    SyncReset, Transparency, TransparencyTarget, WidthMode, Widths,
};
use crate::technology::TechnologyError;

/// A property with the options that it holds for.
#[derive(Clone, Debug)]
pub(super) struct Property<T> {
    pub(super) value: T,
    pub(super) options: Options,
    pub(super) line: usize,
}

impl<T> Property<T> {
    pub(super) fn holds(&self, chosen: &Options) -> bool {
        (self.options.iter()).all(|(name, value)| chosen.get(name) == Some(value))
    }
}

/// The values of each option, in the order of the file.
#[derive(Clone, Debug, Default)]
pub(super) struct Choices(Vec<(String, Vec<OptionValue>)>);

impl Choices {
    fn add(&mut self, name: &str, value: &OptionValue) {
        let known = self.0.iter_mut().find(|(known, _)| known == name);
        match known {
            Some((_, values)) if values.contains(value) => {}
            Some((_, values)) => values.push(value.clone()),
            None => self.0.push((name.to_owned(), vec![value.clone()])),
        }
    }

    pub(super) fn combinations(&self) -> Vec<Options> {
        let mut combinations = vec![Options::new()];
        for (name, values) in &self.0 {
            let extended = combinations.iter().flat_map(|options| {
                values.iter().map(|value| {
                    let mut options = options.clone();
                    options.insert(name.clone(), value.clone());
                    options
                })
            });
            combinations = extended.collect();
        }
        combinations
    }
}

#[derive(Clone, Debug)]
pub(super) enum CellProperty {
    Forbid,
    AddressBits(u32),
    Widths(Widths),
    Cost(f64),
    WidthScale(Option<f64>),
    Byte(u32),
    Contents(bool),
    Port(PortDefinition),
}

#[derive(Clone, Debug)]
pub(super) struct PortDefinition {
    pub(super) kind: PortKind,
    pub(super) names: Vec<String>,
    pub(super) choices: Choices,
    pub(super) properties: Vec<Property<PortProperty>>,
}

#[derive(Clone, Debug)]
pub(super) enum PortProperty {
    Forbid,
    Clock {
        edge: ClockEdge,
        name: Option<String>,
    },
    ClockEnable,
    SeparateByteEnables,
    Width(PortWidths),
    ReadEnable,
    ReadDuringWrite(ReadDuringWrite),
    InitialRead(ResetValue),
    AsyncReset(ResetValue),
    SyncReset(Option<SyncReset>),
    Priority(Vec<String>),
    Transparency(Transparency<String>),
    Optional,
    OptionalWrite,
}

/// The widths that a port can take. An empty list means all widths of the cell.
#[derive(Clone, Debug)]
pub(super) struct PortWidths {
    pub(super) tied: bool,
    pub(super) write: Vec<u32>,
    pub(super) read: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Library,
    Cell,
    Port,
}

impl Level {
    fn describe(self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::Cell => "ram",
            Self::Port => "port",
        }
    }
}

type Word<'t> = (&'t str, usize);

pub(super) struct Parser<'t> {
    path: &'t Path,
    words: Vec<Word<'t>>,
    next: usize,
    conditions: &'t BTreeSet<String>,
    tested: &'t mut BTreeSet<String>,
    is_active: bool,
    options: Vec<(String, OptionValue)>,
    choices: Choices,
    properties: Vec<Property<CellProperty>>,
    port_options: Vec<(String, OptionValue)>,
    port: Option<PortDefinition>,
    cells: Vec<MemoryCell>,
}

type Parsed<T> = Result<T, TechnologyError>;

fn words(text: &str) -> Vec<Word<'_>> {
    let mut words = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line_words = line.split_whitespace();
        for word in line_words.take_while(|word| !word.starts_with('#')) {
            let (word, end) = match word.strip_suffix(';') {
                Some(word) => (word, Some(";")),
                None => (word, None),
            };
            let parts = [Some(word).filter(|word| !word.is_empty()), end];
            words.extend(parts.into_iter().flatten().map(|part| (part, index + 1)));
        }
    }
    words
}

impl<'t> Parser<'t> {
    pub(super) fn new(
        path: &'t Path,
        text: &'t str,
        conditions: &'t BTreeSet<String>,
        tested: &'t mut BTreeSet<String>,
    ) -> Self {
        Self {
            path,
            words: words(text),
            next: 0,
            conditions,
            tested,
            is_active: true,
            options: Vec::new(),
            choices: Choices::default(),
            properties: Vec::new(),
            port_options: Vec::new(),
            port: None,
            cells: Vec::new(),
        }
    }

    pub(super) fn cells(mut self) -> Parsed<Vec<MemoryCell>> {
        while self.peek().is_some() {
            self.item(Level::Library)?;
        }
        Ok(self.cells)
    }

    fn peek(&self) -> Option<&'t str> {
        self.words.get(self.next).map(|(word, _)| *word)
    }

    /// The line of the last word that was taken.
    fn line(&self) -> usize {
        let last = self.words.get(self.next.saturating_sub(1));
        last.map_or(1, |(_, line)| *line)
    }

    fn error(&self, complaint: String) -> TechnologyError {
        TechnologyError::MemoryLibrary {
            path: self.path.to_owned(),
            line: self.line(),
            complaint,
        }
    }

    fn take(&mut self) -> Parsed<&'t str> {
        let word = self.peek().ok_or_else(|| {
            self.error("The file ends inside of a block. Close the block.".to_owned())
        })?;
        self.next += 1;
        Ok(word)
    }

    fn takes(&mut self, word: &str) -> bool {
        let found = self.peek() == Some(word);
        self.next += usize::from(found);
        found
    }

    fn end(&mut self, property: &str) -> Parsed<()> {
        match self.take()? {
            ";" => Ok(()),
            word => Err(self.error(format!(
                "`{property}` does not take `{word}` here. End the property with `;`."
            ))),
        }
    }

    /// Takes one of the words in `known`.
    fn choice<T: Clone>(&mut self, property: &str, known: &[(&str, T)]) -> Parsed<T> {
        let word = self.take()?;
        let value = known.iter().find(|(name, _)| *name == word);
        value.map(|(_, value)| value.clone()).ok_or_else(|| {
            let names: Vec<_> = known.iter().map(|(name, _)| format!("`{name}`")).collect();
            self.error(format!(
                "`{property}` does not support `{word}`. Use {}.",
                names.join(", ")
            ))
        })
    }

    fn number<T: FromStr>(&mut self, property: &str) -> Parsed<T> {
        let word = self.take()?;
        word.parse().map_err(|_| {
            self.error(format!(
                "`{property}` needs a number and `{word}` is none. Write a decimal number."
            ))
        })
    }

    fn positive(&mut self, property: &str) -> Parsed<u32> {
        match self.number(property)? {
            0 => Err(self.error(format!(
                "`{property}` cannot be 0. Write a positive number."
            ))),
            number => Ok(number),
        }
    }

    fn at_number(&self) -> bool {
        let first = self.peek().and_then(|word| word.chars().next());
        first.is_some_and(|first| first.is_ascii_digit())
    }

    fn at_text(&self) -> bool {
        self.peek().is_some_and(|word| word.starts_with('"'))
    }

    fn text(&mut self, property: &str) -> Parsed<String> {
        let word = self.take()?;
        let text = word
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'));
        text.map(str::to_owned).ok_or_else(|| {
            self.error(format!(
                "`{property}` needs a string and `{word}` is none. Write it in quotation marks, without a space."
            ))
        })
    }

    fn texts(&mut self, property: &str) -> Parsed<Vec<String>> {
        let mut texts = vec![self.text(property)?];
        while self.at_text() {
            texts.push(self.text(property)?);
        }
        Ok(texts)
    }

    fn widths(&mut self, property: &str) -> Parsed<Vec<u32>> {
        let mut widths = Vec::new();
        while self.at_number() {
            widths.push(self.positive(property)?);
        }
        Ok(widths)
    }

    fn some_widths(&mut self, property: &str) -> Parsed<Vec<u32>> {
        let widths = self.widths(property)?;
        match widths.is_empty() {
            true => Err(self.error(format!("`{property}` lists no width. Add one."))),
            false => Ok(widths),
        }
    }

    fn block(&mut self, level: Level) -> Parsed<()> {
        if !self.takes("{") {
            return self.item(level);
        }
        while !self.takes("}") {
            self.item(level)?;
        }
        Ok(())
    }

    fn item(&mut self, level: Level) -> Parsed<()> {
        let property = self.take()?;
        match (property, level) {
            ("ifdef" | "ifndef", _) => self.conditional(level, property == "ifdef"),
            ("ram", Level::Library) => self.cell(),
            ("option", Level::Cell | Level::Port) => {
                let (name, value) = self.option(property)?;
                if self.is_active {
                    self.choices.add(&name, &value);
                }
                self.options.push((name, value));
                self.block(level)?;
                self.options.pop();
                Ok(())
            }
            ("portoption", Level::Port) => {
                let (name, value) = self.option(property)?;
                if let Some(port) = self.port.as_mut().filter(|_| self.is_active) {
                    port.choices.add(&name, &value);
                }
                self.port_options.push((name, value));
                self.block(level)?;
                self.port_options.pop();
                Ok(())
            }
            (_, Level::Cell) => self.cell_property(property),
            (_, Level::Port) => self.port_property(property),
            (_, Level::Library) => Err(self.unknown(property, level)),
        }
    }

    fn unknown(&self, property: &str, level: Level) -> TechnologyError {
        self.error(format!(
            "`{property}` is not a supported {} property. Remove it or correct its name.",
            level.describe()
        ))
    }

    fn conditional(&mut self, level: Level, needs_condition: bool) -> Parsed<()> {
        let name = self.take()?;
        self.tested.insert(name.to_owned());
        let holds = self.conditions.contains(name) == needs_condition;
        let was_active = self.is_active;
        self.is_active = was_active && holds;
        self.block(level)?;
        if self.takes("else") {
            self.is_active = was_active && !holds;
            self.block(level)?;
        }
        self.is_active = was_active;
        Ok(())
    }

    fn option(&mut self, property: &str) -> Parsed<(String, OptionValue)> {
        let name = self.text(property)?;
        let value = match self.at_text() {
            true => OptionValue::Text(self.text(property)?),
            false => OptionValue::Integer(self.number(property)?),
        };
        Ok((name, value))
    }

    fn cell(&mut self) -> Parsed<()> {
        let line = self.line();
        self.choice("ram", &[("distributed", ()), ("block", ()), ("huge", ())])?;
        let name = self.take()?;
        if !name.starts_with('$') {
            return Err(self.error(format!(
                "`{name}` is not the name of a generic cell. Start it with `$`."
            )));
        }
        self.block(Level::Cell)?;
        let choices = std::mem::take(&mut self.choices);
        let properties = std::mem::take(&mut self.properties);
        if self.is_active {
            let definition = super::Definition {
                path: self.path,
                line,
                name,
                properties: &properties,
            };
            self.cells.extend(definition.cells(&choices)?);
        }
        Ok(())
    }

    fn cell_property(&mut self, property: &str) -> Parsed<()> {
        let line = self.line();
        let value = match property {
            "forbid" => CellProperty::Forbid,
            "abits" => CellProperty::AddressBits(self.number(property)?),
            "width" => CellProperty::Widths(Widths {
                steps: vec![self.positive(property)?],
                mode: WidthMode::Fixed,
            }),
            "widths" => CellProperty::Widths(self.cell_widths(property)?),
            "cost" => CellProperty::Cost(self.number(property)?),
            "widthscale" => CellProperty::WidthScale(match self.at_number() {
                true => Some(self.number(property)?),
                false => None,
            }),
            "byte" => CellProperty::Byte(self.positive(property)?),
            "init" => CellProperty::Contents(self.choice(
                property,
                &[
                    ("none", false),
                    ("zero", false),
                    ("any", true),
                    ("no_undef", true),
                ],
            )?),
            "prune_rom" => return self.end(property),
            "resource" => {
                self.text(property)?;
                if self.at_number() {
                    self.positive(property)?;
                }
                return self.end(property);
            }
            "style" => {
                self.texts(property)?;
                return self.end(property);
            }
            "port" => return self.port(line),
            _ => return Err(self.unknown(property, Level::Cell)),
        };
        self.end(property)?;
        self.keep(value, line);
        Ok(())
    }

    fn keep(&mut self, value: CellProperty, line: usize) {
        if self.is_active {
            self.properties.push(Property {
                value,
                options: self.options.iter().cloned().collect(),
                line,
            });
        }
    }

    fn cell_widths(&mut self, property: &str) -> Parsed<Widths> {
        let steps = self.some_widths(property)?;
        if let Some(pair) = steps.windows(2).find(|pair| pair[1] < 2 * pair[0]) {
            return Err(self.error(format!(
                "`{property}` steps from {} to {}. Make each width at least twice the one before.",
                pair[0], pair[1]
            )));
        }
        let mode = self.choice(
            property,
            &[
                ("global", WidthMode::Global),
                ("per_port", WidthMode::PerPort),
            ],
        )?;
        Ok(Widths { steps, mode })
    }

    fn port(&mut self, line: usize) -> Parsed<()> {
        let kind = self.choice(
            "port",
            &[
                ("ar", PortKind::AsyncRead),
                ("sr", PortKind::SyncRead),
                ("sw", PortKind::SyncWrite),
                ("arsw", PortKind::AsyncReadSyncWrite),
                ("srsw", PortKind::SyncReadSyncWrite),
            ],
        )?;
        self.port = Some(PortDefinition {
            kind,
            names: self.texts("port")?,
            choices: Choices::default(),
            properties: Vec::new(),
        });
        self.block(Level::Port)?;
        if let Some(port) = self.port.take() {
            self.keep(CellProperty::Port(port), line);
        }
        Ok(())
    }

    fn port_property(&mut self, property: &str) -> Parsed<()> {
        let line = self.line();
        let kind = self.port.as_ref().map(|port| port.kind);
        let kind = kind.expect("a port property is inside of a port");
        self.check_kind(property, kind)?;
        let value = match property {
            "forbid" => PortProperty::Forbid,
            "clock" => PortProperty::Clock {
                edge: self.choice(
                    property,
                    &[
                        ("anyedge", ClockEdge::Any),
                        ("posedge", ClockEdge::Rising),
                        ("negedge", ClockEdge::Falling),
                    ],
                )?,
                name: match self.at_text() {
                    true => Some(self.text(property)?),
                    false => None,
                },
            },
            "clken" => PortProperty::ClockEnable,
            "wrbe_separate" => PortProperty::SeparateByteEnables,
            "width" => PortProperty::Width(self.port_widths(property, kind)?),
            "rden" => PortProperty::ReadEnable,
            "rdwr" => PortProperty::ReadDuringWrite(self.choice(
                property,
                &[
                    ("undefined", ReadDuringWrite::Undefined),
                    ("no_change", ReadDuringWrite::NoChange),
                    ("new", ReadDuringWrite::New),
                    ("old", ReadDuringWrite::Old),
                    ("new_only", ReadDuringWrite::NewOnly),
                ],
            )?),
            "rdinit" => PortProperty::InitialRead(self.choice(property, &RESET_VALUES[..4])?),
            "rdarst" => PortProperty::AsyncReset(self.choice(property, &RESET_VALUES)?),
            "rdsrst" => PortProperty::SyncReset(self.sync_reset(property)?),
            "wrprio" => PortProperty::Priority(self.texts(property)?),
            "wrtrans" => PortProperty::Transparency(Transparency {
                target: match self.takes("all") {
                    true => TransparencyTarget::All,
                    false => TransparencyTarget::Group(self.text(property)?),
                },
                reads_new: self.choice(property, &[("new", true), ("old", false)])?,
            }),
            "optional" => PortProperty::Optional,
            "optional_rw" => PortProperty::OptionalWrite,
            _ => return Err(self.unknown(property, Level::Port)),
        };
        self.end(property)?;
        let options = self.options.iter().chain(&self.port_options).cloned();
        if let Some(port) = self.port.as_mut().filter(|_| self.is_active) {
            port.properties.push(Property {
                value,
                options: options.collect(),
                line,
            });
        }
        Ok(())
    }

    fn check_kind(&self, property: &str, kind: PortKind) -> Parsed<()> {
        let (fits, needed) = match property {
            "clock" | "clken" => (kind.is_clocked(), "a clocked port"),
            "wrbe_separate" | "wrprio" | "wrtrans" => (kind.writes(), "a write port"),
            "rden" | "rdinit" | "rdarst" | "rdsrst" => {
                (kind.reads_synchronously(), "a synchronous read port")
            }
            "rdwr" => (
                kind == PortKind::SyncReadSyncWrite,
                "a synchronous read and write port",
            ),
            _ => (true, ""),
        };
        match fits {
            true => Ok(()),
            false => Err(self.error(format!(
                "`{property}` needs {needed}. Remove it or change the kind of the port."
            ))),
        }
    }

    fn port_widths(&mut self, property: &str, kind: PortKind) -> Parsed<PortWidths> {
        let sides = ["tied", "mix", "rd", "wr"];
        let side = self.peek().filter(|word| sides.contains(word));
        if side.is_some() && !(kind.reads() && kind.writes()) {
            return Err(self.error(format!(
                "`{property}` separates reading from writing on a port that does one of them. List the widths alone."
            )));
        }
        self.next += usize::from(side.is_some());
        let other = match side {
            Some("rd") => "wr",
            _ => "rd",
        };
        let first = match side {
            Some("tied" | "mix") => self.widths(property)?,
            _ => self.some_widths(property)?,
        };
        let second = match side {
            Some("rd" | "wr") => {
                self.choice(property, &[(other, ())])?;
                self.some_widths(property)?
            }
            _ => first.clone(),
        };
        let (write, read) = match side {
            Some("rd") => (second, first),
            _ => (first, second),
        };
        Ok(PortWidths {
            tied: matches!(side, None | Some("tied")),
            write,
            read,
        })
    }

    fn sync_reset(&mut self, property: &str) -> Parsed<Option<SyncReset>> {
        let value = self.choice(property, &RESET_VALUES)?;
        if value == ResetValue::None {
            return Ok(None);
        }
        Ok(Some(SyncReset {
            value,
            gate: self.choice(
                property,
                &[
                    ("ungated", ResetGate::None),
                    ("gated_clken", ResetGate::ClockEnable),
                    ("gated_rden", ResetGate::ReadEnable),
                ],
            )?,
            blocks_write: self.takes("block_wr"),
        }))
    }
}

const RESET_VALUES: [(&str, ResetValue); 5] = [
    ("none", ResetValue::None),
    ("zero", ResetValue::Zero),
    ("any", ResetValue::Any),
    ("no_undef", ResetValue::Any),
    ("init", ResetValue::Initial),
];
