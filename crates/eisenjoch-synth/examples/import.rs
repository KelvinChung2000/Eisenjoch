#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the design goes to stdout and the reports go to stderr"
)]

mod device;

use std::path::Path;
use std::process::ExitCode;

use eisenjoch_synth::{Circt, Context, Error, VerilogSources, DEFAULT_PIPELINE, MAPPING_PIPELINE};

const USAGE: &str = "Run `import <circt prefix> --chipdb=<file> --technology=<directory> \
    [--word-level | --passes=<pipeline>] [--output=verilog|json] <top> <files...>`. The design \
    is mapped to the cells of the technology, or goes only through the word-level passes with \
    `--word-level`. The JSON netlist takes a design that is mapped to cells.";

#[derive(Clone, Copy)]
enum Output {
    Verilog,
    Json,
}

struct Request<'a> {
    prefix: &'a Path,
    chipdb: &'a Path,
    technology: &'a Path,
    pipeline: &'a str,
    output: Output,
    sources: VerilogSources,
}

impl<'a> Request<'a> {
    fn read(arguments: &'a [String]) -> Result<Self, String> {
        let missing = || format!("An argument is missing. {USAGE}");
        let [prefix, chipdb, rest @ ..] = arguments else {
            return Err(missing());
        };
        let options = rest
            .iter()
            .take_while(|argument| argument.starts_with("--"));
        let options: Vec<_> = options.collect();
        let [top, files @ ..] = &rest[options.len()..] else {
            return Err(missing());
        };
        if files.is_empty() {
            return Err(missing());
        }
        let mut technology = None;
        let mut pipeline = MAPPING_PIPELINE;
        let mut output = Output::Verilog;
        for option in options {
            match option.split_once('=') {
                None if option == "--word-level" => pipeline = DEFAULT_PIPELINE,
                Some(("--technology", directory)) => technology = Some(Path::new(directory)),
                Some(("--passes", passes)) => pipeline = passes,
                Some(("--output", "verilog")) => output = Output::Verilog,
                Some(("--output", "json")) => output = Output::Json,
                _ => return Err(format!("`{option}` is not an option. {USAGE}")),
            }
        }
        Ok(Self {
            prefix: Path::new(prefix),
            chipdb: device::chipdb(chipdb)?,
            technology: technology.ok_or_else(missing)?,
            pipeline,
            output,
            sources: VerilogSources {
                files: files.iter().map(Into::into).collect(),
                top: top.clone(),
            },
        })
    }

    fn run(&self) -> Result<String, String> {
        let circt = unsafe { Circt::load(self.prefix) }.map_err(|error| error.to_string())?;
        let context = device::context(&circt, self.technology, self.chipdb)?;
        self.netlist(&context).map_err(|error| error.to_string())
    }

    fn netlist(&self, context: &Context<'_>) -> Result<String, Error> {
        let mut module = context.import_verilog(&self.sources)?;
        eprint!("{}", module.run_passes(self.pipeline)?);
        match self.output {
            Output::Verilog => module.export_verilog(),
            Output::Json => module.export_json(),
        }
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let result = Request::read(&arguments).and_then(|request| request.run());
    match result {
        Ok(design) => {
            print!("{design}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
