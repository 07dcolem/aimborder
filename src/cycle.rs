//! Visibility cycle: off -> 16:9 -> 4:3 -> off.

use crate::config::AspectMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CyclePos {
    Off,
    SixteenNine,
    FourThree,
}

pub fn position(visible: bool, aspect: AspectMode) -> CyclePos {
    if !visible {
        CyclePos::Off
    } else {
        match aspect {
            AspectMode::SixteenNine => CyclePos::SixteenNine,
            AspectMode::FourThree => CyclePos::FourThree,
        }
    }
}

pub fn next(pos: CyclePos) -> CyclePos {
    match pos {
        CyclePos::Off => CyclePos::SixteenNine,
        CyclePos::SixteenNine => CyclePos::FourThree,
        CyclePos::FourThree => CyclePos::Off,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_cycle_and_hidden_restart() {
        let mut pos = CyclePos::Off;
        pos = next(pos);
        assert_eq!(pos, CyclePos::SixteenNine);
        pos = next(pos);
        assert_eq!(pos, CyclePos::FourThree);
        pos = next(pos);
        assert_eq!(pos, CyclePos::Off);
        pos = next(pos);
        assert_eq!(pos, CyclePos::SixteenNine);
    }

    #[test]
    fn hidden_four_three_still_counts_as_off() {
        assert_eq!(position(false, AspectMode::FourThree), CyclePos::Off);
        assert_eq!(
            next(position(false, AspectMode::FourThree)),
            CyclePos::SixteenNine
        );
        assert_eq!(
            next(position(true, AspectMode::SixteenNine)),
            CyclePos::FourThree
        );
        assert_eq!(next(position(true, AspectMode::FourThree)), CyclePos::Off);
    }
}
