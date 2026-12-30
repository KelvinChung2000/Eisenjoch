use std::path::PathBuf;

use super::memory::MemoryComplaint;
use super::options::CellOption;
use crate::target::{LutLibrary, LutLibraryError};
use crate::technology::KnownCell;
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
    #[error("The cell multiplies, and {map:?} builds {shape} from cells without a `bel`. Give the cell that multiplies this attribute in the cell file.")]
    NoBel { map: PathBuf, shape: String },
    #[error("The cell multiplies in some of its shapes, and {shape} differs from the first one. Describe the shapes that multiply as a cell of their own.")]
    UnevenProducts { shape: String },
    #[error("The cell has a memory, and it has ports with `chain_in` and `chain_out`. Remove these attributes.")]
    MemoryWithChain,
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
    #[error("A pass writes this cell with a fixed interface, and {file:?} declares another one. Declare it as `{known}`.")]
    KnownInterface { file: PathBuf, known: KnownCell },
    #[error("The manifest does not list one shape of the LUT for each number of inputs. List `WIDTH = 1`, `WIDTH = 2` and so on, up to between 2 and {max}.", max = LutLibrary::MAX_INPUTS)]
    LutShapes,
    #[error("{map:?} builds the LUT with {inputs} inputs with logic, with a `$lut` that is no smaller, or in a loop. Connect only cells of the cell file and smaller `$lut` between `A` and `Y`.")]
    LutStructure { map: PathBuf, inputs: usize },
    #[error("The LUT with {inputs} inputs has the area {area}, which is no whole number. Correct the `area` of its cells in the cell file.")]
    LutArea { inputs: usize, area: f64 },
    #[error("The LUT with {inputs} inputs has no path from `A[{input}]` to `Y`. Connect this bit in the map file, and give the pins of the cells an `IOPATH` in the SDF file.")]
    LutWithoutPath { inputs: usize, input: usize },
    #[error("The LUTs take the cell `{cell}`, which has no delays. Add it to the SDF file.")]
    LutWithoutDelays { cell: String },
    #[error("The LUTs take the cell `{cell}`, whose delays depend on the parameter `{parameter}`. Set this parameter in the map file.")]
    LutWithoutParameter { cell: String, parameter: String },
    #[error("The SDF file gives a delay to a bit of `{port}` that the cell `{cell}` does not have. Correct the bit.")]
    LutWithoutBit { cell: String, port: String },
    #[error("{map:?} builds no LUT from one cell of the cell file alone. Build at least one of them so, because that cell gives the BEL of the LUTs.")]
    NoLutCell { map: PathBuf },
    #[error("`{cell}` is the largest cell that is a LUT alone, and it has no `net_delay`. Move this attribute to it from the other cell.")]
    NoNetDelay { cell: String },
    #[error(transparent)]
    Luts(#[from] LutLibraryError),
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
