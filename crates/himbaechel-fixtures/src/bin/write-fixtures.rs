//! Writes the chip databases in `data` that the Python tests open.

use himbaechel_fixtures::fixtures::fixtures;

fn main() -> std::io::Result<()> {
    for fixture in fixtures() {
        std::fs::write(&fixture.path, &fixture.bytes)?;
        println!("{}", fixture.path.display());
    }
    Ok(())
}
