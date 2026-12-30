use std::path::Path;
use std::sync::Arc;

use eisenjoch_db::chipdb::ChipDb;
use eisenjoch_synth::{Circt, Context, Technology, TechnologyCosts};

/// The path in a `--chipdb=<file>` option.
pub(crate) fn chipdb(argument: &str) -> Result<&Path, String> {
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
pub(crate) fn context<'c>(
    circt: &'c Circt,
    technology: &Path,
    chipdb: &Path,
) -> Result<Context<'c>, String> {
    let technology = Technology::load(technology).map_err(|error| error.to_string())?;
    let technology = Arc::new(technology);
    let database = ChipDb::load(chipdb).map_err(|error| {
        format!(
            "cannot read \"{}\": {error}. Pass the chip database of a device.",
            chipdb.display()
        )
    })?;
    let device = technology.device(&database);
    let device = device.map_err(|error| format!("\"{}\": {error}", chipdb.display()))?;
    let costs = TechnologyCosts::measure(circt, &technology, device);
    let costs = Arc::new(costs.map_err(|error| error.to_string())?);
    Ok(Context::new(circt, costs).with_technology(technology))
}
