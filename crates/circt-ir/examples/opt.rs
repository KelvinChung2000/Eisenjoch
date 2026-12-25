mod device;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use circt_ir::{Circt, Context, Error, TargetCosts, Technology, PASSES};

const USAGE: &str = "Run `opt <circt prefix> <device> [--technology=<directory>] \
    --passes=<pipeline> <file.mlir>`, where the device is `--chipdb=<file>` or \
    `--device=xc7a100t`, or run `opt --list-passes`.";

fn optimise(
    prefix: &Path,
    costs: Arc<dyn TargetCosts>,
    technology: Option<&Path>,
    pipeline: &str,
    text: &str,
) -> Result<String, Error> {
    let circt = unsafe { Circt::load(prefix) }?;
    let mut context = Context::new(&circt, costs);
    if let Some(directory) = technology {
        context = context.with_technology(Arc::new(Technology::load(directory)?));
    }
    let mut module = context.parse(text)?;
    eprint!("{}", module.run_passes(pipeline)?);
    Ok(module.to_text())
}

fn run(arguments: &[&str]) -> Result<String, String> {
    match arguments {
        ["--list-passes"] => Ok(PASSES
            .iter()
            .map(|pass| format!("{:20} {}\n", pass.name, pass.summary))
            .collect()),
        [prefix, device, technology @ .., passes, file] if technology.len() < 2 => {
            let technology = technology.first().map(|technology| {
                technology
                    .strip_prefix("--technology=")
                    .ok_or_else(|| format!("`{technology}` is not a technology. {USAGE}"))
            });
            let technology = technology.transpose()?.map(Path::new);
            let pipeline = passes
                .strip_prefix("--passes=")
                .ok_or_else(|| format!("`{passes}` is not a pipeline. {USAGE}"))?;
            let text = std::fs::read_to_string(file)
                .map_err(|error| format!("cannot read `{file}`: {error}. {USAGE}"))?;
            let costs = device::costs(device)?;
            optimise(Path::new(prefix), costs, technology, pipeline, &text)
                .map_err(|error| error.to_string())
        }
        _ => Err(format!("The arguments do not match. {USAGE}")),
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match run(&arguments) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
