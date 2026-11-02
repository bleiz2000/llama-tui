//! Последние настройки панели: загрузка и сохранение.
//!
//! Формат намеренно простой — плоский TOML без секций. Свой парсер нужен,
//! чтобы не тянуть `serde`/`toml` ради девяти полей.

use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub model_path: String,
    pub host: String,
    pub port: u16,
    pub ngl: u32,
    pub n_cpu_moe: u32,
    pub context: u32,
    pub threads: u32,
    pub flash_attn: bool,
    pub no_reasoning: bool,
    /// Ручная команда запуска. `None` — собирать из полей.
    pub command: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model_path: String::new(),
            host: "0.0.0.0".to_owned(),
            port: 8080,
            ngl: 30,
            n_cpu_moe: 99,
            context: 4096,
            threads: 8,
            flash_attn: true,
            no_reasoning: true,
            command: None,
        }
    }
}

impl Settings {
    /// Возвращает `None`, если файла ещё нет или его не удалось прочитать.
    pub fn load() -> Option<Self> {
        let text = fs::read_to_string(config_path()?).ok()?;
        Some(Self::parse(&text))
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path().ok_or_else(|| "не удалось определить HOME".to_owned())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }

        let temporary = path.with_extension("toml.tmp");
        fs::write(&temporary, self.render())
            .map_err(|error| format!("{}: {error}", temporary.display()))?;
        fs::rename(&temporary, &path).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();

        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();

            match key.trim() {
                "model_path" => settings.model_path = unquote(value),
                "host" => settings.host = unquote(value),
                "port" => {
                    if let Ok(port) = value.parse::<u16>() {
                        settings.port = port.clamp(1024, 65_535);
                    }
                }
                "ngl" => {
                    if let Ok(ngl) = value.parse::<u32>() {
                        settings.ngl = ngl.min(999);
                    }
                }
                "n_cpu_moe" => {
                    if let Ok(layers) = value.parse::<u32>() {
                        settings.n_cpu_moe = layers.min(999);
                    }
                }
                "context" => {
                    if let Ok(context) = value.parse::<u32>() {
                        settings.context = context.clamp(512, 131_072);
                    }
                }
                "threads" => {
                    if let Ok(threads) = value.parse::<u32>() {
                        settings.threads = threads.clamp(1, 32);
                    }
                }
                "flash_attn" => {
                    if let Some(enabled) = parse_bool(value) {
                        settings.flash_attn = enabled;
                    }
                }
                "no_reasoning" => {
                    if let Some(enabled) = parse_bool(value) {
                        settings.no_reasoning = enabled;
                    }
                }
                "command" => {
                    let command = unquote(value);
                    settings.command = if command.trim().is_empty() {
                        None
                    } else {
                        Some(command)
                    };
                }
                _ => {}
            }
        }

        settings
    }

    fn render(&self) -> String {
        let mut out = format!(
            "# llama-tui: последние настройки. Файл можно править вручную.\n\
             model_path = {}\n\
             host = {}\n\
             port = {}\n\
             ngl = {}\n\
             n_cpu_moe = {}\n\
             context = {}\n\
             threads = {}\n\
             flash_attn = {}\n\
             no_reasoning = {}\n",
            quote(&self.model_path),
            quote(&self.host),
            self.port,
            self.ngl,
            self.n_cpu_moe,
            self.context,
            self.threads,
            self.flash_attn,
            self.no_reasoning,
        );
        if let Some(command) = &self.command {
            out.push_str(&format!("command = {}\n", quote(command)));
        }
        out
    }
}

pub fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("llama-tui").join("settings.toml"))
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    let inner = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value);

    let mut result = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some(other) => result.push(other),
            None => result.push('\\'),
        }
    }
    result
}

fn quote(value: &str) -> String {
    let mut result = String::with_capacity(value.len() + 2);
    result.push('"');
    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\t' => result.push_str("\\t"),
            other if other.is_control() => {}
            other => result.push(other),
        }
    }
    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_paths_with_spaces_and_quotes() {
        let settings = Settings {
            model_path: "/home/bl/Work/ai_mod(loc)/Qwen \"test\" \\ model.gguf".to_owned(),
            host: "127.0.0.1".to_owned(),
            port: 8081,
            ngl: 12,
            n_cpu_moe: 99,
            context: 16_384,
            threads: 6,
            flash_attn: false,
            no_reasoning: true,
            command: Some("llama serve --model \"/tmp/a b.gguf\" -fa on".to_owned()),
        };
        assert_eq!(Settings::parse(&settings.render()), settings);
    }

    #[test]
    fn clamps_numbers_and_skips_broken_lines() {
        let settings = Settings::parse(
            "port = 80\ncontext = 999999\nthreads = 0\nngl = nope\nunknown = 1\nhost = \"::\"\n",
        );
        assert_eq!(settings.port, 1024);
        assert_eq!(settings.context, 131_072);
        assert_eq!(settings.threads, 1);
        assert_eq!(settings.ngl, 30);
        assert_eq!(settings.host, "::");
    }

    #[test]
    fn empty_file_keeps_defaults() {
        assert_eq!(Settings::parse(""), Settings::default());
    }
}
