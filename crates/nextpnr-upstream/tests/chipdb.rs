use std::fs;
use std::path::{Path, PathBuf};

use eisenjoch_db::chipdb::{parse_constids_inc, ChipDb};
use nextpnr_upstream::{ChipdbSummary, Nextpnr};

fn rust_summary(db: &ChipDb) -> ChipdbSummary {
    let count = |n: usize| u64::try_from(n).expect("a count fits u64");
    ChipdbSummary {
        version: db.chip_db_version(),
        width: db.width(),
        height: db.height(),
        bels: count(db.bels().count()),
        wires: count(db.wires().count()),
        pips: count(db.pips().count()),
        wire_checksum: db.wires().fold(0u64, |sum, wire| {
            let id = (u64::from(wire.tile() as u32) << 32) | u64::from(wire.index() as u32);
            sum.wrapping_add(id)
        }),
    }
}

#[test]
#[ignore = "requires NEXTPNR_BUILD with the bridge and the example chip database"]
fn rust_loader_reads_what_upstream_reads() {
    #[expect(
        clippy::disallowed_methods,
        reason = "only this test reads the variable"
    )]
    let build = PathBuf::from(std::env::var_os("NEXTPNR_BUILD").expect("set NEXTPNR_BUILD"));
    let bridge = unsafe { Nextpnr::load(&build.join("libeisenjoch-nextpnr.so")) }.unwrap();
    let chipdb = build.join("share/himbaechel/example/chipdb-example.bin");
    let constids = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/nextpnr/himbaechel/uarch/example/constids.inc");
    let known = parse_constids_inc(&fs::read_to_string(constids).unwrap());

    let upstream = unsafe { bridge.chipdb_summary("EX1", &chipdb) }.unwrap();
    let rust = rust_summary(&ChipDb::load_with_known_constids(&chipdb, &known).unwrap());

    assert_eq!(rust, upstream);
}
