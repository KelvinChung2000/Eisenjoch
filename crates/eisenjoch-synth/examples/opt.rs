#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the design goes to stdout and the reports go to stderr"
)]

mod device;

use std::path::Path;
use std::process::ExitCode;

use eisenjoch_synth::{Circt, Context, Error, PASSES};

const USAGE: &str = "Run `opt <circt prefix> --chipdb=<file> --technology=<directory> \
    --passes=<pipeline> <file.mlir>`, or run `opt --list-passes`.";

fn optimise(context: &Context<'_>, pipeline: &str, text: &str) -> Result<String, Error> {
    let mut module = context.parse(text)?;
    eprint!("{}", module.run_passes(pipeline)?);
    Ok(module.to_text())
}

fn run(arguments: &[&str]) -> Result<String, String> {
    match arguments {
        ["--list-passes"] => Ok(PASSES
            .iter()
            .map(|pass| format!("{:20} {}\n", pass.name, pass.summary))
            .collect::<Vec<_>>()
            .concat()),
        [prefix, chipdb, technology, passes, file] => {
            let chipdb = device::chipdb(chipdb)?;
            let technology = technology
                .strip_prefix("--technology=")
                .ok_or_else(|| format!("`{technology}` is not a technology. {USAGE}"))?;
            let pipeline = passes
                .strip_prefix("--passes=")
                .ok_or_else(|| format!("`{passes}` is not a pipeline. {USAGE}"))?;
            let text = std::fs::read_to_string(file)
                .map_err(|error| format!("cannot read `{file}`: {error}. {USAGE}"))?;
            let circt = unsafe { Circt::load(Path::new(prefix)) };
            let circt = circt.map_err(|error| error.to_string())?;
            let context = device::context(&circt, Path::new(technology), chipdb)?;
            optimise(&context, pipeline, &text).map_err(|error| error.to_string())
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
