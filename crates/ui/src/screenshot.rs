use std::fs;
use std::path::Path;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_ZLIB_BLOCK: usize = 65_535;
const ADLER_MOD: u32 = 65_521;

/// Borrowed RGB or RGBA pixel buffer for PNG encoding.
pub struct FrameImage<'a> {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Bytes per pixel (`3` for RGB, `4` for RGBA).
    pub channels: usize,
    /// Tightly packed row-major pixel data.
    pub pixels: &'a [u8],
}

/// Encodes `image` as an uncompressed PNG file at `path`.
pub fn write_png(path: &Path, image: &FrameImage<'_>) -> Result<(), String> {
    if image.width == 0 || image.height == 0 {
        return Err("image dimensions must be non-zero".to_owned());
    }
    let color_type = match image.channels {
        3 => 2u8,
        4 => 6u8,
        other => return Err(format!("unsupported channel count {other}")),
    };
    let expected = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(image.channels))
        .ok_or_else(|| "image size overflow".to_owned())?;
    if image.pixels.len() != expected {
        return Err(format!(
            "pixel buffer length {} != expected {expected}",
            image.pixels.len()
        ));
    }

    let mut out = Vec::with_capacity(expected + 1024);
    out.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&image.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&image.height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = color_type;
    push_chunk(&mut out, *b"IHDR", &ihdr)?;

    let row_bytes = (image.width as usize)
        .checked_mul(image.channels)
        .ok_or_else(|| "image row size overflow".to_owned())?;
    let mut raw = Vec::with_capacity((row_bytes + 1) * image.height as usize);
    for row in image.pixels.chunks_exact(row_bytes) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let compressed = zlib_store(&raw);
    push_chunk(&mut out, *b"IDAT", &compressed)?;
    push_chunk(&mut out, *b"IEND", &[])?;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
        }
    }
    fs::write(path, out).map_err(|e| format!("write png failed: {e}"))
}

fn push_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) -> Result<(), String> {
    let len = u32::try_from(data.len()).map_err(|_| "PNG chunk exceeds 4 GiB".to_owned())?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let checksum = crc32(&[&chunk_type, data]);
    out.extend_from_slice(&checksum.to_be_bytes());
    Ok(())
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % ADLER_MOD;
        s2 = (s2 + s1) % ADLER_MOD;
    }
    (s2 << 16) | s1
}

fn zlib_store(raw: &[u8]) -> Vec<u8> {
    let block_count = raw.len().div_ceil(MAX_ZLIB_BLOCK).max(1);
    let mut out = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0usize;
    while offset < raw.len() {
        let len = (raw.len() - offset).min(MAX_ZLIB_BLOCK);
        let is_final = u8::from(offset + len == raw.len());
        let len_u16 = u16::try_from(len).unwrap_or(u16::MAX);
        out.push(is_final);
        out.extend_from_slice(&len_u16.to_le_bytes());
        out.extend_from_slice(&(!len_u16).to_le_bytes());
        out.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn write_png_rejects_zero_dimensions() {
        let dir = std::env::temp_dir();
        let path = dir.join("retrovert_ui_zero_dim_test.png");
        let zero_w = FrameImage {
            width: 0,
            height: 2,
            channels: 4,
            pixels: &[],
        };
        assert!(write_png(&path, &zero_w).is_err());

        let zero_h = FrameImage {
            width: 2,
            height: 0,
            channels: 4,
            pixels: &[],
        };
        assert!(write_png(&path, &zero_h).is_err());
    }

    #[test]
    fn write_png_writes_valid_signature_and_multi_block_zlib() {
        let width = 200u32;
        let height = 100u32;
        let pixels = vec![0x7fu8; (width * height * 4) as usize];
        let path = std::env::temp_dir().join("retrovert_ui_multiblock_test.png");
        let img = FrameImage {
            width,
            height,
            channels: 4,
            pixels: &pixels,
        };
        write_png(&path, &img).unwrap();
        let bytes = fs::read(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(bytes.starts_with(&PNG_SIGNATURE));
        assert!(bytes.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]));
    }
}
