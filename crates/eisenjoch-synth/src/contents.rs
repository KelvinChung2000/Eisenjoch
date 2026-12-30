use crate::operation::Operation;

/// The words that a memory starts with. The text has one digit for each bit, which is `0`,
/// `1` or `x`, and ends with the lowest bit of the first word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Contents<'m> {
    digits: &'m str,
    width: u32,
}

impl<'m> Contents<'m> {
    /// Names the attribute with the digits.
    pub(crate) const ATTRIBUTE: &'static str = "eisenjoch.contents";
    /// Stands for the file in the `init` attribute, without which CIRCT folds the reads of
    /// a memory that nothing writes.
    pub(crate) const FILE: &'static str = "eisenjoch_contents";

    /// The text of the `init` attribute.
    pub(crate) fn file_attribute(file: &str) -> String {
        format!("#seq.firmem.init<\"{file}\", true, true>")
    }

    pub(crate) fn read(op: Operation<'m>, depth: u64, width: u32) -> Option<Self> {
        let digits = op.string(Self::ATTRIBUTE)?;
        let is_whole = digits.len() as u64 == depth * u64::from(width);
        let is_known = digits
            .bytes()
            .all(|digit| matches!(digit, b'0' | b'1' | b'x'));
        (is_whole && is_known).then_some(Self { digits, width })
    }

    /// A bit of a word, or `None` if it may have any value.
    pub fn bit(&self, word: u64, lane: u32) -> Option<bool> {
        let at = word as usize * self.width as usize + lane as usize;
        match self.digits.as_bytes()[self.digits.len() - 1 - at] {
            b'x' => None,
            digit => Some(digit == b'1'),
        }
    }

    /// The digits of each word from the first one on.
    pub(crate) fn words(&self) -> impl Iterator<Item = &'m str> {
        let digits = self.digits.as_bytes().rchunks(self.width as usize);
        digits.map(|word| std::str::from_utf8(word).expect("the digits are ASCII"))
    }
}
