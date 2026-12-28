use winnow::ascii::{digit1, multispace0};
use winnow::combinator::{alt, delimited, dispatch, expression, fail, separated_pair, Infix};
use winnow::error::ContextError;
use winnow::token::{one_of, take_while};
use winnow::{ModalParser, ModalResult, Parser};

use crate::cell::Setting;

/// What the parameters of an instance need to be, such as `PREG == 0 && USE_DPORT == TRUE`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Condition {
    Equal(Comparison),
    Both(Box<[Condition; 2]>),
    Either(Box<[Condition; 2]>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Comparison {
    pub(super) parameter: String,
    pub(super) value: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Value {
    Integer(u64),
    Word(String),
}

impl Condition {
    /// Returns `None` for a text that holds anything but comparisons with `==`, `&&`, `||`
    /// and parentheses.
    pub(super) fn read(text: &str) -> Option<Self> {
        condition.parse(text).ok()
    }

    pub(super) fn comparisons(&self) -> Vec<&Comparison> {
        match self {
            Self::Equal(comparison) => vec![comparison],
            Self::Both(terms) | Self::Either(terms) => {
                terms.iter().flat_map(Self::comparisons).collect()
            }
        }
    }

    /// Whether the parameters are as needed, or the name of a parameter that is not set.
    pub(super) fn holds(&self, parameters: &[(String, Setting)]) -> Result<bool, &str> {
        Ok(match self {
            Self::Equal(Comparison { parameter, value }) => {
                let setting = parameters.iter().find(|(name, _)| name == parameter);
                let (_, setting) = setting.ok_or(parameter.as_str())?;
                value.is(setting)
            }
            Self::Both(terms) => {
                let [left, right] = &**terms;
                left.holds(parameters)? & right.holds(parameters)?
            }
            Self::Either(terms) => {
                let [left, right] = &**terms;
                left.holds(parameters)? | right.holds(parameters)?
            }
        })
    }
}

impl Value {
    fn is(&self, setting: &Setting) -> bool {
        match (self, setting) {
            (Self::Integer(value), Setting::Integer(constant)) => {
                constant.value() == (*value).into()
            }
            (Self::Word(word), Setting::Text(text)) => word == text,
            _ => false,
        }
    }
}

fn condition(input: &mut &str) -> ModalResult<Condition> {
    let group = delimited(symbol("("), condition, symbol(")"));
    let operand = alt((group, comparison.map(Condition::Equal)));
    let operator = dispatch! { alt((symbol("&&"), symbol("||")));
        "&&" => Infix::Left(2, |_, left, right| Ok(Condition::Both(Box::new([left, right])))),
        "||" => Infix::Left(1, |_, left, right| Ok(Condition::Either(Box::new([left, right])))),
        _ => fail,
    };
    expression(operand).infix(operator).parse_next(input)
}

fn comparison(input: &mut &str) -> ModalResult<Comparison> {
    let integer = spaced(digit1.parse_to()).map(Value::Integer);
    let value = alt((integer, word.map(Value::Word)));
    separated_pair(word, symbol("=="), value)
        .map(|(parameter, value)| Comparison { parameter, value })
        .parse_next(input)
}

fn word(input: &mut &str) -> ModalResult<String> {
    let first = one_of(|next: char| next.is_ascii_alphabetic() || next == '_');
    let is_in_word = |next: char| next.is_ascii_alphanumeric() || next == '_' || next == '$';
    let word = (first, take_while(0.., is_in_word)).take();
    spaced(word).map(str::to_owned).parse_next(input)
}

fn symbol<'i>(text: &'static str) -> impl ModalParser<&'i str, &'i str, ContextError> {
    spaced(text)
}

fn spaced<'i, O>(
    parser: impl ModalParser<&'i str, O, ContextError>,
) -> impl ModalParser<&'i str, O, ContextError> {
    delimited(multispace0, parser, multispace0)
}

#[cfg(test)]
mod tests {
    use num_bigint::BigUint;
    use rstest::rstest;

    use super::*;
    use crate::view::Constant;

    #[rstest]
    #[case::integer("AREG == 2", Ok(true))]
    #[case::other_integer("AREG == 1", Ok(false))]
    #[case::word("USE_DPORT == FALSE", Ok(true))]
    #[case::integer_is_no_word("USE_DPORT == 0", Ok(false))]
    #[case::and_binds_first("AREG == 2 || AREG == 1 && AREG == 0", Ok(true))]
    #[case::parentheses("(AREG == 2 || AREG == 1) && AREG == 0", Ok(false))]
    #[case::three_terms("AREG == 0 || AREG == 1 || AREG == 2", Ok(true))]
    #[case::not_set("AREG == 1 && MREG == 0", Err("MREG"))]
    fn a_condition_compares_the_parameters(
        #[case] text: &str,
        #[case] expected: Result<bool, &str>,
    ) {
        let parameters = [
            (
                "AREG",
                Setting::Integer(Constant::new(32, &BigUint::from(2u32))),
            ),
            ("USE_DPORT", Setting::Text("FALSE".into())),
        ];
        let parameters = parameters.map(|(name, setting)| (name.to_owned(), setting));
        let condition = Condition::read(text).unwrap();
        assert_eq!(condition.holds(&parameters), expected);
    }

    #[rstest]
    #[case::other_operator("AREG != 1")]
    #[case::negation("!(AREG == 1)")]
    #[case::sized_number("AREG == 1'b1")]
    #[case::no_comparison("AREG")]
    #[case::integer_first("1 == AREG")]
    #[case::open_parenthesis("(AREG == 1")]
    fn another_expression_is_not_a_condition(#[case] text: &str) {
        assert_eq!(Condition::read(text), None);
    }
}
