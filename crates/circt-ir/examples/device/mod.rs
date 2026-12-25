use std::path::Path;
use std::sync::Arc;

use circt_ir::{Capacity, Circt, Context, Technology, TechnologyCosts};
use himbaechel_db::chipdb::ChipDb;

pub const USAGE: &str = "The device is `--chipdb=<file>`, or `--device=<name>` for a name under \
    `[devices]` in the manifest of the technology.";

/// Reads what the device of a `--device` or `--chipdb` option has.
pub fn capacity(technology: &Technology, argument: &str) -> Result<Capacity, String> {
    let capacity = match argument.split_once('=') {
        Some(("--device", name)) => technology.device(name),
        Some(("--chipdb", path)) => {
            let database = ChipDb::load(Path::new(path)).map_err(|error| {
                format!("cannot read `{path}`: {error}. Pass the chip database of a device.")
            })?;
            technology.capacity(database.bels().map(|bel| database.bel_type(bel)))
        }
        _ => return Err(format!("`{argument}` does not name a device. {USAGE}")),
    };
    capacity.map_err(|error| error.to_string())
}

/// A context for designs that go to a device with the cells of a technology.
pub fn context<'c>(
    circt: &'c Circt,
    technology: &Path,
    device: &str,
) -> Result<Context<'c>, String> {
    let technology = Technology::load(technology).map_err(|error| error.to_string())?;
    let technology = Arc::new(technology);
    let capacity = capacity(&technology, device)?;
    let costs = TechnologyCosts::measure(circt, &technology, capacity);
    let costs = Arc::new(costs.map_err(|error| error.to_string())?);
    Ok(Context::new(circt, costs).with_technology(technology))
}
