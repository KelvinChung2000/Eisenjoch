use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use super::attributes::Role;
use super::TechnologyError;

const SPECIAL: &str = "_TECHMAP_";

/// A Verilog file of a technology, with the headers of the modules that it defines.
/// slang reads the bodies.
#[derive(Clone, Debug)]
pub(crate) struct MapFile {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) defines: BTreeMap<String, String>,
    pub(crate) modules: Vec<ModuleHeader>,
}

#[derive(Clone, Debug)]
pub(crate) struct ModuleHeader {
    pub(crate) name: String,
    /// The bytes of the name in the text, with the backslash of an escaped name.
    pub(crate) name_range: Range<usize>,
    /// The bytes from `module` to the end of the port list.
    interface_range: Range<usize>,
    pub(crate) attributes: Vec<Attribute>,
    pub(crate) ports: Vec<PortHeader>,
    pub(crate) parameters: Vec<String>,
    /// The identifiers in the module that start with `_TECHMAP_`.
    pub(crate) specials: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attribute {
    pub(crate) name: String,
    pub(crate) value: Option<AttributeValue>,
    pub(crate) line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AttributeValue {
    Text(String),
    /// What the file has in the place of a text, such as a number.
    Expression(String),
}

#[derive(Clone, Debug)]
pub(crate) struct PortHeader {
    pub(crate) name: String,
    /// The direction and the ranges in the port list, without spaces between their tokens.
    pub(crate) shape: String,
    pub(crate) attributes: Vec<Attribute>,
}

impl MapFile {
    pub(crate) fn read(
        path: PathBuf,
        defines: BTreeMap<String, String>,
        role: Role,
    ) -> Result<Self, TechnologyError> {
        let text = std::fs::read_to_string(&path).map_err(|source| TechnologyError::Read {
            path: path.clone(),
            source,
        })?;
        let tokens = Lexer::new(&path, &text, &defines).tokens()?;
        let modules = Headers {
            path: &path,
            text: &text,
            tokens: &tokens,
            next: 0,
        }
        .modules()?;
        role.check(&path, &modules)?;
        Ok(Self {
            path,
            text,
            defines,
            modules,
        })
    }

    /// The text with its macros, where some of the modules have other names.
    pub(crate) fn text_with_names<'n>(
        &self,
        names: impl Iterator<Item = (&'n ModuleHeader, &'n str)>,
    ) -> String {
        let mut names: Vec<_> = names.collect();
        names.sort_by_key(|(header, _)| std::cmp::Reverse(header.name_range.start));
        let mut text = self.text.clone();
        for (header, name) in names {
            text.replace_range(header.name_range.clone(), name);
        }
        format!(
            "{}`line 1 \"{}\" 0\n{text}",
            self.macros(),
            self.path.display()
        )
    }

    /// The declaration of one of the modules without its body.
    pub(crate) fn black_box(&self, header: &ModuleHeader) -> String {
        let interface = &self.text[header.interface_range.clone()];
        format!("{}(* blackbox *) {interface}; endmodule\n", self.macros())
    }

    fn macros(&self) -> String {
        let defines = self.defines.iter();
        let defines = defines.map(|(name, value)| format!("`define {name} {value}\n"));
        defines.collect::<Vec<_>>().concat()
    }
}

impl ModuleHeader {
    pub(crate) fn port(&self, name: &str) -> Option<&PortHeader> {
        self.ports.iter().find(|port| port.name == name)
    }

    pub(crate) fn ports_with<'h>(
        &'h self,
        attribute: &'h str,
    ) -> impl Iterator<Item = &'h str> + 'h {
        let ports = self.ports.iter();
        let marked = ports.filter(move |port| port.has(attribute));
        marked.map(|port| port.name.as_str())
    }
}

impl PortHeader {
    pub(crate) fn has(&self, attribute: &str) -> bool {
        self.attributes.iter().any(|known| known.name == attribute)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'t> {
    /// A keyword, a simple identifier or the letters of a number.
    Word(&'t str),
    Escaped(&'t str),
    Text(&'t str),
    OpenAttribute,
    CloseAttribute,
    Symbol(char),
}

impl<'t> Token<'t> {
    fn identifier(self) -> Option<&'t str> {
        match self {
            Self::Word(name) | Self::Escaped(name) => Some(name),
            _ => None,
        }
    }
}

type Spanned<'t> = (Token<'t>, Range<usize>);

struct Conditional {
    is_active: bool,
    had_active: bool,
    parent_is_active: bool,
}

struct Lexer<'t> {
    path: &'t Path,
    text: &'t str,
    at: usize,
    defined: HashSet<&'t str>,
    conditionals: Vec<Conditional>,
}

impl<'t> Lexer<'t> {
    fn new(path: &'t Path, text: &'t str, defines: &'t BTreeMap<String, String>) -> Self {
        Self {
            path,
            text,
            at: 0,
            defined: defines.keys().map(String::as_str).collect(),
            conditionals: Vec::new(),
        }
    }

    fn rest(&self) -> &'t str {
        &self.text[self.at..]
    }

    fn error(&self, at: usize, complaint: &'static str) -> TechnologyError {
        TechnologyError::Verilog {
            path: self.path.to_owned(),
            line: line_of(self.text, at),
            complaint,
        }
    }

    fn is_active(&self) -> bool {
        self.conditionals.last().is_none_or(|last| last.is_active)
    }

    /// Takes everything up to and with `end`.
    fn take_past(
        &mut self,
        end: &str,
        complaint: &'static str,
    ) -> Result<&'t str, TechnologyError> {
        let rest = self.rest();
        let length = rest
            .find(end)
            .ok_or_else(|| self.error(self.at, complaint))?;
        self.at += length + end.len();
        Ok(&rest[..length])
    }

    fn take_line(&mut self) -> &'t str {
        let rest = self.rest();
        let length = rest.find('\n').unwrap_or(rest.len());
        self.at += length;
        &rest[..length]
    }

    fn take_while(&mut self, accepts: impl Fn(char) -> bool) -> &'t str {
        let rest = self.rest();
        let length = rest.find(|next| !accepts(next)).unwrap_or(rest.len());
        self.at += length;
        &rest[..length]
    }

    fn tokens(mut self) -> Result<Vec<Spanned<'t>>, TechnologyError> {
        let mut tokens = Vec::new();
        while let Some(first) = self.rest().chars().next() {
            let start = self.at;
            let token = self.token(first)?;
            if let Some(token) = token.filter(|_| self.is_active()) {
                tokens.push((token, start..self.at));
            }
        }
        match self.conditionals.is_empty() {
            true => Ok(tokens),
            false => Err(self.error(self.at, "An `ifdef has no `endif. Add it.")),
        }
    }

    fn token(&mut self, first: char) -> Result<Option<Token<'t>>, TechnologyError> {
        let rest = self.rest();
        if rest.starts_with("//") {
            self.take_line();
            return Ok(None);
        }
        if rest.starts_with("/*") {
            self.at += 2;
            self.take_past("*/", "A comment has no end. Close it with */.")?;
            return Ok(None);
        }
        if rest.starts_with("(*") && !rest[2..].trim_start().starts_with(')') {
            self.at += 2;
            return Ok(Some(Token::OpenAttribute));
        }
        if rest.starts_with("*)") {
            self.at += 2;
            return Ok(Some(Token::CloseAttribute));
        }
        let is_word = |next: char| next.is_ascii_alphanumeric() || next == '_' || next == '$';
        Ok(match first {
            '`' => {
                self.at += 1;
                let start = self.at;
                let directive = self.take_while(is_word);
                self.direct(directive, start)?;
                None
            }
            '\\' => {
                self.at += 1;
                Some(Token::Escaped(
                    self.take_while(|next| !next.is_ascii_whitespace()),
                ))
            }
            '"' => {
                self.at += 1;
                Some(Token::Text(self.take_past(
                    "\"",
                    "A string has no end. Close it with a quotation mark.",
                )?))
            }
            _ if first.is_whitespace() => {
                self.take_while(char::is_whitespace);
                None
            }
            _ if is_word(first) => Some(Token::Word(self.take_while(is_word))),
            _ => {
                self.at += first.len_utf8();
                Some(Token::Symbol(first))
            }
        })
    }

    fn direct(&mut self, directive: &str, start: usize) -> Result<(), TechnologyError> {
        let orphan = "This directive has no `ifdef. Remove it or add the `ifdef.";
        match directive {
            "ifdef" | "ifndef" => {
                let is_defined = self.takes_defined_name();
                let parent_is_active = self.is_active();
                let is_active = parent_is_active && is_defined == (directive == "ifdef");
                self.conditionals.push(Conditional {
                    is_active,
                    had_active: is_active,
                    parent_is_active,
                });
            }
            "elsif" | "else" => {
                let holds = directive == "else" || self.takes_defined_name();
                let orphan = self.error(start, orphan);
                let last = self.conditionals.last_mut().ok_or(orphan)?;
                last.is_active = last.parent_is_active && holds && !last.had_active;
                last.had_active |= last.is_active;
            }
            "endif" => {
                let orphan = self.error(start, orphan);
                self.conditionals.pop().ok_or(orphan)?;
            }
            "define" => {
                let name = self.macro_name();
                if self.is_active() {
                    self.defined.insert(name);
                }
                while self.take_line().ends_with('\\') {
                    self.at += 1;
                }
            }
            "undef" => {
                let name = self.macro_name();
                if self.is_active() {
                    self.defined.remove(name);
                }
            }
            "include" if self.is_active() => {
                return Err(self.error(
                    start,
                    "A map file cannot include another file. List both files in the manifest.",
                ));
            }
            "default_nettype" | "timescale" | "include" => {
                self.take_line();
            }
            _ => {}
        }
        Ok(())
    }

    fn takes_defined_name(&mut self) -> bool {
        let name = self.macro_name();
        self.defined.contains(name)
    }

    fn macro_name(&mut self) -> &'t str {
        self.take_while(|next| next == ' ' || next == '\t');
        self.take_while(|next| next.is_ascii_alphanumeric() || next == '_' || next == '$')
    }
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

struct Headers<'t> {
    path: &'t Path,
    text: &'t str,
    tokens: &'t [Spanned<'t>],
    next: usize,
}

impl<'t> Headers<'t> {
    fn take(&mut self) -> Option<Token<'t>> {
        let (token, _) = self.tokens.get(self.next)?;
        self.next += 1;
        Some(*token)
    }

    fn peek(&self) -> Option<Token<'t>> {
        self.tokens.get(self.next).map(|(token, _)| *token)
    }

    fn error(&self, at: usize, complaint: &'static str) -> TechnologyError {
        TechnologyError::Verilog {
            path: self.path.to_owned(),
            line: line_of(self.text, at),
            complaint,
        }
    }

    fn modules(mut self) -> Result<Vec<ModuleHeader>, TechnologyError> {
        let mut modules = Vec::new();
        let mut attributes = Vec::new();
        while let Some(token) = self.take() {
            match token {
                Token::OpenAttribute => attributes.extend(self.attributes()),
                Token::Word("module") => {
                    modules.push(self.module(std::mem::take(&mut attributes))?);
                }
                _ => attributes.clear(),
            }
        }
        Ok(modules)
    }

    fn attributes(&mut self) -> Vec<Attribute> {
        let items = self.items(|token| token == Token::CloseAttribute);
        let attributes = items.into_iter();
        attributes
            .filter_map(|item| attribute(self.text, item))
            .collect()
    }

    /// Splits the tokens up to `ends` at the commas outside of brackets.
    fn items(&mut self, ends: impl Fn(Token<'t>) -> bool) -> Vec<&'t [Spanned<'t>]> {
        let mut items = Vec::new();
        let mut depth = 0_usize;
        let mut start = self.next;
        while let Some(token) = self.take() {
            if depth == 0 && ends(token) {
                break;
            }
            match token {
                Token::Symbol('(' | '[' | '{') | Token::OpenAttribute => depth += 1,
                Token::Symbol(')' | ']' | '}') | Token::CloseAttribute => {
                    depth = depth.saturating_sub(1);
                }
                Token::Symbol(',') if depth == 0 => {
                    items.push(&self.tokens[start..self.next - 1]);
                    start = self.next;
                }
                _ => {}
            }
        }
        items.push(&self.tokens[start..(self.next - 1).max(start)]);
        items
    }

    fn module(&mut self, attributes: Vec<Attribute>) -> Result<ModuleHeader, TechnologyError> {
        let start = self.tokens[self.next - 1].1.start;
        let nameless = || self.error(start, "A module has no name. Name it.");
        let (name, name_range) = self.tokens.get(self.next).ok_or_else(nameless)?;
        let mut header = ModuleHeader {
            name: name.identifier().ok_or_else(nameless)?.to_owned(),
            name_range: name_range.clone(),
            interface_range: start..start,
            attributes,
            ports: Vec::new(),
            parameters: Vec::new(),
            specials: BTreeSet::new(),
        };
        self.next += 1;
        let body = self.next;
        if self.peek() == Some(Token::Symbol('#')) {
            self.next += 2;
            let items = self.items(|token| token == Token::Symbol(')'));
            let mut is_local = false;
            let settable = items.into_iter().filter(|item| {
                match item.first() {
                    Some((Token::Word("localparam"), _)) => is_local = true,
                    Some((Token::Word("parameter"), _)) => is_local = false,
                    _ => {}
                }
                !is_local
            });
            header.parameters.extend(settable.filter_map(declared_name));
        }
        if self.peek() == Some(Token::Symbol('(')) {
            self.next += 1;
            let items = self.items(|token| token == Token::Symbol(')'));
            for item in items {
                let Some(mut port) = port(self.text, item) else {
                    continue;
                };
                if let (true, Some(before)) = (port.shape.is_empty(), header.ports.last()) {
                    port.shape.clone_from(&before.shape);
                }
                header.ports.push(port);
            }
        }
        header.interface_range.end = self.tokens[self.next - 1].1.end;
        let mut attributes = Vec::new();
        loop {
            let token = self.take().ok_or_else(|| {
                self.error(start, "This module has no end. Close it with endmodule.")
            })?;
            let is_end = |token| token == Token::Symbol(';');
            match token {
                Token::Word("endmodule") => break,
                Token::OpenAttribute => {
                    attributes.extend(self.attributes());
                    continue;
                }
                Token::Word("parameter") => {
                    let items = self.items(is_end);
                    header
                        .parameters
                        .extend(items.into_iter().filter_map(declared_name));
                }
                Token::Word("input" | "output" | "inout") => {
                    for name in self.items(is_end).into_iter().filter_map(declared_name) {
                        if let Some(port) = header.ports.iter_mut().find(|port| port.name == name) {
                            port.attributes.extend(attributes.iter().cloned());
                        }
                    }
                }
                _ => {}
            }
            attributes.clear();
        }
        let names = self.tokens[body..self.next].iter();
        header.specials = names
            .filter_map(|(token, _)| token.identifier())
            .filter(|name| name.starts_with(SPECIAL))
            .map(str::to_owned)
            .collect();
        Ok(header)
    }
}

fn attribute(text: &str, item: &[Spanned<'_>]) -> Option<Attribute> {
    let ((name, name_range), rest) = item.split_first()?;
    let value = match rest {
        [] => None,
        [_, (Token::Text(text), _)] => Some(AttributeValue::Text((*text).to_owned())),
        [(_, equals), ..] => {
            let (_, last) = rest.last().expect("the item has a value");
            let value = text[equals.end..last.end].trim();
            Some(AttributeValue::Expression(value.to_owned()))
        }
    };
    Some(Attribute {
        name: name.identifier()?.to_owned(),
        value,
        line: line_of(text, name_range.start),
    })
}

/// The last identifier outside of brackets and before the default value.
fn declared_name(item: &[Spanned<'_>]) -> Option<String> {
    let mut depth = 0_usize;
    let mut name = None;
    for (token, _) in item {
        match token {
            Token::Symbol('(' | '[' | '{') | Token::OpenAttribute => depth += 1,
            Token::Symbol(')' | ']' | '}') | Token::CloseAttribute => {
                depth = depth.saturating_sub(1);
            }
            Token::Symbol('=') if depth == 0 => break,
            Token::Word(word) | Token::Escaped(word) if depth == 0 => name = Some(*word),
            _ => {}
        }
    }
    name.map(str::to_owned)
}

fn port(text: &str, item: &[Spanned<'_>]) -> Option<PortHeader> {
    let name = declared_name(item)?;
    let mut attributes = Vec::new();
    let mut rest = item;
    while let [(Token::OpenAttribute, _), tail @ ..] = rest {
        let end = (tail.iter()).position(|(token, _)| *token == Token::CloseAttribute)?;
        let items = tail[..end].split(|(token, _)| *token == Token::Symbol(','));
        attributes.extend(items.filter_map(|item| attribute(text, item)));
        rest = &tail[end + 1..];
    }
    let mut end = rest.iter();
    let end = end.rposition(|(token, _)| token.identifier() == Some(&name))?;
    let tokens = rest[..end].iter();
    let tokens =
        tokens.filter(|(token, _)| !matches!(token, Token::Word("wire" | "reg" | "logic")));
    let shape = tokens.map(|(_, range)| &text[range.clone()]).collect();
    Some(PortHeader {
        name,
        shape,
        attributes,
    })
}
