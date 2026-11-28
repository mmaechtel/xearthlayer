//! The colour change of one season: five values and the arithmetic they
//! drive.
//!
//! Every value runs from -1 to 1 and 0 means no change. They are applied in
//! a fixed order: brightness, contrast, saturation, temperature, vegetation.
//! The first four act on every colour; vegetation acts only on colours that
//! are green in the photo (green above both red and blue), so brown fields,
//! roofs, roads and water keep their hue.

use std::fmt;
use std::str::FromStr;

use super::Season;

/// Gain change at the end of the brightness scale.
const BRIGHTNESS_RANGE: f32 = 0.5;
/// Slope change around mid grey at the end of the contrast scale.
const CONTRAST_RANGE: f32 = 0.5;
/// Red and blue change at the end of the temperature scale.
const TEMPERATURE_RANGE: f32 = 0.12;
/// Degrees the hue of a green turns towards yellow and russet at
/// vegetation = 1.
const VEGETATION_HUE_RANGE: f32 = 75.0;
/// The hue a turned green stops at: russet. Without the stop a yellowish
/// green would be turned through red into magenta.
const RUSSET_HUE: f32 = 20.0;
/// The hue a fresher green moves towards at vegetation = -1.
const FRESH_HUE: f32 = 115.0;
/// Saturation gain of a fresher green at vegetation = -1.
const FRESH_SATURATION_GAIN: f32 = 0.35;
/// How far green must lead red and blue, as a share of green, for the
/// vegetation change to apply in full. Below it the change fades in, so a
/// colour on the edge of being green does not jump.
const GREEN_LEAD_FULL: f32 = 0.12;

/// Rec. 709 luma weights.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// The five values of a season's colour change, each from -1 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeasonLook {
    /// Darker (negative) or brighter (positive).
    pub brightness: f32,
    /// Flatter (negative) or more contrast (positive), around mid grey.
    pub contrast: f32,
    /// Paler (negative, -1 is grey) or more colourful (positive).
    pub saturation: f32,
    /// Cooler (negative: blue up, red down) or warmer (positive).
    pub temperature: f32,
    /// Greens only: fresher green (negative) or turned towards yellow and
    /// russet (positive).
    pub vegetation: f32,
}

/// Why a season's five values could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonLookError(String);

impl fmt::Display for SeasonLookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SeasonLookError {}

impl SeasonLook {
    /// The look that changes nothing.
    pub const NEUTRAL: SeasonLook = SeasonLook {
        brightness: 0.0,
        contrast: 0.0,
        saturation: 0.0,
        temperature: 0.0,
        vegetation: 0.0,
    };

    /// What a config value must look like, for error messages and help.
    pub const FORMAT: &'static str =
        "five numbers from -1 to 1: brightness contrast saturation temperature vegetation";

    /// The discreet default look of a season.
    ///
    /// - spring: green a little yellower
    /// - summer: the photo as delivered
    /// - autumn: green a little yellower still, and paler
    /// - winter: green turns olive
    pub fn default_for(season: Season) -> SeasonLook {
        match season {
            Season::Spring => SeasonLook {
                vegetation: 0.1,
                ..SeasonLook::NEUTRAL
            },
            Season::Summer => SeasonLook::NEUTRAL,
            Season::Autumn => SeasonLook {
                saturation: -0.1,
                vegetation: 0.25,
                ..SeasonLook::NEUTRAL
            },
            Season::Winter => SeasonLook {
                saturation: -0.15,
                vegetation: 0.4,
                ..SeasonLook::NEUTRAL
            },
        }
    }

    /// Whether the look changes nothing, so grading can be skipped.
    pub fn is_neutral(&self) -> bool {
        *self == SeasonLook::NEUTRAL
    }

    /// Apply the look to one colour, components from 0 to 1.
    pub fn grade(&self, rgb: [f32; 3]) -> [f32; 3] {
        let [mut r, mut g, mut b] = rgb;

        // 1. Brightness: a gain.
        let gain = 1.0 + BRIGHTNESS_RANGE * self.brightness;
        r *= gain;
        g *= gain;
        b *= gain;

        // 2. Contrast: slope around mid grey.
        let slope = 1.0 + CONTRAST_RANGE * self.contrast;
        r = (r - 0.5) * slope + 0.5;
        g = (g - 0.5) * slope + 0.5;
        b = (b - 0.5) * slope + 0.5;

        // 3. Saturation: distance from the colour's own grey.
        let luma = LUMA[0] * r + LUMA[1] * g + LUMA[2] * b;
        let keep = 1.0 + self.saturation;
        r = luma + (r - luma) * keep;
        g = luma + (g - luma) * keep;
        b = luma + (b - luma) * keep;

        // 4. Temperature: red against blue.
        r *= 1.0 + TEMPERATURE_RANGE * self.temperature;
        b *= 1.0 - TEMPERATURE_RANGE * self.temperature;

        let graded = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];

        // 5. Vegetation: greens only.
        turn_green(graded, self.vegetation)
    }
}

/// Turn the hue of a green colour: towards yellow and russet for a positive
/// amount, towards a fresher green for a negative one. Colours whose green
/// does not lead both red and blue are returned unchanged.
fn turn_green(rgb: [f32; 3], amount: f32) -> [f32; 3] {
    let [r, g, b] = rgb;
    if amount == 0.0 || g <= r || g <= b {
        return rgb;
    }

    // Green is the largest component, so in HSV: value is green, and the hue
    // lies between yellow (60) and cyan (180).
    let lead = (g - r.max(b)) / g;
    let weight = (lead / GREEN_LEAD_FULL).min(1.0);
    let low = r.min(b);
    let chroma = g - low;
    let hue = 120.0 + 60.0 * (b - r) / chroma;
    let saturation = chroma / g;

    let (hue, saturation) = if amount > 0.0 {
        let turned = (hue - VEGETATION_HUE_RANGE * amount * weight).max(RUSSET_HUE.min(hue));
        (turned, saturation)
    } else {
        let strength = -amount * weight;
        (
            hue + (FRESH_HUE - hue) * strength,
            (saturation * (1.0 + FRESH_SATURATION_GAIN * strength)).min(1.0),
        )
    };

    hsv_to_rgb(hue, saturation, g)
}

/// HSV to RGB, hue in degrees from 0 to 360.
fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let chroma = value * saturation;
    let sector = (hue / 60.0).rem_euclid(6.0);
    let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (r, g, b) = match sector as u8 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let lift = value - chroma;
    [r + lift, g + lift, b + lift]
}

impl FromStr for SeasonLook {
    type Err = SeasonLookError;

    /// Five numbers from -1 to 1, separated by spaces or commas, in the
    /// order brightness, contrast, saturation, temperature, vegetation.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || SeasonLookError(format!("must be {}", SeasonLook::FORMAT));
        let values = s
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.parse::<f32>()
                    .ok()
                    .filter(|v| (-1.0..=1.0).contains(v))
                    .ok_or_else(invalid)
            })
            .collect::<Result<Vec<f32>, _>>()?;
        match values[..] {
            [brightness, contrast, saturation, temperature, vegetation] => Ok(SeasonLook {
                brightness,
                contrast,
                saturation,
                temperature,
                vegetation,
            }),
            _ => Err(invalid()),
        }
    }
}

impl fmt::Display for SeasonLook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {} {}",
            self.brightness, self.contrast, self.saturation, self.temperature, self.vegetation
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRASS: [f32; 3] = [0.30, 0.42, 0.20];
    const BROWN_FIELD: [f32; 3] = [0.50, 0.40, 0.28];
    const ROOF: [f32; 3] = [0.60, 0.30, 0.25];
    const ROAD: [f32; 3] = [0.45, 0.45, 0.45];
    const WATER: [f32; 3] = [0.15, 0.25, 0.35];

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    fn only(set: impl Fn(&mut SeasonLook)) -> SeasonLook {
        let mut look = SeasonLook::NEUTRAL;
        set(&mut look);
        look
    }

    /// Hue in degrees of a colour.
    fn hue(rgb: [f32; 3]) -> f32 {
        let [r, g, b] = rgb;
        let max = r.max(g).max(b);
        let chroma = max - r.min(g).min(b);
        let h = if max == r {
            ((g - b) / chroma).rem_euclid(6.0)
        } else if max == g {
            (b - r) / chroma + 2.0
        } else {
            (r - g) / chroma + 4.0
        };
        h * 60.0
    }

    #[test]
    fn neutral_changes_nothing() {
        for colour in [GRASS, BROWN_FIELD, ROOF, ROAD, WATER, [0.0; 3], [1.0; 3]] {
            assert!(close(SeasonLook::NEUTRAL.grade(colour), colour));
        }
        assert!(SeasonLook::NEUTRAL.is_neutral());
    }

    #[test]
    fn summer_is_the_photo_as_delivered() {
        assert!(SeasonLook::default_for(Season::Summer).is_neutral());
        for season in [Season::Spring, Season::Autumn, Season::Winter] {
            assert!(!SeasonLook::default_for(season).is_neutral());
        }
    }

    #[test]
    fn brightness_is_a_gain() {
        let brighter = only(|l| l.brightness = 1.0).grade(ROAD);
        assert!(close(brighter, [0.675; 3]));
        let darker = only(|l| l.brightness = -1.0).grade(ROAD);
        assert!(close(darker, [0.225; 3]));
    }

    #[test]
    fn contrast_pivots_on_mid_grey() {
        let look = only(|l| l.contrast = 1.0);
        assert!(close(look.grade([0.5; 3]), [0.5; 3]));
        assert!(look.grade([0.7; 3])[0] > 0.7);
        assert!(look.grade([0.3; 3])[0] < 0.3);
    }

    #[test]
    fn saturation_at_minus_one_is_grey() {
        let [r, g, b] = only(|l| l.saturation = -1.0).grade(GRASS);
        assert!((r - g).abs() < 1e-5 && (g - b).abs() < 1e-5);
    }

    #[test]
    fn temperature_moves_red_against_blue_by_twelve_percent() {
        let warm = only(|l| l.temperature = 1.0).grade(ROAD);
        assert!(close(warm, [0.45 * 1.12, 0.45, 0.45 * 0.88]));
        let cool = only(|l| l.temperature = -1.0).grade(ROAD);
        assert!(close(cool, [0.45 * 0.88, 0.45, 0.45 * 1.12]));
    }

    #[test]
    fn results_stay_in_range() {
        let extreme = SeasonLook {
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            temperature: 1.0,
            vegetation: 1.0,
        };
        for colour in [GRASS, BROWN_FIELD, ROOF, ROAD, WATER, [0.0; 3], [1.0; 3]] {
            for c in extreme.grade(colour) {
                assert!((0.0..=1.0).contains(&c), "{c}");
            }
        }
    }

    #[test]
    fn vegetation_leaves_everything_that_is_not_green_alone() {
        for amount in [-1.0, 1.0] {
            let look = only(|l| l.vegetation = amount);
            for colour in [BROWN_FIELD, ROOF, ROAD, WATER] {
                assert!(close(look.grade(colour), colour), "{colour:?}");
            }
        }
    }

    #[test]
    fn positive_vegetation_turns_green_towards_yellow_and_russet() {
        // A pure green, far enough from russet that the full turn fits.
        let forest = [0.20, 0.42, 0.22];
        let before = hue(forest);
        let slight = hue(only(|l| l.vegetation = 0.25).grade(forest));
        let full = hue(only(|l| l.vegetation = 1.0).grade(forest));
        assert!((before - slight - 75.0 * 0.25).abs() < 0.1, "{slight}");
        assert!((before - full - 75.0).abs() < 0.1, "{full}");
    }

    #[test]
    fn a_turned_green_stops_at_russet() {
        // A yellowish green: 75 degrees further would pass red.
        let yellow_green = [0.45, 0.55, 0.10];
        assert!(hue(yellow_green) < 95.0);
        let turned = only(|l| l.vegetation = 1.0).grade(yellow_green);
        assert!((hue(turned) - RUSSET_HUE).abs() < 0.1, "{}", hue(turned));
    }

    #[test]
    fn negative_vegetation_makes_a_fresher_green() {
        let fresh = only(|l| l.vegetation = -1.0).grade(GRASS);
        assert!((hue(fresh) - FRESH_HUE).abs() < 0.1);
        let chroma = |c: [f32; 3]| c[1] - c[0].min(c[2]);
        assert!(chroma(fresh) > chroma(GRASS));
        assert!((fresh[1] - GRASS[1]).abs() < 1e-5, "value is kept");
    }

    #[test]
    fn vegetation_fades_in_at_the_edge_of_green() {
        // Green barely leads: the change must be small, not a jump.
        let barely = [0.400, 0.402, 0.20];
        let turned = only(|l| l.vegetation = 1.0).grade(barely);
        assert!((hue(barely) - hue(turned)).abs() < 5.0);
        assert!(turned.iter().zip(barely).all(|(a, b)| (a - b).abs() < 0.03));
    }

    #[test]
    fn winter_default_turns_grass_olive() {
        let olive = SeasonLook::default_for(Season::Winter).grade(GRASS);
        let h = hue(olive);
        assert!((55.0..85.0).contains(&h), "olive hue, got {h}");
        let chroma = |c: [f32; 3]| c[1].max(c[0]) - c[2];
        assert!(chroma(olive) < chroma(GRASS), "and paler");
    }

    #[test]
    fn parses_five_values_separated_by_spaces_or_commas() {
        let expected = SeasonLook {
            brightness: 0.1,
            contrast: -0.2,
            saturation: 0.0,
            temperature: 1.0,
            vegetation: -1.0,
        };
        assert_eq!("0.1 -0.2 0 1 -1".parse(), Ok(expected));
        assert_eq!("0.1, -0.2, 0, 1, -1".parse(), Ok(expected));
        assert_eq!("  0.1,-0.2,0,1,-1 ".parse(), Ok(expected));
    }

    #[test]
    fn rejects_the_wrong_count_range_or_text() {
        for bad in [
            "",
            "0 0 0 0",
            "0 0 0 0 0 0",
            "0 0 0 0 1.5",
            "0 0 0 0 x",
            "0 0 0 0 NaN",
        ] {
            let err = bad.parse::<SeasonLook>().unwrap_err();
            assert!(err.to_string().contains("five numbers"), "{bad:?}");
        }
    }

    #[test]
    fn display_round_trips() {
        for season in Season::ALL {
            let look = SeasonLook::default_for(season);
            assert_eq!(look.to_string().parse(), Ok(look));
        }
        assert_eq!(SeasonLook::NEUTRAL.to_string(), "0 0 0 0 0");
    }
}
