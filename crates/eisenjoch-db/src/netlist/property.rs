//! Cell and net parameters and attributes, as Yosys JSON represents them.

#[derive(Clone, PartialEq, Eq, Hash, Debug, derive_more::Display)]
pub enum Property {
    String(String),
    Int(i64),
    /// '0', '1', 'x' and 'z' characters, MSB first.
    BitVector(String),
}

impl Property {
    pub fn string(s: impl Into<String>) -> Self {
        Self::String(s.into())
    }

    pub const fn int(v: i64) -> Self {
        Self::Int(v)
    }

    pub fn bit_vector(bits: impl Into<String>) -> Self {
        Self::BitVector(bits.into())
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::String(s) => s.parse().ok(),
            Self::BitVector(bits) => {
                let is_binary = bits.chars().all(|c| c == '0' || c == '1');
                is_binary.then(|| i64::from_str_radix(bits, 2).unwrap_or(0))
            }
        }
    }

    pub fn as_str(&self) -> String {
        self.to_string()
    }
}
