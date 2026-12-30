use std::iter;

/// The number of values that fit into a domain.
const MAX_VALUES: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct OptionId(pub(crate) usize);

/// An input of a description that only selects. The cell takes it as a parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CellOption {
    pub(crate) name: String,
    pub(crate) width: u32,
}

impl CellOption {
    pub(super) const MAX_WIDTH: u32 = MAX_VALUES.trailing_zeros();

    pub(super) fn values(&self) -> impl Iterator<Item = u8> + Clone {
        0..1_u8 << self.width
    }

    fn domain(&self) -> u64 {
        self.values()
            .fold(0, |domain, value| domain | 1_u64 << value)
    }
}

/// The values of some options that belong together.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Relation {
    options: Vec<OptionId>,
    rows: Vec<Vec<u8>>,
}

impl Relation {
    pub(super) fn new(options: Vec<OptionId>, rows: Vec<Vec<u8>>) -> Self {
        Self { options, rows }
    }

    fn of_value(option: OptionId, value: u8) -> Self {
        Self::new(vec![option], vec![vec![value]])
    }

    pub(super) fn rows(&self) -> &[Vec<u8>] {
        &self.rows
    }

    pub(super) fn never_holds(&self) -> bool {
        self.rows.is_empty()
    }
}

/// The values that each option can still have, and the relations between them.
#[derive(Clone, Debug)]
pub(crate) struct Domains<'d> {
    values: Vec<u64>,
    relations: Vec<&'d Relation>,
}

impl<'d> Domains<'d> {
    pub(crate) fn of(options: &[CellOption]) -> Self {
        Self {
            values: options.iter().map(CellOption::domain).collect(),
            relations: Vec::new(),
        }
    }

    /// Keeps the values that fulfil the relation too. Returns `false` if an option has
    /// none left.
    #[must_use]
    pub(crate) fn require(&mut self, relation: &'d Relation) -> bool {
        if !self.relations.contains(&relation) {
            self.relations.push(relation);
        }
        while let Some(changed) = self.shrink() {
            if !changed {
                return true;
            }
        }
        false
    }

    /// Returns whether a domain got smaller, or `None` if one is empty.
    fn shrink(&mut self) -> Option<bool> {
        let mut changed = false;
        for Relation { options, rows } in &self.relations {
            let mut left = vec![0_u64; options.len()];
            for row in rows {
                let mut cells = options.iter().zip(row);
                if cells.all(|(option, value)| self.values[option.0] >> value & 1 == 1) {
                    for (left, value) in left.iter_mut().zip(row) {
                        *left |= 1 << value;
                    }
                }
            }
            for (option, left) in options.iter().zip(left) {
                if left == 0 {
                    return None;
                }
                let values = &mut self.values[option.0];
                changed |= *values != left;
                *values = left;
            }
        }
        Some(changed)
    }

    /// The lowest value of each option that agrees with those of the options before it.
    pub(crate) fn lowest(&self) -> Option<Vec<u8>> {
        let open = (self.values.iter()).position(|values| values.count_ones() > 1);
        let Some(open) = open else {
            let values = self.values.iter();
            return Some(values.map(|value| value.trailing_zeros() as u8).collect());
        };
        let left = iter::successors(Some(self.values[open]), |left| Some(left & (left - 1)));
        let values = left.take_while(|left| *left != 0);
        values
            .map(|left| left.trailing_zeros() as u8)
            .find_map(|value| {
                let relation = Relation::of_value(OptionId(open), value);
                let mut fixed = Domains {
                    values: self.values.clone(),
                    relations: self.relations.clone(),
                };
                fixed.require(&relation).then(|| fixed.lowest())?
            })
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn options() -> Vec<CellOption> {
        let option = |name: &str, width| CellOption {
            name: name.to_owned(),
            width,
        };
        vec![option("DEPTH", 2), option("USED", 1), option("KIND", 2)]
    }

    fn relation(options: &[usize], rows: &[&[u8]]) -> Relation {
        let options = options.iter().copied().map(OptionId).collect();
        Relation::new(options, rows.iter().map(|row| row.to_vec()).collect())
    }

    #[rstest]
    #[case::nothing_known(&[], Some(vec![0, 0, 0]))]
    #[case::one_option(&[relation(&[0], &[&[1], &[2], &[3]])], Some(vec![1, 0, 0]))]
    #[case::two_relations(
        &[relation(&[0], &[&[1], &[2], &[3]]), relation(&[0], &[&[0], &[1], &[3]])],
        Some(vec![1, 0, 0])
    )]
    #[case::one_follows_from_another(
        &[relation(&[1, 2], &[&[0, 0], &[1, 2]]), relation(&[2], &[&[1], &[2]])],
        Some(vec![0, 1, 2])
    )]
    #[case::contradiction(&[relation(&[1], &[&[0]]), relation(&[1], &[&[1]])], None)]
    fn the_domains_keep_what_every_relation_allows(
        #[case] relations: &[Relation],
        #[case] expected: Option<Vec<u8>>,
    ) {
        let options = options();
        let mut domains = Domains::of(&options);
        let is_possible = relations.iter().all(|relation| domains.require(relation));
        let lowest = is_possible.then(|| domains.lowest()).flatten();
        assert_eq!(lowest, expected);
    }
}
