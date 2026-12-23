//! Pictures for the model.

use super::Image;
use base64::prelude::{Engine, BASE64_STANDARD};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage, Rgba, RgbaImage};
use std::io::Cursor;

/// Services refuse pictures of more than 5 MB, counted as the base64 text that is sent, which is a third longer.
const BYTES: usize = 3_750_000;
/// Larger ones are encoded again: every later request carries all the pictures, and its size has a limit too.
const SMALL: usize = 1_000_000;
/// Services refuse wider or higher ones in long conversations, and make them smaller themselves otherwise.
const SIDE: u32 = 2000;
/// Memory for one picture while it is decoded.
const MEMORY: u64 = 256 * 1024 * 1024;

/// Recognises a picture by its content.
pub fn format(bytes: &[u8]) -> Option<ImageFormat> {
    use ImageFormat::{Gif, Jpeg, Png, WebP};
    image::guess_format(bytes).ok().filter(|f| matches!(f, Png | Jpeg | Gif | WebP))
}

/// The picture for the model and a line about it. It is always decoded first: once a damaged one is part of the
/// conversation, a service may refuse every request from then on.
pub fn show(bytes: &[u8], format: ImageFormat) -> Result<(Image, String), String> {
    let (picture, turn) = decode(bytes, format)?;
    let (w, h) = (picture.width(), picture.height());
    if bytes.len() <= SMALL && w.max(h) <= SIDE {
        return Ok(image(bytes, format, format!("{w}x{h} pixels")));
    }
    // The copy has no note about which way is up, so it is turned.
    let mut picture = picture;
    picture.apply_orientation(turn);
    let (w, h) = (picture.width(), picture.height());
    let mut size = format!("{w}x{h} pixels");
    if w.max(h) > SIDE {
        picture = picture.resize(SIDE, SIDE, FilterType::Triangle);
        size += &format!(", scaled down to {}x{}", picture.width(), picture.height());
    }
    let new = encode(&picture, format);
    let clear = picture.color().has_alpha();
    // The file itself may be the smaller one.
    let as_it_is = bytes.len() <= BYTES && w.max(h) <= SIDE;
    match new {
        Some((new, to)) if !as_it_is || new.len() < bytes.len() => {
            if clear && to == ImageFormat::Jpeg {
                size += ", any transparent parts in grey";
            }
            Ok(image(&new, to, size))
        }
        _ if as_it_is => Ok(image(bytes, format, size)),
        _ => Err("The picture is too large, and could not be made smaller.".into()),
    }
}

fn image(bytes: &[u8], format: ImageFormat, size: String) -> (Image, String) {
    let media = format.to_mime_type();
    let said = format!("[Picture, {media}, {size}.]");
    (Image { media: media.into(), data: BASE64_STANDARD.encode(bytes).into() }, said)
}

fn decode(bytes: &[u8], format: ImageFormat) -> Result<(DynamicImage, Orientation), String> {
    let damaged = |e| format!("The picture is damaged, or of a kind that can't be shown: {e}.");
    let mut limits = Limits::default();
    limits.max_alloc = Some(MEMORY);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(damaged)?;
    if decoder.total_bytes() > MEMORY {
        let (w, h) = decoder.dimensions();
        return Err(format!("The picture is too large to show: {w}x{h} pixels."));
    }
    let turn = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Ok((DynamicImage::from_decoder(decoder).map_err(damaged)?, turn))
}

/// As PNG, which loses nothing, if that is small. Else as JPEG, which photos are smaller as anyway.
fn encode(picture: &DynamicImage, from: ImageFormat) -> Option<(Vec<u8>, ImageFormat)> {
    let mut to = Cursor::new(Vec::new());
    if from != ImageFormat::Jpeg && picture.write_to(&mut to, ImageFormat::Png).is_ok() && to.get_ref().len() <= SMALL {
        return Some((to.into_inner(), ImageFormat::Png));
    }
    let picture = opaque(picture);
    let jpeg = |quality| {
        let mut to = Vec::new();
        JpegEncoder::new_with_quality(&mut to, quality).encode_image(&picture).ok()?;
        Some(to)
    };
    let new = jpeg(85).filter(|new| new.len() <= SMALL).or_else(|| jpeg(50))?;
    (new.len() <= BYTES).then_some((new, ImageFormat::Jpeg))
}

/// JPEG has no transparency. What shows through is grey, on which both dark and light drawings can be seen.
fn opaque(picture: &DynamicImage) -> RgbImage {
    if !picture.color().has_alpha() {
        return picture.to_rgb8();
    }
    let mut flat = RgbaImage::from_pixel(picture.width(), picture.height(), Rgba([128, 128, 128, 255]));
    image::imageops::overlay(&mut flat, &picture.to_rgba8(), 0, 0);
    DynamicImage::ImageRgba8(flat).into_rgb8()
}
