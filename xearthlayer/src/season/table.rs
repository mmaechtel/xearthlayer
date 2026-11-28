//! A season's look precomputed for every RGB565 colour.
//!
//! A BC1 block stores two RGB565 endpoint colours, so there are only 65,536
//! colours a look can ever be asked about. Computing them once turns grading
//! a texture into two table reads per block.

use super::SeasonLook;

/// Number of RGB565 colours.
const COLOURS: usize = 1 << 16;

/// A [`SeasonLook`] applied to all 65,536 RGB565 colours.
pub struct GradeTable {
    colours: Box<[u16]>,
}

impl GradeTable {
    /// Build the table of a look.
    pub fn build(look: &SeasonLook) -> Self {
        let colours = (0..COLOURS)
            .map(|colour| {
                let colour = colour as u16;
                let rgb = [
                    f32::from(colour >> 11) / 31.0,
                    f32::from((colour >> 5) & 0x3f) / 63.0,
                    f32::from(colour & 0x1f) / 31.0,
                ];
                let [r, g, b] = look.grade(rgb);
                let quantise = |v: f32, max: f32| (v.clamp(0.0, 1.0) * max).round() as u16;
                (quantise(r, 31.0) << 11) | (quantise(g, 63.0) << 5) | quantise(b, 31.0)
            })
            .collect();
        Self { colours }
    }

    /// The graded colour of an RGB565 colour.
    #[inline]
    pub fn map(&self, colour: u16) -> u16 {
        self.colours[usize::from(colour)]
    }
}

impl std::fmt::Debug for GradeTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GradeTable").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::season::Season;

    fn rgb565(r: u16, g: u16, b: u16) -> u16 {
        (r << 11) | (g << 5) | b
    }

    #[test]
    fn the_neutral_look_is_the_identity() {
        let table = GradeTable::build(&SeasonLook::NEUTRAL);
        for colour in 0..=u16::MAX {
            assert_eq!(table.map(colour), colour);
        }
    }

    #[test]
    fn greys_stay_grey_under_a_vegetation_only_look() {
        let table = GradeTable::build(&SeasonLook::default_for(Season::Spring));
        for level in 0..32 {
            // Equal 5-bit red and blue with the matching 6-bit green is not
            // green-dominant, so it must come back untouched.
            let grey = rgb565(level, level * 2, level);
            assert_eq!(table.map(grey), grey);
        }
    }

    #[test]
    fn winter_moves_green_towards_red() {
        let table = GradeTable::build(&SeasonLook::default_for(Season::Winter));
        let grass = rgb565(9, 27, 6);
        let graded = table.map(grass);
        assert_ne!(graded, grass);
        assert!(graded >> 11 > 9, "red rises as green turns olive");
    }

    #[test]
    fn black_and_white_survive_the_defaults() {
        for season in Season::ALL {
            let table = GradeTable::build(&SeasonLook::default_for(season));
            assert_eq!(table.map(0), 0);
            assert_eq!(table.map(u16::MAX), u16::MAX);
        }
    }
}
