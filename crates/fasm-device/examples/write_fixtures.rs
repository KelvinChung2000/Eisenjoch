//! Writes the chip databases in `tests/data` that the Python tests open.

#[path = "../tests/common/mod.rs"]
mod common;
#[path = "../tests/common/fixtures.rs"]
mod fixtures;

fn main() -> std::io::Result<()> {
    for fixture in fixtures::fixtures() {
        std::fs::write(&fixture.path, &fixture.bytes)?;
        println!("{}", fixture.path.display());
    }
    Ok(())
}
