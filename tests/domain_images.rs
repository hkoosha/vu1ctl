use image::{
    ExtendedColorType,
    ImageEncoder,
};
use vu1ctl::serial::backlight::{
    ColorChannel,
    Rgb,
};
use vu1ctl::serial::device::{
    DialIndex,
    DialUid,
};
use vu1ctl::serial::easing::{
    EasingConfig,
    EasingStep,
};
use vu1ctl::serial::image::{
    self as device_image,
    PreparedImage,
};
use vu1ctl::serial::needle::{
    CalibrationValue,
    Percent,
    RawDialValue,
};

fn png(
    pixels: &[u8],
    width: u32,
    height: u32,
    color: ExtendedColorType,
) -> Vec<u8> {
    let mut source = Vec::new();
    image::codecs::png::PngEncoder::new(&mut source)
        .write_image(pixels, width, height, color)
        .unwrap();
    source
}
#[test]
fn domain_deserialization_cannot_bypass_validation() {
    assert!(Percent::try_make(101).is_err());
    assert!(DialIndex::try_make(100).is_err());
    assert!(serde_json::from_str::<Percent>("101").is_err());
    assert!(serde_json::from_str::<Percent>("-1").is_err());
    assert!(serde_json::from_str::<DialIndex>("100").is_err());
    assert!(serde_json::from_str::<ColorChannel>("256").is_err());
    assert!(serde_json::from_str::<ColorChannel>("-1").is_err());
    assert!(serde_json::from_str::<RawDialValue>("65536").is_err());
    assert!(serde_json::from_str::<CalibrationValue>("4294967296").is_err());
    assert!(serde_json::from_str::<EasingStep>("4294967296").is_err());
    for period in [
        "-1",
        "4294967296",
    ] {
        let easing = format!(
            r#"{{"needle_step":1,"needle_period":{period},"backlight_step":1,"backlight_period":50}}"#
        );
        assert!(serde_json::from_str::<EasingConfig>(&easing).is_err());
    }
    let color = Rgb {
        red: ColorChannel::try_make(255).unwrap(),
        ..Rgb::default()
    };
    assert_eq!(
        serde_json::from_str::<Rgb>(&serde_json::to_string(&color).unwrap())
            .unwrap(),
        color
    );
    assert_eq!(EasingStep::try_make(u32::MAX).unwrap().raw(), u32::MAX);
    assert_eq!(
        CalibrationValue::try_make(u32::MAX).unwrap().raw(),
        u32::MAX
    );
    let uid: DialUid = "ABCDEF000102030405060708".parse().unwrap();
    assert_eq!(uid.to_string(), "abcdef000102030405060708");
    assert_eq!(
        serde_json::from_str::<DialUid>(&serde_json::to_string(&uid).unwrap())
            .unwrap(),
        uid
    );
    for invalid in [
        "",
        "0",
        "000102030405060708090a0g",
        "000102030405060708090a0b00",
        "000102030405060708090aé",
    ] {
        assert!(invalid.parse::<DialUid>().is_err());
    }
}
#[test]
fn pillow_threshold_column_order_and_vertical_msb_fixture() {
    let mut pixels = vec![0u8; 200 * 144 * 3];
    let mut set = |x: usize, y: usize, rgb: [u8; 3]| {
        pixels[(y * 200 + x) * 3..(y * 200 + x) * 3 + 3].copy_from_slice(&rgb)
    };
    set(
        0,
        0,
        [
            255,
            255,
            255,
        ],
    );
    set(
        0,
        7,
        [
            255,
            255,
            255,
        ],
    );
    set(
        1,
        8,
        [
            255,
            255,
            255,
        ],
    );
    set(
        2,
        0,
        [
            127,
            127,
            127,
        ],
    );
    set(
        2,
        1,
        [
            128,
            128,
            128,
        ],
    );
    // Pillow's fixed point conversion rounds 217*0.587 below128, 218 above.
    set(
        3,
        0,
        [
            0,
            217,
            0,
        ],
    );
    set(
        3,
        1,
        [
            0,
            218,
            0,
        ],
    );
    let prepared =
        device_image::prepare(&png(&pixels, 200, 144, ExtendedColorType::Rgb8))
            .unwrap();
    let mut expected = vec![0; 3600];
    expected[0] = 0x81;
    expected[19] = 0x80;
    expected[36] = 0x40;
    expected[54] = 0x40;
    assert_eq!(prepared.bytes(), expected);
}
#[test]
fn alpha_is_ignored_and_grayscale16_saturates_like_pillow() {
    let mut rgba = vec![0; 200 * 144 * 4];
    rgba[..4].copy_from_slice(&[
        255,
        255,
        255,
        0,
    ]);
    let image =
        device_image::prepare(&png(&rgba, 200, 144, ExtendedColorType::Rgba8))
            .unwrap();
    assert_eq!(image.bytes()[0], 0x80);
    let mut samples = vec![0u16; 200 * 144];
    samples[0] = 127;
    samples[200] = 128;
    samples[400] = 1000;
    let bytes: Vec<_> =
        samples.into_iter().flat_map(u16::to_ne_bytes).collect();
    let image =
        device_image::prepare(&png(&bytes, 200, 144, ExtendedColorType::L16))
            .unwrap();
    assert_eq!(image.bytes()[0], 0x60);
}
#[test]
fn image_source_and_prepared_limits_are_fallible() {
    let blank = device_image::blank_source().unwrap();
    assert!(
        device_image::prepare(&blank)
            .unwrap()
            .bytes()
            .iter()
            .all(|b| *b == 255)
    );
    assert!(device_image::prepare(&[]).is_err());
    assert!(device_image::prepare(b"not an image").is_err());
    assert!(
        device_image::prepare(&vec![0; device_image::MAX_SOURCE_BYTES + 1])
            .is_err()
    );
    assert!(
        device_image::prepare(&png(&[255], 1, 1, ExtendedColorType::L8))
            .is_err()
    );
    assert!(
        device_image::prepare(&png(
            &vec![255; 201 * 144],
            201,
            144,
            ExtendedColorType::L8
        ))
        .is_err()
    );
    assert!(PreparedImage::from_device_bytes(vec![0; 3599]).is_err());
    assert!(serde_json::from_str::<PreparedImage>("{\"bytes\":[0]}").is_err());
    let valid = PreparedImage::from_device_bytes(vec![0x5a; 3600]).unwrap();
    let serialized = serde_json::to_string(&valid).unwrap();
    assert_eq!(
        serde_json::from_str::<PreparedImage>(&serialized).unwrap(),
        valid
    );
    let oversized = serde_json::json!({"bytes":vec![0u8;3601]}).to_string();
    assert!(serde_json::from_str::<PreparedImage>(&oversized).is_err());
}
