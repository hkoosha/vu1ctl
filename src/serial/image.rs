use std::io::Cursor;
use std::sync::Arc;

use ::image::{
    ImageReader,
    Limits,
};
use serde::{
    Deserialize,
    Deserializer,
    Serialize,
};

use crate::serial::Error;

/// Manufacturer's VU1 panel: 200 × 144 pixels. Each byte holds eight vertical pixels.
pub const WIDTH: u32 = 200;
pub const HEIGHT: u32 = 144;
pub const DEVICE_BYTES: usize = (WIDTH * HEIGHT / 8) as usize;
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PreparedImage {
    bytes: Arc<[u8]>,
}
impl PreparedImage {
    pub fn from_device_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        if bytes.len() != DEVICE_BYTES {
            return Err(Error::InvalidInput(format!(
                "prepared image must contain {DEVICE_BYTES} bytes"
            )));
        }
        Ok(Self {
            bytes: bytes.into(),
        })
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}
impl<'de> Deserialize<'de> for PreparedImage {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            #[serde(deserialize_with = "device_bytes")]
            bytes: Vec<u8>,
        }
        Self::from_device_bytes(Wire::deserialize(deserializer)?.bytes)
            .map_err(serde::de::Error::custom)
    }
}

fn device_bytes<'de, D: Deserializer<'de>>(
    deserializer: D
) -> Result<Vec<u8>, D::Error> {
    struct Bytes;
    impl<'de> serde::de::Visitor<'de> for Bytes {
        type Value = Vec<u8>;
        fn expecting(
            &self,
            formatter: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            write!(formatter, "exactly {DEVICE_BYTES} prepared image bytes")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut bytes = Vec::with_capacity(DEVICE_BYTES);
            while let Some(byte) = sequence.next_element()? {
                if bytes.len() == DEVICE_BYTES {
                    return Err(serde::de::Error::custom(
                        "prepared image byte limit exceeded",
                    ));
                }
                bytes.push(byte);
            }
            if bytes.len() != DEVICE_BYTES {
                return Err(serde::de::Error::custom(
                    "prepared image byte count mismatch",
                ));
            }
            Ok(bytes)
        }
    }
    deserializer.deserialize_seq(Bytes)
}

/// Pillow RGB -> L uses fixed-point ITU-R 601 coefficients, with rounding.
/// Alpha is ignored, exactly as Pillow's RGBA.convert("L") (not composited).
pub fn prepare(source: &[u8]) -> Result<PreparedImage, Error> {
    if source.is_empty() || source.len() > MAX_SOURCE_BYTES {
        return Err(Error::InvalidInput(
            "image source must be 1..=4194304 bytes".into(),
        ));
    }
    let mut reader = ImageReader::new(Cursor::new(source))
        .with_guessed_format()
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(WIDTH);
    limits.max_image_height = Some(HEIGHT);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|e| Error::InvalidInput(format!("image decode: {e}")))?;
    if decoded.width() != WIDTH || decoded.height() != HEIGHT {
        return Err(Error::InvalidInput(format!(
            "image dimensions must be {WIDTH}x{HEIGHT}, got {}x{}",
            decoded.width(),
            decoded.height()
        )));
    }
    use ::image::DynamicImage;
    let gray = |r: u8, g: u8, b: u8| {
        ((19595 * u32::from(r)
            + 38470 * u32::from(g)
            + 7471 * u32::from(b)
            + 32768)
            >> 16) as u8
    };
    let mut bytes = vec![0; DEVICE_BYTES];
    fn pack(
        bytes: &mut [u8],
        pixel: impl Fn(u32, u32) -> u8,
    ) {
        for x in 0..WIDTH {
            for y in 0..HEIGHT {
                if pixel(x, y) > 127 {
                    bytes[(x * (HEIGHT / 8) + y / 8) as usize] |=
                        1 << (7 - y % 8);
                }
            }
        }
    }
    match &decoded {
        DynamicImage::ImageLuma8(image) => {
            pack(&mut bytes, |x, y| image.get_pixel(x, y).0[0])
        }
        DynamicImage::ImageLumaA8(image) => {
            pack(&mut bytes, |x, y| image.get_pixel(x, y).0[0])
        }
        DynamicImage::ImageRgb8(image) => pack(&mut bytes, |x, y| {
            let [
                r,
                g,
                b,
            ] = image.get_pixel(x, y).0;
            gray(r, g, b)
        }),
        DynamicImage::ImageRgba8(image) => pack(&mut bytes, |x, y| {
            let [
                r,
                g,
                b,
                _,
            ] = image.get_pixel(x, y).0;
            gray(r, g, b)
        }),
        // Pillow decodes grayscale16 into integer mode and convert(L) saturates.
        DynamicImage::ImageLuma16(image) => {
            pack(&mut bytes, |x, y| image.get_pixel(x, y).0[0].min(255) as u8)
        }
        // Pillow decodes multichannel PNG16 as eight-bit, dropping low bytes.
        DynamicImage::ImageLumaA16(image) => {
            pack(&mut bytes, |x, y| (image.get_pixel(x, y).0[0] >> 8) as u8)
        }
        DynamicImage::ImageRgb16(image) => pack(&mut bytes, |x, y| {
            let [
                r,
                g,
                b,
            ] = image.get_pixel(x, y).0;
            gray((r >> 8) as u8, (g >> 8) as u8, (b >> 8) as u8)
        }),
        DynamicImage::ImageRgba16(image) => pack(&mut bytes, |x, y| {
            let [
                r,
                g,
                b,
                _,
            ] = image.get_pixel(x, y).0;
            gray((r >> 8) as u8, (g >> 8) as u8, (b >> 8) as u8)
        }),
        _ => {
            return Err(Error::InvalidInput(
                "unsupported decoded image mode".into(),
            ));
        }
    }
    PreparedImage::from_device_bytes(bytes)
}

pub fn blank_source() -> Result<Vec<u8>, Error> {
    use ::image::ImageEncoder;
    let pixels = vec![255; (WIDTH * HEIGHT) as usize];
    let mut source = Vec::new();
    ::image::codecs::png::PngEncoder::new(&mut source)
        .write_image(&pixels, WIDTH, HEIGHT, ::image::ExtendedColorType::L8)
        .map_err(|e| {
            Error::InvalidInput(format!("blank image encoding: {e}"))
        })?;
    Ok(source)
}
