//! Generate the checked-in multi-resolution Windows icon from the same pure
//! Rust renderer used by the tray and window icons.
//!
//! Run from the crate root with:
//! `cargo run --example generate-agent-hub-ico`

#[allow(dead_code)]
#[path = "../src/desktop/icon_render.rs"]
mod icon_render;

use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

use icon_render::{IconState, rgba_for};

const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() -> Result<(), Box<dyn Error>> {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
    fs::create_dir_all(&assets)?;
    let destination = assets.join("agent-hub.ico");
    let icon = encode_ico();
    fs::write(&destination, &icon)?;
    println!(
        "Wrote {} ({} bytes; sizes: {})",
        destination.display(),
        icon.len(),
        SIZES
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

fn encode_ico() -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = SIZES
        .iter()
        .copied()
        .map(|size| {
            let rgba = rgba_for(IconState::Normal, size);
            (size, encode_32bit_dib(size, &rgba))
        })
        .collect();
    let directory_size = 6 + 16 * images.len();
    let mut output = Vec::with_capacity(
        directory_size + images.iter().map(|(_, image)| image.len()).sum::<usize>(),
    );
    push_u16(&mut output, 0);
    push_u16(&mut output, 1);
    push_u16(&mut output, images.len() as u16);
    let mut offset = directory_size;
    for (size, image) in &images {
        output.push(if *size == 256 { 0 } else { *size as u8 });
        output.push(if *size == 256 { 0 } else { *size as u8 });
        output.push(0);
        output.push(0);
        push_u16(&mut output, 1);
        push_u16(&mut output, 32);
        push_u32(&mut output, image.len() as u32);
        push_u32(&mut output, offset as u32);
        offset += image.len();
    }
    for (_, image) in images {
        output.extend_from_slice(&image);
    }
    output
}

/// A 32-bit BI_RGB icon DIB: BITMAPINFOHEADER, bottom-up BGRA pixels, then the
/// legacy AND mask. Keeping every size as a DIB avoids extra dependencies.
fn encode_32bit_dib(size: u32, rgba: &[u8]) -> Vec<u8> {
    let side = size as usize;
    let mask_stride = side.div_ceil(32) * 4;
    let mut output = Vec::with_capacity(40 + side * side * 4 + mask_stride * side);
    push_u32(&mut output, 40);
    push_i32(&mut output, side as i32);
    push_i32(&mut output, side as i32 * 2);
    push_u16(&mut output, 1);
    push_u16(&mut output, 32);
    push_u32(&mut output, 0); // BI_RGB
    push_u32(&mut output, (side * side * 4 + mask_stride * side) as u32);
    push_u32(&mut output, 0);
    push_u32(&mut output, 0);
    push_u32(&mut output, 0);
    push_u32(&mut output, 0);

    for y in (0..side).rev() {
        for x in 0..side {
            let index = (y * side + x) * 4;
            output.extend_from_slice(&[
                rgba[index + 2],
                rgba[index + 1],
                rgba[index],
                rgba[index + 3],
            ]);
        }
    }
    for y in (0..side).rev() {
        let mut row = vec![0u8; mask_stride];
        for x in 0..side {
            if rgba[(y * side + x) * 4 + 3] < 128 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        output.extend_from_slice(&row);
    }
    output
}

fn push_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn push_i32(output: &mut Vec<u8>, value: i32) {
    output.extend_from_slice(&value.to_le_bytes());
}
