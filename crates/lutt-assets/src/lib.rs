//! Embedded cozy LUTT-palette RGBA PNG glyph packs, glowing interactive hardware layout diagrams,
//! normalized hotspot tables, and runtime 4-key movement cluster & single-keycap PNG compositors.
//!
//! Zero external runtime dependencies and zero build-time code generation: every static PNG is
//! pre-baked under `crates/lutt-assets/assets/` and embedded via `include_bytes!`.

mod diagram_hotspots;
mod diagrams;
mod glyphs;
mod inflate;
mod palette;
mod png_codec;
mod raster;
mod vector_font;

/// Asset pack schema version.
pub const ASSET_PACK_VERSION: u32 = 1;

pub use diagrams::{
    diagram, glow_mask_png, menu_night_sky_bg_png, DiagramAsset, DiagramPlatform, HotspotSpec,
};
pub use glyphs::{all_glyphs, glyph_png, GlyphAsset, GlyphPack};
pub use palette::{
    ActionCategory, COLOR_CONFLICT_CORAL, COLOR_LISTEN_AMBER, COLOR_SUCCESS_MINT,
};
pub use png_codec::decode_png_rgba;
pub use raster::{compose_movement_cluster_png, compose_single_keycap_png};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn palette_colors_and_labels_match_contract() {
        assert_eq!(ActionCategory::Movement.rgba_hex(), 0x6EC6_FFFF);
        assert_eq!(ActionCategory::Decorating.rgba_hex(), 0xFFD1_66FF);
        assert_eq!(ActionCategory::CameraView.rgba_hex(), 0x7CE8_B5FF);
        assert_eq!(ActionCategory::WorldTools.rgba_hex(), 0xFF8C_7AFF);
        assert_eq!(ActionCategory::MenusUi.rgba_hex(), 0xC9A7_FFFF);

        for cat in [
            ActionCategory::Movement,
            ActionCategory::Decorating,
            ActionCategory::CameraView,
            ActionCategory::WorldTools,
            ActionCategory::MenusUi,
        ] {
            let lin = cat.linear_rgba();
            assert!((lin[3] - 1.0).abs() < 1e-6);
            assert!(lin.iter().all(|&v| (0.0..=1.0).contains(&v)));
            assert!(!cat.label().is_empty());
        }
        for c in [COLOR_LISTEN_AMBER, COLOR_SUCCESS_MINT, COLOR_CONFLICT_CORAL] {
            assert!((c[3] - 1.0).abs() < 1e-6);
            assert!(c.iter().all(|&v| (0.0..=1.0).contains(&v)));
        }
    }

    #[test]
    fn all_embedded_diagrams_decode_and_hotspots_are_valid() {
        for platform in [
            DiagramPlatform::KbmAnsi,
            DiagramPlatform::XboxSeries,
            DiagramPlatform::Ps5DualSense,
            DiagramPlatform::SwitchPro,
        ] {
            let asset = diagram(platform);
            assert_eq!(asset.platform, platform);
            let (exp_w, exp_h) = if platform == DiagramPlatform::KbmAnsi {
                (2560u32, 1280u32)
            } else {
                (2048u32, 1024u32)
            };
            assert_eq!((asset.width, asset.height), (exp_w, exp_h));

            let (w, h, rgba) = decode_png_rgba(asset.png_bytes).expect("diagram PNG must decode");
            assert_eq!((w, h), (exp_w, exp_h));
            assert_eq!(rgba.len(), (exp_w as usize) * (exp_h as usize) * 4);
            // Must contain both opaque silhouette pixels and transparent outer pixels,
            // AND outer 12px frame must be 100% alpha-transparent (zero rectangular box seam / TA_Wrap bleed).
            assert!(rgba.chunks_exact(4).any(|p| p[3] == 255));
            assert!(rgba.chunks_exact(4).any(|p| p[3] == 0));
            let wu = w as usize;
            let hu = h as usize;
            for y in 0..hu {
                for x in 0..wu {
                    if x < 12 || x >= wu - 12 || y < 12 || y >= hu - 12 {
                        let a = rgba[(y * wu + x) * 4 + 3];
                        assert_eq!(
                            a, 0,
                            "non-transparent border pixel ({x},{y}) alpha={a} in {:?}",
                            platform
                        );
                    }
                }
            }

            let expected_count = if platform == DiagramPlatform::KbmAnsi { 104 } else { 16 };
            assert_eq!(
                asset.hotspots.len(),
                expected_count,
                "unexpected hotspot count in {:?}",
                platform
            );
            if platform == DiagramPlatform::KbmAnsi {
                for np_key in [
                    "NumLock", "Divide", "Multiply", "Subtract", "Add", "Decimal",
                    "NumPadZero", "NumPadOne", "NumPadTwo", "NumPadThree", "NumPadFour",
                    "NumPadFive", "NumPadSix", "NumPadSeven", "NumPadEight", "NumPadNine",
                ] {
                    assert!(
                        asset.hotspots.iter().any(|h| h.ue_key == np_key),
                        "missing Numpad hotspot {np_key} in KbmAnsi"
                    );
                }
            }

            let mut seen_keys = HashSet::new();
            for (i, hs) in asset.hotspots.iter().enumerate() {
                assert!(!hs.ue_key.is_empty());
                assert!(!hs.display_label.is_empty());
                assert!(seen_keys.insert(hs.ue_key), "duplicate hotspot key {} in {:?}", hs.ue_key, platform);
                assert!(hs.x_norm >= 0.0 && hs.y_norm >= 0.0);
                assert!(hs.w_norm > 0.0 && hs.h_norm > 0.0);
                assert!(hs.x_norm + hs.w_norm <= 1.000_001);
                assert!(hs.y_norm + hs.h_norm <= 1.000_001);
                // Verify zero AABB overlap with every subsequent hotspot
                for other in &asset.hotspots[i + 1..] {
                    let sep_x = hs.x_norm + hs.w_norm <= other.x_norm + 1e-5
                        || other.x_norm + other.w_norm <= hs.x_norm + 1e-5;
                    let sep_y = hs.y_norm + hs.h_norm <= other.y_norm + 1e-5
                        || other.y_norm + other.h_norm <= hs.y_norm + 1e-5;
                    assert!(
                        sep_x || sep_y,
                        "overlapping hotspots in {:?}: {} and {}",
                        platform,
                        hs.ue_key,
                        other.ue_key
                    );
                }
                // Verify JSON table mirrors every hotspot key
                let needle = format!("\"ue_key\":\"{}\"", hs.ue_key);
                assert!(asset.hotspots_json.contains(&needle), "missing {} in JSON", hs.ue_key);
            }
            assert!(asset.hotspots_json.trim_start().starts_with('['));
            assert!(asset.hotspots_json.trim_end().ends_with(']'));
        }
    }

    #[test]
    fn menu_night_sky_backdrop_decodes_with_aa_rounded_corners() {
        let (w, h, rgba) =
            decode_png_rgba(menu_night_sky_bg_png()).expect("menu_night_sky_bg PNG must decode");
        assert_eq!((w, h), (3840, 2160));
        assert_eq!(rgba.len(), 3840 * 2160 * 4);
        // >=2px alpha=0 perimeter prevents TA_Wrap bilinear edge bleed at fractional DPI
        let (wu, hu) = (w as usize, h as usize);
        for y in 0..hu {
            for x in 0..wu {
                if x < 2 || x >= wu - 2 || y < 2 || y >= hu - 2 {
                    let a = rgba[(y * wu + x) * 4 + 3];
                    assert_eq!(a, 0, "backdrop border pixel ({x},{y}) must be transparent, got a={a}");
                }
            }
        }
        // Outer rounded corners (58px radius) transparent; center sky opaque dark winter night indigo
        assert_eq!(rgba[(10 * wu + 10) * 4 + 3], 0, "top-left rounded corner must be transparent");
        assert_eq!(rgba[(10 * wu + (wu - 11)) * 4 + 3], 0, "top-right rounded corner must be transparent");
        assert_eq!(rgba[((hu - 11) * wu + 10) * 4 + 3], 0, "bottom-left rounded corner must be transparent");
        assert_eq!(rgba[((hu - 11) * wu + (wu - 11)) * 4 + 3], 0, "bottom-right rounded corner must be transparent");
        let center = (1080 * wu + 1920) * 4;
        assert_eq!(rgba[center + 3], 255, "center sky must be opaque");
        assert!(rgba[center] < 45 && rgba[center + 1] < 55 && rgba[center + 2] < 75);
    }

    #[test]
    fn glow_masks_decode_with_white_rgb_and_smooth_falloff() {
        for is_round in [true, false] {
            let png = glow_mask_png(is_round);
            let (w, h, rgba) = decode_png_rgba(png).expect("glow mask PNG must decode");
            assert_eq!((w, h), (256, 256));
            assert_eq!(rgba.len(), 256 * 256 * 4);
            // Center pixel must be bright white opaque core; corner must be transparent
            let center = ((128 * 256) + 128) * 4;
            assert_eq!(&rgba[center..center + 4], &[255, 255, 255, 255]);
            assert_eq!(rgba[3], 0);
            assert!(rgba.chunks_exact(4).all(|p| p[0] == 255 && p[1] == 255 && p[2] == 255));
        }
    }

    #[test]
    fn all_embedded_glyph_packs_decode_and_cover_required_keys() {
        for pack in [
            GlyphPack::XboxMissing,
            GlyphPack::PlayStation,
            GlyphPack::Nintendo,
            GlyphPack::KeyboardMissing,
        ] {
            let glyphs = all_glyphs(pack);
            assert!(!glyphs.is_empty());
            let mut keys = HashSet::new();
            for g in glyphs {
                assert_eq!(g.pack, pack);
                assert_eq!((g.width, g.height), (256, 256));
                assert!(keys.insert(g.ue_key), "duplicate glyph {} in {:?}", g.ue_key, pack);
                let (w, h, rgba) = decode_png_rgba(g.png_bytes).expect("glyph PNG must decode");
                assert_eq!((w, h), (256, 256));
                assert_eq!(rgba.len(), 256 * 256 * 4);
                assert!(rgba.chunks_exact(4).any(|p| p[3] == 255));
                assert!(rgba.chunks_exact(4).any(|p| p[3] == 0));
                for y in 0..256usize {
                    for x in 0..256usize {
                        if x < 12 || x >= 244 || y < 12 || y >= 244 {
                            assert_eq!(
                                rgba[(y * 256 + x) * 4 + 3],
                                0,
                                "glyph {} in {:?} has non-transparent border ({x},{y})",
                                g.ue_key,
                                pack
                            );
                        }
                    }
                }
                assert_eq!(glyph_png(pack, g.ue_key), Some(g.png_bytes));
            }
        }

        // Spot-check critical required keys + alias fallbacks
        assert!(glyph_png(GlyphPack::XboxMissing, "Gamepad_Special_Right").is_some());
        assert!(glyph_png(GlyphPack::XboxMissing, "Gamepad_LeftTriggerAxis").is_some());
        assert!(glyph_png(GlyphPack::XboxMissing, "Gamepad_RightTriggerAxis").is_some());
        for pack in [GlyphPack::PlayStation, GlyphPack::Nintendo] {
            for k in [
                "Gamepad_FaceButton_Bottom",
                "Gamepad_FaceButton_Right",
                "Gamepad_FaceButton_Left",
                "Gamepad_FaceButton_Top",
                "Gamepad_LeftShoulder",
                "Gamepad_RightShoulder",
                "Gamepad_LeftTrigger",
                "Gamepad_RightTrigger",
                "Gamepad_LeftTriggerAxis",
                "Gamepad_RightTriggerAxis",
                "Gamepad_Special_Left",
                "Gamepad_Special_Right",
                "Gamepad_LeftThumbstick",
                "Gamepad_RightThumbstick",
                "Gamepad_DPad_Up",
            ] {
                assert!(glyph_png(pack, k).is_some(), "missing {k} in {pack:?}");
            }
        }
        for k in [
            "One", "Nine", "1", "Escape", "Tilde", "F1", "F12", "CapsLock",
            "Insert", "Home", "End", "PageUp", "PageDown", "Delete", "BackSpace",
            "ThumbMouseButton", "ThumbMouseButton2", "MouseScrollUp", "MouseScrollDown",
            "NumPadZero", "NumPad9", "Up", "Down", "Left", "Right", "Hyphen", "Minus",
        ] {
            assert!(glyph_png(GlyphPack::KeyboardMissing, k).is_some(), "missing KB {k}");
        }
        assert!(glyph_png(GlyphPack::XboxMissing, "NoSuchKey").is_none());
    }

    #[test]
    fn runtime_compositors_produce_distinct_valid_pngs() {
        let wasd = compose_movement_cluster_png("W", "A", "S", "D");
        let esdf = compose_movement_cluster_png("E", "S", "D", "F");
        let arrows = compose_movement_cluster_png("Up", "Left", "Down", "Right");
        let (w1, h1, p1) = decode_png_rgba(&wasd).expect("WASD cluster must decode");
        let (w2, h2, p2) = decode_png_rgba(&esdf).expect("ESDF cluster must decode");
        let (w3, h3, p3) = decode_png_rgba(&arrows).expect("Arrow cluster must decode");
        assert_eq!((w1, h1), (512, 512));
        assert_eq!((w2, h2), (512, 512));
        assert_eq!((w3, h3), (512, 512));
        assert_ne!(p1, p2, "ESDF cluster must differ visually from WASD");
        assert_ne!(p1, p3, "Arrow cluster must differ visually from WASD");

        let cap_q = compose_single_keycap_png("Q");
        let cap_f12 = compose_single_keycap_png("F12");
        let (cw, ch, cq) = decode_png_rgba(&cap_q).expect("single keycap Q must decode");
        let (cw2, ch2, cf) = decode_png_rgba(&cap_f12).expect("single keycap F12 must decode");
        assert_eq!((cw, ch), (256, 256));
        assert_eq!((cw2, ch2), (256, 256));
        assert_ne!(cq, cf);
    }

    #[test]
    fn decode_png_rgba_rejects_corrupt_inputs() {
        assert!(decode_png_rgba(b"").is_err());
        assert!(decode_png_rgba(b"not a png").is_err());
        let mut bad = compose_single_keycap_png("X");
        let last = bad.len() - 1;
        bad[last] ^= 0xFF; // corrupt IEND CRC
        assert!(decode_png_rgba(&bad).is_err());
    }

    /// Build a tiny valid RFC 1950/1951 fixed-Huffman zlib bomb that expands to `256 KiB` of zeros
    /// from ~160 bytes of compressed input (1 literal 0x00 + repeated length=258 dist=1 copies).
    fn craft_fixed_huffman_zlib_bomb(num_258_copies: usize) -> Vec<u8> {
        let mut bit_buf: u64 = 0;
        let mut bit_cnt: u32 = 0;
        let mut body = Vec::new();
        let mut push_bits = |val: u32, n: u32| {
            bit_buf |= (val as u64) << bit_cnt;
            bit_cnt += n;
            while bit_cnt >= 8 {
                body.push((bit_buf & 0xFF) as u8);
                bit_buf >>= 8;
                bit_cnt -= 8;
            }
        };
        let rev = |v: u32, bits: u32| -> u32 {
            let mut r = 0u32;
            for i in 0..bits {
                if (v & (1 << i)) != 0 {
                    r |= 1 << (bits - 1 - i);
                }
            }
            r
        };
        // BFINAL=1, BTYPE=01 (fixed Huffman)
        push_bits(1, 1);
        push_bits(1, 2);
        // Literal 0x00 -> 8-bit fixed code 0x30 (MSB-first reversed on wire)
        push_bits(rev(0x30, 8), 8);
        // Symbol 285 (length 258, 0 extra bits) -> 8-bit fixed code 0xC5; distance 0 (dist=1) -> 5-bit 0
        for _ in 0..num_258_copies {
            push_bits(rev(0xC5, 8), 8);
            push_bits(0, 5);
        }
        // End-of-block symbol 256 -> 7-bit fixed code 0x00
        push_bits(0, 7);
        if bit_cnt > 0 {
            body.push((bit_buf & 0xFF) as u8);
        }

        let total_len = 1 + num_258_copies * 258;
        let adler = inflate::adler32(&vec![0u8; total_len]);
        let mut out = Vec::with_capacity(2 + body.len() + 4);
        out.extend_from_slice(&[0x78, 0x9C]); // standard zlib header
        out.extend_from_slice(&body);
        out.extend_from_slice(&adler.to_be_bytes());
        out
    }

    fn png_crc32(parts: &[&[u8]]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for part in parts {
            for &b in *part {
                crc ^= b as u32;
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
        }
        !crc
    }

    fn append_png_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(ctype);
        out.extend_from_slice(data);
        out.extend_from_slice(&png_crc32(&[ctype, data]).to_be_bytes());
    }

    #[test]
    fn t7_core_inflate_max_output_cap_rejects_zlib_bomb_and_fuzz_no_panic() {
        // 1024 * 258 + 1 = 264,193 bytes decompressed from ~1.7 KB input
        let bomb = craft_fixed_huffman_zlib_bomb(1024);
        assert!(bomb.len() < 4096);

        // Sanity: succeeds when limit >= exact decompressed size
        let ok = inflate::zlib_decompress(&bomb, 264_193).expect("exact cap must succeed");
        assert_eq!(ok.len(), 264_193);

        // Rejects immediately when max_output_bytes is smaller than the decompressed size
        let err = inflate::zlib_decompress(&bomb, 4096).expect_err("must reject inflate bomb");
        assert!(err.contains("exceeds max limit"), "unexpected err: {err}");

        // Stored-block cap enforcement
        let mut stored = vec![0x78, 0x01, 0x01, 0x10, 0x00, 0xEF, 0xFF];
        stored.extend_from_slice(&[0x42; 16]);
        stored.extend_from_slice(&inflate::adler32(&[0x42; 16]).to_be_bytes());
        assert!(inflate::zlib_decompress(&stored, 16).is_ok());
        assert!(inflate::zlib_decompress(&stored, 15).is_err());

        // Wrap the 264 KB zlib bomb inside a valid 1x1 RGBA PNG (expected_raw == 5 bytes)
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1u32.to_be_bytes()); // width = 1
        ihdr.extend_from_slice(&1u32.to_be_bytes()); // height = 1
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);    // 8-bit RGBA
        append_png_chunk(&mut png, b"IHDR", &ihdr);
        append_png_chunk(&mut png, b"IDAT", &bomb);
        append_png_chunk(&mut png, b"IEND", &[]);
        let png_err = decode_png_rgba(&png).expect_err("1x1 PNG with 264KB IDAT bomb must fail");
        assert!(png_err.contains("exceeds max limit"), "unexpected png err: {png_err}");

        // 2,000-iteration fuzz of zlib_decompress (incl. malformed dynamic Huffman headers) -> 0 panics
        let mut seed: u64 = 0xD1B5_4A32_D192_ED03;
        for i in 0..2000usize {
            let len = 6 + ((i * 17) % 96);
            let mut raw = vec![0u8; len];
            raw[0] = 0x78;
            raw[1] = 0x9C;
            for b in &mut raw[2..] {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *b = (seed & 0xFF) as u8;
            }
            // Force dynamic block header on half the inputs to exercise Huffman::build/decode deeply
            if i % 2 == 0 {
                raw[2] = (raw[2] & !0x06) | 0x04;
            }
            let _ = inflate::zlib_decompress(&raw, 4096);
        }
    }
}
