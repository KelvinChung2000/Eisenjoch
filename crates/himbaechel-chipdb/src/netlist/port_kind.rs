use derive_more::Display;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Display)]
#[display(rename_all = "UPPERCASE")]
#[repr(u8)]
pub enum PortType {
    #[default]
    In = 0,
    Out = 1,
    InOut = 2,
}
