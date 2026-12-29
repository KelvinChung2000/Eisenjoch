#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(u8)]
pub enum PortType {
    #[default]
    In = 0,
    Out = 1,
    InOut = 2,
}
