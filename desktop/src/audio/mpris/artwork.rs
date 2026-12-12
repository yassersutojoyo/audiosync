//! A player's artwork, decoded and encoded with the `image` crate: receiver
//! artwork as JPEGs ([`fit_artwork`]) and the Now Playing card's square tile
//! ([`cover_size`]), premultiplied as the card draws it.

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ExtendedColorType, ImageReader, Limits, RgbaImage};

use crate::audio::now_playing::{FittedArtwork, fit_artwork};
use crate::debug_log::DebugLog;
use crate::now_playing_card::{CardArtwork, cover_region, cover_size, framed_cover};

/// AudioSync's icon, which receivers show while no track's artwork does.
pub const ICON_PNG: &[u8] = include_bytes!("../../../res/audiosync-256.png");

/// The largest side decoded; cover art is a few thousand pixels at most.
const SIDE_LIMIT: u32 = 4096;

/// The most memory one decode may take.
const DECODE_LIMIT: u64 = 256 << 20;

/// AudioSync's icon fitted as receiver artwork; `None`, logged, when it
/// can't be.
pub fn fitted_icon(log: &DebugLog) -> Option<FittedArtwork> {
    match fit_image(ICON_PNG) {
        Ok(Some(artwork)) => Some(artwork),
        Ok(None) => {
            log.log(|| "now playing: AudioSync's icon doesn't fit as artwork".to_owned());
            None
        }
        Err(error) => {
            log.log(|| format!("now playing: AudioSync's icon couldn't be encoded: {error}"));
            None
        }
    }
}

/// An encoded image as fitted receiver artwork.
pub fn fit_image(image: &[u8]) -> Result<Option<FittedArtwork>, String> {
    fit_decoded(&decode(image)?)
}

/// A decoded image as fitted receiver artwork.
pub fn fit_decoded(decoded: &RgbaImage) -> Result<Option<FittedArtwork>, String> {
    let (width, height) = decoded.dimensions();
    let mut failure = None;
    let fitted = fit_artwork(width, height, |width, height, quality| match encode_scaled(
        decoded, width, height, quality,
    ) {
        Ok(jpeg) => Some(jpeg),
        Err(error) => {
            failure = Some(error);
            None
        }
    });
    match failure {
        Some(error) if fitted.is_none() => Err(error),
        _ => Ok(fitted),
    }
}

/// An encoded image scaled whole into the card's tile and framed there;
/// `None` for an empty image.
#[cfg(test)]
pub fn card_artwork(image: &[u8], side: u32) -> Result<Option<CardArtwork>, String> {
    Ok(card_decoded(&decode(image)?, side))
}

/// A decoded image as the card's tile, `side` pixels a side; `None` for
/// an empty image.
pub fn card_decoded(decoded: &RgbaImage, side: u32) -> Option<CardArtwork> {
    let (width, height) = decoded.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let (x, y, kept_width, kept_height) = cover_region(width, height);
    let kept = imageops::crop_imm(decoded, x, y, kept_width, kept_height);
    let (scaled_width, scaled_height) = cover_size(width, height, side);
    let scaled = imageops::resize(&*kept, scaled_width, scaled_height, FilterType::CatmullRom);
    let mut rgba = scaled.into_raw();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        for channel in &mut pixel[..3] {
            *channel = over_black(*channel, alpha);
        }
    }
    let tile = framed_cover(&rgba, scaled_width, scaled_height, side);
    Some(CardArtwork::new(side, tile))
}

/// An encoded image's own pixel size, read from its header.
pub fn image_size(image: &[u8]) -> Result<(u32, u32), String> {
    ImageReader::new(Cursor::new(image))
        .with_guessed_format()
        .map_err(|error| error.to_string())?
        .into_dimensions()
        .map_err(|error| error.to_string())
}

/// An encoded image decoded as RGBA, within the side and memory limits.
pub fn decode(image: &[u8]) -> Result<RgbaImage, String> {
    let mut reader = ImageReader::new(Cursor::new(image))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(SIDE_LIMIT);
    limits.max_image_height = Some(SIDE_LIMIT);
    limits.max_alloc = Some(DECODE_LIMIT);
    reader.limits(limits);
    reader
        .decode()
        .map(DynamicImage::into_rgba8)
        .map_err(|error| error.to_string())
}

/// The image scaled to `width` × `height`, drawn on black (JPEG has no
/// transparency) and encoded as a JPEG at `quality` (0 to 1).
fn encode_scaled(
    image: &RgbaImage,
    width: u32,
    height: u32,
    quality: f32,
) -> Result<Vec<u8>, String> {
    let scaled = imageops::resize(image, width, height, FilterType::CatmullRom);
    let rgb: Vec<u8> = scaled
        .pixels()
        .flat_map(|pixel| {
            let [red, green, blue, alpha] = pixel.0;
            [red, green, blue].map(|channel| over_black(channel, alpha))
        })
        .collect();
    let quality = (quality * 100.0).round().clamp(1.0, 100.0) as u8;
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, quality)
        .encode(&rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(|error| error.to_string())?;
    Ok(jpeg)
}

fn over_black(channel: u8, alpha: u8) -> u8 {
    // At most 255 * 255 / 255, so it fits.
    (u16::from(channel) * u16::from(alpha) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::now_playing::SMALL_ARTWORK;

    #[test]
    fn the_icon_fits_as_a_jpeg_and_as_the_cards_tile() {
        let artwork = fit_image(ICON_PNG).unwrap().expect("the icon fits");
        assert_eq!(artwork.large, artwork.small, "256 px fits the small limits");
        assert!(
            artwork.small.len() <= SMALL_ARTWORK.bytes && artwork.small.starts_with(&[0xFF, 0xD8])
        );
        let tile = card_artwork(ICON_PNG, 256).unwrap().expect("the icon fits");
        assert_eq!(tile.side, 256, "the tile keeps the icon's pixels");
        assert_eq!(
            tile.bands,
            crate::ambient::cover_bands(tile.rgba(), tile.side),
            "the bands are measured where the tile is decoded"
        );
        assert_eq!(tile.rgba().len(), (tile.side * tile.side * 4) as usize);
    }

    #[test]
    fn a_wide_image_shows_whole_on_its_fill_in_the_square_tile() {
        let mut wide = RgbaImage::new(300, 100);
        for pixel in wide.pixels_mut() {
            pixel.0 = [200, 100, 50, 255];
        }
        let mut png = Vec::new();
        wide.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let tile = card_artwork(&png, 100).unwrap().unwrap();
        assert_eq!(tile.side, 100);
        assert_eq!(tile.rgba().len(), (100 * 100 * 4) as usize);
        let centre = (50 * 100 + 50) * 4;
        assert_eq!(&tile.rgba()[centre..centre + 4], &[200, 100, 50, 255]);
        assert_eq!(
            tile.rgba()[3],
            191,
            "the fill above the picture, 0.75 opaque"
        );
        assert_eq!(image_size(&png), Ok((300, 100)), "the size as handed over");
    }

    #[test]
    fn transparency_is_drawn_on_black() {
        assert_eq!(over_black(200, 128), 100);
        assert_eq!(over_black(255, 255), 255);
        assert_eq!(over_black(255, 0), 0);
    }

    #[test]
    fn bytes_that_are_no_image_fail_to_decode() {
        assert!(fit_image(b"not an image").is_err());
        assert!(card_artwork(b"not an image", 100).is_err());
        assert!(image_size(b"not an image").is_err());
    }
}
