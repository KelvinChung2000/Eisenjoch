use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter, Write};

use thiserror::Error;
use winnow::ascii::{dec_int, dec_uint, multispace1, till_line_ending};
use winnow::combinator::{
    alt, cut_err, delimited, dispatch, eof, fail, opt, peek, preceded, repeat, separated,
    separated_pair, terminated,
};
use winnow::error::{StrContext, StrContextValue};
use winnow::prelude::*;
use winnow::token::{any, take_while};
use winnow::LocatingSlice;

const NET: &str = "!pnr.net";

type Input<'t> = LocatingSlice<&'t str>;

/// The generic text form of MLIR breaks at a place in the file.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("line {line}, column {column} is not the generic form of a `pnr` op: {cause}. Print the file with `mlir-opt --irdl-file=pnr.irdl.mlir`.")]
pub struct SyntaxError {
    line: usize,
    column: usize,
    cause: String,
}

/// An attribute of MLIR that the `pnr` dialect uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Attribute {
    Text(String),
    Bits(String),
    Integer(i64),
    Index(i32),
    Flag(bool),
    List(Vec<Self>),
    Rectangle(Vec<i32>),
    Dictionary(Dictionary),
}

pub(super) type Dictionary = BTreeMap<String, Attribute>;

/// An op whose results are the values from `first_result` on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Op<V> {
    pub(super) name: String,
    pub(super) operands: Vec<V>,
    pub(super) results: Vec<V>,
    pub(super) attributes: Dictionary,
    pub(super) line: usize,
}

/// A value by its name in the text and its place in a pack such as `%0:2`.
pub(super) type ValueName<'t> = (&'t str, usize);

pub(super) fn parse(text: &str) -> Result<Vec<Op<ValueName<'_>>>, SyntaxError> {
    let parsed = file.parse(LocatingSlice::new(text));
    let mut ops = parsed.map_err(|error| {
        let before = &text[..error.char_span().start];
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        SyntaxError {
            line: before.matches('\n').count() + 1,
            column: before[line_start..].chars().count() + 1,
            cause: error.inner().to_string().replace('\n', ", "),
        }
    })?;
    let (mut line, mut at) = (1, 0);
    for op in &mut ops {
        line += text[at..op.line].matches('\n').count();
        at = op.line;
        op.line = line;
    }
    Ok(ops)
}

fn file<'t>(input: &mut Input<'t>) -> ModalResult<Vec<Op<ValueName<'t>>>> {
    delimited(space, alt((custom_module, generic_module, ops)), eof).parse_next(input)
}

fn custom_module<'t>(input: &mut Input<'t>) -> ModalResult<Vec<Op<ValueName<'t>>>> {
    let head = (opt("builtin."), "module", space, "{", space);
    delimited(head, ops, cut_err(token("}"))).parse_next(input)
}

fn generic_module<'t>(input: &mut Input<'t>) -> ModalResult<Vec<Op<ValueName<'t>>>> {
    let head = (
        "\"builtin.module\"",
        token("("),
        token(")"),
        token("("),
        token("{"),
    );
    let tail = (token("}"), token(")"), token(":"), token("("), token(")"));
    let tail = (tail, token("->"), token("("), token(")"));
    delimited((space, head), ops, cut_err(tail)).parse_next(input)
}

fn ops<'t>(input: &mut Input<'t>) -> ModalResult<Vec<Op<ValueName<'t>>>> {
    repeat(
        0..,
        preceded(peek(alt(("%", "\"pnr."))), cut_err(located_op)),
    )
    .parse_next(input)
}

/// An op whose `line` is its offset, which [`parse`] turns into a line.
fn located_op<'t>(input: &mut Input<'t>) -> ModalResult<Op<ValueName<'t>>> {
    let located = op.with_span();
    located
        .map(|(op, span)| Op {
            line: span.start,
            ..op
        })
        .parse_next(input)
}

fn op<'t>(input: &mut Input<'t>) -> ModalResult<Op<ValueName<'t>>> {
    let mut results = opt(terminated(separated(1.., result, token(",")), token("=")));
    let results: Vec<(&str, usize)> = results.parse_next(input)?.unwrap_or_default();
    let results: Vec<_> = results
        .into_iter()
        .flat_map(|(name, count)| (0..count).map(move |index| (name, index)))
        .collect();
    let name = terminated(string, space).parse_next(input)?;
    let operands: Vec<_> =
        delimited(token("("), separated(0.., operand, token(",")), token(")")).parse_next(input)?;
    let properties = opt(delimited(token("<"), dictionary, token(">"))).parse_next(input)?;
    let mut attributes = properties.unwrap_or_default();
    attributes.extend(opt(dictionary).parse_next(input)?.unwrap_or_default());
    let _: ((), usize, ()) = (
        token(":"),
        types.verify(|count: &usize| *count == operands.len()),
        token("->"),
    )
        .context(expected("one type for each operand"))
        .parse_next(input)?;
    alt((types, token(NET).value(1)))
        .verify(|count: &usize| *count == results.len())
        .context(expected("one type for each result"))
        .parse_next(input)?;
    Ok(Op {
        name,
        operands,
        results,
        attributes,
        line: 0,
    })
}

fn result<'t>(input: &mut Input<'t>) -> ModalResult<(&'t str, usize)> {
    let count = opt(preceded(":", dec_uint::<_, usize, _>)).map(|count| count.unwrap_or(1));
    terminated((value, count), space).parse_next(input)
}

fn operand<'t>(input: &mut Input<'t>) -> ModalResult<ValueName<'t>> {
    let index = opt(preceded("#", dec_uint::<_, usize, _>)).map(Option::unwrap_or_default);
    terminated((value, index), space).parse_next(input)
}

fn value<'t>(input: &mut Input<'t>) -> ModalResult<&'t str> {
    preceded("%", word)
        .context(expected("a value such as `%0`"))
        .parse_next(input)
}

fn types(input: &mut Input<'_>) -> ModalResult<usize> {
    let nets = separated::<_, _, Vec<()>, _, _, _, _>(0.., token(NET), token(","));
    delimited(token("("), nets, token(")"))
        .map(|nets| nets.len())
        .parse_next(input)
}

fn dictionary(input: &mut Input<'_>) -> ModalResult<Dictionary> {
    let key = terminated(alt((string, word.map(str::to_owned))), space);
    let entry = separated_pair(key, token("="), cut_err(attribute));
    let entries = separated::<_, _, Vec<_>, _, _, _, _>(0.., entry, token(","));
    delimited(token("{"), entries, token("}"))
        .map(Dictionary::from_iter)
        .parse_next(input)
}

fn attribute(input: &mut Input<'_>) -> ModalResult<Attribute> {
    let attribute = dispatch! {peek(any);
        '"' => string.map(Attribute::Text),
        '[' => list.map(Attribute::List),
        '{' => dictionary.map(Attribute::Dictionary),
        '#' => delimited("#pnr.bits<", string, ">").map(Attribute::Bits),
        'a' => rectangle,
        't' => "true".value(Attribute::Flag(true)),
        'f' => "false".value(Attribute::Flag(false)),
        '-' | '0'..='9' => integer,
        _ => fail,
    };
    terminated(attribute, space)
        .context(expected("an attribute of the `pnr` dialect"))
        .parse_next(input)
}

fn list(input: &mut Input<'_>) -> ModalResult<Vec<Attribute>> {
    let items = separated(0.., attribute, token(","));
    delimited(token("["), items, token("]")).parse_next(input)
}

fn integer(input: &mut Input<'_>) -> ModalResult<Attribute> {
    let value = terminated(dec_int::<_, i64, _>, space).parse_next(input)?;
    let mut is_index = preceded(token(":"), alt(("i64".value(false), "i32".value(true))));
    if !is_index.parse_next(input)? {
        return Ok(Attribute::Integer(value));
    }
    match i32::try_from(value) {
        Ok(value) => Ok(Attribute::Index(value)),
        Err(_) => fail
            .context(expected("an integer of 32 bits"))
            .parse_next(input),
    }
}

fn rectangle(input: &mut Input<'_>) -> ModalResult<Attribute> {
    let corners = separated(4..=4, terminated(dec_int::<_, i32, _>, space), token(","));
    delimited(("array<i32", token(":")), corners, ">")
        .map(Attribute::Rectangle)
        .parse_next(input)
}

fn string(input: &mut Input<'_>) -> ModalResult<String> {
    let plain = take_while(0.., |c| c != '"' && c != '\\' && c != '\n');
    let quoted = delimited("\"", plain.map(str::to_owned), "\"");
    alt((quoted, escaped_string)).parse_next(input)
}

fn escaped_string(input: &mut Input<'_>) -> ModalResult<String> {
    let plain = take_while(1.., |c| c != '"' && c != '\\' && c != '\n').map(str::as_bytes);
    let hexadecimal = take_while(2..=2, |c: char| c.is_ascii_hexdigit())
        .try_map(|digits: &str| u8::from_str_radix(digits, 16));
    let escape = alt((
        "\\".value(b'\\'),
        "\"".value(b'"'),
        "n".value(b'\n'),
        "t".value(b'\t'),
        hexadecimal,
    ));
    let piece = alt((
        plain.map(Piece::Plain),
        preceded("\\", cut_err(escape)).map(Piece::Escaped),
    ));
    let bytes = repeat(0.., piece).fold(Vec::new, |mut bytes: Vec<u8>, piece| {
        match piece {
            Piece::Plain(plain) => bytes.extend_from_slice(plain),
            Piece::Escaped(byte) => bytes.push(byte),
        }
        bytes
    });
    delimited("\"", bytes, cut_err("\""))
        .try_map(String::from_utf8)
        .context(expected("a quoted string"))
        .parse_next(input)
}

enum Piece<'t> {
    Plain(&'t [u8]),
    Escaped(u8),
}

fn word<'t>(input: &mut Input<'t>) -> ModalResult<&'t str> {
    let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.');
    take_while(1.., is_part).parse_next(input)
}

fn token<'t>(text: &'static str) -> impl ModalParser<Input<'t>, (), winnow::error::ContextError> {
    (text, space)
        .void()
        .context(StrContext::Expected(StrContextValue::StringLiteral(text)))
}

fn space(input: &mut Input<'_>) -> ModalResult<()> {
    let comment = ("//", till_line_ending).void();
    repeat(0.., alt((multispace1.void(), comment))).parse_next(input)
}

fn expected(what: &'static str) -> StrContext {
    StrContext::Expected(StrContextValue::Description(what))
}

struct Quoted<'t>(&'t str);

impl Display for Quoted<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_char('"')?;
        let is_plain = |byte: u8| matches!(byte, b' '..=b'~') && byte != b'"' && byte != b'\\';
        let mut rest = self.0;
        while let Some(at) = rest.bytes().position(|byte| !is_plain(byte)) {
            let special = rest[at..].chars().next().map_or(0, char::len_utf8);
            formatter.write_str(&rest[..at])?;
            for byte in rest[at..at + special].bytes() {
                write!(formatter, "\\{byte:02X}")?;
            }
            rest = &rest[at + special..];
        }
        formatter.write_str(rest)?;
        formatter.write_char('"')
    }
}

impl Display for Attribute {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => Quoted(text).fmt(formatter),
            Self::Bits(digits) => write!(formatter, "#pnr.bits<{}>", Quoted(digits)),
            Self::Integer(value) => write!(formatter, "{value} : i64"),
            Self::Index(value) => write!(formatter, "{value} : i32"),
            Self::Flag(value) => value.fmt(formatter),
            Self::List(items) => write!(formatter, "[{}]", Commas(items)),
            Self::Rectangle(corners) => write!(formatter, "array<i32: {}>", Commas(corners)),
            Self::Dictionary(entries) => write_dictionary(entries, formatter),
        }
    }
}

fn write_dictionary(entries: &Dictionary, formatter: &mut Formatter<'_>) -> fmt::Result {
    formatter.write_char('{')?;
    for (index, (key, value)) in entries.iter().enumerate() {
        let comma = if index > 0 { ", " } else { "" };
        match is_bare(key) {
            true => write!(formatter, "{comma}{key} = {value}")?,
            false => write!(formatter, "{comma}{} = {value}", Quoted(key))?,
        }
    }
    formatter.write_char('}')
}

fn is_bare(key: &str) -> bool {
    let mut letters = key.chars();
    let starts = letters
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    starts && letters.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.'))
}

struct Commas<'t, T>(&'t [T]);

impl<T: Display> Display for Commas<'_, T> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        for (index, item) in self.0.iter().enumerate() {
            let comma = if index > 0 { ", " } else { "" };
            write!(formatter, "{comma}{item}")?;
        }
        Ok(())
    }
}

impl<V: Display> Display for Op<V> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        if !self.results.is_empty() {
            write!(formatter, "{} = ", Commas(&self.results))?;
        }
        let (name, operands) = (Quoted(&self.name), Commas(&self.operands));
        write!(formatter, "{name}({operands}) ")?;
        write_dictionary(&self.attributes, formatter)?;
        let types = |count| Commas(&[NET; 1].repeat(count)).to_string();
        let (inputs, outputs) = (types(self.operands.len()), types(self.results.len()));
        write!(formatter, " : ({inputs}) -> ({outputs})")
    }
}
