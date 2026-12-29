use crate::chipdb::{BelId, Loc, PipId, WireId, NOTIONAL_PIP_DELAY};
use crate::common::DelayQuad;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;

use super::common::define_view;
use super::design::{Cell, Net};
use super::pins::BelPin;

define_view!(Bel, BelId);
define_view!(Wire, WireId);
define_view!(Pip, PipId);

macro_rules! display_as_id {
    ($($name:ident),+) => {
        $(impl std::fmt::Display for $name<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.id.fmt(f)
            }
        })+
    };
}

display_as_id!(Bel, Wire, Pip);

impl<'a> Bel<'a> {
    #[inline]
    pub fn name(&self) -> &'a str {
        self.ctx.chipdb().bel_name(self.id)
    }

    #[inline]
    pub fn bel_type(&self) -> &'a str {
        self.ctx.chipdb().bel_type(self.id)
    }

    /// BEL bucket name (same as `bel_type` in himbaechel).
    #[inline]
    pub fn bucket(&self) -> &'a str {
        self.bel_type()
    }

    #[inline]
    pub fn loc(&self) -> Loc {
        self.ctx.chipdb().bel_loc(self.id)
    }

    #[inline]
    pub fn is_available(&self) -> bool {
        self.ctx.bel_slot(self.id).is_some_and(Option::is_none)
    }

    #[inline]
    pub fn bound_cell(&self) -> Option<Cell<'a>> {
        self.ctx
            .bel_slot(self.id)
            .copied()
            .flatten()
            .map(|cell_idx| Cell::new(self.ctx, cell_idx))
    }

    #[inline]
    pub fn pin_wire(&self, port: IdString) -> Option<Wire<'a>> {
        self.ctx.bel_pin_wire(BelPin::new(self.id, port))
    }

    #[inline]
    pub fn is_valid_for_cell_type(&self, cell_type: IdString) -> bool {
        let bucket = self.ctx.chipdb().bel_type(self.id);
        let cell_type_str = self.ctx.name_of(cell_type);
        bucket == cell_type_str
    }
}

impl<'a> Wire<'a> {
    #[inline]
    pub fn bound_net(&self) -> Option<Net<'a>> {
        self.ctx
            .wire_binding(self.id)
            .map(|(net_idx, _)| Net::new(self.ctx, net_idx))
    }

    #[inline]
    pub fn strength(&self) -> Option<PlaceStrength> {
        self.ctx.wire_binding(self.id).map(|(_, strength)| strength)
    }

    #[inline]
    pub fn is_available(&self) -> bool {
        self.ctx.wire_binding(self.id).is_none()
    }

    #[inline]
    pub fn delay(&self) -> DelayQuad {
        match self.ctx.speed_grade() {
            Some(sg) => self.ctx.chipdb().compute_wire_delay(sg, self.id),
            None => DelayQuad::default(),
        }
    }
}

impl<'a> Pip<'a> {
    #[inline]
    pub fn src_wire(&self) -> Wire<'a> {
        Wire::new(self.ctx, self.ctx.chipdb().pip_src_wire(self.id))
    }

    #[inline]
    pub fn dst_wire(&self) -> Wire<'a> {
        Wire::new(self.ctx, self.ctx.chipdb().pip_dst_wire(self.id))
    }

    #[inline]
    pub fn bound_net(&self) -> Option<Net<'a>> {
        self.ctx
            .pip_binding(self.id)
            .map(|(net_idx, _)| Net::new(self.ctx, net_idx))
    }

    #[inline]
    pub fn strength(&self) -> Option<PlaceStrength> {
        self.ctx.pip_binding(self.id).map(|(_, strength)| strength)
    }

    #[inline]
    pub fn is_available(&self) -> bool {
        self.ctx.pip_binding(self.id).is_none()
    }

    #[inline]
    pub fn delay(&self) -> DelayQuad {
        match self.ctx.speed_grade() {
            Some(sg) => DelayQuad::uniform(self.ctx.chipdb().compute_pip_delay(sg, self.id)),
            None => DelayQuad::uniform(NOTIONAL_PIP_DELAY),
        }
    }
}
