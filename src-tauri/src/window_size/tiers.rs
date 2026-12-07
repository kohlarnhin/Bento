//! Window size tiers, as pure math on the screen's work area in logical points.
//!
//! 「标准」is Bento's original first-launch size (75% wide, 80% tall, at least 850×600).
//! 「较大」and「最大」scale it up with the same aspect ratio, but never past 80% of the
//! work area's *area* and never closer than [`EDGE_MARGIN`] to any edge of it. When a
//! screen is too small for a bigger tier it collapses onto the tier below.

/// Minimum window size, matching `minWidth` / `minHeight` in tauri.conf.json.
pub const MIN_WIDTH: f64 = 850.0;
pub const MIN_HEIGHT: f64 = 600.0;
/// Bigger tiers keep at least this much free space on each side of the work area.
pub const EDGE_MARGIN: f64 = 40.0;
/// Bigger tiers stay strictly below this share of the work area's area.
pub const MAX_AREA_SHARE: f64 = 0.8;
const SCALES: [f64; 3] = [1.0, 1.07, 1.14];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tier {
    #[default]
    Standard,
    Large,
    Largest,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Standard, Tier::Large, Tier::Largest];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "standard" => Some(Self::Standard),
            "large" => Some(Self::Large),
            "largest" => Some(Self::Largest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Large => "large",
            Self::Largest => "largest",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "标准",
            Self::Large => "较大",
            Self::Largest => "最大",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// Bento's original first-launch size for a work area of `width`×`height` logical points.
pub fn standard(width: f64, height: f64) -> Size {
    Size {
        width: (width * 0.75).max(MIN_WIDTH).min(width).round(),
        height: (height * 0.80).max(MIN_HEIGHT).min(height).round(),
    }
}

/// The three tiers for a work area, smallest first. Equal neighbours mean a tier collapsed.
pub fn sizes(width: f64, height: f64) -> [Size; 3] {
    let base = standard(width, height);
    let mut out = [base; 3];
    let cap_area = width * height * MAX_AREA_SHARE;
    let max_w = width - 2.0 * EDGE_MARGIN;
    let max_h = height - 2.0 * EDGE_MARGIN;
    for index in 1..out.len() {
        let previous = out[index - 1];
        let (w, h) = (base.width * SCALES[index], base.height * SCALES[index]);
        let mut fit = 1f64.min(max_w / w).min(max_h / h).min((cap_area / (w * h)).sqrt());
        let mut out_size = Size { width: (w * fit).floor(), height: (h * fit).floor() };
        // Floating point may land exactly on the cap; the area must stay strictly below it.
        while out_size.width > 0.0 && out_size.width * out_size.height >= cap_area {
            fit -= 0.0005;
            out_size = Size { width: (w * fit).floor(), height: (h * fit).floor() };
        }
        out[index] = if out_size.width > previous.width && out_size.height > previous.height { out_size } else { previous };
    }
    out
}

/// The size of one tier for a work area.
pub fn size(tier: Tier, width: f64, height: f64) -> Size {
    sizes(width, height)[tier.index()]
}

/// Tiers that are actually bigger than the one below on this work area.
pub fn available(width: f64, height: f64) -> [bool; 3] {
    let all = sizes(width, height);
    [true, all[1] != all[0], all[2] != all[1]]
}

/// Top-left corner (physical pixels) that centers `size` (logical) in a work area given in
/// physical pixels, as macOS reports Retina screens.
pub fn centered(area_x: i32, area_y: i32, area_w: u32, area_h: u32, scale: f64, size: Size) -> (i32, i32) {
    (
        area_x + ((f64::from(area_w) - size.width * scale) / 2.0).round() as i32,
        area_y + ((f64::from(area_h) - size.height * scale) / 2.0).round() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Common work areas in logical points (menu bar and, for some, a bottom Dock removed).
    const SCREENS: [(f64, f64); 10] = [
        (1440.0, 875.0),   // 1440×900 MacBook Air, Dock hidden
        (1440.0, 805.0),   // 1440×900 with Dock at the bottom
        (1512.0, 950.0),   // 14" MacBook Pro default
        (1920.0, 1055.0),  // 1920×1080
        (2560.0, 1415.0),  // 2560×1440
        (1280.0, 775.0),   // 1280×800
        (1080.0, 1895.0),  // portrait 1080×1920
        (1024.0, 743.0),   // tiny / scaled display
        (900.0, 650.0),    // smaller than every bigger tier
        (3008.0, 1667.0),  // Pro Display XDR "looks like" 3008×1692
    ];

    #[test]
    fn standard_is_the_original_first_launch_size() {
        assert_eq!(standard(1440.0, 875.0), Size { width: 1080.0, height: 700.0 });
        assert_eq!(standard(1920.0, 1055.0), Size { width: 1440.0, height: 844.0 });
        assert_eq!(standard(1024.0, 743.0), Size { width: 850.0, height: 600.0 });
        assert_eq!(standard(800.0, 500.0), Size { width: 800.0, height: 500.0 });
    }

    #[test]
    fn tiers_grow_monotonically_and_keep_the_aspect_ratio() {
        for (w, h) in SCREENS {
            let all = sizes(w, h);
            assert_eq!(all[0], standard(w, h));
            for pair in all.windows(2) {
                assert!(pair[1].width >= pair[0].width && pair[1].height >= pair[0].height, "{w}×{h}: {all:?}");
            }
            for tier in &all[1..] {
                let ratio = tier.width / tier.height;
                let base = all[0].width / all[0].height;
                assert!((ratio - base).abs() / base < 0.01, "{w}×{h}: aspect {ratio} vs {base}");
            }
        }
    }

    #[test]
    fn bigger_tiers_stay_below_80_percent_of_the_area_and_inside_the_margins() {
        for (w, h) in SCREENS {
            for tier in &sizes(w, h)[1..] {
                if *tier == standard(w, h) { continue; }
                assert!(tier.width * tier.height < w * h * MAX_AREA_SHARE, "{w}×{h}: {tier:?}");
                assert!(tier.width <= w - 2.0 * EDGE_MARGIN && tier.height <= h - 2.0 * EDGE_MARGIN, "{w}×{h}: {tier:?}");
                assert_eq!(tier.width.fract(), 0.0);
                assert_eq!(tier.height.fract(), 0.0);
            }
        }
    }

    #[test]
    fn common_screens_get_three_distinct_tiers() {
        let expect = [
            ((1440.0, 875.0), [(1080.0, 700.0), (1155.0, 749.0), (1226.0, 795.0)]),
            ((1920.0, 1055.0), [(1440.0, 844.0), (1540.0, 903.0), (1641.0, 962.0)]),
            ((2560.0, 1415.0), [(1920.0, 1132.0), (2054.0, 1211.0), (2188.0, 1290.0)]),
        ];
        for ((w, h), sizes_expected) in expect {
            let got: Vec<_> = sizes(w, h).iter().map(|s| (s.width, s.height)).collect();
            assert_eq!(got, sizes_expected.to_vec(), "{w}×{h}");
            assert_eq!(available(w, h), [true, true, true]);
        }
    }

    #[test]
    fn portrait_screens_are_limited_by_area() {
        let all = sizes(1080.0, 1895.0);
        assert_eq!(all[0], Size { width: 850.0, height: 1516.0 });
        assert!(all[2].width * all[2].height < 1080.0 * 1895.0 * 0.8);
        assert!(all[2].width > all[1].width && all[1].width > all[0].width);
    }

    #[test]
    fn small_screens_collapse_tiers_that_do_not_fit() {
        // 850×600 already fills most of a 900×650 work area: nothing bigger fits the margins.
        assert_eq!(sizes(900.0, 650.0), [Size { width: 850.0, height: 600.0 }; 3]);
        assert_eq!(available(900.0, 650.0), [true, false, false]);
        // A 1024×743 work area still fits「较大」, but「最大」hits the area cap first.
        let small = sizes(1024.0, 743.0);
        assert_eq!(small[0], Size { width: 850.0, height: 600.0 });
        assert!(small[1].width > 850.0 && small[2].width >= small[1].width);
        // Smaller than the minimum window: everything stays at the clamped standard.
        assert_eq!(sizes(800.0, 500.0), [Size { width: 800.0, height: 500.0 }; 3]);
    }

    #[test]
    fn tier_names_round_trip() {
        for tier in Tier::ALL {
            assert_eq!(Tier::parse(tier.as_str()), Some(tier));
        }
        assert_eq!(Tier::parse("huge"), None);
        assert_eq!(Tier::default(), Tier::Standard);
    }

    #[test]
    fn centering_uses_physical_pixels_on_retina() {
        // A 2× 1440×875 work area starting below a 25 pt menu bar.
        let pos = centered(0, 50, 2880, 1750, 2.0, Size { width: 1226.0, height: 795.0 });
        assert_eq!(pos, (214, 130));
        assert_eq!(centered(0, 25, 1440, 875, 1.0, Size { width: 1080.0, height: 700.0 }), (180, 113));
    }
}
