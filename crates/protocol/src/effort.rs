//! The effort scale of `delegate_subagent` and the job templates
//! (`docs/site/specs/delegate-model-effort.md` section 5.1): a number from
//! 0 to 100 laid over a model's own ordered levels.

use crate::{AvailableModelDescriptor, AvailableVariantDescriptor};

/// The highest effort number.
pub const EFFORT_MAX: i64 = 100;

impl AvailableModelDescriptor {
    /// The model's variants as an effort control lists them: in
    /// `variant_order`, then any that order leaves out, in the catalog's
    /// order. The first is the least thinking.
    pub fn ordered_variants(&self) -> Vec<&AvailableVariantDescriptor> {
        let ordered = self
            .variant_order
            .iter()
            .filter_map(|id| self.variants.iter().find(|variant| &variant.id == id));
        let rest = self
            .variants
            .iter()
            .filter(|variant| !self.variant_order.contains(&variant.id));
        ordered.chain(rest).collect()
    }
}

/// The level `effort` picks among `levels` ordered levels:
/// `round(effort * (levels - 1) / 100)`, an exact tie going to the lower
/// level. `None` when `effort` is negative (the default level), above
/// [`EFFORT_MAX`], or there are fewer than two levels (nothing to choose).
#[must_use]
pub fn effort_level_index(effort: i64, levels: usize) -> Option<usize> {
    if !(0..=EFFORT_MAX).contains(&effort) || levels < 2 {
        return None;
    }
    let scaled = u128::from(effort.unsigned_abs()) * (levels as u128 - 1);
    // Rounds half down: 50 of 100 stays below, 51 goes up.
    usize::try_from((scaled + 49) / 100).ok()
}

/// The number a client saves for the level at `index` of `levels`: the
/// middle, `floor((lo + hi) / 2)`, of the numbers that pick it. `None` when
/// there are fewer than two levels or `index` is not one of them.
#[must_use]
pub fn effort_band_middle(index: usize, levels: usize) -> Option<i64> {
    if levels < 2 || index >= levels {
        return None;
    }
    let mut band =
        (0..=EFFORT_MAX).filter(|effort| effort_level_index(*effort, levels) == Some(index));
    let lo = band.next()?;
    let hi = band.next_back().unwrap_or(lo);
    Some((lo + hi) / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picks(levels: usize) -> Vec<usize> {
        [0, 25, 50, 75, 100]
            .into_iter()
            .filter_map(|effort| effort_level_index(effort, levels))
            .collect()
    }

    #[test]
    fn five_levels_have_the_documented_bands() {
        for (index, lo, hi) in [
            (0, 0, 12),
            (1, 13, 37),
            (2, 38, 62),
            (3, 63, 87),
            (4, 88, 100),
        ] {
            assert_eq!(effort_level_index(lo, 5), Some(index));
            assert_eq!(effort_level_index(hi, 5), Some(index));
        }
        assert_eq!(picks(5), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn two_levels_split_at_fifty_with_the_tie_going_down() {
        assert_eq!(effort_level_index(50, 2), Some(0));
        assert_eq!(effort_level_index(51, 2), Some(1));
        assert_eq!(effort_level_index(0, 2), Some(0));
        assert_eq!(effort_level_index(100, 2), Some(1));
    }

    #[test]
    fn four_levels_round_the_quarter_points_down_on_exact_ties() {
        // 75 * 3 / 100 = 2.25 rounds to 2; 50 * 3 / 100 = 1.5 ties down to 1.
        assert_eq!(effort_level_index(75, 4), Some(2));
        assert_eq!(effort_level_index(50, 4), Some(1));
        assert_eq!(effort_level_index(51, 4), Some(2));
        assert_eq!(effort_level_index(100, 4), Some(3));
    }

    #[test]
    fn six_levels_cover_the_whole_scale() {
        let mut last = 0;
        for effort in 0..=100 {
            let index = effort_level_index(effort, 6).expect("in range");
            assert!(index >= last && index < 6);
            last = index;
        }
        assert_eq!(effort_level_index(0, 6), Some(0));
        assert_eq!(effort_level_index(100, 6), Some(5));
    }

    #[test]
    fn no_level_is_picked_with_a_negative_number_too_many_or_fewer_than_two() {
        assert_eq!(effort_level_index(-1, 5), None);
        assert_eq!(effort_level_index(101, 5), None);
        assert_eq!(effort_level_index(50, 1), None);
        assert_eq!(effort_level_index(50, 0), None);
    }

    #[test]
    fn band_middles_land_back_on_their_levels() {
        let middles = |levels| {
            (0..levels)
                .map(|index| effort_band_middle(index, levels).expect("middle"))
                .collect::<Vec<_>>()
        };
        assert_eq!(middles(5), vec![6, 25, 50, 75, 94]);
        assert_eq!(middles(2), vec![25, 75]);
        for levels in [2, 4, 5, 6] {
            for (index, middle) in middles(levels).into_iter().enumerate() {
                assert_eq!(effort_level_index(middle, levels), Some(index));
            }
        }
        assert_eq!(effort_band_middle(0, 1), None);
        assert_eq!(effort_band_middle(5, 5), None);
    }
}
