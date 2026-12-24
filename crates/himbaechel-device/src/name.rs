use derive_more::Display;

/// The names of a wire and its tile.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Display)]
#[display("{tile}/{wire}")]
pub struct WireName {
    pub tile: String,
    pub wire: String,
}

/// The names of a PIP from `source` to `destination` inside `tile`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Display)]
#[display("{tile}/{source} -> {destination}")]
pub struct PipName {
    pub tile: String,
    pub source: String,
    pub destination: String,
}

/// Whether `text` can be the name of a tile, wire, pin or site type. It starts with a letter and
/// has only letters, digits and `_`.
pub fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic())
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `text` can be the name of a site, which can join such names with dots.
pub fn is_site_name(text: &str) -> bool {
    text.split('.').all(is_name)
}
