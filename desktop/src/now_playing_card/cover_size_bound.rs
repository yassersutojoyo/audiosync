// The scaled size is what the tile's resize allocates, and any web page can
// hand the browser a 4096 x 1 artwork (16 KB, inside the decoder's limits).

use super::{ARTWORK_SIDE, cover_size, side_at};

/// `mpris::artwork::DECODE_LIMIT`, which builds on Linux only.
const DECODE_LIMIT: u64 = 256 << 20;

fn scaled_bytes(width: u32, height: u32, side: u32) -> u64 {
    let (scaled_width, scaled_height) = cover_size(width, height, side);
    u64::from(scaled_width) * u64::from(scaled_height) * 4
}

#[test]
fn a_thin_artwork_never_scales_past_the_decode_limit_for_the_cards_tile() {
    for side in [side_at(100), ARTWORK_SIDE] {
        for (width, height) in [(4096, 1), (1, 4096), (4096, 2)] {
            let bytes = scaled_bytes(width, height, side);
            assert!(
                bytes <= DECODE_LIMIT,
                "{width} x {height} at side {side}: the tile's scaled image takes {} MB, over the {} MB decode limit",
                bytes >> 20,
                DECODE_LIMIT >> 20
            );
        }
    }
}
