use num_bigint::BigUint;

use super::model::{
    address_bit, bits_of, same_address, Clock, Collision, MemoryModel, OutputReset, ReadPins,
    SyncRead, Word, Write, ALWAYS, NEVER,
};
use crate::operation::Value;
use crate::passes::nets::Nets;
use crate::rewrite::Rewriter;
use crate::view::{Constant, Predicate, Register, Reset};
use crate::wiring::Bit;

/// Makes the registers and the muxes around a memory.
pub(in crate::passes) struct Surroundings<'a, 'm> {
    pub(in crate::passes) nets: &'a mut Nets<'m>,
    pub(in crate::passes) rewriter: &'a Rewriter<'m>,
    pub(in crate::passes) name: &'a str,
}

fn constant(values: &[bool]) -> Constant {
    let bits = values.iter().rev().fold(BigUint::ZERO, |bits, value| {
        (bits << 1_u8) | BigUint::from(u8::from(*value))
    });
    Constant::new(values.len() as u32, &bits)
}

impl<'m> Surroundings<'_, 'm> {
    fn value(&mut self, word: &[Bit<'m>]) -> Value<'m> {
        self.nets.word(self.rewriter, word)
    }

    /// A register that loads `next` while `enable` is high.
    pub(in crate::passes) fn register(
        &mut self,
        suffix: &str,
        clock: &Clock<'m>,
        next: &[Bit<'m>],
        enable: Bit<'m>,
        reset: Option<&OutputReset<'m>>,
        start: Option<&[bool]>,
    ) -> Word<'m> {
        let reset = reset.map(|reset| {
            let values = constant(&reset.values);
            Reset {
                kind: reset.kind,
                signal: self.nets.bit(self.rewriter, reset.signal),
                value: self.rewriter.constant(values.width, &values.value()),
            }
        });
        let name = format!("{}_{suffix}", self.name);
        let register = Register {
            name: None,
            next: self.value(next),
            clock: clock.value,
            enable: (enable != ALWAYS).then(|| self.nets.bit(self.rewriter, enable)),
            reset,
            preset: start.map(constant),
        };
        bits_of(self.rewriter.register(&name, &register), next.len())
    }

    /// Whether the addresses are equal.
    pub(in crate::passes) fn meets(&mut self, left: &[Bit<'m>], right: &[Bit<'m>]) -> Bit<'m> {
        if same_address(left, right) {
            return ALWAYS;
        }
        let width = left.len().max(right.len());
        let [left, right] = [left, right].map(|address| {
            let bits: Word<'m> = (0..width).map(|at| address_bit(address, at)).collect();
            self.value(&bits)
        });
        let equal = self.rewriter.compare(Predicate::Eq, left, right);
        Bit::of(self.rewriter.api(), equal, 0)
    }

    /// The lanes on which `write` writes to `address`.
    fn hits(&mut self, write: &Write<'m>, address: &[Bit<'m>]) -> Word<'m> {
        let meets = self.meets(&write.address, address);
        let enables = write.enable.iter();
        enables
            .map(|enable| self.nets.every(self.rewriter, &[*enable, meets]))
            .collect()
    }

    /// The register behind the lanes `data` of an asynchronous read.
    pub(in crate::passes) fn output_register(
        &mut self,
        memory: &MemoryModel<'m>,
        read: &SyncRead<'m>,
        data: Word<'m>,
    ) -> Word<'m> {
        let mut next = data;
        for (write, collision) in memory.writes.iter().zip(&read.collisions) {
            if *collision == Collision::New {
                let hits = self.hits(write, &read.address);
                next = self.nets.select(self.rewriter, &hits, &write.data, &next);
            }
        }
        let pins = &read.pins;
        let start = known_start(&pins.start);
        self.register(
            "read",
            &pins.clock,
            &next,
            pins.enable,
            pins.reset.as_ref(),
            start.as_deref(),
        )
    }

    /// The write one clock cycle later.
    pub(in crate::passes) fn delayed(&mut self, write: &Write<'m>) -> Write<'m> {
        let mut later = |suffix: &str, word: &[Bit<'m>]| {
            self.register(suffix, &write.clock, word, ALWAYS, None, None)
        };
        let mut enables: Word<'m> = Vec::new();
        for enable in &write.enable {
            if !enables.contains(enable) {
                enables.push(*enable);
            }
        }
        let registers = later("write_enable", &enables);
        let enable = write.enable.iter().map(|enable| {
            let at = enables.iter().position(|known| known == enable);
            registers[at.expect("every enable has a register")]
        });
        Write {
            clock: write.clock,
            enable: enable.collect(),
            address: later("write_address", &write.address),
            data: later("write_data", &write.data),
        }
    }

    /// Holds back `loser` on the lanes on which `winner` writes to the same address.
    pub(in crate::passes) fn outrank(&mut self, winner: &Write<'m>, loser: &mut Write<'m>) {
        let hits = self.hits(winner, &loser.address);
        for (enable, hit) in loser.enable.iter_mut().zip(hits) {
            let hit = self.nets.bit(self.rewriter, hit);
            let misses = self.nets.inverted(self.rewriter, hit);
            let misses = Bit::of(self.rewriter.api(), misses, 0);
            *enable = self.nets.every(self.rewriter, &[*enable, misses]);
        }
    }
}

/// The start value of a register, if the source gives one to any lane.
pub(in crate::passes) fn known_start(start: &[Option<bool>]) -> Option<Vec<bool>> {
    let is_known = start.iter().any(Option::is_some);
    is_known.then(|| start.iter().map(|value| value.unwrap_or(false)).collect())
}

/// Logic between the output of a cell and the design.
enum Stage<'m> {
    /// Shows `data` on the lanes with a high `select`.
    Override { select: Word<'m>, data: Word<'m> },
    /// Shows the last output while `loaded` is low.
    Hold { loaded: Bit<'m>, pins: ReadPins<'m> },
}

/// The pins of a synchronous port, from which each emulation takes a part.
pub(super) struct OutputLogic<'m> {
    pub(super) address: Word<'m>,
    pub(super) pins: ReadPins<'m>,
    /// The outermost stage first.
    stages: Vec<Stage<'m>>,
}

impl<'m> OutputLogic<'m> {
    pub(super) fn new(read: &SyncRead<'m>) -> Self {
        Self {
            address: read.address.clone(),
            pins: read.pins.clone(),
            stages: Vec::new(),
        }
    }

    /// The address bits `address`, as they were when the port read.
    pub(super) fn registered(
        &self,
        surroundings: &mut Surroundings<'_, 'm>,
        address: &[Bit<'m>],
    ) -> Word<'m> {
        let start = self.starts().then(|| vec![false; address.len()]);
        let ReadPins { clock, enable, .. } = &self.pins;
        surroundings.register("read_row", clock, address, *enable, None, start.as_deref())
    }

    fn starts(&self) -> bool {
        self.pins.start.iter().any(Option::is_some)
    }

    /// A flag that is `loaded` after the port reads and `reset` after its reset.
    fn flag(
        &self,
        surroundings: &mut Surroundings<'_, 'm>,
        next: &[Bit<'m>],
        reset: bool,
        start: Option<bool>,
    ) -> Word<'m> {
        let ReadPins { clock, enable, .. } = &self.pins;
        let reset = self.pins.reset.as_ref().map(|own| OutputReset {
            kind: own.kind,
            signal: own.signal,
            values: vec![reset; next.len()],
        });
        let start = start.map(|start| vec![start; next.len()]);
        let start = start.as_deref();
        surroundings.register("read_state", clock, next, *enable, reset.as_ref(), start)
    }

    /// Lets the port read in every cycle.
    pub(super) fn emulate_enable(&mut self, surroundings: &mut Surroundings<'_, 'm>) {
        let enable = std::mem::replace(&mut self.pins.enable, ALWAYS);
        let start = self.starts().then_some(false);
        let loaded = self.flag(surroundings, &[enable], false, start)[0];
        let width = self.pins.start.len();
        let free = ReadPins {
            clock: self.pins.clock,
            enable: ALWAYS,
            reset: None,
            start: vec![None; width],
        };
        let pins = std::mem::replace(&mut self.pins, free);
        self.stages.push(Stage::Hold { loaded, pins });
    }

    /// Shows a constant until the port reads.
    pub(super) fn emulate_start(&mut self, surroundings: &mut Surroundings<'_, 'm>) {
        let is_ready = self.flag(surroundings, &[ALWAYS], true, Some(false))[0];
        let start = std::mem::take(&mut self.pins.start);
        self.pins.start = vec![None; start.len()];
        self.show(
            surroundings,
            is_ready,
            start.iter().map(|value| *value == Some(true)),
        );
    }

    /// Shows a constant from the reset until the port reads.
    pub(super) fn emulate_reset(&mut self, surroundings: &mut Surroundings<'_, 'm>) {
        let start = self.starts().then_some(true);
        let is_ready = self.flag(surroundings, &[ALWAYS], false, start)[0];
        if let Some(reset) = self.pins.reset.take() {
            self.show(surroundings, is_ready, reset.values.into_iter());
        }
    }

    /// Shows constants while `is_ready` is low.
    fn show(
        &mut self,
        surroundings: &mut Surroundings<'_, 'm>,
        is_ready: Bit<'m>,
        values: impl Iterator<Item = bool>,
    ) {
        let Surroundings { nets, rewriter, .. } = surroundings;
        let ready = nets.bit(rewriter, is_ready);
        let waits = Bit::of(rewriter.api(), nets.inverted(rewriter, ready), 0);
        let data: Word<'m> = values.map(Bit::Constant).collect();
        let select = vec![waits; data.len()];
        self.stages.push(Stage::Override { select, data });
    }

    /// Enables the port while it resets.
    pub(super) fn emulate_rank(&mut self, surroundings: &mut Surroundings<'_, 'm>) {
        if let Some(reset) = &self.pins.reset {
            let Surroundings { nets, rewriter, .. } = surroundings;
            self.pins.enable = nets.either(rewriter, &[self.pins.enable, reset.signal]);
        }
    }

    /// Leads the data of a write around the memory.
    pub(super) fn bypass(&mut self, surroundings: &mut Surroundings<'_, 'm>, write: &Write<'m>) {
        let hits = surroundings.hits(write, &self.address);
        let start = self.starts().then_some(false);
        let mut runs: Vec<(Bit<'m>, Bit<'m>)> = Vec::new();
        for hit in &hits {
            if *hit != NEVER && runs.iter().all(|(known, _)| known != hit) {
                let flag = self.flag(surroundings, &[*hit], false, start)[0];
                runs.push((*hit, flag));
            }
        }
        let select = hits.iter().map(|hit| {
            let flag = runs.iter().find(|(known, _)| known == hit);
            flag.map_or(NEVER, |(_, flag)| *flag)
        });
        let select = select.collect();
        let ReadPins { clock, enable, .. } = &self.pins;
        let data = surroundings.register("bypass", clock, &write.data, *enable, None, None);
        self.stages.push(Stage::Override { select, data });
    }

    /// What the design sees when the cells show `data`.
    pub(super) fn apply(
        self,
        surroundings: &mut Surroundings<'_, 'm>,
        mut data: Word<'m>,
    ) -> Word<'m> {
        for stage in self.stages.into_iter().rev() {
            data = match stage {
                Stage::Override {
                    select,
                    data: other,
                } => surroundings
                    .nets
                    .select(surroundings.rewriter, &select, &other, &data),
                Stage::Hold { loaded, pins } => surroundings.held(loaded, &pins, &data),
            };
        }
        data
    }
}

impl<'m> Surroundings<'_, 'm> {
    /// `data` while `loaded` is high, and what was there before otherwise.
    fn held(&mut self, loaded: Bit<'m>, pins: &ReadPins<'m>, data: &[Bit<'m>]) -> Word<'m> {
        let start = known_start(&pins.start);
        let last = self.register(
            "read_last",
            &pins.clock,
            data,
            loaded,
            pins.reset.as_ref(),
            start.as_deref(),
        );
        self.nets
            .select(self.rewriter, &vec![loaded; data.len()], data, &last)
    }
}
