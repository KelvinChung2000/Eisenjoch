use std::path::Path;
use std::sync::Arc;

use circt_ir::{TargetCosts, Xc7};
use himbaechel_db::chipdb::ChipDb;

const CHOICES: &str =
    "Pass `--chipdb=<file>` for a 7-series chip database, or `--device=xc7a100t`.";

pub fn costs(argument: &str) -> Result<Arc<dyn TargetCosts>, String> {
    let device = match argument.split_once('=') {
        Some(("--device", "xc7a100t")) => Xc7::XC7A100T,
        Some(("--chipdb", path)) => {
            let database = ChipDb::load(Path::new(path))
                .map_err(|error| format!("cannot read `{path}`: {error}. {CHOICES}"))?;
            Xc7::from_chipdb(&database).map_err(|error| error.to_string())?
        }
        _ => return Err(format!("`{argument}` does not name a device. {CHOICES}")),
    };
    Ok(Arc::new(device))
}
