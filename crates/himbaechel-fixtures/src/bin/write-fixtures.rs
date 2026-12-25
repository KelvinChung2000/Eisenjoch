//! Writes the chip databases in `data` that the Python tests open.

use himbaechel_fixtures::fixtures::fixtures;
use std::io::Write;

fn main() -> std::io::Result<()> {
    for fixture in fixtures() {
        std::fs::write(&fixture.path, &fixture.bytes)?;
        writeln!(std::io::stdout(), "{}", fixture.path.display())?;
    }
    Ok(())
}
