use super::*;
use crate::ctb::tests::sample_slice;
use crate::ctb::{CtbKind, encode_ctb};
use crate::printer::PrintSettings;
use crate::slice::decode_rle;

const JUPITER: &str = "elegoo-jupiter-2";

fn machine_like(format_name: &str) -> Machine {
    let profile = catalog::PRINTERS
        .iter()
        // The Jupiter 2 has a GOO of its own, and tests of its own.
        .find(|p| p.format_name == format_name && p.id != JUPITER)
        .unwrap_or_else(|| panic!("a {format_name} printer in the catalog"));
    let mut m = Machine::from_profile(profile);
    m.res_x = 64;
    m.res_y = 40;
    m
}

/// Settings unlike the defaults everywhere a file keeps them.
fn settings(two_stage: bool) -> PrintSettings {
    let mut s = PrintSettings {
        layer_mm: 0.05,
        exposure_s: 2.5,
        bottom_exposure_s: 30.0,
        bottom_layers: 1,
        light_off_s: 1.5,
        lift_mm: 6.0,
        lift_speed: 1.5,
        retract_speed: 3.0,
        bottom_lift_mm: 7.0,
        bottom_lift_speed: 1.0,
        bottom_retract_speed: 2.0,
        ..PrintSettings::default()
    };
    if two_stage {
        s.set_two_stage(true);
    }
    s
}

fn slice_for(s: &PrintSettings) -> (Slice, Vec<Vec<u8>>) {
    let (mut slice, images) = sample_slice();
    slice.apply_moves(s);
    slice.apply_exposures(s);
    (slice, images)
}

fn pixels(slice: &Slice, i: usize) -> Vec<u8> {
    decode_rle(&slice.layers[i].rle, slice.width, slice.height).unwrap()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// The layers, their heights and exposures, and the file-wide times came
/// back as written.
fn same_print(read: &PrintFile, slice: &Slice, s: &PrintSettings) {
    let got = &read.slice;
    assert_eq!((got.width, got.height), (slice.width, slice.height));
    assert_eq!(got.layers.len(), slice.layers.len());
    for i in 0..slice.layers.len() {
        assert_eq!(pixels(got, i), pixels(slice, i), "layer {i} pixels");
        let (a, b) = (&got.layers[i], &slice.layers[i]);
        assert!(
            close(a.z_top_mm, b.z_top_mm),
            "layer {i} top {} vs {}",
            a.z_top_mm,
            b.z_top_mm
        );
        assert!(
            close(a.exposure_s, b.exposure_s),
            "layer {i} exposure {} vs {}",
            a.exposure_s,
            b.exposure_s
        );
        let lit = pixels(slice, i).iter().filter(|&&g| g > 0).count();
        assert_eq!(a.nonzero as usize, lit, "layer {i} lit pixels");
    }
    let r = &read.settings;
    assert!(close(r.layer_mm, s.layer_mm), "layer height {}", r.layer_mm);
    assert!(
        close(r.exposure_s, s.exposure_s),
        "exposure {}",
        r.exposure_s
    );
    assert!(
        close(r.bottom_exposure_s, s.bottom_exposure_s),
        "bottom exposure {}",
        r.bottom_exposure_s
    );
    assert_eq!(r.bottom_layers, s.bottom_layers);
}

/// Both trips came back, one-stage or two-stage as written.
fn same_moves(read: &PrintSettings, s: &PrintSettings) {
    for index in [0, s.bottom_layers] {
        let (a, b) = (read.layer_move(index), s.layer_move(index));
        assert!(close(a.lift_mm, b.lift_mm), "lift {a:?} vs {b:?}");
        assert!(
            close(a.lift_speed, b.lift_speed),
            "lift speed {a:?} vs {b:?}"
        );
        assert!(
            close(a.retract_speed, b.retract_speed),
            "retract speed {a:?} vs {b:?}"
        );
        assert!(close(a.peel(), b.peel()), "peel {a:?} vs {b:?}");
        assert!(
            close(a.peel_speed, b.peel_speed),
            "peel speed {a:?} vs {b:?}"
        );
        assert!(close(a.approach(), b.approach()), "approach {a:?} vs {b:?}");
        assert!(
            close(a.approach_speed, b.approach_speed),
            "approach speed {a:?} vs {b:?}"
        );
    }
}

#[test]
fn ctb_reads_back_every_version() {
    let m = machine_like("CTB");
    for v in 2..=5 {
        let s = settings(v >= 4);
        let (slice, _) = slice_for(&s);
        let bytes = encode_ctb(&slice, m, &s, CtbKind::Classic(v)).unwrap();
        let read = open_bytes(&bytes, "ctb").unwrap();
        assert_eq!(read.format, PrintFormat::Ctb);
        assert_eq!(read.version, v);
        assert_eq!(read.kind, format!("CTB v{v}"));
        assert_eq!(read.printer, m.name);
        assert_eq!(read.size_mm, [m.size_x, m.size_y, m.size_z]);
        same_print(&read, &slice, &s);
        if v >= 4 {
            same_moves(&read.settings, &s);
        } else {
            // One retract speed serves bottom and normal layers alike.
            let mut want = s.one_stage();
            want.bottom_retract_speed = want.retract_speed;
            want.bottom_approach_speed = want.retract_speed;
            same_moves(&read.settings, &want);
        }
        assert!(close(read.settings.light_off_s, s.light_off_s));
    }
}

#[test]
fn ctb_layers_xored_by_chitubox_read_back() {
    // Chitubox scrambles v2 and v3 layers with the key at 0x64.
    let m = machine_like("CTB");
    let s = settings(false);
    let (slice, _) = slice_for(&s);
    let mut bytes = encode_ctb(&slice, m, &s, CtbKind::Classic(3)).unwrap();
    let key = 0x1234_5678u32;
    bytes[0x64..0x68].copy_from_slice(&key.to_le_bytes());
    let table = u32::from_le_bytes(bytes[0x40..0x44].try_into().unwrap()) as usize;
    for i in 0..slice.layers.len() {
        let def = table + i * 36;
        let at = u32::from_le_bytes(bytes[def + 12..def + 16].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(bytes[def + 16..def + 20].try_into().unwrap()) as usize;
        crate::ctb::xor_layer(key, i as u32, &mut bytes[at..at + len]);
    }
    let read = open_bytes(&bytes, "ctb").unwrap();
    same_print(&read, &slice, &s);
}

#[test]
fn encrypted_ctb_reads_back() {
    let m = machine_like("ENCRYPTED");
    for v in [4, 5] {
        let s = settings(true);
        let (slice, _) = slice_for(&s);
        let bytes = encode_ctb(&slice, m, &s, CtbKind::Encrypted(v)).unwrap();
        let read = open_bytes(&bytes, "ctb").unwrap();
        assert_eq!(read.format, PrintFormat::CtbEncrypted);
        assert_eq!(read.version, v);
        same_print(&read, &slice, &s);
        same_moves(&read.settings, &s);
    }
}

#[test]
fn gktwo_reads_back() {
    let m = machine_like("GKTWO");
    let s = settings(true);
    let (slice, _) = slice_for(&s);
    let bytes = encode_ctb(&slice, m, &s, CtbKind::GkTwo).unwrap();
    let read = open_bytes(&bytes, "ctb").unwrap();
    assert_eq!(read.kind, "CTB v4 (GKtwo)");
    same_print(&read, &slice, &s);
}

#[test]
fn cbddlp_planes_add_back_up_to_gray() {
    let m = machine_like("CTB");
    let mut s = settings(false);
    s.anti_alias = 4;
    let (slice, _) = slice_for(&s);
    for v in [1, 2] {
        let bytes = encode_ctb(&slice, m, &s, CtbKind::Cbddlp(v)).unwrap();
        let read = open_bytes(&bytes, "cbddlp").unwrap();
        assert_eq!(read.format, PrintFormat::Cbddlp);
        assert_eq!(read.slice.layers.len(), 3);
        for i in 0..3 {
            let (got, want) = (pixels(&read.slice, i), pixels(&slice, i));
            for (g, w) in got.iter().zip(&want) {
                // Full and empty pixels survive whatever the planes.
                if *w == 0 || *w == 255 {
                    assert_eq!(g, w);
                }
                if v == 2 {
                    // Four planes keep a gray within a quarter step.
                    assert!((*g as i32 - *w as i32).abs() <= 80, "{g} vs {w}");
                }
            }
        }
    }
}

#[test]
fn goo_reads_back() {
    let m = machine_like("GOO");
    for two in [false, true] {
        let s = settings(two);
        let (slice, _) = slice_for(&s);
        let bytes = crate::goo::encode_goo(&slice, m, &s).unwrap();
        let read = open_bytes(&bytes, "goo").unwrap();
        assert_eq!(read.format, PrintFormat::Goo);
        assert_eq!(read.printer, m.name);
        same_print(&read, &slice, &s);
        same_moves(&read.settings, &s);
        assert!(close(read.settings.wait_s(), s.wait_s()));
    }
}

#[test]
fn goo_for_the_jupiter_2_reads_back() {
    let mut m = Machine::from_profile(catalog::find(JUPITER).unwrap());
    (m.res_x, m.res_y) = (64, 40);
    let s = settings(true);
    let (slice, _) = slice_for(&s);
    let bytes = crate::goo::encode_goo(&slice, m, &s).unwrap();
    let read = open_bytes(&bytes, "goo").unwrap();
    assert_eq!(read.format, PrintFormat::Goo);
    assert_eq!(read.kind, "GOO V5.1");
    assert_eq!(read.printer, "ELEGOO Jupiter 2");
    same_moves(&read.settings, &s);
    // Eight grays there, and sixteen here.
    for i in 0..slice.layers.len() {
        assert_eq!(read.slice.layers[i].exposure_s, slice.layers[i].exposure_s);
        for (a, b) in pixels(&read.slice, i).iter().zip(pixels(&slice, i)) {
            assert!(a.abs_diff(b) <= 27, "layer {i}: {a} for {b}");
        }
    }
    // Saved again it is still for that printer.
    assert_eq!(machine_for(&read).goo_version, 51);
}

#[test]
fn goo_steps_from_the_last_gray_read_right() {
    // One pixel of gray 100, one stepped up by 3, then four stepped down
    // by 5 with a length byte.
    let body = [0x41, 100, 0x83, 0b1011_0101, 4];
    let mut layer = vec![0x55];
    layer.extend_from_slice(&body);
    let sum = body.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    layer.push(!sum);
    let px = super::elegoo::layer(&layer, 6).unwrap();
    assert!(px.fits);
    let want = [100u8, 103, 98, 98, 98, 98];
    let quantized: Vec<u8> = want
        .iter()
        .map(|&g| (((g as u32 * 15 + 127) / 255) * 17) as u8)
        .collect();
    assert_eq!(decode_rle(&px.rle, 6, 1).unwrap(), quantized);
}

#[test]
fn photon_workshop_reads_back_every_version() {
    let mut m = machine_like("CTB");
    m.native_photon = true;
    for (version, ext) in [
        (1, "pwmx"),
        (515, "pwma"),
        (516, "pm3m"),
        (517, "pwmb"),
        (518, "pm5s"),
    ] {
        let s = settings(version >= 516);
        let (slice, _) = slice_for(&s);
        let bytes = crate::photon::encode_photon(&slice, m, &s, version, ext).unwrap();
        let read = open_bytes(&bytes, ext).unwrap();
        assert_eq!(read.format, PrintFormat::Photon);
        assert_eq!(read.version, version);
        same_print(&read, &slice, &s);
        if version >= 516 {
            assert_eq!(read.printer, m.name);
            same_moves(&read.settings, &s);
        } else {
            let one = s.one_stage();
            let (a, b) = (read.settings.layer_move(5), one.layer_move(5));
            assert!(close(a.lift_mm, b.lift_mm) && close(a.lift_speed, b.lift_speed));
        }
    }
}

#[test]
fn photon_s_planes_read_back() {
    let mut m = machine_like("CTB");
    m.native_photon = true;
    let mut s = settings(false);
    s.anti_alias = 1;
    let (slice, _) = slice_for(&s);
    let bytes = crate::photon::encode_photon(&slice, m, &s, 1, "pws").unwrap();
    let read = open_bytes(&bytes, "pws").unwrap();
    for i in 0..3 {
        let (got, want) = (pixels(&read.slice, i), pixels(&slice, i));
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(*g, if *w >= 128 { 255 } else { 0 });
        }
    }
}

#[test]
fn anycubic_zip_reads_back() {
    let m = machine_like("PM7");
    for two in [false, true] {
        let s = settings(two);
        let (slice, _) = slice_for(&s);
        let bytes = crate::anycubic_zip::encode_anycubic_zip(&slice, m, &s, "pm7").unwrap();
        let read = open_bytes(&bytes, "pm7").unwrap();
        assert_eq!(read.format, PrintFormat::AnycubicZip);
        assert_eq!(read.printer, m.name);
        same_print(&read, &slice, &s);
        if two {
            same_moves(&read.settings, &s);
        } else {
            // Without stages the file keeps one lift for every layer.
            let normal = s.layer_move(s.bottom_layers);
            let mut want = s.clone();
            want.set_moves(normal, normal);
            same_moves(&read.settings, &want);
        }
    }
}

#[test]
fn halot_files_read_back() {
    let s = settings(false);
    let (slice, _) = slice_for(&s);
    let m = machine_like("CXDLP");
    for version in [2u16, 3] {
        let bytes = crate::cxdlp::encode_cxdlp(&slice, m, &s, version).unwrap();
        let read = open_bytes(&bytes, "cxdlp").unwrap();
        assert_eq!(read.format, PrintFormat::Cxdlp);
        assert_eq!(read.version, version as u32);
        assert_eq!(read.printer, crate::cxdlp::model_code(m.name));
        same_print(&read, &slice, &s);
    }
    let s = settings(true);
    let (slice, _) = slice_for(&s);
    let m = machine_like("CXDLPV4");
    let bytes = crate::cxdlp::encode_cxdlp_v4(&slice, m, &s).unwrap();
    let read = open_bytes(&bytes, "cxdlpv4").unwrap();
    assert_eq!(read.format, PrintFormat::CxdlpV4);
    same_print(&read, &slice, &s);
    let (a, b) = (read.settings.layer_move(5), s.layer_move(5));
    assert!(
        close(a.peel(), b.peel()) && close(a.approach(), b.approach()),
        "{a:?} vs {b:?}"
    );
}

#[test]
fn sl1_reads_back() {
    let s = PrintSettings {
        bottom_layers: 1,
        ..settings(false)
    };
    let (slice, _) = slice_for(&s);
    let m = machine_like("SL1");
    let bytes = crate::sl1::encode_sl1(&slice, m, &s, "job").unwrap();
    let read = open_bytes(&bytes, "sl1").unwrap();
    assert_eq!(read.format, PrintFormat::Sl1);
    assert_eq!(read.printer, m.name);
    same_print(&read, &slice, &s);
}

#[test]
fn gcode_zips_read_back_with_their_moves() {
    use crate::gcode_zip::{Flavor, encode_gcode_zip};
    for (flavor, format, name) in [
        (Flavor::Chitubox, PrintFormat::ChituZip, "ZIP"),
        (Flavor::Klipper, PrintFormat::KlipperZip, "KLIPPER"),
    ] {
        for two in [false, true] {
            let mut s = settings(two);
            s.rest_after_lift_s = 0.5;
            let (slice, _) = slice_for(&s);
            let m = machine_like(name);
            let bytes = encode_gcode_zip(&slice, m, &s, flavor, "job").unwrap();
            let read = open_bytes(&bytes, "zip").unwrap();
            assert_eq!(read.format, format);
            assert_eq!(read.printer, m.name);
            same_print(&read, &slice, &s);
            same_moves(&read.settings, &s);
            assert!(close(read.settings.rest_after_lift_s, 0.5));
            for (got, want) in read.slice.layers.iter().zip(&slice.layers) {
                assert!(close(got.motion.lift_mm, want.motion.lift_mm));
            }
        }
    }
}

#[test]
fn an_opened_file_saves_as_another_format() {
    let s = settings(true);
    let (slice, _) = slice_for(&s);
    let m = machine_like("CTB");
    let ctb = encode_ctb(&slice, m, &s, CtbKind::Classic(5)).unwrap();
    let opened = open_bytes(&ctb, "ctb").unwrap();
    let machine = machine_for(&opened);
    let goo = crate::goo::encode_goo(&opened.slice, machine, &opened.settings).unwrap();
    let again = open_bytes(&goo, "goo").unwrap();
    same_print(&again, &slice, &s);
    same_moves(&again.settings, &s);
}

#[test]
fn edited_exposures_mark_the_layers_as_their_own() {
    let s = settings(false);
    let (mut slice, _) = slice_for(&s);
    assert!(!slice.layers_vary(&s, crate::printer::LiftSupport::ALL));
    slice.layers[2].exposure_s = 4.0;
    assert!(slice.exposures_vary(&s));
    let m = machine_like("GOO");
    let bytes = crate::goo::encode_goo(&slice, m, &s).unwrap();
    let read = open_bytes(&bytes, "goo").unwrap();
    assert!(close(read.slice.layers[2].exposure_s, 4.0));
}

#[test]
fn files_name_their_printer_or_get_one() {
    let blank = Slice {
        width: 0,
        height: 0,
        layers: Vec::new(),
        cured_ml: 0.0,
        weight_g: 0.0,
        seconds: 0,
        warnings: Vec::new(),
        thumbnail: crate::thumbs::Picture::filled(1, 1, [0; 4]),
        cavity_ml: 0.0,
        sealed_layers: 0,
        cups: Vec::new(),
    };
    let file = |printer: &str, format, ext: &str, w: u32, h: u32| PrintFile {
        format,
        kind: String::new(),
        extension: ext.into(),
        printer: printer.into(),
        size_mm: [0.0; 3],
        version: 0,
        settings: PrintSettings::default(),
        slice: Slice {
            width: w,
            height: h,
            ..blank.clone()
        },
    };
    // A catalog printer by its name.
    let saturn = catalog::find("elegoo-saturn-4-ultra-16k").unwrap();
    let f = file(
        &format!("ELEGOO {}", saturn.name),
        PrintFormat::Goo,
        "goo",
        saturn.res_x,
        saturn.res_y,
    );
    assert_eq!(machine_for(&f).id, saturn.id);
    // A screen nobody makes gets a printer of its own.
    let f = file("Garage DLP", PrintFormat::Ctb, "ctb", 1234, 777);
    let m = machine_for(&f);
    assert_eq!((m.res_x, m.res_y, m.name), (1234, 777, "Garage DLP"));
    assert_eq!(m.default_format(), PrintFormat::Ctb);
}

#[test]
fn junk_is_refused_not_misread() {
    assert!(open_bytes(b"hello", "ctb").is_err());
    assert!(open_bytes(&[0u8; 4096], "goo").is_err());
    // A CTB header that points past its end.
    let mut bytes = vec![0u8; 112];
    bytes[..4].copy_from_slice(&crate::ctb::MAGIC_CTB.to_le_bytes());
    bytes[4] = 3;
    bytes[0x34] = 64;
    bytes[0x38] = 40;
    bytes[0x44] = 5;
    bytes[0x40] = 0xFF;
    bytes[0x41] = 0xFF;
    assert!(open_bytes(&bytes, "ctb").is_err());
}

#[test]
fn screens_no_printer_has_are_refused() {
    // Every printer in the catalog fits, with room to spare.
    for p in catalog::PRINTERS {
        assert!(check_size(p.res_x, p.res_y).is_ok(), "{}", p.name);
        assert!(check_size(p.res_x, p.res_y * 2).is_ok(), "{}", p.name);
    }
    for (w, h) in [(0, 10), (10, 0), (65536, 65536), (u32::MAX, u32::MAX)] {
        assert!(check_size(w, h).is_err(), "{w}×{h}");
    }
    // A zip of a few hundred bytes that would take a layer's worth of
    // memory for a screen of a million by a million.
    let zip = |side: u64| {
        zipped(&[
            (
                "anycubic_photon_resins.pwsp",
                format!(r#"{{"machine_type":{{"res_x":{side},"res_y":{side}}}}}"#).as_bytes(),
            ),
            (
                "layers_controller.conf",
                br#"{"paras":[{"layer_index":0,"layer_thickness":0.05,"exposure_time":2}]}"#,
            ),
            ("layer_images/layer_0.pw0Img", b""),
        ])
    };
    assert!(open_bytes(&zip(1000), "pm4u").is_ok());
    let err = open_bytes(&zip(1_000_000), "pm4u").err().unwrap();
    assert!(format!("{err:#}").contains("screen"), "{err:#}");
}

fn zipped(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let packed = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in entries {
        zip.start_file(*name, packed).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn a_zip_cannot_unpack_without_end() {
    // One entry read over and over, as a layer table can ask for.
    let data = zipped(&[("a", &vec![0u8; 100 << 20]), ("b", b"b")]);
    assert!(data.len() < 1 << 20);
    let mut zip = zips::Archive::new(&data).unwrap();
    let took = (0..40).take_while(|_| zip.bytes("a").is_ok()).count();
    assert!((19..=21).contains(&took), "{took} times 100 MB");
    // An entry that says it is smaller than it is.
    let mut lies = zipped(&[("a", &vec![0u8; 1 << 20])]);
    let real = (1u32 << 20).to_le_bytes();
    while let Some(at) = lies.windows(4).position(|w| w == real) {
        lies[at..at + 4].copy_from_slice(&9u32.to_le_bytes());
    }
    let mut zip = zips::Archive::new(&lies).unwrap();
    if let Ok(bytes) = zip.bytes("a") {
        assert!(bytes.len() <= 1 << 20);
    }
}

/// One layer lighting a block of the screen, in plate millimetres.
fn block_slice(m: Machine, x_mm: [f32; 2], y_mm: [f32; 2]) -> Slice {
    let (w, h) = (m.res_x as usize, m.res_y as usize);
    let mut img = vec![0u8; w * h];
    for (y, row) in img.chunks_mut(w).enumerate() {
        for (x, v) in row.iter_mut().enumerate() {
            let [px, py] = crate::slice::from_px(x as f32 + 0.5, y as f32 + 0.5, m);
            if (x_mm[0]..x_mm[1]).contains(&px) && (y_mm[0]..y_mm[1]).contains(&py) {
                *v = 255;
            }
        }
    }
    let mut runs = Runs::new(w * h);
    runs.push_image(&img);
    let px = runs.finish();
    let (mut slice, _) = sample_slice();
    slice.width = m.res_x;
    slice.height = m.res_y;
    slice.layers.truncate(1);
    let layer = &mut slice.layers[0];
    layer.rle = px.rle;
    layer.nonzero = px.nonzero;
    layer.coverage = px.coverage;
    slice
}

/// The lit area in mm² and its middle on the plate.
fn lit_area(slice: &Slice, m: Machine) -> (f32, [f32; 2]) {
    let img = pixels(slice, 0);
    let (w, cell) = (slice.width as usize, m.pixel_mm() * m.pixel_mm_y());
    let (mut area, mut mx, mut my) = (0.0f32, 0.0f32, 0.0f32);
    for (i, &g) in img.iter().enumerate() {
        if g > 0 {
            let share = g as f32 / 255.0 * cell;
            let [px, py] = crate::slice::from_px((i % w) as f32 + 0.5, (i / w) as f32 + 0.5, m);
            area += share;
            mx += share * px;
            my += share * py;
        }
    }
    (area, [mx / area, my / area])
}

#[test]
fn refit_keeps_the_print_its_size_and_place() {
    let mut from = machine_like("CTB");
    (from.pixel_um, from.pixel_um_y) = (100.0, 100.0);
    (from.size_x, from.size_y) = (6.4, 4.0);
    (from.mirror_x, from.mirror_y, from.rotate_180) = (false, false, false);
    // A block left of the middle and toward the front.
    let slice = block_slice(from, [1.0, 3.0], [0.8, 2.0]);
    let (area, middle) = lit_area(&slice, from);
    assert!((area - 2.4).abs() < 0.05, "drawn area {area}");
    for (res, um, mirror_x, rotate) in [
        ((50, 30), (150.0, 140.0), true, false),
        ((90, 70), (70.0, 60.0), false, true),
        ((64, 40), (100.0, 100.0), true, false),
    ] {
        let mut to = from;
        (to.res_x, to.res_y) = res;
        (to.pixel_um, to.pixel_um_y) = um;
        to.size_x = res.0 as f32 * um.0 / 1000.0;
        to.size_y = res.1 as f32 * um.1 / 1000.0;
        (to.mirror_x, to.rotate_180) = (mirror_x, rotate);
        let fitted = refit(&slice, from, to);
        assert_eq!((fitted.width, fitted.height), (to.res_x, to.res_y));
        let (got, centre) = lit_area(&fitted, to);
        assert!(
            (got - area).abs() < 0.03 * area,
            "{res:?}: area {got} vs {area}"
        );
        // The same spot relative to each screen's middle.
        let shift = [
            (to.size_x - from.size_x) * 0.5,
            (to.size_y - from.size_y) * 0.5,
        ];
        for k in 0..2 {
            assert!(
                (centre[k] - (middle[k] + shift[k])).abs() < 0.05,
                "{res:?}: middle {centre:?} vs {middle:?} moved by {shift:?}"
            );
        }
        assert!(fitted.warnings.iter().all(|w| !w.contains("cut off")));
    }
    // A screen too small for the block cuts it, and says so.
    let mut small = from;
    (small.res_x, small.res_y, small.size_x, small.size_y) = (20, 20, 2.0, 2.0);
    let fitted = refit(&slice, from, small);
    assert!(fitted.warnings.iter().any(|w| w.contains("cut off")));
}

#[test]
fn every_kind_amber_writes_opens_too() {
    for format in PrintFormat::ALL.iter() {
        assert!(super::READS.contains(format), "{format:?} does not open");
    }
    for format in super::READS {
        assert!(PrintFormat::ALL.contains(format));
    }
    // Files that are not what their name says still fail, and say why.
    for ext in ["ctb", "svgx", "qdt", "n4"] {
        let Err(err) = super::open_bytes(b"bits", ext) else {
            panic!("four bytes opened as .{ext}");
        };
        assert!(!format!("{err:#}").contains("cannot open them yet"));
    }
}

/// The sample print with layers 0.05, 0.02 and 0.10 mm thick, each timed
/// for its thickness.
fn variable_slice(s: &PrintSettings) -> Slice {
    let (mut slice, _) = slice_for(s);
    let mut below = 0.0;
    for (layer, top) in slice.layers.iter_mut().zip([0.05f32, 0.07, 0.17]) {
        layer.z_top_mm = top;
        layer.thickness_mm = top - below;
        below = top;
    }
    slice.apply_exposures(s);
    slice
}

#[test]
fn variable_layers_read_back_from_every_file_that_keeps_them() {
    use crate::gcode_zip::{Flavor, encode_gcode_zip};
    let s = settings(false);
    let slice = variable_slice(&s);
    assert!(slice.heights_vary());
    // The thin layer gets less light than the normal time, the thick one more.
    assert!(slice.layers[1].exposure_s < s.exposure_s);
    assert!(slice.layers[2].exposure_s > s.exposure_s);
    let ctb = machine_like("CTB");
    let mut photon = ctb;
    photon.native_photon = true;
    let mut files: Vec<(Vec<u8>, &str)> = (2..=5)
        .map(|v| {
            (
                encode_ctb(&slice, ctb, &s, CtbKind::Classic(v)).unwrap(),
                "ctb",
            )
        })
        .collect();
    let encrypted = machine_like("ENCRYPTED");
    files.push((
        encode_ctb(&slice, encrypted, &s, CtbKind::Encrypted(5)).unwrap(),
        "ctb",
    ));
    files.push((
        crate::goo::encode_goo(&slice, machine_like("GOO"), &s).unwrap(),
        "goo",
    ));
    for (version, ext) in [(1, "pwmx"), (515, "pwma"), (516, "pm3m"), (518, "pm5s")] {
        let bytes = crate::photon::encode_photon(&slice, photon, &s, version, ext).unwrap();
        files.push((bytes, ext));
    }
    let pm7 = machine_like("PM7");
    files.push((
        crate::anycubic_zip::encode_anycubic_zip(&slice, pm7, &s, "pm7").unwrap(),
        "pm7",
    ));
    let v4 = machine_like("CXDLPV4");
    files.push((
        crate::cxdlp::encode_cxdlp_v4(&slice, v4, &s).unwrap(),
        "cxdlpv4",
    ));
    for (flavor, name) in [(Flavor::Chitubox, "ZIP"), (Flavor::Klipper, "KLIPPER")] {
        let bytes = encode_gcode_zip(&slice, machine_like(name), &s, flavor, "job").unwrap();
        files.push((bytes, "zip"));
    }
    files.push((
        crate::cws::encode_cws(
            &slice,
            machine_like("CWS"),
            &s,
            crate::cws::Flavor::NovaMaker,
        )
        .unwrap(),
        "cws",
    ));
    for (bytes, ext) in &files {
        let read = open_bytes(bytes, ext).unwrap_or_else(|e| panic!(".{ext}: {e:#}"));
        same_print(&read, &slice, &s);
        assert!(read.slice.heights_vary(), ".{ext}");
        for (got, want) in read.slice.layers.iter().zip(&slice.layers) {
            assert!(
                close(got.thickness_mm, want.thickness_mm),
                ".{ext}: layer {} is {} thick, not {}",
                want.index,
                got.thickness_mm,
                want.thickness_mm
            );
        }
    }
}

#[test]
fn files_with_one_layer_height_refuse_variable_layers() {
    let s = settings(false);
    let slice = variable_slice(&s);
    let dir = std::env::temp_dir().join(format!("amber-variable-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let m = machine_like("CTB");
    for format in PrintFormat::ALL {
        if format.keeps_layer_heights() {
            continue;
        }
        let path = dir.join(format!("print.{}", m.format_extension(format)));
        let Err(err) = crate::formats::write_print(&path, &slice, m, &s, format) else {
            panic!("{} took variable layers", format.label());
        };
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("one layer height"), "{err}");
        assert!(!path.exists());
    }
    // Even layers still go anywhere.
    let (even, _) = slice_for(&s);
    let path = dir.join("print.sl1");
    crate::formats::write_print(&path, &even, machine_like("SL1"), &s, PrintFormat::Sl1).unwrap();
    assert!(path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The sample print on the UniFormation GKone's 4920 × 2880 screen, the
/// only one JXS files drive, with its layer tops at `tops`.
fn gkone_print(s: &PrintSettings, tops: [f32; 3]) -> (Slice, Machine) {
    let m = Machine::from_profile(catalog::find("uniformation-gkone").unwrap());
    let (mut slice, images) = sample_slice();
    let (w, h) = (m.res_x as usize, m.res_y as usize);
    let small = slice.width as usize;
    let mut below = 0.0;
    for ((layer, img), top) in slice.layers.iter_mut().zip(&images).zip(tops) {
        let mut big = vec![0u8; w * h];
        for (y, row) in img.chunks_exact(small).enumerate() {
            big[(1000 + y) * w + 2000..][..small].copy_from_slice(row);
        }
        layer.rle = crate::ctb::tests::pw0(&big);
        layer.z_top_mm = top;
        layer.thickness_mm = top - below;
        below = top;
    }
    (slice.width, slice.height) = (m.res_x, m.res_y);
    slice.apply_moves(s);
    slice.apply_exposures(s);
    (slice, m)
}

#[test]
fn jxs_reads_back_with_its_moves_and_waits() {
    for two_stage in [false, true] {
        let mut s = settings(two_stage);
        s.rest_after_lift_s = 0.5;
        let (slice, m) = gkone_print(&s, [0.05, 0.10, 0.15]);
        let bytes = crate::jxs::encode_jxs(&slice, m, &s, "job").unwrap();
        let read = open_bytes(&bytes, "jxs").unwrap_or_else(|e| panic!("{e:#}"));
        assert_eq!(read.format, PrintFormat::Jxs);
        assert_eq!(read.kind, "JXS");
        same_print(&read, &slice, &s);
        same_moves(&read.settings, &s);
        let r = &read.settings;
        assert!(close(r.light_off_s, s.light_off_s + s.rest_before_s));
        assert!(close(r.rest_after_lift_s, 0.5), "{}", r.rest_after_lift_s);
        assert!(!read.slice.heights_vary());
        assert_eq!(machine_for(&read).id, "uniformation-gkone");
    }
    // Layers of several heights come back with them, and their times.
    let s = settings(false);
    let (slice, m) = gkone_print(&s, [0.05, 0.07, 0.17]);
    assert!(slice.heights_vary());
    let bytes = crate::jxs::encode_jxs(&slice, m, &s, "job").unwrap();
    let read = open_bytes(&bytes, "jxs").unwrap();
    same_print(&read, &slice, &s);
    assert!(read.settings.variable_layers);
    for (got, want) in read.slice.layers.iter().zip(&slice.layers) {
        assert!(close(got.thickness_mm, want.thickness_mm));
    }
}

/// The sample print cut to the first `width` columns.
fn narrowed(slice: &Slice, width: u32) -> Slice {
    let mut out = slice.clone();
    out.width = width;
    for (i, layer) in out.layers.iter_mut().enumerate() {
        let img: Vec<u8> = pixels(slice, i)
            .chunks(slice.width as usize)
            .flat_map(|row| row[..width as usize].to_vec())
            .collect();
        let mut runs = Runs::new(img.len());
        runs.push_image(&img);
        let px = runs.finish();
        layer.rle = px.rle;
        layer.nonzero = px.nonzero;
        layer.coverage = px.coverage;
    }
    out
}

#[test]
fn cws_reads_back_in_every_flavor() {
    use crate::cws::{Flavor, encode_cws};
    for (flavor, name, kind) in [
        (Flavor::NovaMaker, "CWS", "NovaMaker CWS"),
        (Flavor::NovaMakerRgb, "RGB", "NovaMaker CWS (RGB)"),
        (Flavor::CreationWorkshop, "XML", "Creation Workshop CWS"),
    ] {
        for two in [false, true] {
            let mut s = settings(two);
            s.rest_after_lift_s = 0.5;
            let (mut slice, _) = slice_for(&s);
            let mut m = machine_like(name);
            if flavor == Flavor::NovaMakerRgb {
                // Three pixels to each picture pixel.
                slice = narrowed(&slice, 63);
                m.res_x = 63;
            }
            let bytes = encode_cws(&slice, m, &s, flavor).unwrap();
            let read = open_bytes(&bytes, "cws").unwrap_or_else(|e| panic!("{kind}: {e:#}"));
            assert_eq!(read.format, PrintFormat::Cws);
            assert_eq!(read.kind, kind);
            same_print(&read, &slice, &s);
            same_moves(&read.settings, &s);
            assert!(close(read.settings.rest_after_lift_s, 0.5), "{kind}");
            assert!(close(read.settings.light_off_s, s.light_off_s), "{kind}");
            for (got, want) in read.slice.layers.iter().zip(&slice.layers) {
                assert!(close(got.motion.lift_mm, want.motion.lift_mm), "{kind}");
            }
            // The screen's size from its pixels per millimetre.
            assert!(
                close(read.size_mm[0], slice.width as f32 * m.pixel_mm()),
                "{kind}"
            );
            assert!(
                close(read.size_mm[1], slice.height as f32 * m.pixel_mm_y()),
                "{kind}"
            );
            // A printer made from the file writes the same flavor again.
            assert_eq!(Flavor::for_machine(machine_for(&read)), flavor, "{kind}");
            // Renamed to .zip it still opens as what it is.
            let again = open_bytes(&bytes, "zip").unwrap();
            assert_eq!(again.format, PrintFormat::Cws);
        }
    }
}

#[test]
fn phz_and_fdg_read_back() {
    use crate::phz::{Kind, encode};
    for (kind, name, format) in [
        (Kind::Phz, "PHZ", PrintFormat::Phz),
        (Kind::Fdg, "FDG", PrintFormat::Fdg),
    ] {
        let s = settings(false);
        let (slice, _) = slice_for(&s);
        let m = machine_like(name);
        let bytes = encode(&slice, m, &s, kind).unwrap();
        let read = open_bytes(&bytes, kind.extension()).unwrap();
        assert_eq!(read.format, format);
        assert_eq!(read.printer, m.name);
        assert_eq!(read.size_mm, [m.size_x, m.size_y, m.size_z]);
        same_print(&read, &slice, &s);
        // One retract speed serves bottom and normal layers alike.
        let mut want = s.one_stage();
        want.bottom_retract_speed = want.retract_speed;
        want.bottom_approach_speed = want.retract_speed;
        same_moves(&read.settings, &want);
        assert!(close(read.settings.light_off_s, s.light_off_s));
        assert_eq!(machine_for(&read).default_format(), format);
        // Chitubox scrambles the layers when the header has a key.
        let mut scrambled = bytes.clone();
        let (key_at, table_at) = if kind == Kind::Phz {
            (88, 36)
        } else {
            (92, 52)
        };
        scrambled[key_at..key_at + 4].copy_from_slice(&0x5EED_1234u32.to_le_bytes());
        let table = u32::from_le_bytes(bytes[table_at..table_at + 4].try_into().unwrap()) as usize;
        for i in 0..slice.layers.len() {
            let rec = table + i * 36;
            let at = u32::from_le_bytes(bytes[rec + 12..rec + 16].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(bytes[rec + 16..rec + 20].try_into().unwrap()) as usize;
            crate::ctb::xor_layer(0x5EED_1234, i as u32, &mut scrambled[at..at + len]);
        }
        same_print(
            &open_bytes(&scrambled, kind.extension()).unwrap(),
            &slice,
            &s,
        );
    }
}

#[test]
fn every_longer_file_reads_back() {
    let s = settings(false);
    let (slice, _) = slice_for(&s);
    let m = machine_like("LGS");
    // The file keeps the lift speed for the way down too.
    let mut want = s.one_stage();
    want.retract_speed = want.lift_speed;
    want.bottom_retract_speed = want.bottom_lift_speed;
    for (ext, kind) in [
        ("lgs", "LGS"),
        ("lgs30", "LGS30"),
        ("lgs120", "LGS120"),
        ("lgs4k", "LGS4K"),
    ] {
        let bytes = crate::lgs::encode_lgs(&slice, m, &s, ext).unwrap();
        let read = open_bytes(&bytes, ext).unwrap_or_else(|e| panic!(".{ext}: {e:#}"));
        assert_eq!(read.format, PrintFormat::Lgs);
        assert_eq!(read.kind, kind);
        same_print(&read, &slice, &s);
        same_moves(&read.settings, &want);
        assert!(close(read.settings.light_off_s, s.light_off_s));
        assert!(close(read.size_mm[0], slice.width as f32 * m.pixel_mm()));
        // A printer made from the file saves the same kind again.
        let again = machine_for(&read);
        assert_eq!(again.format_extension(PrintFormat::Lgs), ext);
    }
}

#[test]
fn nanodlp_plates_read_back() {
    let mut s = settings(false);
    s.rest_after_lift_s = 0.5;
    s.transition_layers = 1;
    let (slice, _) = slice_for(&s);
    // Three pixels to each picture pixel.
    let slice = narrowed(&slice, 63);
    let mut m = machine_like("NANODLP");
    m.res_x = 63;
    let bytes = crate::nanodlp::encode_nanodlp(&slice, m, &s, "plate").unwrap();
    let read = open_bytes(&bytes, "nanodlp").unwrap();
    assert_eq!(read.format, PrintFormat::NanoDlp);
    assert_eq!(read.printer, m.name);
    same_print(&read, &slice, &s);
    let r = &read.settings;
    assert_eq!(r.transition_layers, 1);
    assert!(close(r.lift_mm, s.lift_mm) && close(r.bottom_lift_mm, s.bottom_lift_mm));
    assert!(close(r.rest_after_lift_s, 0.5));
    assert!(close(r.light_off_s, s.light_off_s));
    assert!(close(read.size_mm[0], 63.0 * m.pixel_mm()));
    assert_eq!(machine_for(&read).default_format(), PrintFormat::NanoDlp);
}

#[test]
fn osf_reads_back() {
    let mut s = settings(false);
    s.rest_after_lift_s = 0.5;
    s.anti_alias = 4;
    let (slice, _) = slice_for(&s);
    let m = machine_like("OSF");
    let bytes = crate::osf::encode_osf(&slice, m, &s).unwrap();
    let read = open_bytes(&bytes, "osf").unwrap();
    assert_eq!(read.format, PrintFormat::Osf);
    assert_eq!(read.kind, "OSF v4");
    same_print(&read, &slice, &s);
    same_moves(&read.settings, &s.one_stage());
    assert!(close(read.settings.rest_after_lift_s, 0.5));
    assert!(close(read.settings.light_off_s, s.light_off_s));
    assert!(read.settings.anti_alias > 1);
    let pixel = m.pixel_mm().max(m.pixel_mm_y());
    assert!((read.size_mm[0] - 64.0 * pixel).abs() < 0.01);
    assert_eq!(machine_for(&read).default_format(), PrintFormat::Osf);
    // Without its suffix the bytes are not taken for one.
    assert!(open_bytes(&bytes, "ctb").is_err());
}

#[test]
fn anet_files_read_back() {
    let mut s = settings(false);
    // Whole seconds and millimetres, one lift speed for every layer.
    s.exposure_s = 3.0;
    s.lift_mm = 6.0;
    s.lift_speed = 2.0;
    let (slice, _) = slice_for(&s);
    let want = printed(&slice);
    for (ext, name) in [("n4", "Anet N4"), ("n7", "Anet N7")] {
        let mut m = machine_like(&ext.to_ascii_uppercase());
        m.pixel_um_y = m.pixel_um;
        let bytes = crate::anet::encode_anet(&slice, m, &s, "Benchy").unwrap();
        let read = open_bytes(&bytes, ext).unwrap_or_else(|e| panic!(".{ext}: {e:#}"));
        assert_eq!(read.format, PrintFormat::Anet);
        assert_eq!(read.printer, name);
        assert_eq!(read.version, 3);
        same_print(&read, &want, &s);
        let trip = read.settings.layer_move(1);
        assert!(close(trip.lift_mm, 6.0) && close(trip.lift_speed, 2.0));
        assert!(close(read.size_mm[0], 64.0 * m.pixel_mm()));
        let picture = &read.slice.thumbnail;
        assert_eq!((picture.width, picture.height), (260, 140));
        assert_eq!(machine_for(&read).format_extension(PrintFormat::Anet), ext);
    }
}

#[test]
fn zcodex_reads_back_with_its_moves() {
    for two in [false, true] {
        let s = settings(two);
        let (slice, _) = slice_for(&s);
        let m = machine_like("ZCODEX");
        let bytes = crate::zcodex::encode_zcodex(&slice, m, &s).unwrap();
        let read = open_bytes(&bytes, "zcodex").unwrap();
        assert_eq!(read.format, PrintFormat::Zcodex);
        assert_eq!(read.printer, "Zortrax Inkspire");
        same_print(&read, &slice, &s);
        same_moves(&read.settings, &s);
        assert!(close(read.settings.light_off_s, s.light_off_s));
        for (got, want) in read.slice.layers.iter().zip(&slice.layers) {
            assert!(close(got.motion.lift_mm, want.motion.lift_mm));
        }
        assert_eq!(machine_for(&read).default_format(), PrintFormat::Zcodex);
    }
}

#[test]
fn zcode_reads_back_through_its_signed_script() {
    for two in [false, true] {
        let mut s = settings(two);
        s.rest_after_lift_s = 0.5;
        let (slice, _) = slice_for(&s);
        let m = machine_like("ZCODE");
        let bytes = crate::zcode::encode_zcode(&slice, m, &s, "job").unwrap();
        let read = open_bytes(&bytes, "zcode").unwrap();
        assert_eq!(read.format, PrintFormat::Zcode);
        same_print(&read, &slice, &s);
        same_moves(&read.settings, &s);
        assert!(close(read.settings.rest_after_lift_s, 0.5));
        assert!(close(read.settings.light_off_s, s.light_off_s));
        assert!(close(read.size_mm[0], 64.0 * m.pixel_um / 1000.0));
        assert_eq!(machine_for(&read).default_format(), PrintFormat::Zcode);
    }
}

/// The print as a file without gray keeps it: a pixel prints from half lit.
fn printed(slice: &Slice) -> Slice {
    let mut want = slice.clone();
    for (i, layer) in want.layers.iter_mut().enumerate() {
        let img: Vec<u8> = pixels(slice, i)
            .iter()
            .map(|&g| if g >= 128 { 255 } else { 0 })
            .collect();
        let mut runs = Runs::new(img.len());
        runs.push_image(&img);
        let px = runs.finish();
        layer.rle = px.rle;
        layer.nonzero = px.nonzero;
        layer.coverage = px.coverage;
    }
    want
}

#[test]
fn qdt_reads_back_its_mirrored_runs() {
    let s = settings(false);
    let (mut slice, _) = slice_for(&s);
    // A fourth layer, so two of them are stored mirrored.
    let mut extra = slice.layers[1].clone();
    extra.index = 3;
    extra.z_top_mm = 0.2;
    slice.layers.push(extra);
    let want = printed(&slice);
    let bytes = crate::qdt::encode_qdt(&slice, &s).unwrap();
    let read = open_bytes(&bytes, "qdt").unwrap();
    assert_eq!(read.format, PrintFormat::Qdt);
    assert_eq!(read.printer, "Emake3D Galaxy 1");
    assert!(close(read.settings.layer_mm, 0.05));
    assert_eq!(read.slice.layers.len(), 4);
    for (i, (got, want_layer)) in read.slice.layers.iter().zip(&want.layers).enumerate() {
        assert_eq!(pixels(&read.slice, i), pixels(&want, i), "layer {i}");
        assert!(close(got.z_top_mm, want_layer.z_top_mm));
    }
    assert!(read.slice.warnings.is_empty(), "{:?}", read.slice.warnings);
}

#[test]
fn svgx_outlines_fill_back_into_pixels() {
    let s = settings(false);
    let (slice, _) = slice_for(&s);
    let want = printed(&slice);
    let m = machine_like("SVGX");
    let bytes = crate::svgx::encode_svgx(&slice, m, &s).unwrap();
    let read = open_bytes(&bytes, "svgx").unwrap();
    assert_eq!(read.format, PrintFormat::Svgx);
    assert_eq!(read.printer, m.name);
    same_print(&read, &want, &s);
    assert!(close(read.size_mm[0], 64.0 * m.pixel_mm()));
    assert!(close(read.size_mm[1], 40.0 * m.pixel_mm_y()));
    let picture = &read.slice.thumbnail;
    assert_eq!((picture.width, picture.height), (200, 240));
    assert_eq!(machine_for(&read).default_format(), PrintFormat::Svgx);
    assert!(read.slice.warnings.is_empty(), "{:?}", read.slice.warnings);
}

#[test]
fn drawn_pixels_are_saved_with_the_file() {
    use crate::layer_edit::{Brush, Mark, draw};
    let s = settings(false);
    let (slice, _) = slice_for(&s);
    let m = machine_like("GOO");
    let bytes = crate::goo::encode_goo(&slice, m, &s).unwrap();
    let mut read = open_bytes(&bytes, "goo").unwrap();
    let machine = machine_for(&read);
    let before = read.slice.cured_ml;
    // A dark band through the middle rows of the top two layers, which
    // stays in the middle however the printer turns its layers.
    let brush = Brush {
        size: 1,
        square: true,
        aspect: 1.0,
        gray: 0,
    };
    let band = Mark::Box([0, 15], [63, 24]);
    let edit = draw(&mut read.slice, machine, 1..=2, brush, &[band])
        .unwrap()
        .expect("pixels changed");
    assert_eq!(edit.drawn, vec![1, 2]);
    assert!(edit.lit < 0 && read.slice.cured_ml < before);
    for i in 1..=2 {
        let img = pixels(&read.slice, i);
        assert!(img[15 * 64..25 * 64].iter().all(|&p| p == 0), "layer {i}");
    }
    let again = crate::goo::encode_goo(&read.slice, machine, &s).unwrap();
    let back = open_bytes(&again, "goo").unwrap();
    for i in 0..read.slice.layers.len() {
        assert_eq!(pixels(&back.slice, i), pixels(&read.slice, i), "layer {i}");
    }
    assert_ne!(pixels(&back.slice, 1), pixels(&slice, 1));
    assert_eq!(pixels(&back.slice, 0), pixels(&slice, 0));
}

/// Every kind of file Amber writes, cut short or with bytes overwritten,
/// either opens or is refused: none of them crashes the reader.
#[test]
fn every_file_reads_back_with_light_power_and_a_first_layer_rest() {
    let mut s = settings(false);
    // Whole seconds, which every file keeps.
    s.exposure_s = 3.0;
    s.light_pwm_pct = 75;
    s.bottom_light_pwm_pct = 60;
    s.rest_before_s = 1.0;
    s.bottom_rest_before_s = 20.0;
    s.bottom_rest_height_mm = 0.0;
    let (slice, _) = slice_for(&s);
    // Some printers pack three pixels into one.
    let slice = narrowed(&slice, 63);
    let dir = std::env::temp_dir().join(format!("amber-light-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for format in PrintFormat::ALL {
        let profile = catalog::PRINTERS
            .iter()
            .find(|p| p.id != JUPITER && Machine::from_profile(p).reads_format(format))
            .unwrap_or_else(|| panic!("a printer that reads {format:?}"));
        let mut m = Machine::from_profile(profile);
        (m.res_x, m.res_y) = (slice.width, slice.height);
        let (slice, m) = if format == PrintFormat::Jxs {
            gkone_print(&s, [0.05, 0.10, 0.15])
        } else {
            (slice.clone(), m)
        };
        let ext = m.format_extension(format);
        let path = dir.join(format!("plate.{ext}"));
        crate::formats::write_print(&path, &slice, m, &s, format)
            .unwrap_or_else(|e| panic!(".{ext}: {e}"));
        let bytes = std::fs::read(&path).unwrap();
        let read = open_bytes(&bytes, ext).unwrap_or_else(|e| panic!(".{ext}: {e:#}"));
        // The new values sit where the readers expect nothing else. QDT
        // files keep only the pixels and heights.
        let bare = format == PrintFormat::Qdt;
        assert_eq!(read.slice.layers.len(), slice.layers.len(), ".{ext}");
        for (a, b) in read.slice.layers.iter().zip(&slice.layers) {
            assert!(close(a.z_top_mm, b.z_top_mm), ".{ext}: top {}", a.z_top_mm);
            assert!(
                bare || close(a.exposure_s, b.exposure_s),
                ".{ext}: exposure {} vs {}",
                a.exposure_s,
                b.exposure_s
            );
        }
        if !bare {
            assert_eq!(read.settings.bottom_layers, s.bottom_layers, ".{ext}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn damaged_files_are_refused_not_crashed_on() {
    let s = settings(false);
    let (slice, _) = slice_for(&s);
    // Some printers pack three pixels into one.
    let slice = narrowed(&slice, 63);
    let dir = std::env::temp_dir().join(format!("amber-damaged-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut crashed = Vec::new();
    // Reads get threads of their own. In a full test run the shared pool is
    // busy with other tests, and a read waiting its turn there for seconds
    // is not a slow read.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let mut cases: Vec<(PrintFormat, Machine, Slice)> = PrintFormat::ALL
        .iter()
        .map(|&format| {
            let profile = catalog::PRINTERS
                .iter()
                .find(|p| p.id != JUPITER && Machine::from_profile(p).reads_format(format))
                .unwrap_or_else(|| panic!("a printer that reads {format:?}"));
            (format, Machine::from_profile(profile), slice.clone())
        })
        .collect();
    let jupiter = Machine::from_profile(catalog::find(JUPITER).unwrap());
    cases.push((PrintFormat::Goo, jupiter, narrowed(&slice, 62)));
    for (format, mut m, slice) in cases {
        (m.res_x, m.res_y) = (slice.width, slice.height);
        // JXS files drive only the GKone's whole screen.
        let (slice, m) = if format == PrintFormat::Jxs {
            gkone_print(&s, [0.05, 0.10, 0.15])
        } else {
            (slice.clone(), m)
        };
        let ext = m.format_extension(format);
        let path = dir.join(format!("plate.{ext}"));
        crate::formats::write_print(&path, &slice, m, &s, format)
            .unwrap_or_else(|e| panic!(".{ext}: {e}"));
        let bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        let mut tries: Vec<(String, Vec<u8>)> = Vec::new();
        for cut in (0..n.min(512)).chain((512..n).step_by((n / 97).max(1))) {
            tries.push((format!("cut at {cut} of {n}"), bytes[..cut].to_vec()));
        }
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for k in 0..300 {
            let mut b = bytes.clone();
            let mut at = Vec::new();
            for _ in 0..=k % 4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                // Headers sit near the start: aim half the changes there.
                let span = if seed & 1 == 0 { n.min(256) } else { n };
                let i = (seed >> 8) as usize % span;
                if k % 3 == 0 && i + 4 <= n {
                    // A count or an offset gone wild.
                    let wild =
                        [u32::MAX, 1 << 31, i32::MAX as u32, 1 << 24][(seed >> 20) as usize % 4];
                    b[i..i + 4].copy_from_slice(&wild.to_le_bytes());
                } else {
                    b[i] = (seed >> 40) as u8;
                }
                at.push(i);
            }
            tries.push((format!("bytes {at:?} changed"), b));
        }
        for (what, data) in &tries {
            let started = std::time::Instant::now();
            let crash = pool.install(|| {
                std::panic::catch_unwind(|| {
                    let _ = open_bytes(data, ext);
                })
            });
            if crash.is_err() {
                crashed.push(format!(".{ext}: {what}"));
            }
            // Each takes well under a second on its own; the limit is for a
            // reader that loops or allocates without end.
            assert!(
                started.elapsed().as_secs() < 10,
                ".{ext}: {what} took {:?}",
                started.elapsed()
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        crashed.is_empty(),
        "{} crashes: {crashed:#?}",
        crashed.len()
    );
}
