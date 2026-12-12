//! What the media sessions reader ([`super::media_sessions`]) makes of a
//! session: its description for track info, and its thumbnail decoded
//! through the WinRT imaging codecs, as JPEGs for receivers ([`fit_artwork`])
//! or as the Now Playing card's square tile ([`cover_size`]). Decoding works on bytes already read, so it never waits
//! on the app behind a session.

use windows::Foundation::PropertyType;
use windows::Foundation::PropertyValue;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapEncoder, BitmapInterpolationMode,
    BitmapPixelFormat, BitmapPropertySet, BitmapTransform, BitmapTypedValue, ColorManagementMode,
    ExifOrientationMode,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::{
    Buffer, DataReader, DataWriter, IRandomAccessStream, InMemoryRandomAccessStream,
    InputStreamOptions,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, IShellItem2, KF_FLAG_DEFAULT, SHCreateItemInKnownFolder,
};
use windows::core::{HSTRING, Interface, w};

use super::com::take_com_string;

use crate::audio::now_playing::{FittedArtwork, MediaSession, fit_artwork};
use crate::debug_log::DebugLog;
use crate::now_playing_card::{CardArtwork, cover_region, cover_size, framed_cover};

/// AudioSync's icon, which receivers show while no track's artwork does.
pub(super) const ICON_PNG: &[u8] = include_bytes!("../../../res/audiosync-256.png");

/// The JPEG encoder's quality option.
const IMAGE_QUALITY: &str = "ImageQuality";

/// A session as track info sees it, from its media properties.
pub(super) fn describe(
    session: &Session,
    properties: &MediaProperties,
) -> windows::core::Result<MediaSession> {
    let status = session.GetPlaybackInfo()?.PlaybackStatus()?;
    Ok(MediaSession {
        app_id: session.SourceAppUserModelId()?.to_string(),
        executable: None,
        title: properties.Title()?.to_string(),
        artist: properties.Artist()?.to_string(),
        album: properties.AlbumTitle()?.to_string(),
        playing: status == PlaybackStatus::Playing,
        paused: status == PlaybackStatus::Paused,
    })
}

/// The executable a desktop app's ID stands for, from the shortcut that
/// lists the app in the Start menu (Firefox's ID is a hash, for one);
/// `None` for an ID without one, such as a packaged app's.
pub(super) fn executable_behind(app_id: &str) -> Option<String> {
    let mut key = PROPERTYKEY::default();
    // SAFETY: `key` is a valid PROPERTYKEY to write to.
    unsafe { PSGetPropertyKeyFromName(w!("System.Link.TargetParsingPath"), &mut key) }.ok()?;
    // SAFETY: the folder ID is a valid GUID and the ID a NUL-terminated string.
    let item: IShellItem2 = unsafe {
        SHCreateItemInKnownFolder(
            &FOLDERID_AppsFolder,
            KF_FLAG_DEFAULT,
            &HSTRING::from(app_id),
        )
    }
    .ok()?;
    // SAFETY: GetString hands back a CoTaskMemAlloc string, used only here.
    unsafe { take_com_string(item.GetString(&key).ok()?) }.filter(|path| !path.is_empty())
}

/// AudioSync's icon fitted as receiver artwork; `None`, logged, when it
/// can't be.
pub(super) fn fitted_icon(log: &DebugLog) -> Option<FittedArtwork> {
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
pub(super) fn fit_image(image: &[u8]) -> windows::core::Result<Option<FittedArtwork>> {
    let decoder = BitmapDecoder::CreateAsync(&memory_stream(image)?)?.join()?;
    let (width, height) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    let mut failure = None;
    let fitted = fit_artwork(width, height, |width, height, quality| match encode_scaled(
        &decoder, width, height, quality,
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

/// An encoded image's own pixel size.
pub(super) fn image_size(image: &[u8]) -> windows::core::Result<(u32, u32)> {
    let decoder = BitmapDecoder::CreateAsync(&memory_stream(image)?)?.join()?;
    Ok((decoder.PixelWidth()?, decoder.PixelHeight()?))
}

/// An encoded image scaled whole into the card's tile, `side` pixels a
/// side, and framed there ([`framed_cover`]); `None` for an empty image.
pub(super) fn card_artwork(image: &[u8], side: u32) -> windows::core::Result<Option<CardArtwork>> {
    let decoder = BitmapDecoder::CreateAsync(&memory_stream(image)?)?.join()?;
    let (width, height) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if let Some(region) = thin_cut(width, height) {
        if region.2 == 0 {
            return Ok(None);
        }
        // WIC scales the whole image, so a thin image is cut down to its region first.
        return card_artwork(&region_png(&decoder, region)?, side);
    }
    let (scaled_width, scaled_height) = cover_size(width, height, side);
    let transform = BitmapTransform::new()?;
    transform.SetScaledWidth(scaled_width)?;
    transform.SetScaledHeight(scaled_height)?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Rgba8,
            BitmapAlphaMode::Premultiplied,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::ColorManageToSRgb,
        )?
        .join()?
        .DetachPixelData()?;
    if pixels.len() != (scaled_width * scaled_height * 4) as usize {
        return Ok(None);
    }
    let tile = framed_cover(&pixels[..], scaled_width, scaled_height, side);
    Ok(Some(CardArtwork::new(side, tile)))
}

/// The most pixels a side of a thin image the card takes, as Linux decodes:
/// its cut then stays under 4096 × 1024.
const THIN_SIDE_LIMIT: u32 = 4096;

/// The part of a thin image decoded unscaled before it covers the tile;
/// `None` for an image scaled whole, an empty part for a thin image over
/// [`THIN_SIDE_LIMIT`], which gets no tile.
fn thin_cut(width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let region = cover_region(width, height);
    if (region.2, region.3) == (width, height) {
        return None;
    }
    Some(if width.max(height) > THIN_SIDE_LIMIT {
        (0, 0, 0, 0)
    } else {
        region
    })
}

/// The decoded image's `(x, y, width, height)` part, unscaled, as a PNG.
fn region_png(
    decoder: &BitmapDecoder,
    (x, y, width, height): (u32, u32, u32, u32),
) -> windows::core::Result<Vec<u8>> {
    let transform = BitmapTransform::new()?;
    transform.SetBounds(BitmapBounds {
        X: x,
        Y: y,
        Width: width,
        Height: height,
    })?;
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Straight,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::ColorManageToSRgb,
        )?
        .join()?
        .DetachPixelData()?;
    let output = InMemoryRandomAccessStream::new()?;
    let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId()?, &output)?.join()?;
    encoder.SetPixelData(
        BitmapPixelFormat::Bgra8,
        BitmapAlphaMode::Straight,
        width,
        height,
        96.0,
        96.0,
        &pixels,
    )?;
    encoder.FlushAsync()?.join()?;
    read_all(&output)
}

/// `bytes` as a stream the imaging codecs can read.
pub(super) fn memory_stream(bytes: &[u8]) -> windows::core::Result<IRandomAccessStream> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    stream.WriteAsync(&writer.DetachBuffer()?)?.join()?;
    stream.Seek(0)?;
    stream.cast()
}

/// The decoded image scaled to `width` × `height`, drawn on black (JPEG has
/// no transparency) and encoded as a JPEG at `quality`.
fn encode_scaled(
    decoder: &BitmapDecoder,
    width: u32,
    height: u32,
    quality: f32,
) -> windows::core::Result<Vec<u8>> {
    let transform = BitmapTransform::new()?;
    transform.SetScaledWidth(width)?;
    transform.SetScaledHeight(height)?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    // Premultiplied pixels are the image over black once alpha is dropped.
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::ColorManageToSRgb,
        )?
        .join()?
        .DetachPixelData()?;
    let output = InMemoryRandomAccessStream::new()?;
    let options = BitmapPropertySet::new()?;
    options.Insert(
        &HSTRING::from(IMAGE_QUALITY),
        &BitmapTypedValue::Create(&PropertyValue::CreateSingle(quality)?, PropertyType::Single)?,
    )?;
    let encoder = BitmapEncoder::CreateWithEncodingOptionsAsync(
        BitmapEncoder::JpegEncoderId()?,
        &output,
        &options,
    )?
    .join()?;
    encoder.SetPixelData(
        BitmapPixelFormat::Bgra8,
        BitmapAlphaMode::Ignore,
        width,
        height,
        96.0,
        96.0,
        &pixels,
    )?;
    encoder.FlushAsync()?.join()?;
    read_all(&output)
}

fn read_all(stream: &InMemoryRandomAccessStream) -> windows::core::Result<Vec<u8>> {
    let size = u32::try_from(stream.Size()?).unwrap_or(u32::MAX);
    stream.Seek(0)?;
    let buffer = Buffer::Create(size)?;
    let filled = stream
        .ReadAsync(&buffer, size, InputStreamOptions::None)?
        .join()?;
    let mut data = vec![0; filled.Length()? as usize];
    DataReader::FromBuffer(&filled)?.ReadBytes(&mut data)?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::now_playing::SMALL_ARTWORK;

    #[test]
    fn the_icon_fits_as_a_jpeg_and_as_the_cards_tile() {
        let _apartment = super::super::com::Apartment::enter().unwrap();
        let artwork = fit_image(ICON_PNG).unwrap().expect("the icon fits");
        assert_eq!(artwork.large, artwork.small, "256 px fits the small limits");
        assert!(
            artwork.small.len() <= SMALL_ARTWORK.bytes && artwork.small.starts_with(&[0xFF, 0xD8])
        );
        let tile = card_artwork(ICON_PNG, 256).unwrap().expect("the icon fits");
        assert_eq!(tile.side, 256, "the tile keeps the icon's pixels");
        assert_eq!(image_size(ICON_PNG).unwrap(), (256, 256));
        assert_eq!(
            tile.bands,
            crate::ambient::cover_bands(tile.rgba(), tile.side),
            "the bands are measured where the tile is decoded"
        );
        assert_eq!(tile.rgba().len(), (tile.side * tile.side * 4) as usize);
    }

    #[test]
    fn a_large_thin_image_is_never_cut_out_at_full_size() {
        let pixels =
            |(_, _, width, height): (u32, u32, u32, u32)| u64::from(width) * u64::from(height);
        assert!(thin_cut(80000, 16000).map_or(0, pixels) <= 4096 * 1024);
        assert!(thin_cut(16000, 80000).map_or(0, pixels) <= 4096 * 1024);
    }

    #[test]
    fn a_thin_image_is_cut_to_its_region_before_it_is_scaled_into_the_tile() {
        let _apartment = super::super::com::Apartment::enter().unwrap();
        let output = InMemoryRandomAccessStream::new().unwrap();
        let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId().unwrap(), &output)
            .unwrap()
            .join()
            .unwrap();
        let row = [50u8, 100, 200, 255].repeat(4096);
        encoder
            .SetPixelData(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Straight,
                4096,
                1,
                96.0,
                96.0,
                &row,
            )
            .unwrap();
        encoder.FlushAsync().unwrap().join().unwrap();
        let tile = card_artwork(&read_all(&output).unwrap(), 640)
            .unwrap()
            .expect("a thin image still fills the tile");
        assert_eq!(tile.side, 640);
        let centre = (320 * 640 + 320) * 4;
        assert_eq!(&tile.rgba()[centre..centre + 4], &[200, 100, 50, 255]);
        assert_eq!(
            tile.rgba()[3],
            191,
            "the fill above the 4:1 cut, 0.75 opaque"
        );
    }
}
