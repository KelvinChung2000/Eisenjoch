use std::process::Command;

#[test]
fn the_engine_reads_the_chip_database_only_through_eisenjoch_db() {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["tree", "--locked", "--offline", "--prefix=none"])
        .args(["--color=never", "--depth=1", "--edges=normal,build"])
        .args(["-p", "eisenjoch", "-p", "eisenjoch-synth"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let tree = String::from_utf8(output.stdout).unwrap();
    assert!(tree.contains("eisenjoch-db "), "{tree}");
    let readers: Vec<_> = tree
        .lines()
        .filter(|name| name.starts_with("himbaechel"))
        .collect();
    assert!(readers.is_empty(), "{readers:?}");
}
