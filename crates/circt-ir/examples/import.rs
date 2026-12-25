mod device;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use circt_ir::{Circt, Context, Error, TargetCosts, Technology, VerilogSources, DEFAULT_PIPELINE};

const USAGE: &str = "Run `import <circt prefix> <device> [--technology=<directory>] \
    [--passes=<pipeline>] <top> <files...>`, where the device is `--chipdb=<file>` or \
    `--device=xc7a100t`. Without `--passes`, the design goes through the default pipeline.";

struct Request<'a> {
    prefix: &'a Path,
    costs: Arc<dyn TargetCosts>,
    technology: Option<&'a Path>,
    pipeline: &'a str,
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
            pipeline: DEFAULT_PIPELINE,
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
                Some(("--passes", pipeline)) => request.pipeline = pipeline,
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
        eprint!("{}", module.run_passes(self.pipeline)?);
        module.export_verilog()
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let result = Request::read(&arguments)
        .and_then(|request| request.run().map_err(|error| error.to_string()));
    match result {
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
