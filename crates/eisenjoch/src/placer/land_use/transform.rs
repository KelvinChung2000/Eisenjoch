/// `out[k] = sum_j mass[j] * |at[k] - pos[j]|` in one pass.
/// Panics unless `at` and `pos` ascend and the lengths of each pair agree.
pub(super) fn l1_transform_at(at: &[f64], pos: &[f64], mass: &[f64], out: &mut [f64]) {
    assert_eq!(pos.len(), mass.len());
    assert_eq!(at.len(), out.len());
    for axis in [at, pos] {
        assert!(
            axis.windows(2).all(|w| w[0] <= w[1]),
            "positions must ascend"
        );
    }
    let total_mass: f64 = mass.iter().sum();
    let total_moment: f64 = pos.iter().zip(mass).map(|(p, m)| p * m).sum();
    let (mut left_mass, mut left_moment) = (0.0, 0.0);
    let mut below = pos.iter().zip(mass).peekable();
    for (&x, out) in at.iter().zip(out) {
        while let Some((p, m)) = below.next_if(|(p, _)| **p <= x) {
            left_mass += m;
            left_moment += p * m;
        }
        *out = x * (2.0 * left_mass - total_mass) + total_moment - 2.0 * left_moment;
    }
}

/// `out[k] = sum_j mass[j] * |pos[k] - pos[j]|` in O(n) by prefix sums.
/// Panics unless `pos` ascends and all three slices share one length.
pub(super) fn l1_transform(pos: &[f64], mass: &[f64], out: &mut [f64]) {
    assert_eq!(pos.len(), mass.len());
    assert_eq!(pos.len(), out.len());
    assert!(
        pos.windows(2).all(|w| w[0] <= w[1]),
        "positions must ascend"
    );
    let total_mass: f64 = mass.iter().sum();
    let total_moment: f64 = pos.iter().zip(mass).map(|(p, m)| p * m).sum();
    let mut left_mass = 0.0;
    let mut left_moment = 0.0;
    for k in 0..pos.len() {
        let right_mass = total_mass - left_mass;
        let right_moment = total_moment - left_moment;
        out[k] = pos[k] * left_mass - left_moment + right_moment - pos[k] * right_mass;
        left_mass += mass[k];
        left_moment += pos[k] * mass[k];
    }
}

#[cfg(test)]
mod tests {
    use super::{l1_transform, l1_transform_at};
    use rstest::rstest;

    fn dense(pos: &[f64], mass: &[f64]) -> Vec<f64> {
        pos.iter()
            .map(|&p| pos.iter().zip(mass).map(|(&q, &m)| m * (p - q).abs()).sum())
            .collect()
    }

    #[rstest]
    #[case::single(vec![3.0], vec![2.0])]
    #[case::uniform(vec![0.0, 1.0, 2.0, 3.0], vec![1.0, 0.0, 2.0, 0.5])]
    #[case::uneven(vec![0.5, 4.0, 4.5, 11.0, 30.0], vec![0.25, 1.0, 0.0, 3.0, 0.125])]
    #[case::repeated(vec![1.0, 1.0, 2.0, 7.5], vec![1.0, 2.0, 3.0, 4.0])]
    #[case::grid_axis((0..33).map(|i| 8.0 * f64::from(i) + 3.5).collect(), (0..33).map(|i| f64::from((i * 7) % 5)).collect())]
    fn transform_matches_dense_reference(#[case] pos: Vec<f64>, #[case] mass: Vec<f64>) {
        let mut out = vec![0.0; pos.len()];
        l1_transform(&pos, &mass, &mut out);
        for (got, want) in out.iter().zip(dense(&pos, &mass)) {
            assert!(
                (got - want).abs() <= 1e-9 * want.abs().max(1.0),
                "{got} != {want}"
            );
        }
    }

    #[rstest]
    #[case::same(0.0)]
    #[case::below(-3.0)]
    #[case::above(2.5)]
    #[case::outside(40.0)]
    fn a_shifted_transform_matches_dense_reference(#[case] shift: f64) {
        let pos = [0.5, 4.0, 4.5, 11.0, 30.0];
        let mass = [0.25, 1.0, 0.0, 3.0, 0.125];
        let at = pos.map(|p| p + shift);
        let mut out = [0.0; 5];
        l1_transform_at(&at, &pos, &mass, &mut out);
        for (x, got) in at.iter().zip(out) {
            let want: f64 = pos.iter().zip(mass).map(|(p, m)| m * (x - p).abs()).sum();
            assert!((got - want).abs() < 1e-9, "{got} != {want}");
        }
    }

    #[rstest]
    #[case(3, 4, 1.0, 2.0)]
    #[case(5, 2, 1.0, 1.0)]
    #[case(6, 6, 0.5, 3.0)]
    fn separable_grid_transform_matches_dense_zone_product(
        #[case] nx: usize,
        #[case] ny: usize,
        #[case] a: f64,
        #[case] b: f64,
    ) {
        let zones = nx * ny;
        let px: Vec<f64> = (0..nx).map(|i| (i * i) as f64).collect();
        let py: Vec<f64> = (0..ny).map(|j| 2.0 * j as f64).collect();
        let p: Vec<f64> = (0..zones).map(|z| ((z * 13) % 7) as f64 / 7.0).collect();
        let mut mx = vec![0.0; nx];
        let mut my = vec![0.0; ny];
        for z in 0..zones {
            mx[z % nx] += p[z];
            my[z / nx] += p[z];
        }
        let mut tx = vec![0.0; nx];
        let mut ty = vec![0.0; ny];
        l1_transform(&px, &mx, &mut tx);
        l1_transform(&py, &my, &mut ty);
        for z in 0..zones {
            let want: f64 = (0..zones)
                .map(|w| {
                    p[w] * (a * (px[z % nx] - px[w % nx]).abs()
                        + b * (py[z / nx] - py[w / nx]).abs())
                })
                .sum();
            let got = a * tx[z % nx] + b * ty[z / nx];
            assert!(
                (got - want).abs() <= 1e-9 * want.max(1.0),
                "{got} != {want}"
            );
        }
    }
}
