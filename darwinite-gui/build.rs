use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::imageops::FilterType;
use image::{ExtendedColorType, Rgba, RgbaImage};
use std::env;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let assets_dir = manifest_dir.join("..").join("assets");
    let _ = fs::create_dir_all(&assets_dir);

    let master = render_ferris_finder_icon(256);

    let out_png = out_dir.join("darwinite.png");
    master
        .save(&out_png)
        .expect("failed to save OUT_DIR/darwinite.png");
    let _ = master.save(assets_dir.join("darwinite.png"));

    let out_ico = out_dir.join("darwinite.ico");
    write_multi_res_ico(&master, &out_ico);
    let _ = fs::copy(&out_ico, assets_dir.join("darwinite.ico"));

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let rc_path = out_dir.join("darwinite.rc");
        let res_obj = out_dir.join("darwinite_res.o");
        fs::write(&rc_path, "1 ICON \"darwinite.ico\"\n").expect("failed to write darwinite.rc");

        let windres_status = Command::new("windres")
            .current_dir(&out_dir)
            .args(["darwinite.rc", "-O", "coff", "-o", "darwinite_res.o"])
            .status();

        match windres_status {
            Ok(s) if s.success() => {
                println!("cargo:rustc-link-arg-bin=darwinite-gui={}", res_obj.display());
            }
            _ => {
                let mut res = winres::WindowsResource::new();
                res.set_icon(&out_ico.to_string_lossy());
                if let Err(err) = res.compile() {
                    println!("cargo:warning=failed to embed darwinite.ico: {err}");
                }
            }
        }
    }
}

fn write_multi_res_ico(master: &RgbaImage, path: &PathBuf) {
    let sizes = [16u32, 32, 48, 64, 128, 256];
    let mut frames = Vec::with_capacity(sizes.len());

    for &sz in &sizes {
        let resized = if sz == master.width() {
            master.clone()
        } else {
            image::imageops::resize(master, sz, sz, FilterType::Lanczos3)
        };
        let frame = IcoFrame::as_png(resized.as_raw(), sz, sz, ExtendedColorType::Rgba8)
            .expect("failed to encode ICO frame");
        frames.push(frame);
    }

    let file = File::create(path).expect("failed to create darwinite.ico");
    let writer = BufWriter::new(file);
    let encoder = IcoEncoder::new(writer);
    encoder
        .encode_images(&frames)
        .expect("failed to encode multi-resolution ICO");
}

fn render_ferris_finder_icon(size: u32) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let center = (size as f32 - 1.0) * 0.5;
    let half_box = size as f32 * 0.465;
    let corner_r = 56.0_f32 * (size as f32 / 256.0);

    let bg_top = [18.0_f32, 25.0, 44.0]; // #12192C
    let bg_bot = [11.0_f32, 16.0, 30.0];
    let cyan_glow = [56.0_f32, 189.0, 248.0]; // #38BDF8

    let finder_blue = [37.0_f32, 99.0, 235.0]; // #2563EB
    let finder_silver = [226.0_f32, 232.0, 240.0]; // #E2E8F0
    let dark_ink = [15.0_f32, 23.0, 42.0]; // #0F172A
    let crab_orange = [249.0_f32, 115.0, 22.0]; // #F97316
    let crab_dark = [220.0_f32, 78.0, 14.0];

    for y in 0..size {
        for x in 0..size {
            let px = x as f32;
            let py = y as f32;

            // 1. Outer rounded squircle mask (#12192C + #38BDF8 glow border)
            let d_outer = sd_rounded_box(px - center, py - center, half_box, half_box, corner_r);
            let outer_alpha = smooth_coverage(-d_outer);
            if outer_alpha <= 0.0 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                continue;
            }

            let t_y = (py / size as f32).clamp(0.0, 1.0);
            let mut rgb = lerp_rgb(bg_top, bg_bot, t_y);

            // Crisp cyan outer glow border
            let border_band = ((d_outer + 3.0).abs() / 3.0).clamp(0.0, 1.0);
            rgb = lerp_rgb(rgb, cyan_glow, (1.0 - border_band) * 0.90);

            // 2. Centered Finder-style rounded square emblem
            let f_cx = center;
            let f_cy = center + 24.0;
            let f_hw = 66.0;
            let f_hh = 62.0;
            let f_r = 20.0;
            let d_finder = sd_rounded_box(px - f_cx, py - f_cy, f_hw, f_hh, f_r);

            // Subtle drop shadow behind Finder square
            let d_f_shadow = sd_rounded_box(px - f_cx, py - (f_cy + 6.0), f_hw + 2.0, f_hh + 2.0, f_r);
            let shadow_cov = ((-d_f_shadow + 8.0) / 14.0).clamp(0.0, 1.0) * 0.45;
            rgb = lerp_rgb(rgb, [4.0, 6.0, 12.0], shadow_cov);

            let finder_cov = smooth_coverage(-d_finder);
            if finder_cov > 0.0 {
                // Iconic Finder nose curve split
                let nose_bump = 7.0 * (-((py - (f_cy - 6.0)) / 16.0).powi(2)).exp();
                let split_x = f_cx - 3.0 + nose_bump;
                let right_mix = smooth_coverage(px - split_x);
                let mut f_col = lerp_rgb(finder_blue, finder_silver, right_mix);

                // Finder eyes (clean rounded pills)
                let eye_y = f_cy - 18.0;
                let left_eye = sd_rounded_box(px - (f_cx - 25.0), py - eye_y, 3.2, 8.5, 3.2);
                let right_eye = sd_rounded_box(px - (f_cx + 25.0), py - eye_y, 3.2, 8.5, 3.2);
                let eye_cov = smooth_coverage(-left_eye).max(smooth_coverage(-right_eye));
                f_col = lerp_rgb(f_col, dark_ink, eye_cov);

                // Finder curved smile with smooth rounded end-caps
                let d_smile = sd_smile_arc(px - f_cx, py - (f_cy - 4.0), 34.0, 0.95, 2.8);
                let smile_cov = smooth_coverage(-d_smile);
                f_col = lerp_rgb(f_col, dark_ink, smile_cov);

                rgb = lerp_rgb(rgb, f_col, finder_cov);
            }

            // 3. Ferris the Rust Crab perched on top of the Finder emblem
            let c_cx = center;
            let c_cy = f_cy - f_hh + 2.0;

            // Subtle shadow under crab on top of Finder
            let d_crab_shadow = sd_circle((px - c_cx) * 0.65, py - (c_cy + 14.0), 26.0);
            let c_shadow_cov = ((-d_crab_shadow + 6.0) / 10.0).clamp(0.0, 1.0) * 0.25;
            if finder_cov > 0.0 {
                rgb = lerp_rgb(rgb, dark_ink, c_shadow_cov);
            }

            // Little crab legs gripping the Finder top edge
            let d_leg_l1 = sd_segment(px, py, c_cx - 26.0, c_cy + 14.0, c_cx - 38.0, c_cy + 26.0) - 3.4;
            let d_leg_l2 = sd_segment(px, py, c_cx - 18.0, c_cy + 17.0, c_cx - 26.0, c_cy + 28.0) - 3.2;
            let d_leg_r1 = sd_segment(px, py, c_cx + 26.0, c_cy + 14.0, c_cx + 38.0, c_cy + 26.0) - 3.4;
            let d_leg_r2 = sd_segment(px, py, c_cx + 18.0, c_cy + 17.0, c_cx + 26.0, c_cy + 28.0) - 3.2;
            let legs_d = d_leg_l1.min(d_leg_l2).min(d_leg_r1).min(d_leg_r2);
            rgb = lerp_rgb(rgb, crab_dark, smooth_coverage(-legs_d));

            // Raised arms + C-shaped claws
            let d_l_arm = sd_segment(px, py, c_cx - 32.0, c_cy + 4.0, c_cx - 54.0, c_cy - 18.0) - 5.5;
            let d_r_arm = sd_segment(px, py, c_cx + 32.0, c_cy + 4.0, c_cx + 54.0, c_cy - 18.0) - 5.5;
            let d_l_p1 = sd_segment(px, py, c_cx - 54.0, c_cy - 18.0, c_cx - 66.0, c_cy - 30.0) - 5.2;
            let d_l_p2 = sd_segment(px, py, c_cx - 54.0, c_cy - 18.0, c_cx - 46.0, c_cy - 34.0) - 4.8;
            let d_r_p1 = sd_segment(px, py, c_cx + 54.0, c_cy - 18.0, c_cx + 66.0, c_cy - 30.0) - 5.2;
            let d_r_p2 = sd_segment(px, py, c_cx + 54.0, c_cy - 18.0, c_cx + 46.0, c_cy - 34.0) - 4.8;
            let claws_d = d_l_arm
                .min(d_r_arm)
                .min(d_l_p1)
                .min(d_l_p2)
                .min(d_r_p1)
                .min(d_r_p2);
            rgb = lerp_rgb(rgb, crab_dark, smooth_coverage(-claws_d));

            // Crab shell body with clean spiky ridge
            let ex = (px - c_cx) / 40.0;
            let ey = (py - c_cy) / 24.0;
            let angle = (py - c_cy).atan2(px - c_cx);
            let spike = if py < c_cy + 2.0 {
                0.09 * (angle * 9.0).cos().max(0.0)
            } else {
                0.0
            };
            let d_shell = ((ex * ex + ey * ey).sqrt() - (1.0 + spike)) * 26.0;
            let shell_cov = smooth_coverage(-d_shell);
            if shell_cov > 0.0 {
                let shade = ((py - (c_cy - 22.0)) / 44.0).clamp(0.0, 1.0);
                let mut s_col = lerp_rgb(crab_orange, crab_dark, shade * 0.42);

                // Crab eyes with crisp white highlights
                let ce_y = c_cy - 6.0;
                let d_ce_l = sd_circle(px - (c_cx - 13.0), py - ce_y, 5.8);
                let d_ce_r = sd_circle(px - (c_cx + 13.0), py - ce_y, 5.8);
                let ce_cov = smooth_coverage(-d_ce_l).max(smooth_coverage(-d_ce_r));
                s_col = lerp_rgb(s_col, dark_ink, ce_cov);

                let d_hi_l = sd_circle(px - (c_cx - 11.4), py - (ce_y - 1.8), 2.0);
                let d_hi_r = sd_circle(px - (c_cx + 14.6), py - (ce_y - 1.8), 2.0);
                let hi_cov = smooth_coverage(-d_hi_l).max(smooth_coverage(-d_hi_r));
                s_col = lerp_rgb(s_col, [255.0, 255.0, 255.0], hi_cov);

                // Rounded-cap crab smile
                let d_c_smile = sd_smile_arc(px - c_cx, py - (c_cy + 2.0), 10.5, 0.90, 1.8);
                s_col = lerp_rgb(s_col, dark_ink, smooth_coverage(-d_c_smile));

                rgb = lerp_rgb(rgb, s_col, shell_cov);
            }

            let a = (outer_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            img.put_pixel(
                x,
                y,
                Rgba([
                    rgb[0].round().clamp(0.0, 255.0) as u8,
                    rgb[1].round().clamp(0.0, 255.0) as u8,
                    rgb[2].round().clamp(0.0, 255.0) as u8,
                    a,
                ]),
            );
        }
    }

    img
}

/// Signed distance to a downward-curving smile arc centered at origin with radius `r`,
/// half-angle `half_angle` (radians from bottom `+Y`), and stroke half-width `thickness`.
fn sd_smile_arc(px: f32, py: f32, r: f32, half_angle: f32, thickness: f32) -> f32 {
    let ax = px.abs();
    let sc_x = half_angle.sin();
    let sc_y = half_angle.cos();
    let d = if sc_y * ax > sc_x * py {
        let dx = ax - r * sc_x;
        let dy = py - r * sc_y;
        (dx * dx + dy * dy).sqrt()
    } else {
        ((ax * ax + py * py).sqrt() - r).abs()
    };
    d - thickness
}

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn sd_circle(px: f32, py: f32, r: f32) -> f32 {
    (px * px + py * py).sqrt() - r
}

fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

fn smooth_coverage(signed_inside: f32) -> f32 {
    (signed_inside + 0.5).clamp(0.0, 1.0)
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}
