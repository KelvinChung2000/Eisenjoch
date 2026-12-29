use std::process::Command;

#[test]
fn chip_database_crates_depend_on_no_fasm_or_eisenjoch_crate() {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "tree",
            "--locked",
            "--offline",
            "--prefix=none",
            "--color=never",
        ])
        .args(["-p", "himbaechel-chipdb", "-p", "himbaechel-device"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let tree = String::from_utf8(output.stdout).unwrap();
    let above: Vec<_> = tree
        .lines()
        .filter(|name| name.starts_with("fasm") || name.starts_with("eisenjoch"))
        .collect();
    assert!(above.is_empty(), "{above:?}");
}
