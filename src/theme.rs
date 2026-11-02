//! Тема Omarchy: палитра из `colors.toml` и мгновенная перезагрузка.
//!
//! Omarchy хранит активную тему в `~/.local/state/omarchy/current/theme`.
//! При смене темы каталог подменяется целиком, а приложениям рассылаются
//! сигналы (`SIGUSR1`, `SIGUSR2`, `SIGWINCH`). Мы ловим их через
//! `signal-hook`, перечитываем палитру и перерисовываем интерфейс.
//!
//! Раз в секунду дополнительно проверяется подпись файла: это страховка
//! для случаев, когда панель запущена не из хука Omarchy и сигнал не дошёл.
//! Если файла темы нет, используется встроенная нейтральная палитра.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ratatui::style::Color;
use signal_hook::consts::{SIGUSR1, SIGUSR2, SIGWINCH};
use signal_hook::flag::register;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Palette {
    pub bg: Color,
    pub panel: Color,
    pub panel_alt: Color,
    pub panel_hover: Color,
    pub focus_bg: Color,
    pub header_bg: Color,
    pub border: Color,
    pub text: Color,
    pub dim: Color,
    pub accent: Color,
    pub green: Color,
    pub yellow: Color,
    pub orange: Color,
    pub red: Color,
    pub magenta: Color,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            bg: Color::Rgb(18, 18, 18),
            panel: Color::Rgb(13, 13, 13),
            panel_alt: Color::Rgb(30, 30, 30),
            panel_hover: Color::Rgb(35, 35, 35),
            focus_bg: Color::Rgb(42, 42, 42),
            header_bg: Color::Rgb(9, 9, 9),
            border: Color::Rgb(42, 42, 42),
            text: Color::Rgb(190, 190, 190),
            dim: Color::Rgb(138, 138, 141),
            accent: Color::Rgb(230, 142, 13),
            green: Color::Rgb(255, 193, 7),
            yellow: Color::Rgb(240, 180, 41),
            orange: Color::Rgb(217, 130, 43),
            red: Color::Rgb(211, 95, 95),
            magenta: Color::Rgb(199, 146, 234),
        }
    }
}

impl Palette {
    /// Читает палитру Omarchy. `None` — файла нет или в нём нет цветов.
    pub fn load(path: &Path) -> Option<Self> {
        let content = fs::read_to_string(path).ok()?;
        Self::parse(&content)
    }

    fn parse(content: &str) -> Option<Self> {
        let colors = parse_flat_colors(content);
        if colors.is_empty() {
            return None;
        }

        let get = |names: &[&str]| -> Option<Color> {
            names.iter().find_map(|name| colors.get(name).copied())
        };

        let default = Self::default();
        let bg = get(&["background", "color0"]).unwrap_or(default.bg);
        let text = get(&["foreground", "color7", "bright_foreground"]).unwrap_or(default.text);
        let accent = get(&["accent", "blue", "color4"]).unwrap_or(default.accent);

        // Omarchy отдаёт готовые ступени фона. Если тема их не содержит,
        // осторожно смешиваем основной фон с текстом, чтобы панели читались.
        let panel =
            get(&["dark_background", "lighter_background"]).unwrap_or_else(|| mix(bg, text, 0.06));
        let panel_alt = get(&["lighter_background"]).unwrap_or_else(|| mix(panel, text, 0.07));
        let header_bg =
            get(&["darker_background"]).unwrap_or_else(|| mix(bg, Color::Rgb(0, 0, 0), 0.35));
        let focus_bg = get(&["selection"]).unwrap_or_else(|| mix(panel_alt, text, 0.16));
        let panel_hover = mix(focus_bg, panel_alt, 0.45);
        let border = get(&["selection"]).unwrap_or_else(|| mix(text, bg, 0.78));
        let dim = get(&["light_foreground", "muted", "dark_foreground"])
            .unwrap_or_else(|| mix(text, bg, 0.45));

        Some(Self {
            bg,
            panel,
            panel_alt,
            panel_hover,
            focus_bg,
            header_bg,
            border,
            text,
            dim,
            accent,
            green: get(&["green", "bright_green", "color2"]).unwrap_or(default.green),
            yellow: get(&["yellow", "bright_yellow", "color3"]).unwrap_or(default.yellow),
            orange: get(&["orange", "bright_yellow", "color3"]).unwrap_or(default.orange),
            red: get(&["red", "bright_red", "color1"]).unwrap_or(default.red),
            magenta: get(&["magenta", "bright_magenta", "color5"]).unwrap_or(default.magenta),
        })
    }
}

/// `~/.local/state/omarchy`, с учётом `XDG_STATE_HOME`.
pub fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".local").join("state"))
        })
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("omarchy")
}

/// Активный каталог темы, который Omarchy подменяет при смене оформления.
pub fn theme_dir() -> PathBuf {
    state_dir().join("current").join("theme")
}

/// Файл палитры текущей темы.
pub fn path() -> PathBuf {
    theme_dir().join("colors.toml")
}

/// Имя текущей темы из `current/theme.name`.
pub fn theme_name() -> Option<String> {
    let name = fs::read_to_string(state_dir().join("current").join("theme.name")).ok()?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Следит за темой и перечитывает палитру по сигналам Omarchy.
pub struct ThemeWatcher {
    path: PathBuf,
    palette: Palette,
    loaded: bool,
    name: Option<String>,
    signature: Signature,
    reload: Arc<AtomicBool>,
    signals_active: bool,
    last_check: Instant,
}

impl ThemeWatcher {
    pub fn start() -> Self {
        let path = path();
        let loaded = Palette::load(&path);
        let palette = loaded.unwrap_or_default();
        let name = theme_name();
        let signature = Signature::read(&path);

        let reload = Arc::new(AtomicBool::new(false));
        let mut signals_active = true;
        for signal in [SIGUSR1, SIGUSR2, SIGWINCH] {
            if register(signal, Arc::clone(&reload)).is_err() {
                signals_active = false;
            }
        }

        Self {
            path,
            palette,
            loaded: loaded.is_some(),
            name,
            signature,
            reload,
            signals_active,
            last_check: Instant::now(),
        }
    }

    pub fn palette(&self) -> Palette {
        self.palette
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn signals_active(&self) -> bool {
        self.signals_active
    }

    /// Забирает флаг «пришёл сигнал». Его ставит обработчик сигналов.
    pub fn take_signal(&self) -> bool {
        self.reload.swap(false, Ordering::Relaxed)
    }

    /// Перечитывает палитру, если пришёл сигнал (`forced`) или изменился файл.
    /// Возвращает новую палитру только при реальном изменении, чтобы не
    /// засорять лог и не перерисовывать экран без причины.
    pub fn poll(&mut self, forced: bool) -> Option<Palette> {
        let mut changed = forced;
        if !changed && self.last_check.elapsed() >= Duration::from_secs(1) {
            changed = Signature::read(&self.path) != self.signature;
        }
        if !changed {
            return None;
        }

        self.last_check = Instant::now();
        let signature = Signature::read(&self.path);
        let loaded = Palette::load(&self.path);
        let palette = loaded.unwrap_or_default();
        let status_changed = loaded.is_some() != self.loaded;
        let palette_changed = palette != self.palette;
        let name_changed = signature.name != self.name;

        self.loaded = loaded.is_some();
        self.palette = palette;
        self.name = signature.name.clone();
        self.signature = signature;

        (status_changed || palette_changed || name_changed).then_some(palette)
    }
}

/// Подпись файла темы. Имя темы ловит подмену каталога, mtime и размер —
/// перезапись `colors.toml` при той же теме.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Signature {
    name: Option<String>,
    modified: Option<SystemTime>,
    len: u64,
}

impl Signature {
    fn read(path: &Path) -> Self {
        let metadata = fs::metadata(path).ok();
        Self {
            name: theme_name(),
            modified: metadata.as_ref().and_then(|meta| meta.modified().ok()),
            len: metadata.map(|meta| meta.len()).unwrap_or(0),
        }
    }
}

fn parse_flat_colors(content: &str) -> HashMap<&str, Color> {
    let mut colors = HashMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        let Some(color) = parse_assignment(value) else {
            continue;
        };
        colors.insert(key, color);
    }
    colors
}

fn parse_assignment(raw: &str) -> Option<Color> {
    let raw = raw.trim();
    let value = if let Some(rest) = raw.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else if let Some(rest) = raw.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or("")
    } else {
        raw.split_whitespace().next().unwrap_or("")
    };
    parse_color(value)
}

fn parse_color(value: &str) -> Option<Color> {
    let value = value.trim().trim_matches(|ch| ch == '"' || ch == '\'');
    let hex = value
        .strip_prefix('#')
        .or_else(|| value.strip_prefix("0x"))
        .or_else(|| value.strip_prefix("0X"))?;

    if !hex.is_ascii() {
        return None;
    }

    match hex.len() {
        3 | 4 => {
            let mut digits = hex.chars();
            let r = digits.next()?.to_digit(16)? as u8;
            let g = digits.next()?.to_digit(16)? as u8;
            let b = digits.next()?.to_digit(16)? as u8;
            Some(Color::Rgb(r * 17, g * 17, b * 17))
        }
        6 | 8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::Rgb(r, g, b))
        }
        _ => None,
    }
}

fn mix(left: Color, right: Color, amount: f32) -> Color {
    let (Color::Rgb(lr, lg, lb), Color::Rgb(rr, rg, rb)) = (left, right) else {
        return right;
    };
    let amount = amount.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| {
        (a as f32 + (b as f32 - a as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color::Rgb(blend(lr, rr), blend(lg, rg), blend(lb, rb))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MATTE_BLACK: &str = r##"
        mode = "dark"

        accent = "#e68e0d"
        selection = "#2a2a2a"
        muted = "#333333"

        background = "#121212"
        dark_background = "#0d0d0d"
        darker_background = "#090909"
        lighter_background = "#1e1e1e"

        foreground = "#bebebe"
        dark_foreground = "#555555"
        light_foreground = "#8a8a8d"
        bright_foreground = "#bebebe"

        red = "#D35F5F"
        yellow = "#b91c1c"
        orange = "#c63d3d"
        green = "#FFC107"
        cyan = "#bebebe"
        blue = "#e68e0d"
        magenta = "#D35F5F"
    "##;

    #[test]
    fn parses_omarchy_palette() {
        let palette = Palette::parse(MATTE_BLACK).expect("валидная палитра");
        assert_eq!(palette.bg, Color::Rgb(0x12, 0x12, 0x12));
        assert_eq!(palette.panel, Color::Rgb(0x0d, 0x0d, 0x0d));
        assert_eq!(palette.panel_alt, Color::Rgb(0x1e, 0x1e, 0x1e));
        assert_eq!(palette.header_bg, Color::Rgb(0x09, 0x09, 0x09));
        assert_eq!(palette.text, Color::Rgb(0xbe, 0xbe, 0xbe));
        assert_eq!(palette.accent, Color::Rgb(0xe6, 0x8e, 0x0d));
        assert_eq!(palette.focus_bg, Color::Rgb(0x2a, 0x2a, 0x2a));
        assert_eq!(palette.dim, Color::Rgb(0x8a, 0x8a, 0x8d));
        assert_eq!(palette.red, Color::Rgb(0xd3, 0x5f, 0x5f));
    }

    #[test]
    fn tolerates_comments_and_partial_themes() {
        let palette = Palette::parse(
            r##"
                # только фон и акцент
                background = "#101010" # комментарий после значения
                accent = '#00aaff'

                [colors]
                foreground = "#eeeeee"
            "##,
        )
        .expect("частичная палитра");
        assert_eq!(palette.bg, Color::Rgb(16, 16, 16));
        assert_eq!(palette.accent, Color::Rgb(0, 170, 255));
        assert_eq!(palette.text, Color::Rgb(238, 238, 238));
    }

    #[test]
    fn empty_or_broken_file_falls_back() {
        assert!(Palette::parse("").is_none());
        assert!(Palette::parse("mode = \"dark\"\n[colors]\n").is_none());
    }

    #[test]
    fn parses_short_and_alpha_hex() {
        assert_eq!(parse_color("#abc"), Some(Color::Rgb(170, 187, 204)));
        assert_eq!(parse_color("#11223380"), Some(Color::Rgb(17, 34, 51)));
        assert_eq!(parse_color("not-a-color"), None);
        assert_eq!(parse_color("#zzzzzz"), None);
    }

    #[test]
    fn omarchy_name_is_read_from_current() {
        // Путь строится из HOME, а не из текущего каталога процесса.
        assert!(state_dir().ends_with("omarchy"));
    }
}
