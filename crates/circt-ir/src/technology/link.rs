use std::collections::{HashMap, HashSet};
use std::mem;

use himbaechel_db::chipdb::{BelId, ChipDb, WireId};
use serde::Deserialize;

use super::TechnologyError;

/// The longest way between two BELs of a chain, in PIPs. Dedicated wires need few.
const MOST_PIPS: usize = 8;
/// The wires that can lead to an input within a dedicated link. General routing has more.
const MOST_WIRES: usize = 256;

/// The pins of neighbouring BELs that dedicated wires connect.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Link {
    pub(crate) bel: String,
    pub(crate) output: String,
    pub(crate) input: String,
}

impl Link {
    /// The number of BELs in the longest chain of a device. `cell` is the cell that names
    /// the link.
    pub(super) fn longest_chain(
        &self,
        cell: &str,
        database: &ChipDb,
    ) -> Result<usize, TechnologyError> {
        let bels = database.bels();
        let bels: Vec<_> = bels
            .filter(|bel| database.bel_type(*bel) == self.bel)
            .collect();
        if bels.is_empty() {
            return Err(TechnologyError::NoChainBel {
                cell: cell.to_owned(),
                bel: self.bel.clone(),
            });
        }
        let [outputs, inputs] = [&self.output, &self.input].map(|pin| {
            let wires: Vec<_> = bels.iter().map(|bel| wire(database, *bel, pin)).collect();
            match wires.iter().any(Option::is_some) {
                true => Ok(wires),
                false => Err(TechnologyError::NoChainPin {
                    cell: cell.to_owned(),
                    bel: self.bel.clone(),
                    pin: pin.clone(),
                }),
            }
        });
        let outputs = outputs?.into_iter().zip(0..);
        let senders = outputs.filter_map(|(wire, bel)| Some((wire?, bel)));
        let senders = senders.collect();
        let inputs = inputs?.into_iter().enumerate();
        let before = inputs.map(|(bel, wire)| sender_of(database, &senders, bel, wire?));
        let before: Vec<_> = before.collect();
        if before.iter().all(Option::is_none) {
            return Err(TechnologyError::NoChainLink {
                cell: cell.to_owned(),
                bel: self.bel.clone(),
                output: self.output.clone(),
                input: self.input.clone(),
            });
        }
        Ok(longest_walk(&before))
    }
}

/// The wire at a pin, as the one that stands for its node.
fn wire(database: &ChipDb, bel: BelId, pin: &str) -> Option<WireId> {
    let mut pins = database.bel_info(bel).pins.get().iter();
    pins.find_map(|candidate| {
        let (name, wire, _) = database.bel_pin_fields(candidate);
        let wire = WireId::new(bel.tile(), wire);
        (database.constid_str(name) == Some(pin)).then(|| database.canonical_wire(wire))
    })
}

/// The nearest other BEL that can drive the wire `input` of `bel`. The search goes against
/// the signal, because dedicated wires bring few sources to an input.
fn sender_of(
    database: &ChipDb,
    senders: &HashMap<WireId, usize>,
    bel: usize,
    input: WireId,
) -> Option<usize> {
    let mut known = HashSet::from([input]);
    let mut front = vec![input];
    for _ in 0..=MOST_PIPS {
        let mut found = front.iter().filter_map(|wire| senders.get(wire));
        if let Some(sender) = found.find(|sender| **sender != bel) {
            return Some(*sender);
        }
        for wire in mem::take(&mut front) {
            database.pips_uphill_cb(wire, |pip| {
                let source = database.canonical_wire(database.pip_src_wire(pip));
                if known.insert(source) {
                    front.push(source);
                }
            });
        }
        if known.len() > MOST_WIRES {
            return None;
        }
    }
    None
}

/// The most BELs on a walk from a BEL to the ones before it. A ring counts once.
fn longest_walk(before: &[Option<usize>]) -> usize {
    let mut walk_through = vec![None; before.len()];
    let lengths = (0..before.len()).map(|start| {
        let mut length = 0;
        let mut at = Some(start);
        while let Some(bel) = at.filter(|bel| walk_through[*bel] != Some(start)) {
            walk_through[bel] = Some(start);
            length += 1;
            at = before[bel];
        }
        length
    });
    lengths.max().unwrap_or(0)
}
