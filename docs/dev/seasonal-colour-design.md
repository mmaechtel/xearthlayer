# Seasonal Colour Design

Ortho photos are mostly taken in summer. XEarthLayer gives them the colours of the season of the flight by recolouring the DDS textures it already generates, as they are read through FUSE. No other imagery is downloaded, and no snow is attempted: white cannot be made credibly from a summer photo.

Code: `xearthlayer/src/season/`. User documentation: `[season]` in [configuration.md](../configuration.md).

The technique (recolouring BC1 endpoints through a table of all RGB565 colours) is the one OrthoStudio XP Live describes for its "season" look. This is an independent implementation of that description; no code was copied (OrthoStudio XP is GPLv3 with additional terms, XEarthLayer is MIT).

## Which season

`season.mode` chooses:

| Mode | Season of a texture |
|------|---------------------|
| `auto` (default) | The astronomical season of the flight's date, reversed in the southern hemisphere |
| `spring`, `summer`, `autumn`, `winter` | That season in both hemispheres |
| `off` | None: no grader is installed and every read is the zero-copy slice it was before |

In every mode a texture between the tropics (`|latitude| < 23.44°`) is left alone.

- **Date**: `sim/time/local_date_days` (0 = 1 January), subscribed as an optional dataref on the Web API connection that already carries position and sim state, and held in `SimState::local_date_days`. A missing dataref never fails the connection. Until X-Plane reports a date, `auto` uses this computer's date.
- **Seasons** (`Season::northern`): spring from 20 March, summer from 21 June, autumn from 23 September, winter from 21 December. X-Plane's date has no year, so the days are those of a 365-day year.
- **Latitude**: the latitude of the texture's own centre, computed from the row and chunk zoom in its file name (`texture_latitude`), not the aircraft's. A flight across the equator or a tropic gets the right season on each side.

### Season changes during a session

The season is not fixed at flight start: every read asks for the current date. X-Plane reads each texture once, so after a date change only textures loaded afterwards show the new season. That was chosen over latching the first date because a new flight on another date reloads its scenery and then gets the right season with nothing to reset, and because a latch taken before X-Plane reported a date would hold this computer's date for the whole session. The cost is a seam when the date is changed mid-flight, or when a flight crosses midnight on one of four days of the year.

The season in use is logged at INFO when it is first needed and whenever it changes (`Seasonal colours: season in use`), with whether the date came from X-Plane.

On macOS virtual DDS files are served through the kernel page cache (see [fuse-filesystem.md](fuse-filesystem.md)), so a texture X-Plane reads again after a season change may come from pages graded for the earlier season.

## The colour change

A season's look is five values from -1 to 1, 0 meaning no change, applied in this order (`SeasonLook::grade`):

| # | Value | Effect | At the end of the scale |
|---|-------|--------|-------------------------|
| 1 | brightness | Gain on every component | ±50% |
| 2 | contrast | Slope around mid grey | ±50% |
| 3 | saturation | Distance from the colour's own grey (Rec. 709 luma) | -1 is grey, +1 doubles |
| 4 | temperature | Red up and blue down (warmer), or the reverse | ±12% |
| 5 | vegetation | Hue of greens only | +1 turns 75° towards yellow and russet, -1 moves to a fresh green (hue 115°) with 35% more saturation |

Vegetation acts only on colours that are green in the photo: green above both red and blue. Brown fields, roofs, roads and water are untouched. Two details keep it from producing artefacts:

- The change fades in with how far green leads the larger of red and blue (full at a lead of 12% of green), so a colour on the edge of being green does not jump.
- A turned hue stops at russet (20°); without the stop a yellowish green would turn through red into magenta.

The arithmetic is done on the stored (gamma-encoded) values.

Defaults (`SeasonLook::default_for`), deliberately discreet:

| Season | brightness | contrast | saturation | temperature | vegetation | Reads as |
|--------|-----------|----------|------------|-------------|------------|----------|
| spring | 0 | 0 | 0 | 0 | 0.1 | green a little yellower |
| summer | 0 | 0 | 0 | 0 | 0 | the photo as delivered |
| autumn | 0 | 0 | -0.1 | 0 | 0.25 | green yellower and paler |
| winter | 0 | 0 | -0.15 | 0 | 0.4 | green turns olive |

These were chosen from the arithmetic and have not been tuned in the simulator yet.

## Recolouring blocks, not pixels

A BC1 block is 8 bytes: two RGB565 endpoint colours and a 2-bit index for each of its 16 pixels. Recolouring the two endpoints recolours all 16 pixels. There are only 65,536 RGB565 colours, so a look is precomputed once as a `GradeTable` and grading a block is two table reads.

- **BC3**: the colour half of a 16-byte BC3 block is the same 8 bytes after 8 bytes of alpha; the alpha is copied untouched.
- **Mode switch** (`blocks.rs` `regrade`): a BC1 block whose first endpoint is greater than its second has four colours; otherwise it has three, and index 3 is transparent black. A table can reverse the order of two endpoints, so the block is put back into the mode it was encoded in:
  - four-colour block, order reversed: swap the endpoints and mirror every index (0↔1, 2↔3);
  - four-colour block, endpoints now equal: every pixel takes index 0 (equal endpoints mean three-colour mode, where index 3 would be black);
  - three-colour block, order reversed: swap the endpoints and exchange indices 0 and 1 only, so the mean and the transparent pixels stay.
  
  The colour half of a BC3 block always has four colours, in either order, so it is remapped with no reordering.

Measured (`season::blocks::tests`):

- Against the graded photo before encoding, recolouring blocks is 1.4 to 1.7 levels (of 255) away on average, where grading the pixels and then encoding is 1.3 (`recolouring_blocks_matches_grading_pixels_then_encoding`, ISPC BC1, default looks).
- A table builds in about 2 ms and a whole 10.66 MiB texture grades in about 18 ms on one core of the development machine (`timing_of_a_full_texture`, release build). One FUSE read is at most 1 MiB, so about 2 ms.

## Where it runs: per read, in FUSE

```
X-Plane read(offset, size)
  └─ Fuse3OrthoUnionFS::read
       ├─ lit texture  → LitTextureSource          (never graded)
       └─ ortho texture → tile (cache or executor) (season-neutral)
            └─ SeasonGrader::serve(row, zoom, tile, offset, end)
                 ├─ no season / neutral look / not BC1 or BC3 → tile.slice(..)   zero copy
                 └─ graded_range(tile, layout, table, offset, end)              copy of the window
```

After its 128-byte header a DDS file is nothing but blocks, level after level, so every block of every mipmap level sits at `128 + n × block size`. Any byte range can therefore be graded on its own: `graded_range` copies the window, grades from the source tile every block the window touches (a block cut by either end is graded whole), and writes the bytes that fall inside the window. The result does not depend on how the kernel splits a file into reads, which is tested for every start and end over a small file.

Consequences:

- **The caches stay season-neutral.** Memory, DDS disk and chunk disk hold what the encoder produced. A season change needs no download, no re-encode and no cache clear, and `season.mode` or a look can be changed between sessions freely.
- **No extra memory is pinned.** The tile an open handle memoises is still the cache's own allocation; only the window of each read is copied. A graded read costs one copy of at most 1 MiB plus the table reads. Reads that are not graded (summer by default, the tropics, mode `off`) keep the zero-copy path of #237.
- **Every encoder works.** Grading runs after encoding, so ISPC, software and GPU tiles are treated alike. The layout is read from the FourCC of the tile itself (`DXT1` or `DXT5`); anything else is served as it is.
- **Lit textures are left alone.** They are served by the lit source on a separate branch and never reach the grader.
- **Installed DDS files are left alone.** Only virtual (generated) textures are graded; real files in a package or patch pass through unchanged.

The placeholder texture served when generation fails or times out goes through the same path; it has no green, so only a look with non-zero global values changes it.

## Wiring

`ServiceOrchestrator::new` passes `[season]` and the shared sim state to `MountManager::set_season`. Settings that can change no texture (`SeasonSettings::is_active` false: mode `off`, or every reachable look neutral) install no grader. Otherwise the consolidated ortho mount gets `Fuse3OrthoUnionFS::with_season_grader`. Tables are built on first use, one per season, inside `OnceLock`s.

`SimDate` is the one-method trait the grader reads the date through; `SharedSimState` implements it, and tests inject a fixed date.

## Configuration

`[season]` has five keys: `mode`, and `spring`, `summer`, `autumn`, `winter`, each holding its five values on one line (spaces or commas). One line per season was chosen over twenty separate keys: a look is edited as a whole, and the `ConfigKey` surface stays small.

## Performance

### What is known

Measured in a development container, synthetic data, one core, release build:

| | |
|---|---|
| Table build, once per season | about 2 ms |
| A whole texture (10.66 MiB) | about 18 ms |
| One FUSE read (at most 1 MiB) | about 2 ms |

Against the rest of the pipeline, per texture:

| Path | Cost without grading | Grading adds |
|------|---------------------|--------------|
| Cold download | about 1 to 2 s | about 1% |
| Re-encode from cached chunks | about 50 to 200 ms | 10 to 35% |
| DDS disk cache hit | about 3.5 ms | about five times as much |
| Memory cache hit | under 1 ms | grading is nearly all of it |

So grading shows where XEarthLayer is fastest, on cache hits, and stays about 18 ms per texture in absolute terms. Summer by default, the tropics and `mode = off` cost nothing.

Nothing has been measured in a flight.

### Risks

- **Boundary bursts.** At a DSF boundary X-Plane reads hundreds of textures, almost all from cache. 500 textures are about 9 CPU-seconds spread over the cores: nothing on 16 cores, possibly felt on 4 to 6 cores shared with the simulator.
- **Work on the Tokio workers.** Grading runs inline in the async `read`, not on the blocking pool: about 2 ms per read during which that worker serves nothing else.
- **Copies.** Each graded read copies its window (up to 1 MiB, freed when the reply is sent), which gives up the zero-copy delivery of #237 for graded textures. A 1 MiB allocation is at the `M_MMAP_THRESHOLD` pin (see CLAUDE.md, Process Memory Management), so it may be an `mmap`/`munmap` pair per read. Not measured.
- **macOS** serves repeat reads from the page cache, so a file is mostly graded once.

### Measuring it

The FUSE latency line of the dashboard and the `fuse_latency_*` fields of the metrics log **do not show grading**: they measure waits for tile generation in the executor and exclude cache hits by construction, and grading runs afterwards, in the read. The grader therefore keeps its own counters (`SeasonGrader::cost`) and logs them at INFO:

- `Seasonal colours: grading cost so far`, each time another 1 GiB (about 96 textures) has been graded;
- `Seasonal colours: grading cost this session`, when the mount comes down.

Fields: `graded_reads`, `graded_mib`, `total_ms` (summed over threads), `mean_us_per_read`, `slowest_us`. Only graded reads are counted.

A measurement:

1. Build a release binary of this branch.
2. Set `[season] mode = winter` (a fixed season grades every texture outside the tropics, whatever the date) and fly a route across at least one DSF boundary, with a warm cache so the reads are cache hits. Stop XEarthLayer and take the `grading cost this session` line from the log.
3. Set `mode = off`, restart, fly the same route. No cache clear is needed between the runs.
4. Compare, between the two runs: X-Plane's frame time and any stutter at the boundary, the scenery load time at flight start, and XEarthLayer's CPU time (`ps -o cputime` at the end of each run).

What the numbers mean:

- `total_ms / graded_mib` is the cost per MiB on this machine; about 1.7 ms was measured in the container.
- `mean_us_per_read` near 2000 for 1 MiB reads is as expected. A `slowest_us` far above the mean (tens of milliseconds) means reads were descheduled under load, which is the boundary-burst risk above showing.
- If frame time and load time do not differ between the runs, nothing below is worth doing.

### If it needs to be faster

In order of expected gain for effort:

1. **Skip blocks the table does not change.** With the default looks only green endpoints change, so most blocks of most textures need no write; a block whose two endpoints map to themselves can be left as copied.
2. **Reuse buffers** in place of an allocation per read.
3. **Split large reads over cores** (rayon over block ranges).

Not recommended: grading the whole texture once per open handle (pins another 10.66 MiB per handle, against the pinned-tile budget), or grading at cache write (the caches would no longer be season-neutral).

## Not done

- **Fade at the tropics.** The change stops at 23.44° with a hard edge between a graded texture and an ungraded one. With the default looks only greens differ. A fade would need a table per strength step.
- **Dashboard.** The season in use is logged, not shown in the Status pane.
- **Tuning by flight** of the default looks.
- **Snow.**
