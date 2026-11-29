//! The service FUSE calls on every read of a virtual ortho texture.
//!
//! [`SeasonGrader`] decides the season of a texture (mode, date, latitude),
//! keeps one [`GradeTable`] per season, built on first use, and grades the
//! byte range of a read. A texture whose season changes nothing (summer by
//! default, anything between the tropics, a neutral look) is served as the
//! zero-copy slice it always was.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tracing::info;

use super::{
    graded_range, texture_latitude, BlockLayout, GradeTable, Season, SeasonLook, SeasonMode,
};

/// Where the flight's date comes from.
pub trait SimDate: Send + Sync {
    /// The 0-based day of the year of the flight in X-Plane
    /// (`sim/time/local_date_days`), `None` while X-Plane has not reported it.
    fn day_of_year(&self) -> Option<u16>;
}

/// A shared [`SimDate`].
pub type SharedSimDate = Arc<dyn SimDate>;

impl SimDate for crate::aircraft_position::web_api::SharedSimState {
    fn day_of_year(&self) -> Option<u16> {
        self.read().ok().and_then(|state| state.local_date_days)
    }
}

/// The `[season]` settings: the mode and the look of each season.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeasonSettings {
    /// How the season is chosen.
    pub mode: SeasonMode,
    /// The look of each season, indexed by [`Season::index`].
    pub looks: [SeasonLook; 4],
}

impl Default for SeasonSettings {
    fn default() -> Self {
        Self {
            mode: SeasonMode::default(),
            looks: Season::ALL.map(SeasonLook::default_for),
        }
    }
}

impl SeasonSettings {
    /// The look of a season.
    pub fn look(&self, season: Season) -> &SeasonLook {
        &self.looks[season.index()]
    }

    /// Whether these settings can change any texture. False for mode `off`
    /// and when every look the mode can reach is neutral.
    pub fn is_active(&self) -> bool {
        match self.mode {
            SeasonMode::Off => false,
            SeasonMode::Auto => self.looks.iter().any(|look| !look.is_neutral()),
            SeasonMode::Fixed(season) => !self.look(season).is_neutral(),
        }
    }
}

/// The 0-based day of the year on this computer's clock: the date used in
/// `auto` mode until X-Plane reports the flight's date.
fn system_day_of_year() -> u16 {
    use chrono::Datelike;
    chrono::Local::now().ordinal0() as u16
}

/// What was last logged, so the season is logged when it changes and not on
/// every read. 0 is "nothing yet"; otherwise season index + 1, plus 8 when
/// the date came from X-Plane.
const NOTHING_LOGGED: u8 = 0;
const FROM_SIM: u8 = 8;

/// Graded bytes between two progress lines in the log: about 96 textures.
const REPORT_EVERY_BYTES: u64 = 1 << 30;

/// What grading has cost this session. Grading runs inside the FUSE read,
/// after the tile is resolved, so no executor or FUSE latency figure sees
/// it; these counters are its only measure.
#[derive(Debug, Default)]
struct GradeCost {
    reads: AtomicU64,
    bytes: AtomicU64,
    nanos: AtomicU64,
    slowest_nanos: AtomicU64,
}

/// A copy of the grading cost counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GradeCostSnapshot {
    /// Reads that were graded (ungraded reads are not counted).
    pub reads: u64,
    /// Bytes returned by those reads.
    pub bytes: u64,
    /// Time spent grading them, summed over all threads.
    pub total: Duration,
    /// The slowest single read.
    pub slowest: Duration,
}

impl GradeCostSnapshot {
    /// Mean time per graded read.
    pub fn mean(&self) -> Duration {
        match self.reads {
            0 => Duration::ZERO,
            reads => self.total / reads as u32,
        }
    }
}

/// Grades virtual ortho textures as they are read.
pub struct SeasonGrader {
    settings: SeasonSettings,
    /// One table per season, built on first use. `None` inside means the
    /// season's look is neutral and needs no table.
    tables: [OnceLock<Option<GradeTable>>; 4],
    sim_date: SharedSimDate,
    today: fn() -> u16,
    logged: AtomicU8,
    cost: GradeCost,
}

impl SeasonGrader {
    /// A grader for `settings`, following the date `sim_date` reports.
    pub fn new(settings: SeasonSettings, sim_date: SharedSimDate) -> Self {
        Self {
            settings,
            tables: Default::default(),
            sim_date,
            today: system_day_of_year,
            logged: AtomicU8::new(NOTHING_LOGGED),
            cost: GradeCost::default(),
        }
    }

    /// Replace the clock used until X-Plane reports the flight's date.
    pub fn with_today(mut self, today: fn() -> u16) -> Self {
        self.today = today;
        self
    }

    /// The settings this grader was built with.
    pub fn settings(&self) -> &SeasonSettings {
        &self.settings
    }

    /// The northern-hemisphere season in `auto` mode right now: from the
    /// flight's date when X-Plane has reported it, else from this computer's
    /// date. The bool says whether the date came from X-Plane.
    fn northern_now(&self) -> (Season, bool) {
        match self.sim_date.day_of_year() {
            Some(day) => (Season::northern(day), true),
            None => (Season::northern((self.today)()), false),
        }
    }

    /// The season of a texture at `latitude`, `None` when the texture is not
    /// graded: mode `off`, or a latitude between the tropics.
    pub fn season_at(&self, latitude: f64) -> Option<Season> {
        match self.settings.mode {
            SeasonMode::Off => None,
            SeasonMode::Fixed(season) => (!super::in_tropics(latitude)).then_some(season),
            SeasonMode::Auto => {
                if super::in_tropics(latitude) {
                    return None;
                }
                let (northern, from_sim) = self.northern_now();
                self.log_once(northern, from_sim);
                Some(if latitude < 0.0 {
                    northern.opposite()
                } else {
                    northern
                })
            }
        }
    }

    /// Log the season in use the first time and whenever it changes.
    fn log_once(&self, northern: Season, from_sim: bool) {
        let code = northern.index() as u8 + 1 + if from_sim { FROM_SIM } else { 0 };
        if self.logged.swap(code, Ordering::Relaxed) != code {
            info!(
                northern = %northern,
                southern = %northern.opposite(),
                source = if from_sim { "flight date in X-Plane" } else { "this computer's date" },
                "Seasonal colours: season in use"
            );
        }
    }

    /// The table of a season, `None` when its look is neutral.
    fn table(&self, season: Season) -> Option<&GradeTable> {
        self.tables[season.index()]
            .get_or_init(|| {
                let look = self.settings.look(season);
                (!look.is_neutral()).then(|| GradeTable::build(look))
            })
            .as_ref()
    }

    /// The table for the ortho texture `{row}_{col}_ZL{chunk_zoom}.dds`,
    /// `None` when the texture is to be served as it is.
    pub fn table_for(&self, row: u32, chunk_zoom: u8) -> Option<&GradeTable> {
        let season = self.season_at(texture_latitude(row, chunk_zoom))?;
        self.table(season)
    }

    /// The bytes `start..end` of the texture `tile`, graded for its season.
    ///
    /// Returns a slice of `tile` itself (no copy) when nothing is to change:
    /// no season, a neutral look, or bytes that are not a BC1/BC3 DDS.
    ///
    /// # Panics
    ///
    /// Panics when `start..end` is not a valid range of `tile`.
    pub fn serve(&self, row: u32, chunk_zoom: u8, tile: &Bytes, start: usize, end: usize) -> Bytes {
        let started = Instant::now();
        let graded = self.table_for(row, chunk_zoom).and_then(|table| {
            BlockLayout::of(tile).map(|layout| graded_range(tile, layout, table, start, end))
        });
        match graded {
            Some(bytes) => {
                self.record_cost(bytes.len() as u64, started.elapsed());
                Bytes::from(bytes)
            }
            None => tile.slice(start..end),
        }
    }

    /// Count one graded read, and log the running cost each time another
    /// [`REPORT_EVERY_BYTES`] has been graded.
    fn record_cost(&self, bytes: u64, elapsed: Duration) {
        let nanos = elapsed.as_nanos() as u64;
        self.cost.reads.fetch_add(1, Ordering::Relaxed);
        self.cost.nanos.fetch_add(nanos, Ordering::Relaxed);
        self.cost.slowest_nanos.fetch_max(nanos, Ordering::Relaxed);
        let before = self.cost.bytes.fetch_add(bytes, Ordering::Relaxed);
        if before / REPORT_EVERY_BYTES != (before + bytes) / REPORT_EVERY_BYTES {
            self.log_cost("Seasonal colours: grading cost so far");
        }
    }

    /// What grading has cost since this grader was built.
    pub fn cost(&self) -> GradeCostSnapshot {
        GradeCostSnapshot {
            reads: self.cost.reads.load(Ordering::Relaxed),
            bytes: self.cost.bytes.load(Ordering::Relaxed),
            total: Duration::from_nanos(self.cost.nanos.load(Ordering::Relaxed)),
            slowest: Duration::from_nanos(self.cost.slowest_nanos.load(Ordering::Relaxed)),
        }
    }

    fn log_cost(&self, message: &'static str) {
        let cost = self.cost();
        info!(
            graded_reads = cost.reads,
            graded_mib = cost.bytes >> 20,
            total_ms = cost.total.as_millis() as u64,
            mean_us_per_read = cost.mean().as_micros() as u64,
            slowest_us = cost.slowest.as_micros() as u64,
            "{message}"
        );
    }
}

impl Drop for SeasonGrader {
    /// The session's total, logged when the mount comes down.
    fn drop(&mut self) {
        if self.cost().reads > 0 {
            self.log_cost("Seasonal colours: grading cost this session");
        }
    }
}

impl std::fmt::Debug for SeasonGrader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeasonGrader")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dds::{DdsFormat, DdsHeader};
    use std::sync::Mutex;

    /// A date that can be set, or absent.
    struct FixedDate(Mutex<Option<u16>>);

    impl FixedDate {
        fn shared(day: Option<u16>) -> Arc<Self> {
            Arc::new(Self(Mutex::new(day)))
        }
        fn set(&self, day: Option<u16>) {
            *self.0.lock().unwrap() = day;
        }
    }

    impl SimDate for FixedDate {
        fn day_of_year(&self) -> Option<u16> {
            *self.0.lock().unwrap()
        }
    }

    const JANUARY: u16 = 14;
    const JULY: u16 = 195;
    const OCTOBER: u16 = 287;

    fn grader(mode: SeasonMode, day: Option<u16>) -> SeasonGrader {
        let settings = SeasonSettings {
            mode,
            ..SeasonSettings::default()
        };
        SeasonGrader::new(settings, FixedDate::shared(day)).with_today(|| JULY)
    }

    /// Row and chunk zoom of the texture at a latitude.
    fn texture_at(latitude: f64) -> (u32, u8) {
        let tile = crate::coord::to_tile_coords(latitude, 11.0, 12).unwrap();
        let (row, _, zoom) = tile.chunk_origin();
        (row, zoom)
    }

    /// One green BC1 block behind a header.
    fn green_tile() -> Bytes {
        let mut dds = DdsHeader::new(4, 4, 1, DdsFormat::BC1).to_bytes();
        let first: u16 = (10 << 11) | (40 << 5) | 6;
        let second: u16 = (4 << 11) | (20 << 5) | 3;
        dds.extend_from_slice(&first.to_le_bytes());
        dds.extend_from_slice(&second.to_le_bytes());
        dds.extend_from_slice(&0xE4E4_E4E4u32.to_le_bytes());
        Bytes::from(dds)
    }

    #[test]
    fn off_grades_nothing() {
        let grader = grader(SeasonMode::Off, Some(JANUARY));
        assert_eq!(grader.season_at(48.0), None);
        assert!(!grader.settings().is_active());
    }

    #[test]
    fn auto_follows_the_flight_date_by_hemisphere() {
        let grader = grader(SeasonMode::Auto, Some(OCTOBER));
        assert_eq!(grader.season_at(48.0), Some(Season::Autumn));
        assert_eq!(grader.season_at(-34.0), Some(Season::Spring));
        assert_eq!(grader.season_at(10.0), None, "between the tropics");
    }

    #[test]
    fn auto_uses_this_computers_date_until_x_plane_reports_one() {
        let date = FixedDate::shared(None);
        let grader =
            SeasonGrader::new(SeasonSettings::default(), date.clone()).with_today(|| JANUARY);
        assert_eq!(grader.season_at(48.0), Some(Season::Winter));
        date.set(Some(JULY));
        assert_eq!(grader.season_at(48.0), Some(Season::Summer));
    }

    #[test]
    fn auto_follows_a_date_change() {
        let date = FixedDate::shared(Some(JULY));
        let grader = SeasonGrader::new(SeasonSettings::default(), date.clone());
        assert_eq!(grader.season_at(48.0), Some(Season::Summer));
        date.set(Some(JANUARY));
        assert_eq!(grader.season_at(48.0), Some(Season::Winter));
    }

    #[test]
    fn a_fixed_season_ignores_date_and_hemisphere_but_not_the_tropics() {
        let grader = grader(SeasonMode::Fixed(Season::Autumn), Some(JANUARY));
        assert_eq!(grader.season_at(48.0), Some(Season::Autumn));
        assert_eq!(grader.season_at(-34.0), Some(Season::Autumn));
        assert_eq!(grader.season_at(5.0), None);
    }

    #[test]
    fn summer_and_the_tropics_have_no_table() {
        let (north_row, zoom) = texture_at(48.0);
        let (tropic_row, _) = texture_at(5.0);
        let summer = grader(SeasonMode::Auto, Some(JULY));
        assert!(summer.table_for(north_row, zoom).is_none(), "neutral look");
        let winter = grader(SeasonMode::Auto, Some(JANUARY));
        assert!(winter.table_for(north_row, zoom).is_some());
        assert!(winter.table_for(tropic_row, zoom).is_none());
    }

    #[test]
    fn an_ungraded_read_is_a_slice_of_the_tile() {
        let tile = green_tile();
        let (row, zoom) = texture_at(48.0);
        let served = grader(SeasonMode::Auto, Some(JULY)).serve(row, zoom, &tile, 0, tile.len());
        assert_eq!(served.as_ptr(), tile.as_ptr(), "no copy");
        assert_eq!(served, tile);
    }

    #[test]
    fn a_winter_read_is_graded_and_the_tile_is_untouched() {
        let tile = green_tile();
        let before = tile.clone();
        let (row, zoom) = texture_at(48.0);
        let grader = grader(SeasonMode::Auto, Some(JANUARY));

        let served = grader.serve(row, zoom, &tile, 0, tile.len());
        assert_eq!(served.len(), tile.len());
        assert_eq!(served[..128], tile[..128], "header as it was");
        assert_ne!(served[128..], tile[128..], "colours changed");
        assert_eq!(tile, before, "the cached tile stays season-neutral");

        // A read cut through the block gives the same bytes.
        let part = grader.serve(row, zoom, &tile, 130, 133);
        assert_eq!(part[..], served[130..133]);
    }

    #[test]
    fn only_graded_reads_are_counted_in_the_cost() {
        let tile = green_tile();
        let (row, zoom) = texture_at(48.0);

        let summer = grader(SeasonMode::Auto, Some(JULY));
        summer.serve(row, zoom, &tile, 0, tile.len());
        assert_eq!(summer.cost(), GradeCostSnapshot::default());
        assert_eq!(summer.cost().mean(), Duration::ZERO);

        let winter = grader(SeasonMode::Auto, Some(JANUARY));
        winter.serve(row, zoom, &tile, 0, tile.len());
        winter.serve(row, zoom, &tile, 128, 136);
        let cost = winter.cost();
        assert_eq!(cost.reads, 2);
        assert_eq!(cost.bytes, tile.len() as u64 + 8);
        assert!(cost.slowest <= cost.total);
        assert!(cost.mean() <= cost.slowest);
    }

    #[test]
    fn the_southern_hemisphere_gets_the_opposite_table() {
        let tile = green_tile();
        let (north_row, zoom) = texture_at(48.0);
        let (south_row, _) = texture_at(-40.0);
        let grader = grader(SeasonMode::Auto, Some(JANUARY));
        let north = grader.serve(north_row, zoom, &tile, 0, tile.len());
        let south = grader.serve(south_row, zoom, &tile, 0, tile.len());
        assert_ne!(north, tile, "northern winter");
        assert_eq!(south, tile, "southern summer");
    }

    #[test]
    fn bytes_that_are_not_a_dds_are_served_as_they_are() {
        let junk = Bytes::from(vec![7u8; 300]);
        let (row, zoom) = texture_at(48.0);
        let served = grader(SeasonMode::Auto, Some(JANUARY)).serve(row, zoom, &junk, 10, 200);
        assert_eq!(served[..], junk[10..200]);
    }

    #[test]
    fn settings_are_inactive_when_every_reachable_look_is_neutral() {
        let mut settings = SeasonSettings::default();
        assert!(settings.is_active());
        settings.mode = SeasonMode::Fixed(Season::Summer);
        assert!(!settings.is_active(), "summer is the photo as delivered");
        settings.mode = SeasonMode::Auto;
        settings.looks = [SeasonLook::NEUTRAL; 4];
        assert!(!settings.is_active());
    }

    #[test]
    fn shared_sim_state_reports_its_date() {
        let state = crate::aircraft_position::web_api::shared_sim_state();
        assert_eq!(state.day_of_year(), None);
        state.write().unwrap().local_date_days = Some(OCTOBER);
        assert_eq!(state.day_of_year(), Some(OCTOBER));
    }
}
