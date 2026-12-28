//! Generate the 1024x1024 PNG master icon for macOS `.icns` packaging from
//! the shared pure-Rust origami honeycomb renderer.
//!
//! Run from the crate root with:
//! `cargo run --example generate-agent-hub-png`

#[allow(dead_code)]
#[path = "../src/desktop/icon_render.rs"]
mod icon_render;

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use icon_render::{IconState, rgba_for};

const SIZE: u32 = 1024;

fn main() -> Result<(), Box<dyn Error>> {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
    fs::create_dir_all(&assets)?;
    let destination = assets.join("agent-hub-1024.png");
    let rgba = rgba_for(IconState::Normal, SIZE);
    let png = encode_rgba_png(SIZE, SIZE, &rgba)?;
    fs::write(&destination, &png)?;
    println!(
        "Wrote {} ({} bytes; {}x{} RGBA PNG)",
        destination.display(),
        png.len(),
        SIZE,
        SIZE
    );
    Ok(())
}

fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let row_bytes = (width as usize) * 4;
    assert_eq!(rgba.len(), row_bytes * (height as usize));

    let mut raw = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for y in 0..height as usize {
        raw.push(0); // filter type 0 (None)
        let start = y * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&raw)?;
    let compressed = encoder.finish()?;

    let mut output = Vec::with_capacity(64 + compressed.len());
    output.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type RGBA
    ihdr[10] = 0; // compression method
    ihdr[11] = 0; // filter method
    ihdr[12] = 0; // interlace method
    write_chunk(&mut output, b"IHDR", &ihdr);
    write_chunk(&mut output, b"IDAT", &compressed);
    write_chunk(&mut output, b"IEND", &[]);
    Ok(output)
}

fn write_chunk(output: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(chunk_type);
    output.extend_from_slice(data);
    let mut crc = crc32(chunk_type, data);
    crc = !crc;
    output.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}
