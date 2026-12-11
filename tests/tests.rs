use mozjpeg::*;

pub fn decompress_jpeg(jpeg: &[u8]) -> Vec<Vec<u8>> {
    let decomp = mozjpeg::Decompress::new_mem(jpeg).unwrap();

    let mut bitmaps:Vec<_> = decomp.components().iter().map(|c|{
        Vec::with_capacity(c.row_stride() * c.col_stride())
    }).collect();

    let mut decomp = decomp.raw().unwrap();
    {
        let mut bitmap_refs: Vec<_> = bitmaps.iter_mut().collect();
        decomp.read_raw_data(&mut bitmap_refs);
        decomp.finish().unwrap();
    }

    bitmaps
}

#[test]
fn color_jpeg() {
    for size in 1..64 {
        let mut comp = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);

        comp.set_scan_optimization_mode(mozjpeg::ScanMode::AllComponentsTogether);
        comp.set_size(size, size);
        let mut comp = comp.start_compress(Vec::new()).unwrap();

        let lines = vec![128; size * size * 3];
        comp.write_scanlines(&lines[..]).unwrap();

        let jpeg = comp.finish().unwrap();
        assert!(!jpeg.is_empty());
        decompress_jpeg(&jpeg);
    }
}

#[test]
fn raw_jpeg() {
    for size in 1..64 {
        let mut comp = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_YCbCr);

        comp.set_scan_optimization_mode(mozjpeg::ScanMode::AllComponentsTogether);

        comp.set_raw_data_in(true);
        comp.set_size(size, size);

        let mut comp = comp.start_compress(Vec::new()).unwrap();

        let rounded_size = (size + 7) / 8 * 8;
        let t = vec![128; rounded_size * rounded_size];
        let components = [&t[..], &t[..], &t[..]];
        comp.write_raw_data(&components[..]);

        let jpeg = comp.finish().unwrap();
        assert!(!jpeg.is_empty());
        decompress_jpeg(&jpeg);
    }
}

#[test]
fn decode_test() {
    let d = Decompress::with_markers(ALL_MARKERS)
        .from_path("tests/test.jpg")
        .unwrap();

    assert_eq!(45, d.width());
    assert_eq!(30, d.height());
    assert_eq!(1.0, d.gamma());
    assert_eq!(ColorSpace::JCS_YCbCr, d.color_space());
    assert_eq!(1, d.markers().count());

    let image = d.rgb().unwrap();
    assert_eq!(45, image.width());
    assert_eq!(30, image.height());
    assert_eq!(ColorSpace::JCS_RGB, image.color_space());
}

#[test]
fn decode_failure_test() {
    assert!(std::panic::catch_unwind(|| {
        Decompress::with_markers(ALL_MARKERS)
            .from_path("tests/test.rs")
            .unwrap();
    })
    .is_err());
}

#[test]
fn roundtrip() {
    let decoded = decode_jpeg(&std::fs::read("tests/test.jpg").unwrap());
    decode_jpeg(&encode_subsampled_jpeg(decoded));
}

#[test]
fn icc_profile() {
    let decoded = decode_jpeg(&std::fs::read("tests/test.jpg").unwrap());
    let img = encode_jpeg_with_icc_profile(decoded);
    let d = Decompress::with_markers(ALL_MARKERS)
        .from_mem(&img)
        .unwrap();

    assert_eq!(45, d.width());
    assert_eq!(30, d.height());
    assert_eq!(1.0, d.gamma());
    assert_eq!(ColorSpace::JCS_YCbCr, d.color_space());
    assert_eq!(10, d.markers().count()); // 9 for icc profile

    // silly checks
    d.markers().skip(1).for_each(|marker| {
        assert!(marker.data.starts_with(b"ICC_PROFILE\0"));
    });

    let image = d.rgb().unwrap();
    assert_eq!(45, image.width());
    assert_eq!(30, image.height());
    assert_eq!(ColorSpace::JCS_RGB, image.color_space());
}

fn encode_subsampled_jpeg((width, height, data): (usize, usize, Vec<[u8; 3]>)) -> Vec<u8> {
    let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
    encoder.set_size(width, height);

    encoder.set_color_space(mozjpeg::ColorSpace::JCS_YCbCr);
    {
        let comp = encoder.components_mut();
        comp[0].h_samp_factor = 1;
        comp[0].v_samp_factor = 1;

        let (h, v) = (2, 2); // CbCr420 subsampling factors
                             // 0 - Y, 1 - Cb, 2 - Cr, 3 - K
        comp[1].h_samp_factor = h;
        comp[1].v_samp_factor = v;
        comp[2].h_samp_factor = h;
        comp[2].v_samp_factor = v;
    }

    let mut encoder = encoder.start_compress(Vec::new()).unwrap();
    let _ = encoder.write_scanlines(bytemuck::cast_slice(&data));
    encoder.finish().unwrap()
}

fn encode_jpeg_with_icc_profile((width, height, data): (usize, usize, Vec<[u8; 3]>)) -> Vec<u8> {
    let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
    encoder.set_size(width, height);

    encoder.set_color_space(mozjpeg::ColorSpace::JCS_YCbCr);

    let mut encoder = encoder.start_compress(Vec::new()).unwrap();

    encoder.write_icc_profile(&std::fs::read("tests/test.icc").unwrap());

    let _ = encoder.write_scanlines(bytemuck::cast_slice(&data));
    encoder.finish().unwrap()
}

fn decode_jpeg(buffer: &[u8]) -> (usize, usize, Vec<[u8; 3]>) {
    let mut decoder = match mozjpeg::Decompress::new_mem(buffer).unwrap().image().unwrap() {
        mozjpeg::decompress::Format::RGB(d) => d,
        _ => unimplemented!(),
    };

    let width = decoder.width();
    let height = decoder.height();

    let image = decoder.read_scanlines::<[u8; 3]>().unwrap();

    (width, height, image)
}

fn pattern(width: usize, height: usize) -> Vec<u8> {
    (0..width * height * 3).map(|i| ((i / 3 % width) * 7 + (i / 3 / width) * 13 + (i % 3) * 50 + i * i % 17) as u8).collect()
}

fn encode_rgb(rgb: &[u8], width: usize, height: usize, restart_interval: u16) -> Vec<u8> {
    let mut comp = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
    comp.set_fastest_defaults();
    comp.set_size(width, height);
    comp.set_restart_interval(restart_interval);
    let mut comp = comp.start_compress(Vec::new()).unwrap();
    comp.write_scanlines(rgb).unwrap();
    comp.finish().unwrap()
}

fn decode_rgb(jpeg: &[u8]) -> Vec<u8> {
    let mut dec = mozjpeg::Decompress::new_mem(jpeg).unwrap().rgb().unwrap();
    let pixels = dec.read_scanlines::<u8>().unwrap();
    dec.finish().unwrap();
    pixels
}

#[test]
fn restart_interval() {
    let (width, height) = (200, 120);
    let rgb = pattern(width, height);
    let plain = encode_rgb(&rgb, width, height, 0);
    let with_restarts = encode_rgb(&rgb, width, height, 3);
    let has_restarts = |jpeg: &[u8]| jpeg.windows(2).any(|m| m[0] == 0xFF && (0xD0..=0xD7).contains(&m[1]));
    assert!(!has_restarts(&plain));
    assert!(has_restarts(&with_restarts));
    assert_eq!(decode_rgb(&plain), decode_rgb(&with_restarts));
}

#[test]
fn crop_and_skip() {
    let (width, height) = (200, 120);
    let jpeg = encode_rgb(&pattern(width, height), width, height, 0);
    let full = decode_rgb(&jpeg);

    let mut dec = mozjpeg::Decompress::new_mem(&jpeg).unwrap().rgb().unwrap();
    let x = dec.crop_scanline(37, 50);
    let cropped_width = dec.width();
    assert!(x <= 37 && x + cropped_width >= 87);
    assert_eq!(23, dec.skip_scanlines(23));
    let mut region = vec![0u8; cropped_width * 40 * 3];
    dec.read_scanlines_into(&mut region).unwrap();
    assert_eq!(height - 63, dec.skip_scanlines(height));
    dec.finish().unwrap();

    // Without the first and last column, which the chroma upsampling at the edges changes.
    for row in 0..40 {
        let start = ((23 + row) * width + x + 1) * 3;
        let inner = (cropped_width - 2) * 3;
        assert_eq!(&full[start..start + inner], &region[(row * cropped_width + 1) * 3..][..inner], "row {row}");
    }
}

fn encode_rgb_with(rgb: &[u8], width: usize, height: usize, setup: impl Fn(&mut mozjpeg::Compress)) -> Vec<u8> {
    let mut comp = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
    comp.set_fastest_defaults();
    setup(&mut comp);
    comp.set_size(width, height);
    let mut comp = comp.start_compress(Vec::new()).unwrap();
    comp.write_scanlines(rgb).unwrap();
    comp.finish().unwrap()
}

/// Decodes the region of `jpeg` covering the rectangle and compares it with the full decode,
/// without the borders that are not borders of the image, which the chroma upsampling changes.
fn check_region(jpeg: &[u8], wanted: mozjpeg::region::Region, expected: mozjpeg::region::Region) {
    let full = decode_rgb(jpeg);
    let index = mozjpeg::region::RestartIndex::new(jpeg).unwrap();
    let (image_width, image_height) = index.size();
    let region = index.aligned(wanted);
    let dec = mozjpeg::DecompressBuilder::new().from_region(&index, wanted).unwrap();
    assert_eq!(expected, region);
    assert_eq!((region.width, region.height), dec.size());
    let mut dec = dec.rgb().unwrap();
    let pixels = dec.read_scanlines::<[u8; 3]>().unwrap();
    dec.finish().unwrap();

    let left = usize::from(region.x > 0);
    let right = region.width - usize::from(region.x + region.width < image_width);
    let top = usize::from(region.y > 0);
    let bottom = region.height - usize::from(region.y + region.height < image_height);
    for row in top..bottom {
        for column in left..right {
            let i = ((region.y + row) * image_width + region.x + column) * 3;
            assert_eq!(&full[i..i + 3], &pixels[row * region.width + column], "pixel ({column}, {row}) of the region");
        }
    }
}

#[test]
fn region_from_restart_segments() {
    use mozjpeg::region::Region;

    // 12 MCUs of 16×16 per row, segments of 3 MCUs (48×16 px).
    let jpeg = encode_rgb_with(&pattern(192, 120), 192, 120, |c| c.set_restart_interval(3));
    let index = mozjpeg::region::RestartIndex::new(&jpeg).unwrap();
    assert_eq!((16, 16), index.mcu_size());
    assert_eq!((48, 16), index.segment_size());
    check_region(&jpeg, Region { x: 50, y: 20, width: 60, height: 30 }, Region { x: 48, y: 16, width: 96, height: 48 });
    check_region(&jpeg, Region { x: 0, y: 0, width: 192, height: 120 }, Region { x: 0, y: 0, width: 192, height: 120 });

    // 13 MCUs per row, the last one 8 px wide; 120 px are 7.5 MCU rows.
    let jpeg = encode_rgb_with(&pattern(200, 120), 200, 120, |c| c.set_restart_interval(1));
    check_region(&jpeg, Region { x: 180, y: 100, width: 20, height: 20 }, Region { x: 176, y: 96, width: 24, height: 24 });
    check_region(&jpeg, Region { x: 17, y: 0, width: 1, height: 1 }, Region { x: 16, y: 0, width: 16, height: 16 });

    // Segments of two whole MCU rows.
    let jpeg = encode_rgb_with(&pattern(200, 120), 200, 120, |c| c.set_restart_in_rows(2));
    assert_eq!((208, 32), mozjpeg::region::RestartIndex::new(&jpeg).unwrap().segment_size());
    check_region(&jpeg, Region { x: 40, y: 40, width: 10, height: 30 }, Region { x: 0, y: 32, width: 200, height: 64 });
    check_region(&jpeg, Region { x: 40, y: 100, width: 10, height: 20 }, Region { x: 0, y: 96, width: 200, height: 24 });

    // Grayscale: MCUs of 8×8.
    let gray: Vec<u8> = pattern(64, 40).chunks(3).map(|p| p[0]).collect();
    let mut comp = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_GRAYSCALE);
    comp.set_fastest_defaults();
    comp.set_size(64, 40);
    comp.set_restart_interval(2);
    let mut comp = comp.start_compress(Vec::new()).unwrap();
    comp.write_scanlines(&gray).unwrap();
    let jpeg = comp.finish().unwrap();
    let index = mozjpeg::region::RestartIndex::new(&jpeg).unwrap();
    assert_eq!(((8, 8), (16, 8)), (index.mcu_size(), index.segment_size()));
    let wanted = Region { x: 20, y: 10, width: 10, height: 10 };
    assert_eq!(Region { x: 16, y: 8, width: 16, height: 16 }, index.aligned(wanted));
    let dec = mozjpeg::DecompressBuilder::new().from_region(&index, wanted).unwrap();
    assert_eq!((16, 16), dec.size());
    let mut dec = dec.grayscale().unwrap();
    let pixels = dec.read_scanlines::<u8>().unwrap();
    let mut full = mozjpeg::Decompress::new_mem(&jpeg).unwrap().grayscale().unwrap();
    let full = full.read_scanlines::<u8>().unwrap();
    for row in 0..16 {
        assert_eq!(&full[(8 + row) * 64 + 16..][..16], &pixels[row * 16..][..16]);
    }
}

#[test]
fn region_scaled() {
    let jpeg = encode_rgb_with(&pattern(192, 120), 192, 120, |c| c.set_restart_interval(3));
    let index = mozjpeg::region::RestartIndex::new(&jpeg).unwrap();
    let wanted = mozjpeg::region::Region { x: 50, y: 20, width: 60, height: 30 };
    let region = index.aligned(wanted);
    let mut dec = mozjpeg::DecompressBuilder::new().from_region(&index, wanted).unwrap();
    dec.scale(2);
    let mut dec = dec.rgb().unwrap();
    assert_eq!((region.width / 4, region.height / 4), (dec.width(), dec.height()));
    dec.read_scanlines::<[u8; 3]>().unwrap();
    dec.finish().unwrap();
}

#[test]
fn restart_index_requirements() {
    use std::io::ErrorKind;
    let rgb = pattern(200, 120);
    let error = |jpeg: &[u8]| mozjpeg::region::RestartIndex::new(jpeg).unwrap_err().kind();
    assert_eq!(ErrorKind::Unsupported, error(&encode_rgb_with(&rgb, 200, 120, |_| ())));
    // 13 MCUs per row are not divisible by 3.
    assert_eq!(ErrorKind::Unsupported, error(&encode_rgb_with(&rgb, 200, 120, |c| c.set_restart_interval(3))));
    assert_eq!(ErrorKind::Unsupported, error(&encode_rgb_with(&rgb, 200, 120, |c| c.set_progressive_mode())));
    assert_eq!(ErrorKind::InvalidData, error(b"not a JPEG"));
    let jpeg = encode_rgb_with(&rgb, 200, 120, |c| c.set_restart_interval(1));
    assert_eq!(ErrorKind::InvalidData, error(&jpeg[..300]));
}

/// Progressive mode with restart markers used to read a stale pointer to the compressor state
/// (moved after `start_compress`) and crash or fail depending on the memory content.
#[test]
fn progressive_restart() {
    let seeded = |width: usize, height: usize, seed: usize| -> Vec<u8> {
        pattern(width, height).iter().enumerate().map(|(i, &p)| p.wrapping_add((seed * i % 251) as u8)).collect()
    };
    let has_restarts = |jpeg: &[u8]| jpeg.windows(2).any(|m| m[0] == 0xFF && (0xD0..=0xD7).contains(&m[1]));
    for seed in 0..8 {
        for (width, height) in [(200, 120), (192, 120), (33, 17)] {
            let rgb = seeded(width, height, seed);
            for interval in [1, 3, 7] {
                // The default profile: progressive with scan optimization and trellis quantization.
                let mut comp = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
                comp.set_size(width, height);
                comp.set_restart_interval(interval);
                let mut comp = comp.start_compress(Vec::new()).unwrap();
                comp.write_scanlines(&rgb).unwrap();
                let jpeg = comp.finish().unwrap();
                assert!(has_restarts(&jpeg));
                assert_eq!(width * height * 3, decode_rgb(&jpeg).len());

                // Plain progression: the restart markers must not change the pixels.
                let progressive = |restart_interval| encode_rgb_with(&rgb, width, height, |c| {
                    c.set_progressive_mode();
                    c.set_restart_interval(restart_interval);
                });
                let jpeg = progressive(interval);
                assert!(has_restarts(&jpeg));
                assert_eq!(decode_rgb(&progressive(0)), decode_rgb(&jpeg), "seed {seed}, {width}x{height}, interval {interval}");
            }
        }
    }
}
