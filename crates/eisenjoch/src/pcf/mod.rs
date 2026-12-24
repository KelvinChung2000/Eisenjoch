//! FABulous physical constraints, the command set of upstream nextpnr's viaduct FABulous `pcf.cc`.
//! [`parse`] turns the text into typed [`Command`]s without a chipdb, so a malformed file fails
//! before any design state changes; [`apply`] then resolves names against the context.

mod apply;

pub use apply::{apply, Applied, ApplyError, ApplyFault, Element};

use regex::Regex;
use thiserror::Error;

/// One command and the line it starts on.
#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    pub line: usize,
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Constrain the IO cell behind top-level port `port` to BEL `pin`.
    SetIo {
        port: String,
        pin: String,
    },
    SetCell {
        cell: String,
        bel: String,
    },
    SetFrequency {
        net: String,
        mhz: f64,
    },
    SetPseudoPlug {
        plug: String,
        ports: Vec<PlugPort>,
        arcs: Vec<PlugArc>,
    },
    ProhibitBel(NamePattern),
    ProhibitWire(NamePattern),
    ProhibitPip(NamePattern),
}

/// A region-plug port bound straight to a routing wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlugPort {
    pub port: String,
    pub wire: String,
}

/// A region-plug delay from `from` to `to`, in ns.
#[derive(Debug, Clone, PartialEq)]
pub struct PlugArc {
    pub from: String,
    pub to: String,
    pub min_ns: f64,
    pub max_ns: f64,
}

/// A regular expression that must match a whole resource name.
#[derive(Debug, Clone)]
pub struct NamePattern {
    pub source: String,
    anchored: Regex,
}

impl NamePattern {
    fn new(source: &str) -> Result<Self, ParseFault> {
        let anchored =
            Regex::new(&format!("^(?:{source})$")).map_err(|error| ParseFault::Pattern {
                pattern: source.to_owned(),
                message: error.to_string(),
            })?;
        Ok(Self {
            source: source.to_owned(),
            anchored,
        })
    }

    pub fn matches(&self, name: &str) -> bool {
        self.anchored.is_match(name)
    }
}

impl PartialEq for NamePattern {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("PCF line {line}: {fault}")]
pub struct ParseError {
    pub line: usize,
    pub fault: ParseFault,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseFault {
    #[error("unsupported command '{0}'")]
    UnknownCommand(String),
    #[error("{command} takes {expected} positional arguments, got {found}")]
    Arity {
        command: &'static str,
        expected: usize,
        found: usize,
    },
    #[error("{command} has no option '{flag}'")]
    UnknownFlag { command: &'static str, flag: String },
    #[error("option '--{0}' needs at least one value")]
    MissingFlagValue(&'static str),
    #[error("frequency '{0}' is not a positive number of MHz")]
    Frequency(String),
    #[error("port mapping '{0}' is not <port>:<wire>")]
    PortMapping(String),
    #[error("timing arc '{0}' is not <port-in>:<port-out>:<min-ns>:<max-ns> with 0 <= min <= max")]
    TimingArc(String),
    #[error("pattern '{pattern}' is not a regular expression: {message}")]
    Pattern { pattern: String, message: String },
    #[error("the file ends inside a command continued with '\\'")]
    UnterminatedContinuation,
}

/// Parse PCF text: `#` starts a comment, a trailing `\` joins the next line, and fields split on
/// whitespace. Fails on the first malformed command, naming the line it starts on.
pub fn parse(text: &str) -> Result<Vec<Located>, ParseError> {
    let mut commands = Vec::new();
    let mut pending: Option<(usize, String)> = None;
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let content = raw.split('#').next().unwrap_or_default().trim_end();
        let (content, continues) = match content.strip_suffix('\\') {
            Some(head) => (head.trim_end(), true),
            None => (content, false),
        };
        let (start, mut joined) = pending.take().unwrap_or((line, String::new()));
        if !joined.is_empty() && !content.is_empty() {
            joined.push(' ');
        }
        joined.push_str(content);
        if continues {
            pending = Some((start, joined));
            continue;
        }
        let words: Vec<&str> = joined.split_whitespace().collect();
        if let Some((&name, args)) = words.split_first() {
            let command =
                parse_command(name, args).map_err(|fault| ParseError { line: start, fault })?;
            commands.push(Located {
                line: start,
                command,
            });
        }
    }
    match pending {
        Some((line, _)) => Err(ParseError {
            line,
            fault: ParseFault::UnterminatedContinuation,
        }),
        None => Ok(commands),
    }
}

fn parse_command(name: &str, args: &[&str]) -> Result<Command, ParseFault> {
    Ok(match name {
        "set_io" => {
            let [port, pin] = positional("set_io", args)?;
            Command::SetIo { port, pin }
        }
        "set_cell" => {
            let [cell, bel] = positional("set_cell", args)?;
            Command::SetCell { cell, bel }
        }
        "set_frequency" => {
            let [net, mhz] = positional("set_frequency", args)?;
            let frequency = mhz
                .parse::<f64>()
                .ok()
                .filter(|mhz| mhz.is_finite() && *mhz > 0.0)
                .ok_or(ParseFault::Frequency(mhz))?;
            Command::SetFrequency {
                net,
                mhz: frequency,
            }
        }
        "set_pseudo_plug" => parse_pseudo_plug(args)?,
        "prohibit_bel" => Command::ProhibitBel(pattern("prohibit_bel", args)?),
        "prohibit_wire" => Command::ProhibitWire(pattern("prohibit_wire", args)?),
        "prohibit_pip" => Command::ProhibitPip(pattern("prohibit_pip", args)?),
        other => return Err(ParseFault::UnknownCommand(other.to_owned())),
    })
}

fn positional<const N: usize>(
    command: &'static str,
    args: &[&str],
) -> Result<[String; N], ParseFault> {
    if let Some(flag) = args.iter().find(|arg| arg.starts_with("--")) {
        return Err(ParseFault::UnknownFlag {
            command,
            flag: (*flag).to_owned(),
        });
    }
    let owned: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
    owned
        .try_into()
        .map_err(|found: Vec<String>| ParseFault::Arity {
            command,
            expected: N,
            found: found.len(),
        })
}

fn pattern(command: &'static str, args: &[&str]) -> Result<NamePattern, ParseFault> {
    let [source] = positional(command, args)?;
    NamePattern::new(&source)
}

#[derive(Debug, Clone, Copy)]
enum PlugFlag {
    Port,
    Timing,
}

impl PlugFlag {
    fn name(self) -> &'static str {
        match self {
            Self::Port => "port",
            Self::Timing => "timing",
        }
    }
}

fn parse_pseudo_plug(args: &[&str]) -> Result<Command, ParseFault> {
    let mut plug = Vec::new();
    let mut ports = Vec::new();
    let mut arcs = Vec::new();
    let mut open: Option<(PlugFlag, usize)> = None;
    let mut push = |flag: PlugFlag, value: &str| -> Result<(), ParseFault> {
        match flag {
            PlugFlag::Port => ports.push(plug_port(value)?),
            PlugFlag::Timing => arcs.push(plug_arc(value)?),
        }
        Ok(())
    };
    for &arg in args {
        let Some(option) = arg.strip_prefix("--") else {
            match &mut open {
                Some((flag, values)) => {
                    push(*flag, arg)?;
                    *values += 1;
                }
                None => plug.push(arg),
            }
            continue;
        };
        if let Some((flag, 0)) = open {
            return Err(ParseFault::MissingFlagValue(flag.name()));
        }
        let (name, value) = option
            .split_once('=')
            .map_or((option, None), |(n, v)| (n, Some(v)));
        let flag = match name {
            "port" => PlugFlag::Port,
            "timing" => PlugFlag::Timing,
            _ => {
                return Err(ParseFault::UnknownFlag {
                    command: "set_pseudo_plug",
                    flag: arg.to_owned(),
                })
            }
        };
        if let Some(value) = value {
            push(flag, value)?;
        }
        open = Some((flag, usize::from(value.is_some())));
    }
    if let Some((flag, 0)) = open {
        return Err(ParseFault::MissingFlagValue(flag.name()));
    }
    let [plug] = positional("set_pseudo_plug", &plug)?;
    Ok(Command::SetPseudoPlug { plug, ports, arcs })
}

fn plug_port(mapping: &str) -> Result<PlugPort, ParseFault> {
    match mapping.split_once(':') {
        Some((port, wire)) if !port.is_empty() && !wire.is_empty() => Ok(PlugPort {
            port: port.to_owned(),
            wire: wire.to_owned(),
        }),
        _ => Err(ParseFault::PortMapping(mapping.to_owned())),
    }
}

fn plug_arc(spec: &str) -> Result<PlugArc, ParseFault> {
    let fault = || ParseFault::TimingArc(spec.to_owned());
    let [from, to, min, max]: [&str; 4] = spec
        .split(':')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| fault())?;
    let delay = |text: &str| {
        text.parse::<f64>()
            .ok()
            .filter(|ns| ns.is_finite() && *ns >= 0.0)
    };
    match (delay(min), delay(max)) {
        (Some(min_ns), Some(max_ns)) if min_ns <= max_ns && !from.is_empty() && !to.is_empty() => {
            Ok(PlugArc {
                from: from.to_owned(),
                to: to.to_owned(),
                min_ns,
                max_ns,
            })
        }
        _ => Err(fault()),
    }
}
