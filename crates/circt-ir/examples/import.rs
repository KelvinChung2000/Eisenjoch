mod device;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use circt_ir::{
    Circt, Context, Error, TargetCosts, Technology, VerilogSources, DEFAULT_PIPELINE,
    MAPPING_PIPELINE,
};

const USAGE: &str = "Run `import <circt prefix> <device> [--technology=<directory>] \
    [--passes=<pipeline>] [--output=verilog|json] <top> <files...>`, where the device is \
    `--chipdb=<file>` or `--device=xc7a100t`. Without `--passes`, the design is \
    mapped to the cells of the technology, or goes through the word-level passes if there is no \
    technology. The JSON netlist takes a design that is mapped to cells.";

#[derive(Clone, Copy)]
enum Output {
    Verilog,
    Json,
}

struct Request<'a> {
    prefix: &'a Path,
    costs: Arc<dyn TargetCosts>,
    technology: Option<&'a Path>,
    pipeline: Option<&'a str>,
    output: Output,
    sources: VerilogSources,
}

impl<'a> Request<'a> {
    fn read(arguments: &'a [String]) -> Result<Self, String> {
        let missing = || format!("An argument is missing. {USAGE}");
        let [prefix, device, rest @ ..] = arguments else {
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
        let mut request = Self {
            prefix: Path::new(prefix),
            costs: device::costs(device)?,
            technology: None,
            pipeline: None,
            output: Output::Verilog,
            sources: VerilogSources {
                files: files.iter().map(Into::into).collect(),
                top: top.clone(),
            },
        };
        for option in options {
            match option.split_once('=') {
                Some(("--technology", directory)) => {
                    request.technology = Some(Path::new(directory));
                }
                Some(("--passes", pipeline)) => request.pipeline = Some(pipeline),
                Some(("--output", "verilog")) => request.output = Output::Verilog,
                Some(("--output", "json")) => request.output = Output::Json,
                _ => return Err(format!("`{option}` is not an option. {USAGE}")),
            }
        }
        Ok(request)
    }

    fn run(self) -> Result<String, Error> {
        let circt = unsafe { Circt::load(self.prefix) }?;
        let mut context = Context::new(&circt, self.costs);
        if let Some(directory) = self.technology {
            context = context.with_technology(Arc::new(Technology::load(directory)?));
        }
        let mut module = context.import_verilog(&self.sources)?;
        let pipeline = self.pipeline.unwrap_or(match self.technology {
            Some(_) => MAPPING_PIPELINE,
            None => DEFAULT_PIPELINE,
        });
        eprint!("{}", module.run_passes(pipeline)?);
        match self.output {
            Output::Verilog => module.export_verilog(),
            Output::Json => module.export_json(),
        }
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let result = Request::read(&arguments)
        .and_then(|request| request.run().map_err(|error| error.to_string()));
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
