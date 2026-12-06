//! 主窗口的本机记忆。位置和尺寸一律使用物理像素，不依赖 Tauri 或当前屏幕。

use serde::{Deserialize, Serialize};

// 只有默认大小和原生最小尺寸是逻辑像素。
const DEFAULT_LOGICAL_SIZE: (f64, f64) = (780.0, 640.0);
pub(crate) const MIN_LOGICAL_SIZE: (f64, f64) = (560.0, 420.0);
const MIN_VISIBLE_WIDTH: u32 = 120;
const TITLE_BAND_HEIGHT: u32 = 48;

/// 正常态窗口的外框左上角和外框尺寸，四者均为物理像素。
/// 最大化只记意图，不覆盖还原用的几何。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MainWindowState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default = "default_last_tab")]
    pub last_tab: String,
}

pub(super) fn deserialize_optional<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<MainWindowState>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(
        match serde_json::from_value::<Option<MainWindowState>>(value) {
            Ok(saved) => saved,
            Err(_) => {
                log::warn!("主窗口几何字段无效，忽略窗口记忆");
                None
            }
        },
    )
}

fn default_last_tab() -> String {
    "accounts".into()
}

impl Default for MainWindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: None,
            height: None,
            maximized: false,
            last_tab: default_last_tab(),
        }
    }
}

// 保留左侧/上方副屏的负坐标，排除 Windows 最小化哨兵区（含 -32000）。
fn valid_position(&(x, y): &(i32, i32)) -> bool {
    let range = -29_999..=100_000;
    range.contains(&x) && range.contains(&y)
}

fn valid_size(&(width, height): &(u32, u32)) -> bool {
    let range = 1..=16_384;
    range.contains(&width) && range.contains(&height)
}

impl MainWindowState {
    fn position(&self) -> Option<(i32, i32)> {
        self.x.zip(self.y).filter(valid_position)
    }

    fn size(&self) -> Option<(u32, u32)> {
        self.width.zip(self.height).filter(valid_size)
    }
}

/// 各自成对校验位置和尺寸：坏坐标不连带抹掉合法尺寸或页签。
pub(crate) fn sanitize_main_window_state(state: &mut MainWindowState) {
    (state.x, state.y) = state.position().unzip();
    (state.width, state.height) = state.size().unzip();
    if !matches!(state.last_tab.as_str(), "accounts" | "usage") {
        state.last_tab = default_last_tab();
    }
}

/// 只用完整、合法的正常态采样替换上一次外框。最小化优先于最大化；
/// 若状态通知稍晚于哨兵坐标到达，同样保留整份还原几何和最大化意图。
pub(crate) fn capture_window_geometry(
    prev: Option<&MainWindowState>,
    pos: (i32, i32),
    size: (u32, u32),
    maximized: bool,
    minimized: bool,
    last_tab: &str,
) -> MainWindowState {
    let mut state = prev.cloned().unwrap_or_default();
    if !minimized {
        if maximized {
            state.maximized = true;
        } else if valid_position(&pos) && valid_size(&size) {
            (state.x, state.y) = (Some(pos.0), Some(pos.1));
            (state.width, state.height) = (Some(size.0), Some(size.1));
            state.maximized = false;
        }
    }
    last_tab.clone_into(&mut state.last_tab);
    sanitize_main_window_state(&mut state);
    state
}

/// 显示器工作区（不含任务栏）；原点和尺寸均为虚拟桌面的物理像素。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

// f64 不能派生 Eq；按位比较倍率，使同一份屏幕描述（包括 NaN）始终等于自身。
impl PartialEq for WorkArea {
    fn eq(&self, other: &Self) -> bool {
        self.x == other.x
            && self.y == other.y
            && self.width == other.width
            && self.height == other.height
            && self.scale_factor.to_bits() == other.scale_factor.to_bits()
    }
}

impl Eq for WorkArea {}

/// 先按物理像素放置正常态外框，再应用最大化；未知主屏时由窗口系统居中。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ResolvedWindowPlacement {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    pub center_on_primary: bool,
}

impl WorkArea {
    /// 只对顶端标题栏可拖动的屏幕计分，分数取整个外框与工作区的交集面积。
    fn visible_area(&self, (x, y): (i32, i32), (width, height): (u32, u32)) -> Option<u64> {
        // 用有符号宽整数算两端，负原点加上 u32 尺寸也不会溢出。
        fn overlap(a: i32, a_len: u32, b: i32, b_len: u32) -> u32 {
            let (a, b) = (i64::from(a), i64::from(b));
            ((a + i64::from(a_len)).min(b + i64::from(b_len)) - a.max(b)).max(0) as u32
        }
        let w = overlap(x, width, self.x, self.width);
        let h = overlap(y, height, self.y, self.height);
        // 顶边不在工作区上方且向下可见至少 48px，才是标题栏而非正文可见。
        (w >= MIN_VISIBLE_WIDTH && y >= self.y && h >= TITLE_BAND_HEIGHT)
            .then_some(u64::from(w) * u64::from(h))
    }

    fn scaled_size(&self, (width, height): (f64, f64)) -> (u32, u32) {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let pixels = |logical: f64, limit| ((logical * scale).round() as u32).max(1).min(limit);
        (pixels(width, self.width), pixels(height, self.height))
    }

    fn place(
        &self,
        pos: Option<(i32, i32)>,
        (width, height): (u32, u32),
        maximized: bool,
    ) -> ResolvedWindowPlacement {
        let origin = |saved: Option<i32>, start: i32, slack: u32| match saved {
            Some(value) => value.clamp(start, start.saturating_add_unsigned(slack)),
            None => start.saturating_add_unsigned(slack / 2),
        };
        let (x, y) = pos.unzip();
        ResolvedWindowPlacement {
            x: Some(origin(x, self.x, self.width - width)),
            y: Some(origin(y, self.y, self.height - height)),
            width,
            height,
            maximized,
            center_on_primary: false,
        }
    }
}

/// 找不到可用的旧外框时，在主屏生成新的正常态外框；保留最大化意图，
/// 这样最大化启动后点「还原」也不会回到已拔掉的副屏。
pub(crate) fn resolve_main_window_placement(
    saved: Option<&MainWindowState>,
    monitors: &[WorkArea],
    primary: Option<WorkArea>,
) -> ResolvedWindowPlacement {
    let maximized = saved.is_some_and(|s| s.maximized);
    if let Some((pos, size)) = saved.and_then(|s| s.position().zip(s.size())) {
        // 相同面积取枚举靠前的屏幕（max_by_key 在相等时取遍历的最后一个）。
        let hit = monitors
            .iter()
            .rev()
            .filter_map(|area| Some((area.visible_area(pos, size)?, area)))
            .max_by_key(|(pixels, _)| *pixels);
        if let Some((_, area)) = hit {
            let (min_w, min_h) = area.scaled_size(MIN_LOGICAL_SIZE);
            let fitted = (
                size.0.clamp(min_w, area.width),
                size.1.clamp(min_h, area.height),
            );
            return area.place(Some(pos), fitted, maximized);
        }
    }
    match primary {
        Some(area) => area.place(None, area.scaled_size(DEFAULT_LOGICAL_SIZE), maximized),
        None => ResolvedWindowPlacement {
            x: None,
            y: None,
            width: DEFAULT_LOGICAL_SIZE.0 as u32,
            height: DEFAULT_LOGICAL_SIZE.1 as u32,
            maximized,
            center_on_primary: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal(x: i32, y: i32, width: u32, height: u32) -> MainWindowState {
        MainWindowState {
            x: Some(x),
            y: Some(y),
            width: Some(width),
            height: Some(height),
            ..MainWindowState::default()
        }
    }

    fn area(x: i32, y: i32, width: u32, height: u32, scale_factor: f64) -> WorkArea {
        WorkArea {
            x,
            y,
            width,
            height,
            scale_factor,
        }
    }

    fn placed(x: i32, y: i32, width: u32, height: u32, maximized: bool) -> ResolvedWindowPlacement {
        ResolvedWindowPlacement {
            x: Some(x),
            y: Some(y),
            width,
            height,
            maximized,
            center_on_primary: false,
        }
    }

    #[test]
    fn missing_geometry_centers_defaults_only_on_the_primary() {
        let primary = area(100, -100, 2000, 1500, 1.5);
        let fallback = placed(515, 170, 1170, 960, false);
        assert_eq!(
            resolve_main_window_placement(None, &[primary], Some(primary)),
            fallback
        );
        // 仅记了页签或只有半套几何，也不猜测旧位置。
        let partial = MainWindowState {
            x: Some(300),
            y: Some(60),
            last_tab: "usage".into(),
            ..MainWindowState::default()
        };
        assert_eq!(
            resolve_main_window_placement(Some(&partial), &[primary], Some(primary)),
            fallback
        );
        assert_eq!(
            resolve_main_window_placement(None, &[primary], None),
            ResolvedWindowPlacement {
                x: None,
                y: None,
                width: 780,
                height: 640,
                maximized: false,
                center_on_primary: true,
            }
        );
    }

    #[test]
    fn placement_chooses_largest_eligible_intersection_by_area() {
        // 左屏可见部分更宽（500 对 300），但更矮（70 对 700）；右屏面积更大。
        let monitors = [area(0, 0, 1600, 500, 1.0), area(1600, 0, 1200, 1400, 1.0)];
        let saved = normal(1100, 430, 800, 700);
        assert_eq!(
            resolve_main_window_placement(Some(&saved), &monitors, Some(monitors[0])),
            placed(1600, 430, 800, 700, false)
        );

        // 大部分窗口在右屏，但标题栏在右屏只露出 8 像素；应选仍可拖动的左屏。
        let monitors = [area(0, 140, 1600, 900, 1.0), area(-800, 100, 800, 810, 1.0)];
        let saved = normal(-200, 100, 1000, 600);
        assert_eq!(
            resolve_main_window_placement(Some(&saved), &monitors, Some(monitors[0])),
            placed(-800, 100, 800, 600, false)
        );
    }

    #[test]
    fn mixed_dpi_uses_target_minimum_without_rescaling_saved_pixels() {
        let monitors = [
            area(0, 40, 1920, 1040, 1.0),
            area(-2560, -100, 2560, 1440, 1.5),
            area(1920, -260, 3200, 2160, 2.0),
        ];
        for (x, y, width, height) in [
            (80, 80, 560, 420),
            (-1800, -50, 840, 630),
            (2200, -60, 1120, 840),
        ] {
            let small = normal(x, y, 320, 200);
            assert_eq!(
                resolve_main_window_placement(Some(&small), &monitors, Some(monitors[0])),
                placed(x, y, width, height, false)
            );
        }
        for maximized in [false, true] {
            let saved = MainWindowState {
                maximized,
                ..normal(-1800, 60, 925, 650)
            };
            assert_eq!(
                resolve_main_window_placement(Some(&saved), &monitors, None),
                placed(-1800, 60, 925, 650, maximized)
            );
        }
    }

    #[test]
    fn title_visibility_thresholds_are_inclusive_and_physical() {
        let primary = area(0, 0, 1920, 1040, 1.5);
        // 右下角恰好 120×48：命中后收回整窗，而不是回到默认大小。
        let barely = normal(1800, 992, 900, 700);
        assert_eq!(
            resolve_main_window_placement(Some(&barely), &[primary], Some(primary)),
            placed(1020, 340, 900, 700, false)
        );
        for (x, y) in [(1801, 992), (1800, 993), (0, -1)] {
            let clipped = normal(x, y, 900, 700);
            assert_eq!(
                resolve_main_window_placement(Some(&clipped), &[primary], Some(primary)),
                placed(375, 40, 1170, 960, false)
            );
        }
    }

    #[test]
    fn unplugged_screen_or_empty_monitor_list_rehomes_maximized_window() {
        let primary = area(0, 0, 1920, 1040, 1.0);
        let unplugged = MainWindowState {
            maximized: true,
            ..normal(-1800, 60, 1000, 750)
        };
        let fallback = placed(570, 200, 780, 640, true);
        assert_eq!(
            resolve_main_window_placement(Some(&unplugged), &[primary], Some(primary)),
            fallback
        );
        let on_primary = MainWindowState {
            maximized: true,
            ..normal(80, 60, 1000, 750)
        };
        assert_eq!(
            resolve_main_window_placement(Some(&on_primary), &[], Some(primary)),
            fallback
        );
        assert_eq!(
            resolve_main_window_placement(Some(&unplugged), &[], None),
            ResolvedWindowPlacement {
                x: None,
                y: None,
                width: 780,
                height: 640,
                maximized: true,
                center_on_primary: true,
            }
        );
    }

    #[test]
    fn tiny_work_area_caps_both_default_and_minimum_sizes() {
        let tiny = area(-300, 80, 320, 180, 2.0);
        let fitted = placed(-300, 80, 320, 180, false);
        assert_eq!(
            resolve_main_window_placement(None, &[tiny], Some(tiny)),
            fitted
        );
        assert_eq!(
            resolve_main_window_placement(Some(&normal(-250, 100, 160, 60)), &[tiny], None),
            fitted
        );
        let oversized = normal(-300, 80, 16_384, 16_384);
        assert_eq!(
            resolve_main_window_placement(Some(&oversized), &[tiny], None),
            fitted
        );
    }

    #[test]
    fn invalid_scale_uses_one_to_one_pixels() {
        for scale in [0.0, f64::NAN, f64::INFINITY] {
            let primary = area(0, 0, 1920, 1040, scale);
            assert_eq!(
                resolve_main_window_placement(None, &[], Some(primary)),
                placed(570, 200, 780, 640, false)
            );
        }
    }

    /// 连续事件：正常 → 最大化 → 最小化 → 还原。只有正常态能写外框。
    #[test]
    fn capture_remembers_normal_bounds_across_maximize_and_minimize() {
        let first =
            capture_window_geometry(None, (-1200, 80), (880, 660), false, false, "accounts");
        assert_eq!(first, normal(-1200, 80, 880, 660));
        let enlarged =
            capture_window_geometry(Some(&first), (0, 0), (1920, 1040), true, false, "usage");
        assert_eq!(
            enlarged,
            MainWindowState {
                maximized: true,
                last_tab: "usage".into(),
                ..first.clone()
            }
        );
        for reported_maximized in [false, true] {
            let minimized = capture_window_geometry(
                Some(&enlarged),
                (-32000, -32000),
                (1, 1),
                reported_maximized,
                true,
                "accounts",
            );
            assert_eq!(
                minimized,
                MainWindowState {
                    maximized: true,
                    ..first.clone()
                }
            );
        }
        let restored =
            capture_window_geometry(Some(&enlarged), (32, 48), (920, 680), false, false, "usage");
        assert_eq!(
            restored,
            MainWindowState {
                last_tab: "usage".into(),
                ..normal(32, 48, 920, 680)
            }
        );
    }

    #[test]
    fn capture_without_previous_bounds_never_records_transient_geometry() {
        let minimized =
            capture_window_geometry(None, (-32000, -32000), (0, 0), true, true, "usage");
        assert_eq!(
            minimized,
            MainWindowState {
                last_tab: "usage".into(),
                ..MainWindowState::default()
            }
        );
        let maximized = capture_window_geometry(None, (0, 0), (1920, 1040), true, false, "unknown");
        assert_eq!(
            maximized,
            MainWindowState {
                maximized: true,
                ..MainWindowState::default()
            }
        );
    }

    #[test]
    fn invalid_normal_sample_does_not_mix_new_and_previous_bounds() {
        let prev = MainWindowState {
            maximized: true,
            ..normal(160, 32, 900, 600)
        };
        for (pos, size) in [((-32000, 40), (820, 640)), ((80, 40), (820, 0))] {
            let next = capture_window_geometry(Some(&prev), pos, size, false, false, "usage");
            assert_eq!(
                next,
                MainWindowState {
                    last_tab: "usage".into(),
                    ..prev.clone()
                }
            );
        }
    }

    #[test]
    fn sanitize_checks_pairs_independently_at_their_limits() {
        let valid = normal(-29_999, 100_000, 1, 16_384);
        let mut state = valid.clone();
        sanitize_main_window_state(&mut state);
        assert_eq!(state, valid);
        for (x, y) in [
            (Some(-30_000), valid.y),
            (valid.x, Some(100_001)),
            (Some(i32::MIN), Some(i32::MAX)),
            (None, valid.y),
            (valid.x, None),
        ] {
            let mut state = MainWindowState {
                x,
                y,
                ..valid.clone()
            };
            sanitize_main_window_state(&mut state);
            assert_eq!(
                state,
                MainWindowState {
                    x: None,
                    y: None,
                    ..valid.clone()
                }
            );
        }
        for (width, height) in [
            (Some(0), valid.height),
            (valid.width, Some(16_385)),
            (None, valid.height),
            (valid.width, None),
        ] {
            let mut state = MainWindowState {
                width,
                height,
                ..valid.clone()
            };
            sanitize_main_window_state(&mut state);
            assert_eq!(
                state,
                MainWindowState {
                    width: None,
                    height: None,
                    ..valid.clone()
                }
            );
        }
    }
}
