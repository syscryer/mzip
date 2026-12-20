use gpui::{Hsla, WindowAppearance, WindowBackgroundAppearance as Backdrop, rgb, rgba};
use mzip_platform::{config, window};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const COLORS: [u32; 10] = [
    0xc04709, 0x1171be, 0x5c5cc7, 0x9049bf, 0xc6257e, 0xcc3236, 0x99620c, 0x187a30, 0x0a7877,
    0x627178,
];
pub const NAMES: [&str; 12] = [
    "赤橙",
    "海蓝",
    "靛蓝",
    "紫罗兰",
    "玫红",
    "朱红",
    "琥珀",
    "森林绿",
    "青绿",
    "岩灰",
    "系统强调色",
    "自定义",
];
pub const SCALES: [f32; 6] = [0.85, 0.9, 1., 1.1, 1.25, 1.5];
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub hide_nav: bool,
    pub hide_tools: bool,
    pub hide_status: bool,
    pub hide_date: bool,
    pub hide_packed: bool,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            hide_nav: true,
            hide_packed: true,
            hide_tools: false,
            hide_status: false,
            hide_date: false,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    #[serde(default)]
    layout_version: u8,
    pub theme: usize,
    pub night: usize,
    pub accent: usize,
    pub custom: u32,
    pub material: usize,
    pub tint: usize,
    pub picture: Option<PathBuf>,
    pub font: String,
    pub zoom: usize,
    pub density: usize,
    pub layout: Layout,
    pub grid: bool,
    pub hidden: bool,
    pub new_tab: bool,
    pub case: bool,
    pub full_path: bool,
    pub overwrite: usize,
    pub no_keys: bool,
    pub home: usize,
    pub keep_dirs: bool,
    pub zip_encoding: usize,
    pub silent_extract: bool,
    pub open_extracted: bool,
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            layout_version: 1,
            theme: 0,
            night: 0,
            accent: 1,
            custom: 0xe77339,
            material: 0,
            tint: 0,
            picture: None,
            font: String::new(),
            zoom: 2,
            density: 1,
            layout: Layout::default(),
            grid: false,
            hidden: false,
            new_tab: true,
            case: false,
            full_path: false,
            overwrite: 0,
            no_keys: false,
            home: 0,
            keep_dirs: true,
            zip_encoding: 0,
            silent_extract: true,
            open_extracted: false,
        }
    }
}
fn path() -> PathBuf {
    config::default_path().with_file_name("appearance.json")
}
impl Prefs {
    pub fn load(dark: bool) -> Self {
        let mut p = fs::read(path())
            .ok()
            .and_then(|data| serde_json::from_slice::<Self>(&data).ok())
            .unwrap_or(Self {
                theme: usize::from(dark),
                ..Self::default()
            });
        p.validate();
        p
    }
    fn validate(&mut self) {
        // The first GPUI build wrote the entire default layout on any settings change.
        // Migrate that layout once. Preserve customized layouts and subsequent opt-ins.
        if self.layout_version == 0 {
            let previous = Layout {
                hide_nav: false,
                hide_packed: false,
                ..Layout::default()
            };
            if self.layout == previous {
                self.layout = Layout::default();
            }
            self.layout_version = 1;
        }
        for (i, n) in [
            (&mut self.theme, 3),
            (&mut self.night, 3),
            (&mut self.accent, 12),
            (&mut self.material, 4),
            (&mut self.tint, 5),
            (&mut self.zoom, SCALES.len()),
            (&mut self.density, 3),
            (&mut self.overwrite, 3),
            (&mut self.zip_encoding, 5),
            (&mut self.home, 2),
        ] {
            if *i >= n {
                *i = 0;
            }
        }
        self.custom &= 0xffffff;
    }
    pub fn save(&self) -> Result<(), String> {
        self.store(&path())
            .map_err(|e| format!("无法保存设置 · {e}"))
    }
    fn store(&self, target: &Path) -> std::io::Result<()> {
        let parent = target.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut f = tempfile::NamedTempFile::new_in(parent)?;
        f.write_all(&serde_json::to_vec_pretty(self)?)?;
        f.flush()?;
        f.persist(target)?;
        Ok(())
    }
    pub fn backdrop(&self, support: (bool, bool)) -> Backdrop {
        match self.material {
            0 if support.0 => Backdrop::MicaBackdrop,
            1 if support.0 => Backdrop::MicaAltBackdrop,
            2 if support.1 => Backdrop::Blurred,
            _ => Backdrop::Opaque,
        }
    }
    pub fn color(&self, idx: usize) -> u32 {
        match idx {
            10 => window::accent_rgb(),
            11 => self.custom,
            _ => COLORS[idx],
        }
    }
    pub fn palette(&self, appearance: WindowAppearance, support: (bool, bool)) -> Palette {
        let dark = self.theme == 1
            || (self.theme == 2
                && matches!(
                    appearance,
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                ));
        self.palette_for(dark, support)
    }
    pub fn palette_for(&self, dark: bool, support: (bool, bool)) -> Palette {
        let (bg, card, ink, muted, line, hover) = if dark {
            let (b, c) = [
                (0x1c1c1e, 0x28282b),
                (0x101824, 0x1d2837),
                (0x000000, 0x141414),
            ][self.night];
            (b, c, 0xf7f7f8, 0xb8b9bc, 0x404044, 0xffffff18)
        } else {
            (0xf4f7fb, 0xffffff, 0x101828, 0x667085, 0xdfe6ef, 0xedf1f6ff)
        };
        let a = self.color(self.accent);
        let mut accent: Hsla = rgb(a).into();
        if dark {
            accent.l = accent.l.max(0.67);
        }
        let tone = match (self.tint, dark) {
            (0, false) => 0xf8fafc,
            (1, false) => 0xffebdb,
            (1, true) => 0x38281d,
            (2, false) => 0xdfefff,
            (2, true) => 0x172d42,
            (3, false) => 0xe5f6e9,
            (3, true) => 0x192f24,
            (4, _) => mix(bg, a),
            _ => bg,
        };
        let opacity = if self.backdrop(support) == Backdrop::Opaque {
            255
        } else {
            [157, 116, 204, 255][self.material]
        };
        Palette {
            dark,
            bg: rgb(bg).into(),
            card: rgb(card).into(),
            ink: rgb(ink).into(),
            muted: rgb(muted).into(),
            line: rgb(line).into(),
            hover: rgba(hover).into(),
            accent,
            selection: rgba((a << 8) | if dark { 60 } else { 32 }).into(),
            chrome: rgba((tone << 8) | opacity).into(),
        }
    }
}
fn mix(bg: u32, color: u32) -> u32 {
    [0, 8, 16]
        .into_iter()
        .map(|s| (((bg >> s & 255) * 4 + (color >> s & 255)) / 5) << s)
        .sum()
}
#[derive(Clone, Copy, Default)]
pub struct Palette {
    pub dark: bool,
    pub bg: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub card: Hsla,
    pub hover: Hsla,
    pub accent: Hsla,
    pub selection: Hsla,
    pub chrome: Hsla,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_and_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        for material in 0..4 {
            let p = Prefs {
                material,
                theme: 2,
                accent: 11,
                font: "微软雅黑".into(),
                ..Prefs::default()
            };
            p.store(&file).unwrap();
            let q: Prefs = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            assert_eq!(q.font, p.font);
            assert_eq!(q.material, material);
            assert!(q.palette(WindowAppearance::Dark, (true, true)).dark);
            assert_eq!(q.backdrop((false, false)), Backdrop::Opaque);
            assert_eq!(
                q.backdrop((true, true)),
                [
                    Backdrop::MicaBackdrop,
                    Backdrop::MicaAltBackdrop,
                    Backdrop::Blurred,
                    Backdrop::Opaque
                ][material]
            );
        }
    }
    #[test]
    fn layout_migration_preserves_customization() {
        let mut p: Prefs = serde_json::from_str(
            r#"{"layout":{"hide_nav":false,"hide_packed":false},"material":2}"#,
        )
        .unwrap();
        let mut customized = p.clone();
        customized.layout.hide_date = true;
        customized.validate();
        assert!(!customized.layout.hide_nav && customized.layout.hide_date);
        p.validate();
        assert!(p.layout.hide_nav && p.layout.hide_packed);
        assert_eq!(p.material, 2);
        p.layout.hide_nav = false;
        p.layout.hide_packed = false;
        let mut reopened: Prefs = serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
        reopened.validate();
        assert!(!reopened.layout.hide_nav && !reopened.layout.hide_packed);
    }
    #[test]
    fn invalid_indices() {
        let mut p: Prefs = serde_json::from_str(r#"{"zoom":42,"accent":50,"night":4}"#).unwrap();
        p.validate();
        assert_eq!((p.zoom, p.accent, p.night), (0, 0, 0));
    }
}
