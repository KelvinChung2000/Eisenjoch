use rayon::prelude::*;

use super::cover::Cover;
use super::recipe::Cookbook;
use super::resynthesis::{Goal, Resynthesis};
use super::sweep::Sweep;
use super::Network;
use crate::target::LutLibrary;

const DELAY_PASSES: usize = 6;

/// Improves the structure of a network step by step. The structure with the fewest gates
/// or the shortest paths does not always have the best cover, so it keeps several.
struct Optimisation {
    structures: Vec<Network>,
    cookbook: Cookbook,
}

impl Network {
    /// The cover with the least product of area and delay among several structures.
    pub(crate) fn mapped(&self, library: &LutLibrary) -> Cover {
        let mut optimisation = Optimisation {
            structures: vec![self.clone()],
            cookbook: Cookbook::default(),
        };
        optimisation.run();
        let structures = optimisation.structures.par_iter();
        let covers = structures.map(|network| Cover::of(network, library));
        let covers: Vec<_> = covers.collect();
        let best = covers.into_iter().min_by_key(|cover| cover.cost.rank());
        best.expect("the network itself is one of the structures")
    }
}

impl Optimisation {
    fn run(&mut self) {
        let swept = Sweep::run(self.last());
        self.structures.push(swept);
        let smaller = self.with_fewer_gates(self.last().clone());
        self.structures.push(Sweep::run(&smaller));
        self.shorten();
        let smaller = self.with_fewer_gates(self.last().clone());
        let swept = Sweep::run(&smaller);
        let last = self.resynthesised(&swept, Goal::Gates);
        self.structures.extend([smaller, swept, last]);
    }

    fn last(&self) -> &Network {
        let last = self.structures.last();
        last.expect("the network itself is one of the structures")
    }

    fn resynthesised(&mut self, network: &Network, goal: Goal) -> Network {
        Resynthesis::of(network).run(&mut self.cookbook, goal)
    }

    fn with_fewer_gates(&mut self, network: Network) -> Network {
        let network = self.resynthesised(&network, Goal::Structures);
        self.resynthesised(&network, Goal::Gates)
    }

    fn shorten(&mut self) {
        for _ in 0..DELAY_PASSES {
            let network = self.last().clone();
            let shorter = self.resynthesised(&network, Goal::Delay);
            let is_shorter = shorter.slowest() < network.slowest();
            self.structures.push(shorter);
            if !is_shorter {
                return;
            }
        }
    }
}
