use std::fmt::{self, Display, Formatter, Write};

/// Text quoted as Python's `repr` quotes a string, such as `'ff'`.
pub(crate) struct Repr<'a>(pub(crate) &'a str);

impl Display for Repr<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let quote = if self.0.contains('\'') && !self.0.contains('"') {
            '"'
        } else {
            '\''
        };
        f.write_char(quote)?;
        for character in self.0.chars() {
            match character {
                '\\' => f.write_str("\\\\")?,
                '\n' => f.write_str("\\n")?,
                '\r' => f.write_str("\\r")?,
                '\t' => f.write_str("\\t")?,
                _ if character == quote => write!(f, "\\{quote}")?,
                _ if character.is_control() => match u32::from(character) {
                    code @ ..=0xff => write!(f, "\\x{code:02x}")?,
                    code => write!(f, "\\u{code:04x}")?,
                },
                _ => f.write_char(character)?,
            }
        }
        f.write_char(quote)
    }
}
