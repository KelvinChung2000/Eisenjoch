/// Why a pass cannot use a description of a memory cell.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MemoryComplaint {
    #[error("The module holds {count} memories. Describe a cell with one array of words without `initial` contents. List a cell without a memory under `[descriptions]`.")]
    Memories { count: usize },
    #[error("The memory has {depth} words. Give it 2**n words for an address of n bits.")]
    Depth { depth: u64 },
    #[error("The module uses a `{operation}`, which a memory cell cannot have. Write the cell with registers, `&&`, `||`, `==` and `?:`, and compute with parameters in a `localparam`.")]
    Operation { operation: String },
    #[error("The logic of the module depends on itself. Put a register into the loop.")]
    Loop,
    #[error("The {role} of a write, a read or a register is not an input of the module. Give it a port of its own, and move the logic in front of it to the map file.")]
    Role { role: &'static str },
    #[error("Register `{register}` has an asynchronous reset. Reset it with the clock, or leave the reset out.")]
    AsynchronousReset { register: String },
    #[error("A bit that is written at `{address}` does not come from the same bit of one input. Give each write a data input as wide as a word, and write each bit in one place.")]
    WriteData { address: String },
    #[error("The write at `{address}` has no enable of its own. Add an input that a write needs and a read does not.")]
    NoWriteEnable { address: String },
    #[error("Output `{output}` shows neither the word at one address nor one register behind it. Give each output an address, a width of {width} bits and at most one register.")]
    Output { output: String, width: u32 },
    #[error("Output `{output}` does not show the word at `{address}` after a clock edge without a write and a reset. Let it read the memory in that case.")]
    Idle { output: String, address: String },
    #[error("`{input}` changes the port at `{address}` in a way that a memory port cannot have. Let it be an enable of each lane, an enable of the port or of its output, or a reset. Make it a parameter in the map file if it only selects.")]
    Control { input: String, address: String },
    #[error(
        "Several ports use `{input}`. Give each port inputs of its own, except for the clock."
    )]
    SharedInput { input: String },
    #[error("Output `{output}` resets to a value that is neither zero nor an input that is a parameter of the map file. Use one of them.")]
    ResetValue { output: String },
    #[error("Output `{output}` starts with a value that is neither zero nor a parameter. Set it to a parameter in an `initial` statement, or leave it out.")]
    Start { output: String },
    #[error("Output `{output}` is too narrow to show which parameter gives its start. List a wider shape with a similar cost.")]
    NarrowStart { output: String },
    #[error("Option `{option}` changes several ports. Give each port an option of its own, or make it a parameter and list its values under `shapes` in the manifest.")]
    SharedOption { option: String },
    #[error("The options of the port at `{address}` have more than {limit} bits. Split the cell into cells with fewer options.")]
    ManyOptions { address: String, limit: u32 },
    #[error("No port depends on `{input}`. Use it, or remove it from both files.")]
    Unused { input: String },
    #[error("The map file lacks `{input}`, so its value is unknown, but it selects or enables. Add it to the map file, as a parameter if it only selects.")]
    UnknownControl { input: String },
    #[error("The manifest lists no shape. Add one with a cost under `shapes`.")]
    NoShape,
    #[error("The shapes in the manifest list different parameters. Give each shape a value for all of them.")]
    UnevenShapes,
    #[error("The manifest gives a cost to `{option}`, which is no option. Name an input that is a parameter of the map file.")]
    UnknownOption { option: String },
}
