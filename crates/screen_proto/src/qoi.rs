//! Ultra-fast lossless QOI-style codec for small crisp RGB/BGRX dirty rects.
//!
//! Zero external dependencies, fixed 64-slot running pixel table, operates
//! directly on caller-provided slice buffers to avoid per-frame allocations.
//! Uses `BGRX` input (alpha ignored) matching PipeWire/DRM native byte order.

const OP_INDEX: u8 = 0x00; // 00xxxxxx
const OP_DIFF: u8 = 0x40;  // 01xxxxxx
const OP_LUMA: u8 = 0x80;  // 10xxxxxx
const OP_RUN: u8 = 0xC0;   // 11xxxxxx (0..61 => run 1..62)
const OP_RGB: u8 = 0xFE;   // 11111110 + r, g, b

#[inline]
fn color_hash(r: u8, g: u8, b: u8) -> usize {
    ((r as usize) * 3 + (g as usize) * 5 + (b as usize) * 7 + 255 * 11) & 63
}

/// Worst-case output size in bytes for `pixel_count` RGB pixels.
#[inline]
pub const fn max_encoded_len(pixel_count: usize) -> usize {
    pixel_count.saturating_mul(4).saturating_add(4)
}

/// Encode `w * h` pixels from `BGRX` (4 bytes/pixel, alpha ignored) into `out`.
///
/// Returns the number of bytes written to `out`, or `None` if `out` is too small
/// or `bgrx` does not contain at least `w * h * 4` bytes.
pub fn encode_bgrx(bgrx: &[u8], pixel_count: usize, out: &mut [u8]) -> Option<usize> {
    if bgrx.len() < pixel_count.checked_mul(4)? || out.len() < 4 {
        return None;
    }

    let mut table = [(0u8, 0u8, 0u8); 64];
    let mut prev = (0u8, 0u8, 0u8);
    let mut run: u8 = 0;
    let mut pos = 0usize;

    for i in 0..pixel_count {
        let base = i * 4;
        let b = bgrx[base];
        let g = bgrx[base + 1];
        let r = bgrx[base + 2];
        let cur = (r, g, b);

        if cur == prev {
            run += 1;
            if run == 62 || i + 1 == pixel_count {
                if pos >= out.len() {
                    return None;
                }
                out[pos] = OP_RUN | (run - 1);
                pos += 1;
                run = 0;
            }
            continue;
        }

        if run > 0 {
            if pos >= out.len() {
                return None;
            }
            out[pos] = OP_RUN | (run - 1);
            pos += 1;
            run = 0;
        }

        let idx = color_hash(r, g, b);
        if table[idx] == cur {
            if pos >= out.len() {
                return None;
            }
            out[pos] = OP_INDEX | (idx as u8);
            pos += 1;
        } else {
            table[idx] = cur;

            let dr = r.wrapping_sub(prev.0) as i8;
            let dg = g.wrapping_sub(prev.1) as i8;
            let db = b.wrapping_sub(prev.2) as i8;
            let dr_dg = dr.wrapping_sub(dg);
            let db_dg = db.wrapping_sub(dg);

            if (-2..=1).contains(&dr) && (-2..=1).contains(&dg) && (-2..=1).contains(&db) {
                if pos >= out.len() {
                    return None;
                }
                out[pos] = OP_DIFF
                    | (((dr + 2) as u8) << 4)
                    | (((dg + 2) as u8) << 2)
                    | ((db + 2) as u8);
                pos += 1;
            } else if (-32..=31).contains(&dg) && (-8..=7).contains(&dr_dg) && (-8..=7).contains(&db_dg) {
                if pos + 2 > out.len() {
                    return None;
                }
                out[pos] = OP_LUMA | ((dg + 32) as u8);
                out[pos + 1] = (((dr_dg + 8) as u8) << 4) | ((db_dg + 8) as u8);
                pos += 2;
            } else {
                if pos + 4 > out.len() {
                    return None;
                }
                out[pos] = OP_RGB;
                out[pos + 1] = r;
                out[pos + 2] = g;
                out[pos + 3] = b;
                pos += 4;
            }
        }

        prev = cur;
    }

    Some(pos)
}

/// Decode `pixel_count` RGB pixels into `out_bgrx` (sets alpha byte to `0xFF`).
pub fn decode_to_bgrx(data: &[u8], pixel_count: usize, out_bgrx: &mut [u8]) -> Option<usize> {
    if out_bgrx.len() < pixel_count.checked_mul(4)? {
        return None;
    }

    let mut table = [(0u8, 0u8, 0u8); 64];
    let mut prev = (0u8, 0u8, 0u8);
    let mut in_pos = 0usize;
    let mut run = 0usize;

    for i in 0..pixel_count {
        let cur = if run > 0 {
            run -= 1;
            prev
        } else {
            let b1 = *data.get(in_pos)?;
            in_pos += 1;
            if b1 == OP_RGB {
                let r = *data.get(in_pos)?;
                let g = *data.get(in_pos + 1)?;
                let b = *data.get(in_pos + 2)?;
                in_pos += 3;
                let px = (r, g, b);
                table[color_hash(r, g, b)] = px;
                px
            } else {
                match b1 & 0xC0 {
                    OP_INDEX => table[(b1 & 0x3F) as usize],
                    OP_DIFF => {
                        let dr = ((b1 >> 4) & 0x03) as i8 - 2;
                        let dg = ((b1 >> 2) & 0x03) as i8 - 2;
                        let db = (b1 & 0x03) as i8 - 2;
                        let px = (
                            prev.0.wrapping_add(dr as u8),
                            prev.1.wrapping_add(dg as u8),
                            prev.2.wrapping_add(db as u8),
                        );
                        table[color_hash(px.0, px.1, px.2)] = px;
                        px
                    }
                    OP_LUMA => {
                        let b2 = *data.get(in_pos)?;
                        in_pos += 1;
                        let dg = (b1 & 0x3F) as i8 - 32;
                        let dr_dg = ((b2 >> 4) & 0x0F) as i8 - 8;
                        let db_dg = (b2 & 0x0F) as i8 - 8;
                        let px = (
                            prev.0.wrapping_add((dg + dr_dg) as u8),
                            prev.1.wrapping_add(dg as u8),
                            prev.2.wrapping_add((dg + db_dg) as u8),
                        );
                        table[color_hash(px.0, px.1, px.2)] = px;
                        px
                    }
                    OP_RUN => {
                        run = (b1 & 0x3F) as usize;
                        prev
                    }
                    _ => return None,
                }
            }
        };

        prev = cur;
        let base = i * 4;
        out_bgrx[base] = cur.2;
        out_bgrx[base + 1] = cur.1;
        out_bgrx[base + 2] = cur.0;
        out_bgrx[base + 3] = 0xFF;
    }

    Some(in_pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_round_trip_flat_and_gradient() {
        let pixels = 64 * 16;
        let mut src = vec![0u8; pixels * 4];
        for i in 0..pixels {
            let (b, g, r) = if i < pixels / 2 {
                // Solid text background region -> hits OP_RUN heavily.
                (30, 30, 34)
            } else {
                // Varying pattern -> hits OP_DIFF, OP_LUMA, OP_INDEX, OP_RGB.
                (
                    ((i * 17) & 0xFF) as u8,
                    ((i * 5) & 0xFF) as u8,
                    ((i * 3) & 0xFF) as u8,
                )
            };
            src[i * 4] = b;
            src[i * 4 + 1] = g;
            src[i * 4 + 2] = r;
            src[i * 4 + 3] = 0xFF;
        }

        let mut encoded = vec![0u8; max_encoded_len(pixels)];
        let enc_len = encode_bgrx(&src, pixels, &mut encoded).unwrap();
        assert!(enc_len < src.len(), "expected compression: {enc_len} < {}", src.len());

        let mut decoded = vec![0u8; pixels * 4];
        let used = decode_to_bgrx(&encoded[..enc_len], pixels, &mut decoded).unwrap();
        assert_eq!(used, enc_len);
        assert_eq!(src, decoded);
    }

    #[test]
    fn handles_single_pixel() {
        let src = [0x11, 0x22, 0x33, 0xFF];
        let mut enc = [0u8; 8];
        let enc_len = encode_bgrx(&src, 1, &mut enc).unwrap();
        let mut dec = [0u8; 4];
        let used = decode_to_bgrx(&enc[..enc_len], 1, &mut dec).unwrap();
        assert_eq!(used, enc_len);
        assert_eq!(src, dec);
    }
}
