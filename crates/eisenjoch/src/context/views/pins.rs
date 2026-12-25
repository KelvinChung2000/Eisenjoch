use crate::chipdb::BelId;
use crate::common::IdString;

#[derive(Clone, Copy)]
pub struct BelPin {
    bel: BelId,
    port: IdString,
}

impl BelPin {
    pub fn new(bel: BelId, port: IdString) -> Self {
        Self { bel, port }
    }

    #[inline]
    pub fn bel(&self) -> BelId {
        self.bel
    }

    #[inline]
    pub fn port(&self) -> IdString {
        self.port
    }
}
