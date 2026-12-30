use super::{remove_added, unused_name};
use crate::common::{IdString, PlaceStrength};
use crate::context::{Context, LutPorts};
use crate::netlist::{CellId, CellPin, NetId, PortType, Property};
use crate::packer::helpers::{connect_port, disconnect_port};
use crate::sta::DelayBounds;

/// The cell of this device that passes its one input to its output.
pub(super) struct LutBuffer {
    pub cell_type: IdString,
    input: IdString,
    output: IdString,
    table_key: IdString,
    table: Property,
    pub delay: DelayBounds,
}

/// A buffer spliced into one connection, with what [`Splice::undo`] needs.
pub(super) struct Splice {
    pub cell: CellId,
    pub source_net: NetId,
    sink: CellPin,
}

impl LutBuffer {
    /// `None` for a device that declares no LUT, or whose LUTs have no timing.
    pub(super) fn of(ctx: &Context) -> Option<Self> {
        ctx.device()
            .luts()
            .iter()
            .find_map(|lut| Self::of_type(ctx, lut))
    }

    fn of_type(ctx: &Context, lut: &LutPorts) -> Option<Self> {
        let (cell_type, input, output) = (lut.cell_type(), lut.inputs()[0], lut.output());
        let speed_grade = ctx.speed_grade()?;
        let chipdb = ctx.chipdb();
        let timing = chipdb.cell_timing_index(speed_grade, cell_type.index())?;
        let delay = chipdb.cell_comb_timing(speed_grade, timing, input.index(), output.index())?;
        Some(Self {
            cell_type,
            input,
            output,
            table_key: lut.table(),
            table: lut.buffer_table(),
            delay: DelayBounds::of(delay),
        })
    }

    /// Put an unplaced buffer between the driver of `sink`'s net and `sink` alone.
    pub(super) fn splice(&self, ctx: &mut Context, sink: CellPin) -> Splice {
        let source_net = ctx
            .design
            .cell(sink.cell)
            .port_net(sink.port)
            .expect("a timed connection has a net");
        let region = ctx.design.cell(sink.cell).region;
        let sink_name = ctx.name_of(ctx.design.cell(sink.cell).name);
        let stem = format!("$hold_buffer${sink_name}.{}", ctx.name_of(sink.port));
        let name = unused_name(ctx, &stem);
        let cell = ctx.design.add_cell(name, self.cell_type);
        ctx.design
            .cell_edit(cell)
            .add_port(self.input, PortType::In)
            .add_port(self.output, PortType::Out)
            .set_param(self.table_key, self.table.clone())
            .set_region(region);
        let sink_net = ctx.design.add_net(name);
        disconnect_port(ctx, sink.cell, sink.port);
        connect_port(ctx, cell, self.input, source_net);
        connect_port(ctx, cell, self.output, sink_net);
        connect_port(ctx, sink.cell, sink.port, sink_net);
        Splice {
            cell,
            source_net,
            sink,
        }
    }

    pub(super) fn input_pin(&self, splice: &Splice) -> CellPin {
        CellPin::new(splice.cell, self.input)
    }
}

impl Splice {
    pub(super) fn bind(&self, ctx: &mut Context, bel: crate::chipdb::BelId) {
        assert!(
            ctx.bind_bel(bel, self.cell, PlaceStrength::Weak),
            "a free BEL takes the buffer"
        );
    }

    pub(super) fn undo(self, ctx: &mut Context) {
        disconnect_port(ctx, self.sink.cell, self.sink.port);
        connect_port(ctx, self.sink.cell, self.sink.port, self.source_net);
        remove_added(ctx, self.cell);
    }
}
