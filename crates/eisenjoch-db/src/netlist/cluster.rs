use super::CellId;

pub struct Cluster {
    pub root: CellId,
    pub members: Vec<CellId>,
    pub constr_children: Vec<CellId>,
}

impl Cluster {
    pub fn new(root: CellId) -> Self {
        Self {
            root,
            members: vec![root],
            constr_children: Vec::new(),
        }
    }

    pub fn add_member(&mut self, cell: CellId) {
        if !self.members.contains(&cell) {
            self.members.push(cell);
        }
    }

    pub fn add_constrained_child(&mut self, cell: CellId) {
        if !self.constr_children.contains(&cell) {
            self.constr_children.push(cell);
        }
    }
}
