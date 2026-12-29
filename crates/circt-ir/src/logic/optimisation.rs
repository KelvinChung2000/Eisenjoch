use std::sync::{mpsc, Arc};

use rayon::prelude::*;

use super::cover::{Cover, Draft};
use super::recipe::Cookbook;
use super::resynthesis::{Goal, Resynthesis};
use super::sweep::Sweep;
use super::Network;
use crate::target::LutLibrary;

const DELAY_PASSES: usize = 6;
/// The largest draft worth finishing, in percent of the smallest. The best cover of each
/// of 24 designs came from a draft of at most 101.2 %.
const PROMISING_PERCENT: u128 = 102;

/// Improves the structure of a network step by step. The structure with the fewest gates
/// or the shortest paths does not always have the best cover, so it gives several to
/// `offer`.
struct Optimisation<Offer> {
    offer: Offer,
    cookbook: Cookbook,
}

impl Network {
    /// Refines the cover with the least product of area and delay among several structures.
    /// Of equal covers, the first structure has it.
    pub(crate) fn mapped(&self, library: &LutLibrary) -> Cover {
        let (sender, drafts) = mpsc::channel();
        rayon::scope(|scope| {
            let mut structures: Vec<Arc<Self>> = Vec::new();
            let offer = |structure: Arc<Self>| {
                if structures.contains(&structure) {
                    return;
                }
                let (place, sender) = (structures.len(), sender.clone());
                structures.push(structure.clone());
                scope.spawn(move |_| {
                    let sent = sender.send((place, Draft::of(structure, library)));
                    sent.expect("the receiver outlives the scope");
                });
            };
            let cookbook = Cookbook::default();
            Optimisation { offer, cookbook }.run(self.clone());
        });
        drop(sender);
        let mut drafts: Vec<_> = drafts.iter().collect();
        let product = |draft: &Draft| draft.cost().product();
        let least = drafts.iter().map(|(_, draft)| product(draft)).min();
        let least = least.expect("the network itself is one of the structures");
        drafts.retain(|(_, draft)| product(draft) * 100 <= least * PROMISING_PERCENT);
        let covers = drafts.into_par_iter();
        let covers = covers.map(|(place, mut draft)| (draft.finished(), place, draft));
        let best = covers.min_by_key(|(cover, place, _)| (cover.cost.rank(), *place));
        let (_, _, draft) = best.expect("the least draft is promising");
        draft.refined()
    }

    /// A cover of the network without its redundant gates, to compare it with other networks.
    pub(crate) fn sketched(&self, library: &LutLibrary) -> Cover {
        Draft::of(Arc::new(Sweep::run(self)), library).finished()
    }
}

impl<Offer: FnMut(Arc<Network>)> Optimisation<Offer> {
    fn run(mut self, network: Network) {
        let network = self.offered(network);
        let swept = self.offered(Sweep::run(&network));
        let smaller = self.with_fewer_gates(&swept);
        let swept = self.offered(Sweep::run(&smaller));
        let shorter = self.shortened(swept);
        self.offer_shortest(&shorter);
        let smaller = self.with_fewer_gates(&shorter);
        let smaller = self.offered(smaller);
        let swept = self.offered(Sweep::run(&smaller));
        let last = self.resynthesised(&swept, Goal::Gates);
        self.offered(last);
    }

    fn offered(&mut self, network: Network) -> Arc<Network> {
        let network = Arc::new(network);
        (self.offer)(network.clone());
        network
    }

    fn resynthesised(&mut self, network: &Network, goal: Goal) -> Network {
        Resynthesis::of(network).run(&mut self.cookbook, goal)
    }

    fn with_fewer_gates(&mut self, network: &Network) -> Network {
        let network = self.resynthesised(network, Goal::Structures);
        self.resynthesised(&network, Goal::Gates)
    }

    fn offer_shortest(&mut self, network: &Network) {
        let shorter = |network: &Network, cookbook: &mut Cookbook| {
            let shorter = Resynthesis::of(network).run(cookbook, Goal::SlowestPaths);
            (shorter.slowest() < network.slowest()).then_some(shorter)
        };
        let first = shorter(network, &mut self.cookbook);
        let steps = std::iter::successors(first, |last| shorter(last, &mut self.cookbook));
        if let Some(shortest) = steps.last() {
            self.offered(shortest);
        }
    }

    fn shortened(&mut self, mut network: Arc<Network>) -> Arc<Network> {
        for _ in 0..DELAY_PASSES {
            let shorter = self.resynthesised(&network, Goal::Delay);
            let shorter = self.offered(shorter);
            let is_shorter = shorter.slowest() < network.slowest();
            network = shorter;
            if !is_shorter {
                break;
            }
        }
        network
    }
}
