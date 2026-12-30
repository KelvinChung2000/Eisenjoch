#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceSectionError {
    #[error("the device section describes LUT type {bel_type} twice. Correct its producer.")]
    RepeatedLut { bel_type: String },
    #[error("LUT type {bel_type} gives pin {pin} two roles. Correct the producer of the device section.")]
    RepeatedPin { bel_type: String, pin: String },
    #[error(
        "BEL {bel} of tile type {tile_type} is a LUT, and the device section gives its input pin \
         {pin} no role. Correct the producer of the device section."
    )]
    PinWithoutRole {
        tile_type: String,
        bel: String,
        pin: String,
    },
    #[error(
        "BEL {bel} of tile type {tile_type} is a LUT without the first table inputs or without an \
         output of its type. Correct the producer of the device section."
    )]
    IncompleteLut { tile_type: String, bel: String },
    #[error("the device section describes tile type {tile_type} twice. Correct its producer.")]
    RepeatedTileType { tile_type: String },
    #[error(
        "wire {wire} of tile type {tile_type} is in two sites or LUT slots of the device section. \
         Correct its producer."
    )]
    RepeatedWire { tile_type: String, wire: String },
    #[error(
        "BEL {bel} of tile type {tile_type} has pins inside and outside a site. \
         Correct the producer of the device section."
    )]
    SplitBel { tile_type: String, bel: String },
    #[error(
        "PIP {pip} of tile type {tile_type} connects two sites. \
         Correct the producer of the device section."
    )]
    SplitPip { tile_type: String, pip: u32 },
    #[error(
        "a variant of site {site} of tile type {tile_type} has BEL {bel}, which is not in the site \
         or is in another variant. Correct the producer of the device section."
    )]
    VariantBel {
        tile_type: String,
        site: usize,
        bel: String,
    },
    #[error(
        "a variant of site {site} of tile type {tile_type} has PIP {pip}, which is not in the site \
         or is in another variant. Correct the producer of the device section."
    )]
    VariantPip {
        tile_type: String,
        site: usize,
        pip: u32,
    },
    #[error(
        "LUT slot {slot} of tile type {tile_type} has {wires} input wires, and no LUT type has \
         that many. Correct the producer of the device section."
    )]
    SlotWidth {
        tile_type: String,
        slot: usize,
        wires: usize,
    },
    #[error(
        "the device section names BEL type {bel_type}, which no tile has. Correct its producer."
    )]
    NoBel { bel_type: String },
    #[error(
        "logic cell {bel_type} needs pin {pin}, which one of its BELs does not have. Correct the \
         producer of the device section."
    )]
    NoLogicPin { bel_type: String, pin: String },
    #[error(
        "the logic cells of the device section take cell type {cell_type} twice. Correct its \
         producer."
    )]
    RepeatedCell { cell_type: String },
    #[error(
        "cell type {cell_type} has a table of {inputs} inputs, and its logic cell has {bel_inputs}. \
         Correct the producer of the device section."
    )]
    WideTable {
        cell_type: String,
        inputs: u32,
        bel_inputs: usize,
    },
    #[error(
        "the device section has {count} contexts. Correct its producer to give 2 or more, or none."
    )]
    FewContexts { count: u32 },
    #[error(
        "PIP {pip} of tile type {tile_type} has two places in a PIP chain. \
         Correct the producer of the device section."
    )]
    RepeatedChainPip { tile_type: String, pip: u32 },
}
