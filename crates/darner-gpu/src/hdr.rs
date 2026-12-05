//! HDR output (`DARNER_HDR=1`, off without it): the display's luminance for
//! the title's `XDisplayTryEnableHdrMode` (`darner_hle`'s display module),
//! and the swap chain's colour space from the colour space of the scene
//! plane the title presents. Ported from Darner's darner-gpu/src/host/hdr.rs.
//!
//! With HDR on, the title renders its scene in HDR10 (PQ, BT.2020, ten-bit)
//! and passes its interface as an SDR plane (colour space 0) beside the
//! scene's HDR10 plane (colour space 12), the interface first
//! (`crate::queue`'s present shows the scene first, then the interface over
//! it). The interface (`crate::planes`) and the layer's panels
//! (`crate::overlay`) are brought into PQ at a paper white of
//! `DARNER_HDR_PAPER_WHITE` nits (80 to 500, 150 by default).
//!
//! Without `DARNER_HDR=1`, or on a display Windows does not run in HDR,
//! nothing here changes anything: the title is told HDR is off, as before,
//! and no swap chain's colour space is set.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// Whether HDR output is asked for (`DARNER_HDR=1`).
pub fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DARNER_HDR").is_ok_and(|v| matches!(v.trim(), "1" | "on")))
}

/// The swap chain shows an HDR colour space (PQ or scRGB).
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the swap chain shows HDR now.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// The colour space of the scene plane of the title's last present
/// (`u32::MAX`: none given).
static PLANE_COLOR_SPACE: AtomicU32 = AtomicU32::new(u32::MAX);

/// The scene plane's colour space at a present (`crate::queue`).
pub(crate) fn set_plane_color_space(color_space: Option<u32>) {
    PLANE_COLOR_SPACE.store(color_space.unwrap_or(u32::MAX), Ordering::Relaxed);
}

/// The plane colour space of HDR10: `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`.
pub(crate) const HDR10: u32 = 12;

/// How bright SDR content (the title's interface, the layer's panels) is
/// shown on an HDR output, in nits (`DARNER_HDR_PAPER_WHITE`, 80 to 500,
/// default 150).
pub fn paper_white() -> f32 {
    static NITS: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *NITS.get_or_init(|| {
        std::env::var("DARNER_HDR_PAPER_WHITE")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(150.0)
            .clamp(80.0, 500.0)
    })
}

/// SMPTE ST 2084's constants, written as the standard writes them.
pub(crate) const PQ_M1: f64 = 2610.0 / 16384.0;
pub(crate) const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
pub(crate) const PQ_C1: f64 = 3424.0 / 4096.0;
pub(crate) const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
pub(crate) const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// Linear BT.709 to linear BT.2020, rows applied to a column (r, g, b);
/// `crate::planes` carries the same digits.
pub(crate) const P709_TO_P2020: [[f64; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

/// SMPTE ST 2084 inverse EOTF: nits (0 to 10000) to the 0 to 1 PQ signal.
pub(crate) fn pq_encode(nits: f64) -> f64 {
    let y = if nits.is_finite() { nits.clamp(0.0, 10000.0) / 10000.0 } else { 0.0 };
    let p = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p)).powf(PQ_M2)
}

/// An SDR colour (8-bit, gamma 2.2, BT.709) as an R10G10B10A2 word on an
/// HDR10 output: BT.2020 in PQ, its white at `white` nits.
pub(crate) fn pq_word([r, g, b]: [u8; 3], white: f32) -> u32 {
    let lin = [r, g, b].map(|c| (f64::from(c) / 255.0).powf(2.2));
    let code = |row: &[f64; 3]| {
        let l = row[0] * lin[0] + row[1] * lin[1] + row[2] * lin[2];
        (pq_encode(l * f64::from(white)) * 1023.0).round() as u32
    };
    let [cr, cg, cb] = P709_TO_P2020.each_ref().map(code);
    cr | cg << 10 | cb << 20 | 3 << 30
}

/// The host display's HDR luminance `[min, max, max_full_frame]` in nits,
/// with `DARNER_HDR=1` and a display Windows runs in HDR
/// (`IDXGIOutput6::GetDesc1`); `DARNER_HDR_MAX_NITS` overrides the peak.
/// Asked once.
pub fn display_info() -> Option<[f32; 3]> {
    static INFO: std::sync::OnceLock<Option<[f32; 3]>> = std::sync::OnceLock::new();
    *INFO.get_or_init(|| {
        if !wanted() {
            return None;
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: the display could not be asked about HDR; the title renders SDR");
            return None;
        };
        tracing::info!(
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR: the display as DXGI gives it"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: the display is not in HDR (turn HDR on in Windows for it); the title renders SDR"
            );
            return None;
        }
        let override_max = std::env::var("DARNER_HDR_MAX_NITS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|n| n.clamp(200.0, 10_000.0));
        let min = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() { d.MinLuminance } else { 0.001 };
        let mut max = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() { d.MaxLuminance } else { 1000.0 };
        let mut max_full =
            if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite() { d.MaxFullFrameLuminance } else { max };
        if let Some(n) = override_max {
            max = n;
            max_full = max_full.min(n);
        }
        Some([min, max, max_full])
    })
}

/// The description of the display to go by: of every card's displays, the
/// first in HDR, else the first.
fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    // SAFETY: DXGI calls on interfaces we own.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut all = Vec::new();
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                if let Some(d) = output.cast::<IDXGIOutput6>().ok().and_then(|o| o.GetDesc1().ok()) {
                    all.push(d);
                }
            }
        }
        let picked = all
            .iter()
            .position(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
            .or((!all.is_empty()).then_some(0))?;
        Some(all[picked])
    }
}

/// The colour space for a swap chain of `format` showing a scene plane in
/// `plane`: HDR10 (PQ, BT.2020) or scRGB only with HDR on and a display in
/// HDR; else the SDR one every swap chain starts in.
fn target_color_space(format: DXGI_FORMAT, plane: Option<u32>) -> DXGI_COLOR_SPACE_TYPE {
    if display_info().is_none() {
        return DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    }
    if plane == Some(HDR10) || (format == DXGI_FORMAT_R10G10B10A2_UNORM && plane != Some(0)) {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else if plane == Some(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709.0 as u32)
        || (format == DXGI_FORMAT_R16G16B16A16_FLOAT && plane != Some(0))
    {
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    }
}

/// The colour space a new swap chain, or one whose buffers were made again,
/// is in: SDR, and no HDR shown until one is set on it.
pub(crate) fn new_swap_chain() -> DXGI_COLOR_SPACE_TYPE {
    ACTIVE.store(false, Ordering::Relaxed);
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
}

/// Sets the colour space of `swap_chain` (of `format`, now in `current`)
/// for the scene plane last presented, when it differs. Without HDR the
/// wanted one is the SDR one it is in: nothing is called.
pub(crate) fn show_color_space(swap_chain: &IDXGISwapChain3, current: &mut DXGI_COLOR_SPACE_TYPE, format: DXGI_FORMAT) {
    let plane = Some(PLANE_COLOR_SPACE.load(Ordering::Relaxed)).filter(|&c| c != u32::MAX);
    let want = target_color_space(format, plane);
    if *current == want {
        return;
    }
    // SAFETY: our live swap chain.
    let support = unsafe { swap_chain.CheckColorSpaceSupport(want) }.unwrap_or(0);
    // SAFETY: as above.
    match unsafe { swap_chain.SetColorSpace1(want) } {
        Ok(()) => {
            ACTIVE.store(
                want == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 || want == DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
                Ordering::Relaxed,
            );
            tracing::info!(color_space = want.0, format = format.0, support, "HDR: swap chain colour space set");
            *current = want;
        }
        Err(e) => {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    error = %e,
                    color_space = want.0,
                    format = format.0,
                    support,
                    "HDR: swap chain colour space not set (asked again each present, said once)"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SMPTE ST 2084, table values: nits and the 10-bit full range code.
    #[test]
    fn pq_matches_st_2084() {
        for (nits, code) in [(80.0, 497), (100.0, 520), (203.0, 594), (400.0, 668), (1000.0, 769), (10000.0, 1023)] {
            assert_eq!((pq_encode(nits) * 1023.0).round() as u32, code, "{nits} nits");
        }
    }

    #[test]
    fn text_white_is_paper_white_and_black_is_black() {
        let white = pq_word([255, 255, 255], 203.0);
        for channel in [white & 1023, (white >> 10) & 1023, (white >> 20) & 1023] {
            assert_eq!(channel, 594);
        }
        assert_eq!(pq_word([0, 0, 0], 203.0), 3 << 30);
    }

    #[test]
    fn the_planes_shader_carries_the_same_numbers() {
        let source = crate::planes::PQ_SOURCE;
        for row in P709_TO_P2020.map(|row| row.map(|v| format!("{v:.7}")).join(", ")) {
            assert!(source.contains(row.as_str()), "the planes' shader lost the matrix row {row}");
        }
    }
}
