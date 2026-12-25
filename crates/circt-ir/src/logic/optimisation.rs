use std::sync::{mpsc, Arc};

use super::cover::Cover;
use super::recipe::Cookbook;
use super::resynthesis::{Goal, Resynthesis};
use super::sweep::Sweep;
use super::Network;
use crate::target::LutLibrary;

const DELAY_PASSES: usize = 6;

/// Improves the structure of a network step by step. The structure with the fewest gates
/// or the shortest paths does not always have the best cover, so it gives several to
/// `offer`.
struct Optimisation<Offer> {
    offer: Offer,
    cookbook: Cookbook,
}

impl Network {
    /// The cover with the least product of area and delay among several structures. Of
    /// equal covers, the first structure has it.
    pub(crate) fn mapped(&self, library: &LutLibrary) -> Cover {
        let (sender, covers) = mpsc::channel();
        rayon::scope(|scope| {
            let mut places = 0..;
            let offer = |structure: Arc<Self>| {
                let (place, sender) = (places.next(), sender.clone());
                scope.spawn(move |_| {
                    let cover = Cover::of(&structure, library);
                    let sent = sender.send((cover.cost.rank(), place, cover));
                    sent.expect("the receiver outlives the scope");
                });
            };
            let cookbook = Cookbook::default();
            Optimisation { offer, cookbook }.run(self.clone());
        });
        drop(sender);
        let best = covers.iter().min_by_key(|(rank, place, _)| (*rank, *place));
        let (_, _, cover) = best.expect("the network itself is one of the structures");
        cover
    }
}

impl<Offer: FnMut(Arc<Network>)> Optimisation<Offer> {
    fn run(mut self, network: Network) {
        let network = self.offered(network);
        let swept = self.offered(Sweep::run(&network));
        let smaller = self.with_fewer_gates(&swept);
        let swept = self.offered(Sweep::run(&smaller));
        let shorter = self.shortened(swept);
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
