//! Seasonal colour grading of ortho textures.
//!
//! Ortho photos are mostly taken in summer. This module gives them the
//! colours of the season of the flight by recolouring the DDS textures XEL
//! already generates, as they are served through FUSE. Nothing else is
//! downloaded, and no snow is attempted.
//!
//! The parts:
//!
//! - [`Season`] and [`SeasonMode`]: which season applies to a texture, from
//!   the day of the year and the texture's latitude.
//! - [`SeasonLook`] (`look.rs`): the five values of a season's colour change
//!   and the per-colour arithmetic.
//! - [`GradeTable`] (`table.rs`): a look precomputed for all 65,536 RGB565
//!   colours.
//! - `blocks.rs`: applies a table to the endpoint colours of BC1/BC3 blocks
//!   inside a byte range of a DDS file.
//! - [`SeasonGrader`] (`grader.rs`): the service FUSE calls per read.
//!
//! The DDS caches stay season-neutral: grading happens on the bytes of each
//! read, so a season change needs no download and no re-encode. See
//! `docs/dev/seasonal-colour-design.md`.

mod blocks;
mod grader;
mod look;
mod table;

pub use blocks::{graded_range, BlockLayout, DDS_HEADER_LEN};
pub use grader::{GradeCostSnapshot, SeasonGrader, SeasonSettings, SharedSimDate, SimDate};
pub use look::{SeasonLook, SeasonLookError};
pub use table::GradeTable;

use std::fmt;
use std::str::FromStr;

/// Latitude of the tropics in degrees. Between them (`|lat|` below this) no
/// seasonal change is applied: the four temperate seasons do not exist there.
pub const TROPIC_LATITUDE: f64 = 23.44;

/// First day (0-based day of a 365-day year) of astronomical spring in the
/// northern hemisphere: 20 March.
const SPRING_START: u16 = 78;
/// 21 June.
const SUMMER_START: u16 = 171;
/// 23 September.
const AUTUMN_START: u16 = 265;
/// 21 December.
const WINTER_START: u16 = 354;

/// One of the four temperate seasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Season {
    Spring,
    Summer,
    Autumn,
    Winter,
}

impl Season {
    /// All seasons, in the order used to index per-season arrays.
    pub const ALL: [Season; 4] = [
        Season::Spring,
        Season::Summer,
        Season::Autumn,
        Season::Winter,
    ];

    /// Position in [`Season::ALL`].
    pub fn index(self) -> usize {
        match self {
            Season::Spring => 0,
            Season::Summer => 1,
            Season::Autumn => 2,
            Season::Winter => 3,
        }
    }

    /// The config name of the season.
    pub fn name(self) -> &'static str {
        match self {
            Season::Spring => "spring",
            Season::Summer => "summer",
            Season::Autumn => "autumn",
            Season::Winter => "winter",
        }
    }

    /// The astronomical season of the northern hemisphere on a 0-based day
    /// of the year (`sim/time/local_date_days`: 0 is 1 January).
    pub fn northern(day_of_year: u16) -> Season {
        match day_of_year {
            d if d < SPRING_START => Season::Winter,
            d if d < SUMMER_START => Season::Spring,
            d if d < AUTUMN_START => Season::Summer,
            d if d < WINTER_START => Season::Autumn,
            _ => Season::Winter,
        }
    }

    /// The season half a year away, which is the same day's season in the
    /// other hemisphere.
    pub fn opposite(self) -> Season {
        match self {
            Season::Spring => Season::Autumn,
            Season::Summer => Season::Winter,
            Season::Autumn => Season::Spring,
            Season::Winter => Season::Summer,
        }
    }

    /// The season at a latitude on a day of the year: reversed in the
    /// southern hemisphere, `None` between the tropics.
    pub fn at(day_of_year: u16, latitude: f64) -> Option<Season> {
        if in_tropics(latitude) {
            return None;
        }
        let northern = Season::northern(day_of_year);
        Some(if latitude < 0.0 {
            northern.opposite()
        } else {
            northern
        })
    }
}

impl fmt::Display for Season {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether a latitude lies between the tropics.
pub fn in_tropics(latitude: f64) -> bool {
    latitude.abs() < TROPIC_LATITUDE
}

/// How the season of a texture is chosen (`season.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeasonMode {
    /// No grading at all: textures are served exactly as generated.
    Off,
    /// The season of the flight's date in X-Plane, by hemisphere.
    #[default]
    Auto,
    /// One season everywhere outside the tropics, whatever the date and
    /// hemisphere.
    Fixed(Season),
}

/// The values `season.mode` accepts.
pub const SEASON_MODE_VALUES: &[&str] = &["auto", "spring", "summer", "autumn", "winter", "off"];

impl SeasonMode {
    /// The config value of the mode.
    pub fn name(self) -> &'static str {
        match self {
            SeasonMode::Off => "off",
            SeasonMode::Auto => "auto",
            SeasonMode::Fixed(season) => season.name(),
        }
    }
}

impl fmt::Display for SeasonMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for SeasonMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "off" => Ok(SeasonMode::Off),
            "auto" => Ok(SeasonMode::Auto),
            "spring" => Ok(SeasonMode::Fixed(Season::Spring)),
            "summer" => Ok(SeasonMode::Fixed(Season::Summer)),
            "autumn" => Ok(SeasonMode::Fixed(Season::Autumn)),
            "winter" => Ok(SeasonMode::Fixed(Season::Winter)),
            _ => Err(format!("must be one of: {}", SEASON_MODE_VALUES.join(", "))),
        }
    }
}

/// Latitude in degrees of the centre of an ortho texture, from the row and
/// chunk zoom in its file name (`{row}_{col}_ZL{zoom}.dds`). A texture spans
/// 16 chunk rows, so its centre is at `row + 8`.
pub fn texture_latitude(row: u32, chunk_zoom: u8) -> f64 {
    let rows = 2f64.powi(i32::from(chunk_zoom));
    let half = (crate::coord::CHUNKS_PER_TILE_SIDE / 2) as f64;
    let y = (f64::from(row) + half) / rows;
    (std::f64::consts::PI * (1.0 - 2.0 * y))
        .sinh()
        .atan()
        .to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0-based day of a non-leap year.
    fn day(month: u16, day_of_month: u16) -> u16 {
        const BEFORE: [u16; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        BEFORE[usize::from(month - 1)] + day_of_month - 1
    }

    #[test]
    fn northern_seasons_start_on_the_astronomical_dates() {
        assert_eq!(Season::northern(day(3, 19)), Season::Winter);
        assert_eq!(Season::northern(day(3, 20)), Season::Spring);
        assert_eq!(Season::northern(day(6, 20)), Season::Spring);
        assert_eq!(Season::northern(day(6, 21)), Season::Summer);
        assert_eq!(Season::northern(day(9, 22)), Season::Summer);
        assert_eq!(Season::northern(day(9, 23)), Season::Autumn);
        assert_eq!(Season::northern(day(12, 20)), Season::Autumn);
        assert_eq!(Season::northern(day(12, 21)), Season::Winter);
        assert_eq!(Season::northern(day(1, 1)), Season::Winter);
        assert_eq!(Season::northern(day(12, 31)), Season::Winter);
    }

    #[test]
    fn a_day_past_the_year_is_winter() {
        // A leap year's day 365, or a value X-Plane should never send.
        assert_eq!(Season::northern(365), Season::Winter);
        assert_eq!(Season::northern(u16::MAX), Season::Winter);
    }

    #[test]
    fn the_southern_hemisphere_is_reversed() {
        let july = day(7, 15);
        assert_eq!(Season::at(july, 48.0), Some(Season::Summer));
        assert_eq!(Season::at(july, -34.0), Some(Season::Winter));
        let october = day(10, 15);
        assert_eq!(Season::at(october, 48.0), Some(Season::Autumn));
        assert_eq!(Season::at(october, -34.0), Some(Season::Spring));
    }

    #[test]
    fn between_the_tropics_there_is_no_season() {
        let january = day(1, 15);
        assert_eq!(Season::at(january, 0.0), None);
        assert_eq!(Season::at(january, 23.43), None);
        assert_eq!(Season::at(january, -23.43), None);
        assert_eq!(Season::at(january, 23.44), Some(Season::Winter));
        assert_eq!(Season::at(january, -23.44), Some(Season::Summer));
    }

    #[test]
    fn opposite_is_half_a_year_away() {
        for season in Season::ALL {
            assert_ne!(season.opposite(), season);
            assert_eq!(season.opposite().opposite(), season);
        }
    }

    #[test]
    fn index_matches_the_position_in_all() {
        for (i, season) in Season::ALL.iter().enumerate() {
            assert_eq!(season.index(), i);
        }
    }

    #[test]
    fn mode_round_trips_through_its_config_value() {
        for value in SEASON_MODE_VALUES {
            let mode: SeasonMode = value.parse().unwrap();
            assert_eq!(mode.name(), *value);
        }
        assert_eq!(" Autumn ".parse(), Ok(SeasonMode::Fixed(Season::Autumn)));
        assert!("monsoon".parse::<SeasonMode>().is_err());
        assert_eq!(SeasonMode::default(), SeasonMode::Auto);
    }

    #[test]
    fn texture_latitude_matches_the_tile_centre() {
        // Tile zoom 12 around 48N 11E: chunk zoom 16.
        let tile = crate::coord::to_tile_coords(48.0, 11.0, 12).unwrap();
        let (centre_lat, _) = crate::coord::tile_to_lat_lon_center(&tile);
        let (chunk_row, _, chunk_zoom) = tile.chunk_origin();
        let lat = texture_latitude(chunk_row, chunk_zoom);
        assert!(
            (lat - centre_lat).abs() < 1e-6,
            "{lat} against tile centre {centre_lat}"
        );
    }

    #[test]
    fn texture_latitude_is_negative_in_the_south() {
        let tile = crate::coord::to_tile_coords(-34.0, 151.0, 12).unwrap();
        let (chunk_row, _, chunk_zoom) = tile.chunk_origin();
        let lat = texture_latitude(chunk_row, chunk_zoom);
        assert!((-34.2..-33.8).contains(&lat), "{lat}");
    }
}
