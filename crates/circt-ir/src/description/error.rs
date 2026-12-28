use std::path::PathBuf;

use super::memory::MemoryComplaint;
use super::options::CellOption;
use crate::Error;

/// Why a description of a cell cannot be used.
#[derive(Debug, thiserror::Error)]
#[error("{}: {complaint}", path.display())]
pub struct DescriptionError {
    pub(crate) path: PathBuf,
    pub(crate) complaint: Complaint,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Complaint {
    #[error("The file defines no module `{module}`. Give the module the name of the cell in the manifest.")]
    NoModule { module: String },
    #[error("Port `{port}` is neither a port nor a parameter of the module with the same name in {map:?}. Add it there, as a parameter if it only selects.")]
    PortWithoutMap { port: String, map: PathBuf },
    #[error("Parameter `{parameter}` is not a parameter of the module with the same name in {map:?}. Add it there, or make it a `localparam`.")]
    ParameterWithoutMap { parameter: String, map: PathBuf },
    #[error("{map:?} has `{name}`, which the description lacks. Add an input for it, or remove it from the map file.")]
    MapWithoutPort { name: String, map: PathBuf },
    #[error("The manifest lists shapes of `{parameter}`, which is no parameter. Name one of the parameters of the module.")]
    UnknownShape { parameter: String },
    #[error(
        "The manifest lists no shape. Remove the empty `shapes`, or give the cell at least one."
    )]
    NoShape,
    #[error("{map:?} instantiates no cell of the cell file for {shape}. Build it from at least one, and declare that in the cell file.")]
    NoRealCell { map: PathBuf, shape: String },
    #[error("The cell multiplies, and the manifest has no `minimum` for it. Give the smallest `operand` and `result` that are worth the cell.")]
    NoMinimum,
    #[error("The cell multiplies, and {map:?} builds {shape} from cells without a `bel`. Give the cell that multiplies this attribute in the cell file.")]
    NoBel { map: PathBuf, shape: String },
    #[error("The cell neither multiplies nor has a memory, and the manifest has a `minimum` for it. Remove it.")]
    LogicWithMinimum,
    #[error("The cell has a memory, and it has a `minimum` in the manifest or ports with `chain_in` and `chain_out`. Remove them.")]
    MemoryWithDatapath,
    #[error("The shapes in the manifest set different parameters. Give each shape a value for all of them.")]
    UnevenShapes,
    #[error("The module marks {inputs} ports with `chain_in` and {outputs} with `chain_out`. Mark one of each, or none.")]
    ChainEnds { inputs: usize, outputs: usize },
    #[error("Chain port `{port}` is no port of the module with the same name in {map:?}. Mark a data port of the cell.")]
    ChainOption { port: String, map: PathBuf },
    #[error("{map:?} does not connect the chain ports `{input}` and `{output}` to pins of one cell with `chain_in` and `chain_out`. Connect both to one cell, and give these attributes to its pins in the cell file.")]
    LooseChain {
        input: String,
        output: String,
        map: PathBuf,
    },
    #[error("{map:?} connects the chain ports to other BEL pins in some shapes. Build all shapes from the same cell.")]
    UnevenChains { map: PathBuf },
    #[error("sv-elab cannot read the description.{}\n{error}", hint(starts))]
    Import {
        starts: Vec<String>,
        error: Box<Error>,
    },
    #[error("Option `{port}` has {width} bits. Give an option at most {} bits, or make it a port in the map file.", CellOption::MAX_WIDTH)]
    WideOption { port: String, width: u32 },
    #[error("Option `{port}` drives a `{operation}`. Let it only select, or make it a port in the map file.")]
    OptionAsData { port: String, operation: String },
    #[error("A select in front of `{port}` depends on too many options. Split it into selects of fewer options.")]
    LargeSelect { port: String },
    #[error("Output `{port}` depends on a `{operation}`, which a match cannot use. Write the cell with registers, `+`, `-`, `*` and `?:`.")]
    Operation { port: String, operation: String },
    #[error("Output `{port}` depends on the memory `{memory}`. Let all shapes of the cell have the memory, or none.")]
    Memory { port: String, memory: String },
    #[error("The {role} of register `{register}` is not a bit of one port. Connect it to a port without logic in between.")]
    Control {
        role: &'static str,
        register: String,
    },
    #[error("Port `{port}` drives registers in two ways. Give each use a port of its own.")]
    SeveralRoles { port: String },
    #[error("Register `{register}` resets to a value that is not constant. Reset it to a constant, a parameter or an option.")]
    VariableReset { register: String },
    #[error("Parameter `{parameter}` changes more than the start of registers. List its values under `shapes` in the manifest.")]
    HiddenShape { parameter: String },
    #[error("Parameter `{parameter}` sets the start of more than {width} bits. Split it into narrower parameters.")]
    WideStart { parameter: String, width: u32 },
    #[error(transparent)]
    MemoryCell(#[from] MemoryComplaint),
}

/// Parameters that the manifest does not list are read with all bits clear and set.
fn hint(starts: &[String]) -> String {
    match starts {
        [] => String::new(),
        starts => format!(
            " If one of the parameters `{}` changes more than the start of registers, list its values under `shapes` in the manifest.",
            starts.join("`, `")
        ),
    }
}
