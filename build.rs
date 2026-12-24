#[path = "src/icon.rs"]
mod icon;

use std::{env, fs, path::PathBuf, process::Command};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const SIZES: &[usize] = &[16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

// Win32 .res records with ordinal type/name, neutral language and DWORD alignment.
fn resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for word in [0xffff, kind, 0xffff, id] {
        out.extend(word.to_le_bytes());
    }
    out.extend([0; 16]);
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn icon_bitmap(size: usize) -> Vec<u8> {
    let pixels = icon::render(size);
    // BITMAPINFOHEADER. The height includes both the color bitmap and the AND mask.
    let mut dib = Vec::new();
    for field in [40, size as u32, 2 * size as u32] {
        dib.extend(field.to_le_bytes());
    }
    dib.extend(1u16.to_le_bytes());
    dib.extend(32u16.to_le_bytes());
    dib.resize(40, 0);
    for pixel in pixels.chunks_exact(size).rev().flatten() {
        dib.extend(pixel.to_le_bytes());
    }
    let stride = size.div_ceil(32) * 4;
    for row in pixels.chunks_exact(size).rev() {
        let start = dib.len();
        dib.resize(start + stride, 0);
        for (x, pixel) in row.iter().enumerate() {
            if pixel >> 24 == 0 {
                dib[start + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    dib
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let mut res = Vec::new();
    resource(&mut res, 0, 0, &[]); // Required null record.
    let mut group = vec![0, 0, 1, 0];
    group.extend((SIZES.len() as u16).to_le_bytes());
    for (index, &size) in SIZES.iter().enumerate() {
        let id = (index + 1) as u16;
        let bitmap = icon_bitmap(size);
        resource(&mut res, RT_ICON, id, &bitmap);
        // GRPICONDIRENTRY encodes 256 pixels as zero.
        group.extend([size as u8, size as u8, 0, 0]);
        group.extend(1u16.to_le_bytes());
        group.extend(32u16.to_le_bytes());
        group.extend((bitmap.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    resource(&mut res, RT_GROUP_ICON, 1, &group);
    let mut path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("frostwin.res");
    fs::write(&path, res).unwrap();
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        let obj = path.with_extension("o");
        let status = Command::new("windres")
            .args(["-J", "res", "-O", "coff"])
            .arg(&path)
            .arg(&obj)
            .status()
            .expect("GNU builds need windres to convert Windows resources");
        assert!(status.success());
        path = obj;
    }
    println!("cargo:rustc-link-arg={}", path.display());
}
