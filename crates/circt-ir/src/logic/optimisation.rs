use super::cover::Cover;
use super::recipe::Cookbook;
use super::resynthesis::{Goal, Resynthesis};
use super::sweep::Sweep;
use super::Network;
use crate::target::LutLibrary;

const DELAY_PASSES: usize = 6;

/// Improves the structure of a network step by step. The structure with the fewest gates
/// or the shortest paths does not always have the best cover, so it covers several.
struct Optimisation<'l> {
    network: Network,
    cookbook: Cookbook,
    library: &'l LutLibrary,
    best: Option<Cover>,
}

impl Network {
    /// The cover with the least delay among several structures, and with the least area
    /// among those.
    pub(crate) fn mapped(&self, library: &LutLibrary) -> Cover {
        let mut optimisation = Optimisation {
            network: Sweep::run(self),
            cookbook: Cookbook::default(),
            library,
            best: None,
        };
        optimisation.cover();
        optimisation.resynthesise(Goal::Structures);
        optimisation.resynthesise(Goal::Gates);
        optimisation.sweep();
        optimisation.shorten();
        optimisation.resynthesise(Goal::Structures);
        optimisation.resynthesise(Goal::Gates);
        optimisation.cover();
        optimisation.sweep();
        optimisation.resynthesise(Goal::Gates);
        optimisation.cover();
        optimisation
            .best
            .expect("the first cover is the best at first")
    }
}

impl Optimisation<'_> {
    fn sweep(&mut self) {
        self.network = Sweep::run(&self.network);
        self.cover();
    }

    fn resynthesise(&mut self, goal: Goal) {
        self.network = Resynthesis::of(&self.network).run(&mut self.cookbook, goal);
    }

    fn shorten(&mut self) {
        for _ in 0..DELAY_PASSES {
            let slowest = self.network.slowest();
            self.resynthesise(Goal::Delay);
            self.cover();
            if self.network.slowest() >= slowest {
                return;
            }
        }
    }

    fn cover(&mut self) {
        let cover = Cover::of(&self.network, self.library);
        if self.best.as_ref().is_none_or(|best| cover.cost < best.cost) {
            self.best = Some(cover);
        }
    }
}
