//! Recolouring BC1/BC3 blocks inside a byte range of a DDS file.
//!
//! A BC1 block is 8 bytes: two RGB565 endpoint colours and a 2-bit index for
//! each of its 16 pixels. Recolouring only the two endpoints through a
//! [`GradeTable`] recolours all 16 pixels, at a small fraction of the cost of
//! decoding, grading and encoding again. The colour half of a BC3 block is
//! the same 8 bytes after 8 bytes of alpha.
//!
//! After the 128-byte header a DDS file is nothing but blocks, mipmap level
//! after mipmap level, so every block of every level sits at
//! `128 + n * block size`. That lets any byte range of the file be graded on
//! its own: the blocks the range touches are graded from the source tile,
//! and the bytes inside the range are copied out.
//!
//! The care point is BC1's mode switch. A block whose first endpoint is
//! greater than its second has four colours; otherwise it has three and
//! index 3 is transparent black. A table can reverse the order of two
//! endpoints, so the block is put back into the mode it was encoded in by
//! swapping the endpoints and rewriting the indices.

use super::GradeTable;

/// Length of the DDS header (magic plus `DDS_HEADER`); blocks start here.
pub const DDS_HEADER_LEN: usize = 128;

/// Offset of the pixel format's FourCC in the header.
const FOURCC_OFFSET: usize = 84;

/// Bytes of the colour part of a block.
const COLOUR_LEN: usize = 8;

/// Low bit of every 2-bit index.
const INDEX_LOW_BITS: u32 = 0x5555_5555;

/// How the blocks of a DDS file are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockLayout {
    /// BC1 (DXT1): 8-byte blocks, all colour.
    Bc1,
    /// BC3 (DXT5): 16-byte blocks, 8 bytes of alpha then 8 of colour.
    Bc3,
}

impl BlockLayout {
    /// The layout a DDS file declares in its header, `None` when the bytes
    /// are not a BC1 or BC3 DDS (such a file is served ungraded).
    pub fn of(dds: &[u8]) -> Option<BlockLayout> {
        if dds.len() < DDS_HEADER_LEN || &dds[..4] != b"DDS " {
            return None;
        }
        match &dds[FOURCC_OFFSET..FOURCC_OFFSET + 4] {
            b"DXT1" => Some(BlockLayout::Bc1),
            b"DXT5" => Some(BlockLayout::Bc3),
            _ => None,
        }
    }

    /// Bytes per block.
    fn block_len(self) -> usize {
        match self {
            BlockLayout::Bc1 => 8,
            BlockLayout::Bc3 => 16,
        }
    }

    /// Offset of the colour part inside a block.
    fn colour_offset(self) -> usize {
        match self {
            BlockLayout::Bc1 => 0,
            BlockLayout::Bc3 => 8,
        }
    }
}

/// Recolour the colour part of one block.
///
/// `mode_switch` is true for BC1, whose endpoint order selects between four
/// colours and three colours plus transparent black. The colour part of a
/// BC3 block always has four colours, in either order.
fn regrade(colour: [u8; COLOUR_LEN], table: &GradeTable, mode_switch: bool) -> [u8; COLOUR_LEN] {
    let first = u16::from_le_bytes([colour[0], colour[1]]);
    let second = u16::from_le_bytes([colour[2], colour[3]]);
    let mut indices = u32::from_le_bytes([colour[4], colour[5], colour[6], colour[7]]);

    let mut new_first = table.map(first);
    let mut new_second = table.map(second);

    if mode_switch {
        if first > second {
            // Four colours: 0 = first, 1 = second, 2 and 3 between them.
            if new_first < new_second {
                // Reversed order: swap, and mirror every index (0<->1, 2<->3).
                std::mem::swap(&mut new_first, &mut new_second);
                indices ^= INDEX_LOW_BITS;
            } else if new_first == new_second {
                // Both endpoints became one colour, which puts the block in
                // three-colour mode where index 3 is black. Every pixel has
                // that one colour, so every pixel takes index 0.
                indices = 0;
            }
        } else if first < second && new_first > new_second {
            // Three colours: 0 = first, 1 = second, 2 = their mean, 3 =
            // transparent black. Swap, and exchange 0 and 1 only.
            std::mem::swap(&mut new_first, &mut new_second);
            indices ^= !(indices >> 1) & INDEX_LOW_BITS;
        }
        // Equal endpoints stay equal (one table entry), and a three-colour
        // block whose endpoints became equal still has index 3 black.
    }

    let mut out = [0u8; COLOUR_LEN];
    out[0..2].copy_from_slice(&new_first.to_le_bytes());
    out[2..4].copy_from_slice(&new_second.to_le_bytes());
    out[4..8].copy_from_slice(&indices.to_le_bytes());
    out
}

/// The bytes `start..end` of a DDS file, with every block the range touches
/// recoloured through `table`.
///
/// The result has the same length as `dds[start..end]`. Header bytes and BC3
/// alpha bytes are copied as they are. A block cut by either end of the range
/// is graded whole from `dds`, so the result does not depend on how a file is
/// split into reads.
///
/// # Panics
///
/// Panics when `start..end` is not a valid range of `dds`.
pub fn graded_range(
    dds: &[u8],
    layout: BlockLayout,
    table: &GradeTable,
    start: usize,
    end: usize,
) -> Vec<u8> {
    let mut out = dds[start..end].to_vec();

    let block_len = layout.block_len();
    let colour_offset = layout.colour_offset();
    let mode_switch = layout == BlockLayout::Bc1;

    let first_block = start.saturating_sub(DDS_HEADER_LEN) / block_len;
    let mut block_start = DDS_HEADER_LEN + first_block * block_len;

    // A trailing partial block cannot be graded and is left as copied.
    while block_start < end && block_start + block_len <= dds.len() {
        let colour_start = block_start + colour_offset;
        let colour_end = colour_start + COLOUR_LEN;

        if colour_end > start && colour_start < end {
            let mut colour = [0u8; COLOUR_LEN];
            colour.copy_from_slice(&dds[colour_start..colour_end]);
            let graded = regrade(colour, table, mode_switch);

            let from = colour_start.max(start);
            let to = colour_end.min(end);
            out[from - start..to - start]
                .copy_from_slice(&graded[from - colour_start..to - colour_start]);
        }

        block_start += block_len;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dds::{DdsFormat, DdsHeader};
    use crate::season::{Season, SeasonLook};

    fn rgb565(r: u16, g: u16, b: u16) -> u16 {
        (r << 11) | (g << 5) | b
    }

    fn rgb888(colour: u16) -> [i32; 3] {
        let r = i32::from(colour >> 11);
        let g = i32::from((colour >> 5) & 0x3f);
        let b = i32::from(colour & 0x1f);
        [
            (r << 3) | (r >> 2),
            (g << 2) | (g >> 4),
            (b << 3) | (b >> 2),
        ]
    }

    fn block(first: u16, second: u16, indices: u32) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..2].copy_from_slice(&first.to_le_bytes());
        out[2..4].copy_from_slice(&second.to_le_bytes());
        out[4..8].copy_from_slice(&indices.to_le_bytes());
        out
    }

    fn parts(block: [u8; 8]) -> (u16, u16, u32) {
        (
            u16::from_le_bytes([block[0], block[1]]),
            u16::from_le_bytes([block[2], block[3]]),
            u32::from_le_bytes([block[4], block[5], block[6], block[7]]),
        )
    }

    /// The 16 pixels of a block as a decoder shows them; `None` is the
    /// transparent black of BC1's three-colour mode.
    fn decode(block: [u8; 8], mode_switch: bool) -> Vec<Option<[i32; 3]>> {
        let (first, second, indices) = parts(block);
        let (a, b) = (rgb888(first), rgb888(second));
        let mix = |x: [i32; 3], y: [i32; 3], wx: i32, wy: i32| {
            [0, 1, 2].map(|i| (x[i] * wx + y[i] * wy) / (wx + wy))
        };
        let palette: [Option<[i32; 3]>; 4] = if first > second || !mode_switch {
            [
                Some(a),
                Some(b),
                Some(mix(a, b, 2, 1)),
                Some(mix(a, b, 1, 2)),
            ]
        } else {
            [Some(a), Some(b), Some(mix(a, b, 1, 1)), None]
        };
        (0..16)
            .map(|pixel| palette[((indices >> (2 * pixel)) & 3) as usize])
            .collect()
    }

    /// A real table together with a colour pair whose order it reverses.
    ///
    /// Full desaturation orders colours by luma, where green outweighs red:
    /// a colour with more red but far less green is greater as RGB565 and
    /// darker as grey.
    fn reversing_table() -> (GradeTable, u16, u16) {
        let look = SeasonLook {
            saturation: -1.0,
            ..SeasonLook::NEUTRAL
        };
        let table = GradeTable::build(&look);
        let high = rgb565(20, 10, 10);
        let low = rgb565(19, 60, 10);
        assert!(high > low);
        assert!(table.map(high) < table.map(low), "the table reverses them");
        (table, high, low)
    }

    #[test]
    fn layout_is_read_from_the_header() {
        let bc1 = DdsHeader::new(8, 8, 1, DdsFormat::BC1).to_bytes();
        let bc3 = DdsHeader::new(8, 8, 1, DdsFormat::BC3).to_bytes();
        assert_eq!(BlockLayout::of(&bc1), Some(BlockLayout::Bc1));
        assert_eq!(BlockLayout::of(&bc3), Some(BlockLayout::Bc3));
    }

    #[test]
    fn anything_else_has_no_layout() {
        assert_eq!(BlockLayout::of(b"DDS "), None, "too short");
        assert_eq!(BlockLayout::of(&[0u8; 200]), None, "no magic");
        let mut other = DdsHeader::new(8, 8, 1, DdsFormat::BC1).to_bytes();
        other[84..88].copy_from_slice(b"DX10");
        assert_eq!(BlockLayout::of(&other), None, "another format");
    }

    #[test]
    fn the_identity_table_changes_no_block() {
        let table = GradeTable::build(&SeasonLook::NEUTRAL);
        for original in [
            block(rgb565(20, 40, 10), rgb565(5, 10, 3), 0xE4E4_E4E4),
            block(rgb565(5, 10, 3), rgb565(20, 40, 10), 0xE4E4_E4E4),
            block(rgb565(7, 7, 7), rgb565(7, 7, 7), 0),
        ] {
            assert_eq!(regrade(original, &table, true), original);
        }
    }

    #[test]
    fn a_four_colour_block_stays_four_colour_when_the_order_reverses() {
        let (table, high, low) = reversing_table();
        // Every index value appears: 0, 1, 2, 3 repeating.
        let original = block(high, low, 0xE4E4_E4E4);
        let graded = regrade(original, &table, true);

        let (first, second, _) = parts(graded);
        assert!(first > second, "still four-colour mode");
        assert_eq!((first, second), (table.map(low), table.map(high)));

        // Each pixel shows the graded version of what it showed before:
        // endpoints exactly, in-between colours still in between.
        let expected = decode(block(table.map(high), table.map(low), 0xE4E4_E4E4), false);
        assert_eq!(decode(graded, true), expected);
        assert!(decode(graded, true).iter().all(Option::is_some));
    }

    #[test]
    fn endpoints_that_become_equal_leave_no_black_pixel() {
        // Full desaturation plus full darkening maps near-black colours to
        // one value.
        let look = SeasonLook {
            brightness: -1.0,
            contrast: -1.0,
            saturation: -1.0,
            ..SeasonLook::NEUTRAL
        };
        let table = GradeTable::build(&look);
        let high = rgb565(16, 32, 17);
        let low = rgb565(16, 32, 16);
        assert!(high > low);
        assert_eq!(table.map(high), table.map(low), "the table merges them");

        let graded = regrade(block(high, low, 0xFFFF_FFFF), &table, true);
        let (first, second, indices) = parts(graded);
        assert_eq!(first, second);
        assert_eq!(indices, 0, "no pixel may keep index 3");
        assert!(decode(graded, true).iter().all(Option::is_some));
    }

    #[test]
    fn a_three_colour_block_keeps_its_transparent_pixels() {
        let (table, high, low) = reversing_table();
        // Three-colour mode: first below second. Indices 0, 1, 2, 3.
        let original = block(low, high, 0xE4E4_E4E4);
        let graded = regrade(original, &table, true);

        let (first, second, _) = parts(graded);
        assert!(first < second, "still three-colour mode");

        let before = decode(original, true);
        let after = decode(graded, true);
        let expected = decode(block(table.map(low), table.map(high), 0xE4E4_E4E4), false);
        for pixel in 0..16 {
            match before[pixel] {
                None => assert_eq!(after[pixel], None, "transparent stays transparent"),
                Some(_) if pixel % 4 < 2 => assert_eq!(after[pixel], expected[pixel]),
                Some(_) => assert!(after[pixel].is_some()),
            }
        }
    }

    #[test]
    fn bc3_colour_is_remapped_without_reordering() {
        let (table, high, low) = reversing_table();
        let original = block(high, low, 0xE4E4_E4E4);
        let graded = regrade(original, &table, false);
        assert_eq!(
            parts(graded),
            (table.map(high), table.map(low), 0xE4E4_E4E4),
            "BC3 colour has four colours in either order"
        );
    }

    /// A DDS file of `blocks` blocks with distinct green-dominant endpoints.
    fn dds(format: DdsFormat, blocks: usize) -> Vec<u8> {
        let mut out = DdsHeader::new(4, 4 * blocks as u32, 1, format).to_bytes();
        for n in 0..blocks as u16 {
            if format == DdsFormat::BC3 {
                out.extend_from_slice(&[0xA0 | n as u8; 8]);
            }
            out.extend_from_slice(&block(
                rgb565(10, 40 + n % 20, 6),
                rgb565(4, 20 + n % 20, 3),
                0xE4E4_E4E4,
            ));
        }
        out
    }

    fn winter() -> GradeTable {
        GradeTable::build(&SeasonLook::default_for(Season::Winter))
    }

    #[test]
    fn a_whole_file_keeps_its_header_and_changes_its_colours() {
        let table = winter();
        let source = dds(DdsFormat::BC1, 6);
        let graded = graded_range(&source, BlockLayout::Bc1, &table, 0, source.len());

        assert_eq!(graded.len(), source.len());
        assert_eq!(graded[..DDS_HEADER_LEN], source[..DDS_HEADER_LEN]);
        for n in 0..6 {
            let at = DDS_HEADER_LEN + n * 8;
            let mut colour = [0u8; 8];
            colour.copy_from_slice(&source[at..at + 8]);
            assert_eq!(graded[at..at + 8], regrade(colour, &table, true));
            assert_ne!(graded[at..at + 8], source[at..at + 8]);
        }
    }

    #[test]
    fn any_split_into_reads_gives_the_same_bytes() {
        let table = winter();
        for (format, layout) in [
            (DdsFormat::BC1, BlockLayout::Bc1),
            (DdsFormat::BC3, BlockLayout::Bc3),
        ] {
            let source = dds(format, 9);
            let whole = graded_range(&source, layout, &table, 0, source.len());
            // Every start and length, so every way a block can be cut.
            for start in 0..source.len() {
                for end in start..=source.len() {
                    let part = graded_range(&source, layout, &table, start, end);
                    assert_eq!(part, whole[start..end], "{format:?} {start}..{end}");
                }
            }
        }
    }

    #[test]
    fn bc3_alpha_is_untouched() {
        let table = winter();
        let source = dds(DdsFormat::BC3, 4);
        let graded = graded_range(&source, BlockLayout::Bc3, &table, 0, source.len());
        for n in 0..4 {
            let at = DDS_HEADER_LEN + n * 16;
            assert_eq!(graded[at..at + 8], source[at..at + 8], "alpha");
            assert_ne!(graded[at + 8..at + 16], source[at + 8..at + 16], "colour");
        }
    }

    #[test]
    fn a_trailing_partial_block_is_copied() {
        let table = winter();
        let mut source = dds(DdsFormat::BC1, 2);
        source.extend_from_slice(&[1, 2, 3]);
        let graded = graded_range(&source, BlockLayout::Bc1, &table, 0, source.len());
        assert_eq!(graded[graded.len() - 3..], [1, 2, 3]);
    }

    /// A photo-like image: smooth fields of grass, forest, soil and road
    /// with fine texture, so blocks hold real gradients.
    fn landscape(size: u32) -> image::RgbaImage {
        const GROUND: [[f32; 3]; 4] = [
            [70.0, 105.0, 50.0],
            [40.0, 70.0, 38.0],
            [130.0, 105.0, 75.0],
            [120.0, 120.0, 118.0],
        ];
        image::RgbaImage::from_fn(size, size, |x, y| {
            let (fx, fy) = (x as f32 / size as f32, y as f32 / size as f32);
            let field = ((fx * 3.0).sin() + (fy * 5.0).cos() + 2.0) / 4.0 * 3.0;
            let (low, blend) = (field.floor() as usize % 4, field.fract());
            let high = (low + 1) % 4;
            let texture = ((x * 7 + y * 13) % 17) as f32 - 8.0;
            let channel = |i: usize| {
                (GROUND[low][i] * (1.0 - blend) + GROUND[high][i] * blend + texture)
                    .clamp(0.0, 255.0) as u8
            };
            image::Rgba([channel(0), channel(1), channel(2), 255])
        })
    }

    /// Decode the top level of a BC1 DDS to RGBA.
    fn decode_bc1(dds: &[u8], size: usize) -> Vec<u8> {
        let mut rgba = vec![0u8; size * size * 4];
        let blocks = size / 4;
        for by in 0..blocks {
            for bx in 0..blocks {
                let at = DDS_HEADER_LEN + (by * blocks + bx) * 8;
                let mut pixels = [0u8; 64];
                bcdec_rs::bc1(&dds[at..at + 8], &mut pixels, 16);
                for row in 0..4 {
                    let to = ((by * 4 + row) * size + bx * 4) * 4;
                    rgba[to..to + 16].copy_from_slice(&pixels[row * 16..row * 16 + 16]);
                }
            }
        }
        rgba
    }

    /// The claim the whole approach rests on: recolouring the endpoints of
    /// the encoded blocks looks the same as grading every pixel and encoding
    /// the result. Two BC1 encodings never agree byte for byte, so both are
    /// measured against the graded photo before encoding: recolouring blocks
    /// must be about as close to it as encoding the graded photo is.
    #[test]
    fn recolouring_blocks_matches_grading_pixels_then_encoding() {
        const SIZE: u32 = 256;
        let encoder = crate::dds::DdsEncoder::new(DdsFormat::BC1).without_mipmaps();
        let photo = landscape(SIZE);
        let mean = |a: &[u8], b: &[u8]| {
            let total: u64 = a
                .iter()
                .zip(b)
                .map(|(x, y)| u64::from(x.abs_diff(*y)))
                .sum();
            total as f64 / a.len() as f64
        };

        for season in [Season::Spring, Season::Autumn, Season::Winter] {
            let look = SeasonLook::default_for(season);

            let mut graded_photo = photo.clone();
            for pixel in graded_photo.pixels_mut() {
                let rgb = look.grade([0, 1, 2].map(|i| f32::from(pixel[i]) / 255.0));
                for i in 0..3 {
                    pixel[i] = (rgb[i] * 255.0).round() as u8;
                }
            }
            let truth = graded_photo.as_raw().clone();
            let per_pixel = decode_bc1(&encoder.encode(graded_photo).unwrap(), SIZE as usize);

            let encoded = encoder.encode(photo.clone()).unwrap();
            let table = GradeTable::build(&look);
            let recoloured = graded_range(&encoded, BlockLayout::Bc1, &table, 0, encoded.len());
            let per_block = decode_bc1(&recoloured, SIZE as usize);

            let block_error = mean(&per_block, &truth);
            let pixel_error = mean(&per_pixel, &truth);
            let worst = per_block
                .iter()
                .zip(&per_pixel)
                .map(|(x, y)| x.abs_diff(*y))
                .max()
                .unwrap();

            assert!(
                block_error < pixel_error * 1.25 + 0.25,
                "{season}: {block_error:.2} levels from the graded photo, \
                 against {pixel_error:.2} for grading pixels first"
            );
            assert!(worst < 32, "{season}: worst pixel differs by {worst}");
            assert!(
                per_block.chunks(4).all(|p| p[3] == 255),
                "{season}: no pixel may become transparent"
            );
        }
    }

    #[test]
    #[ignore = "timing, run by hand with --ignored --nocapture"]
    fn timing_of_a_full_texture() {
        let source = {
            let mut out = DdsHeader::new(4096, 4096, 1, DdsFormat::BC1).to_bytes();
            let blocks = 1024 * 1024 * 4 / 3;
            for n in 0..blocks as u32 {
                let first = (n.wrapping_mul(2654435761) >> 16) as u16;
                let second = (n.wrapping_mul(40503) >> 8) as u16;
                out.extend_from_slice(&block(first, second, n.wrapping_mul(97)));
            }
            out
        };
        let started = std::time::Instant::now();
        let table = winter();
        let built = started.elapsed();
        let started = std::time::Instant::now();
        let graded = graded_range(&source, BlockLayout::Bc1, &table, 0, source.len());
        println!(
            "table {built:?}, {} MiB graded in {:?}",
            graded.len() >> 20,
            started.elapsed()
        );
    }

    #[test]
    fn an_empty_range_is_empty() {
        let source = dds(DdsFormat::BC1, 2);
        assert!(graded_range(&source, BlockLayout::Bc1, &winter(), 130, 130).is_empty());
    }
}
