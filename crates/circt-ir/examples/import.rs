use std::path::Path;
use std::process::ExitCode;

use circt_ir::{Circt, Context, Error, VerilogSources, DEFAULT_PIPELINE};

fn verilog_through_circt(prefix: &Path, sources: &VerilogSources) -> Result<String, Error> {
    let circt = unsafe { Circt::load(prefix) }?;
    let context = Context::new(&circt);
    let mut module = context.import_verilog(sources)?;
    module.run_passes(DEFAULT_PIPELINE)?;
    module.export_verilog()
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [prefix, top, first, rest @ ..] = arguments.as_slice() else {
        eprintln!("An argument is missing. Run `import <circt prefix> <top> <files...>`.");
        return ExitCode::FAILURE;
    };
    let sources = VerilogSources {
        files: [first].into_iter().chain(rest).map(Into::into).collect(),
        top: top.clone(),
    };
    match verilog_through_circt(Path::new(prefix), &sources) {
        Ok(verilog) => {
            print!("{verilog}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
