use himbaechel_fixtures::fixtures::fixtures;

#[test]
fn committed_fixtures_are_current() {
    for fixture in fixtures() {
        let path = fixture.path.display();
        let committed = std::fs::read(&fixture.path).unwrap_or_else(|error| {
            panic!(
                "{path}: {error}. Run `cargo run -p himbaechel-fixtures` to \
                 write it"
            )
        });
        assert!(
            committed == fixture.bytes,
            "{path} is stale. Run `cargo run -p himbaechel-fixtures` to update it"
        );
    }
}
