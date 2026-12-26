use std::path::Path;
use std::sync::Arc;

use circt_ir::{Circt, Context, Technology, TechnologyCosts};
use himbaechel_db::chipdb::ChipDb;

/// The path in a `--chipdb=<file>` option.
pub fn chipdb(argument: &str) -> Result<&Path, String> {
    let path = argument.strip_prefix("--chipdb=").map(Path::new);
    path.ok_or_else(|| {
        format!(
            "`{argument}` is in the place of the chip database. Pass `--chipdb=<file>` with the \
             Himbächel `.bin` file of the device."
        )
    })
}

/// A context for designs that go to the device of a chip database with the cells of a
/// technology.
pub fn context<'c>(
    circt: &'c Circt,
    technology: &Path,
    chipdb: &Path,
) -> Result<Context<'c>, String> {
    let technology = Technology::load(technology).map_err(|error| error.to_string())?;
    let technology = Arc::new(technology);
    let database = ChipDb::load(chipdb).map_err(|error| {
        format!("cannot read {chipdb:?}: {error}. Pass the chip database of a device.")
    })?;
    let device = technology.device(&database);
    let device = device.map_err(|error| format!("{chipdb:?}: {error}"))?;
    let costs = TechnologyCosts::measure(circt, &technology, device);
    let costs = Arc::new(costs.map_err(|error| error.to_string())?);
    Ok(Context::new(circt, costs).with_technology(technology))
}
