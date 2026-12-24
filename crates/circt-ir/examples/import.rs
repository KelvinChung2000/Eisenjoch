mod device;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use circt_ir::{Circt, Context, Error, TargetCosts, VerilogSources, DEFAULT_PIPELINE};

const USAGE: &str = "Run `import <circt prefix> <device> <top> <files...>`, where the device \
    is `--chipdb=<file>` or `--device=xc7a100t`.";

fn verilog_through_circt(
    prefix: &Path,
    costs: Arc<dyn TargetCosts>,
    sources: &VerilogSources,
) -> Result<String, Error> {
    let circt = unsafe { Circt::load(prefix) }?;
    let context = Context::new(&circt, costs);
    let mut module = context.import_verilog(sources)?;
    eprint!("{}", module.run_passes(DEFAULT_PIPELINE)?);
    module.export_verilog()
}

fn run(arguments: &[String]) -> Result<String, String> {
    let [prefix, device, top, first, rest @ ..] = arguments else {
        return Err(format!("An argument is missing. {USAGE}"));
    };
    let sources = VerilogSources {
        files: [first].into_iter().chain(rest).map(Into::into).collect(),
        top: top.clone(),
    };
    verilog_through_circt(Path::new(prefix), device::costs(device)?, &sources)
        .map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match run(&arguments) {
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
