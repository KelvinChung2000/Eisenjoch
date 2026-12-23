//! Writes the chip databases in `tests/data` that the Python tests open.

use fasm_tests::support::fixtures::fixtures;

fn main() -> std::io::Result<()> {
    for fixture in fixtures() {
        std::fs::write(&fixture.path, &fixture.bytes)?;
        println!("{}", fixture.path.display());
    }
    Ok(())
}
