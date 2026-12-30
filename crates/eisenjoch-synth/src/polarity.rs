/// The level or the edge at which a pin acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Polarity {
    Negative,
    Positive,
}
