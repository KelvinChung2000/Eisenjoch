use std::path::Path;
use std::process::ExitCode;

use circt_ir::{Circt, Context, Error, PASSES};

const USAGE: &str =
    "Run `opt <circt prefix> --passes=<pipeline> <file.mlir>` or `opt --list-passes`.";

fn optimise(prefix: &Path, pipeline: &str, text: &str) -> Result<String, Error> {
    let circt = unsafe { Circt::load(prefix) }?;
    let context = Context::new(&circt);
    let mut module = context.parse(text)?;
    module.run_passes(pipeline)?;
    Ok(module.to_text())
}

fn run(arguments: &[&str]) -> Result<String, String> {
    match arguments {
        ["--list-passes"] => Ok(PASSES
            .iter()
            .map(|pass| format!("{:20} {}\n", pass.name, pass.summary))
            .collect()),
        [prefix, passes, file] => {
            let pipeline = passes
                .strip_prefix("--passes=")
                .ok_or_else(|| format!("`{passes}` is not a pipeline. {USAGE}"))?;
            let text = std::fs::read_to_string(file)
                .map_err(|error| format!("cannot read `{file}`: {error}. {USAGE}"))?;
            optimise(Path::new(prefix), pipeline, &text).map_err(|error| error.to_string())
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
