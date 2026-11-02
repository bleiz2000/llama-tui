mod config;
mod models;
mod monitor;
mod server;
mod theme;
mod ui;

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::panic;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

use monitor::Metrics;
use server::{LaunchConfig, LogStream, ServerEvent, ServerHandle};

const HISTORY_LEN: usize = 120;
const MAX_LOG_LINES: usize = 600;
const MAX_TEXT_CHARS: usize = 4_096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Item {
    Path,
    Ngl,
    NCpuMoe,
    Ctx,
    Threads,
    Port,
    Host,
    Flash,
    NoReasoning,
    Network,
    Start,
    Stop,
    Command,
}

impl Item {
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Path => {
                "Начни вводить имя модели — панель найдёт .gguf в домашнем каталоге. ↑↓ — выбор, Enter — подставить, Esc — закрыть. Или вставь готовый путь (Ctrl+Shift+V)."
            }
            Self::Ngl => {
                "Сколько слоёв модели отдать видеокарте. Больше — быстрее, но может не хватить VRAM. Для RTX 4060 8 ГБ начни с 30 и повышай до ошибки CUDA out of memory."
            }
            Self::NCpuMoe => {
                "Сколько «экспертов» MoE-модели держать в обычной RAM, а не в VRAM. 99 помогает запустить большие MoE на 8 ГБ. Для обычных моделей ни на что не влияет."
            }
            Self::Ctx => {
                "Сколько токенов модель помнит в одном диалоге. 4096 — безопасный старт. Чем больше, тем длиннее диалог, но выше расход RAM и VRAM. Не хватает памяти — уменьши."
            }
            Self::Threads => {
                "Сколько ядер процессора использовать. 8 — оптимально для твоего i5-13500H: остальные останутся системе и видеокарте. Слишком много потоков может замедлить работу."
            }
            Self::Port => {
                "Порт сервера. Если 8080 занят другим llama-server, выбери 8081 или выше — панель сама покажет ошибку до запуска."
            }
            Self::Host => {
                "Адрес, по которому сервер принимает подключения. 0.0.0.0 разрешает зайти с телефона по Wi-Fi. Для доступа только с этого компьютера поставь 127.0.0.1."
            }
            Self::Flash => {
                "Flash Attention ускоряет генерацию и экономит видеопамять на совместимых моделях. Если модель падает или отвечает странно — выключи эту галочку."
            }
            Self::NoReasoning => {
                "Не сохранять «размышления» модели в истории. Для обычного чата ответы будут чище и короче. Если нужен режим рассуждений — сними галочку."
            }
            Self::Network => {
                "Открыть сервер для телефона: адрес 0.0.0.0. Телефон должен быть в той же Wi-Fi — открой в нём ссылку «Телефон» из шапки. Выключено — сервер доступен только на этом компьютере (127.0.0.1)."
            }
            Self::Start => {
                "Запустить llama-server с этими настройками. Программа покажет логи и адрес, по которому открыть чат. Пока сервер работает, кнопка неактивна."
            }
            Self::Stop => {
                "Корректно остановить сервер (SIGINT). Он закроется и освободит оперативную и видеопамять. Если не ответит за 4 секунды, программа завершит его принудительно."
            }
            Self::Command => {
                "Команда запуска. F8 или Enter — редактировать вручную; знакомые флаги (--model, --port, -ngl, -c, -t, --host, -fa) синхронизируются с полями в обе стороны. Ctrl+U в редакторе — вернуть автоматическую сборку."
            }
        }
    }

    pub fn is_text(self) -> bool {
        matches!(self, Self::Path | Self::Host)
    }

    pub fn is_numeric(self) -> bool {
        matches!(
            self,
            Self::Ngl | Self::NCpuMoe | Self::Ctx | Self::Threads | Self::Port
        )
    }
}

const FOCUS_ORDER: [Item; 13] = [
    Item::Path,
    Item::Ngl,
    Item::NCpuMoe,
    Item::Ctx,
    Item::Threads,
    Item::Port,
    Item::Host,
    Item::Flash,
    Item::NoReasoning,
    Item::Network,
    Item::Start,
    Item::Stop,
    Item::Command,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HitTarget {
    Path,
    Ngl,
    NglMinus,
    NglPlus,
    NCpuMoe,
    NCpuMoeMinus,
    NCpuMoePlus,
    Ctx,
    CtxMinus,
    CtxPlus,
    Threads,
    ThreadsMinus,
    ThreadsPlus,
    Port,
    PortMinus,
    PortPlus,
    Host,
    Flash,
    NoReasoning,
    Network,
    Start,
    Stop,
    Command,
    CopyLogs,
    OpenBrowser,
    OpenPhone,
    Cpu,
    Ram,
    Swap,
    Gpu,
    Vram,
    Temp,
    Suggestion(usize),
}

impl HitTarget {
    pub fn item(self) -> Option<Item> {
        match self {
            Self::Path => Some(Item::Path),
            Self::Ngl | Self::NglMinus | Self::NglPlus => Some(Item::Ngl),
            Self::NCpuMoe | Self::NCpuMoeMinus | Self::NCpuMoePlus => Some(Item::NCpuMoe),
            Self::Ctx | Self::CtxMinus | Self::CtxPlus => Some(Item::Ctx),
            Self::Threads | Self::ThreadsMinus | Self::ThreadsPlus => Some(Item::Threads),
            Self::Port | Self::PortMinus | Self::PortPlus => Some(Item::Port),
            Self::Host => Some(Item::Host),
            Self::Flash => Some(Item::Flash),
            Self::NoReasoning => Some(Item::NoReasoning),
            Self::Network => Some(Item::Network),
            Self::Start => Some(Item::Start),
            Self::Stop => Some(Item::Stop),
            Self::Command => Some(Item::Command),
            Self::Suggestion(_) => Some(Item::Path),
            Self::CopyLogs | Self::OpenBrowser | Self::OpenPhone => None,
            Self::Cpu | Self::Ram | Self::Swap | Self::Gpu | Self::Vram | Self::Temp => None,
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Cpu => {
                "Загрузка всех ядер процессора. Высокая нагрузка на холостом ходу — ищи причину в логах llama-server: возможно, сервер ещё загружает модель."
            }
            Self::Ram => {
                "Сколько оперативной памяти занято. Если близко к 100%, уменьши -c или закрой лишние программы — иначе система уйдёт в swap."
            }
            Self::Swap => {
                "Использование подкачки. Рост swap сильно замедляет llama-server — лучше уменьшить -c или -ngl."
            }
            Self::Gpu => {
                "Загрузка видеокарты. 100% при генерации — нормально. Если 0% и ответы медленные, проверь, что модель ушла на GPU (-ngl)."
            }
            Self::Vram => {
                "Использование видеопамяти. Если 100% — уменьши -ngl или -c; при нехватке llama-server завершится с ошибкой CUDA out of memory."
            }
            Self::Temp => {
                "Температура GPU. До 80 °C — норма; выше 85 °C — проверь охлаждение и снизь нагрузку, иначе видеокарта начнёт троттлить."
            }
            Self::CopyLogs => {
                "Скопировать все строки лога в буфер обмена (F7). Удобно, когда нужна помощь с ошибкой."
            }
            Self::OpenBrowser => {
                "Открыть адрес сервера в браузере. Работает, когда сервер запущен (F5)."
            }
            Self::OpenPhone => {
                "Открыть адрес для телефона в браузере на этом компьютере. На самом телефоне введи этот же адрес вручную — нужна общая Wi-Fi."
            }
            _ => self.item().map(Item::tooltip).unwrap_or_default(),
        }
    }

    fn step(self) -> Option<(Item, i32)> {
        match self {
            Self::NglMinus => Some((Item::Ngl, -1)),
            Self::NglPlus => Some((Item::Ngl, 1)),
            Self::NCpuMoeMinus => Some((Item::NCpuMoe, -1)),
            Self::NCpuMoePlus => Some((Item::NCpuMoe, 1)),
            Self::CtxMinus => Some((Item::Ctx, -1)),
            Self::CtxPlus => Some((Item::Ctx, 1)),
            Self::ThreadsMinus => Some((Item::Threads, -1)),
            Self::ThreadsPlus => Some((Item::Threads, 1)),
            Self::PortMinus => Some((Item::Port, -1)),
            Self::PortPlus => Some((Item::Port, 1)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Hitbox {
    pub rect: Rect,
    pub target: HitTarget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerPhase {
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogKind {
    Out,
    Err,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub kind: LogKind,
    pub text: String,
}

pub struct App {
    pub model_path: String,
    pub host: String,
    pub ngl: u32,
    pub n_cpu_moe: u32,
    pub context: u32,
    pub threads: u32,
    pub port: u16,
    pub flash_attn: bool,
    pub no_reasoning: bool,
    pub command_override: Option<String>,
    pub command_edit: Option<String>,
    pub command_cursor: usize,

    pub focus: usize,
    pub path_cursor: usize,
    pub host_cursor: usize,
    pub suggestions: Vec<PathBuf>,
    pub suggestion_index: usize,
    pub suggestions_dismissed: bool,
    pub hover: Option<HitTarget>,
    pub hits: Vec<Hitbox>,
    pub log_area: Rect,

    pub logs: VecDeque<LogLine>,
    pub log_scroll: usize,

    pub phase: ServerPhase,
    pub pid: Option<u32>,
    pub started_at: Option<Instant>,
    pub metrics: Option<Metrics>,
    pub hist_cpu: VecDeque<f32>,
    pub hist_ram: VecDeque<f32>,
    pub hist_swap: VecDeque<f32>,
    pub hist_vram: VecDeque<f32>,
    pub hist_temp: VecDeque<f32>,

    pub server_bin: server::ServerBinary,
    pub server_found: bool,
    pub local_ip: Option<String>,
    pub theme: theme::Palette,
    pub dirty: bool,
    pub quit: bool,

    settings_dirty: bool,
    settings_changed_at: Option<Instant>,
    clipboard: Option<String>,

    server: ServerHandle,
    theme_watcher: theme::ThemeWatcher,
    monitor: monitor::MonitorHandle,
    model_index: models::ModelIndex,
}

impl App {
    pub fn new() -> io::Result<Self> {
        let server_bin = server::locate_server();
        let server_found = server_bin.available;
        let server = ServerHandle::start()?;
        let monitor = monitor::MonitorHandle::start()?;
        let theme_watcher = theme::ThemeWatcher::start();
        let theme = theme_watcher.palette();
        let model_index = models::ModelIndex::start();
        let local_ip = detect_local_ip();
        let settings = config::Settings::load();
        let restored = settings.is_some();
        let settings = settings.unwrap_or_default();
        let path_cursor = settings.model_path.chars().count();
        let host_cursor = settings.host.chars().count();

        let mut app = Self {
            model_path: settings.model_path.clone(),
            host: settings.host.clone(),
            ngl: settings.ngl,
            n_cpu_moe: settings.n_cpu_moe,
            context: settings.context,
            threads: settings.threads,
            port: settings.port,
            flash_attn: settings.flash_attn,
            no_reasoning: settings.no_reasoning,
            command_override: settings.command.clone(),
            command_edit: None,
            command_cursor: 0,

            focus: 0,
            path_cursor,
            host_cursor,
            suggestions: Vec::new(),
            suggestion_index: 0,
            suggestions_dismissed: false,
            hover: None,
            hits: Vec::with_capacity(24),
            log_area: Rect::default(),

            logs: VecDeque::with_capacity(256),
            log_scroll: 0,

            phase: ServerPhase::Stopped,
            pid: None,
            started_at: None,
            metrics: None,
            hist_cpu: VecDeque::with_capacity(HISTORY_LEN),
            hist_ram: VecDeque::with_capacity(HISTORY_LEN),
            hist_swap: VecDeque::with_capacity(HISTORY_LEN),
            hist_vram: VecDeque::with_capacity(HISTORY_LEN),
            hist_temp: VecDeque::with_capacity(HISTORY_LEN),

            server_bin,
            server_found,
            local_ip,
            theme,
            dirty: true,
            quit: false,

            settings_dirty: false,
            settings_changed_at: None,
            clipboard: None,

            server,
            theme_watcher,
            monitor,
            model_index,
        };

        app.push_log(
            LogKind::Info,
            "Добро пожаловать! Шаг 1: начни вводить имя модели — панель найдёт .gguf. Шаг 2: проверь настройки. Шаг 3: нажми F5.",
        );
        if restored {
            let path = config::config_path()
                .map(|path| models::short_path(&path))
                .unwrap_or_else(|| "settings.toml".to_owned());
            app.push_log(
                LogKind::Info,
                format!("Последние настройки восстановлены из {path}."),
            );
        }
        if let Some(command) = app.command_override.clone() {
            if app.sync_from_command(&command) {
                app.mark_settings_dirty();
            }
        }
        if app.theme_watcher.loaded() {
            app.push_log(
                LogKind::Info,
                format!(
                    "Тема Omarchy: {}.",
                    app.theme_watcher.name().unwrap_or("без имени")
                ),
            );
        } else {
            app.push_log(
                LogKind::Warn,
                "Тема Omarchy не найдена — используется встроенная палитра.",
            );
        }
        if !app.theme_watcher.signals_active() {
            app.push_log(
                LogKind::Warn,
                "Не удалось подписаться на сигналы темы. Палитра будет проверяться раз в секунду.",
            );
        }
        if app.server_found {
            app.push_log(
                LogKind::Info,
                format!("Сервер llama.cpp найден: {}", app.server_bin.display()),
            );
        } else {
            app.push_log(
                LogKind::Warn,
                "llama.cpp не найден. Установи llama.cpp (llama-server или unified llama) либо задай LLAMA_SERVER_BIN=/полный/путь и перезапусти панель.",
            );
        }
        if port_in_use(app.host.trim(), app.port) {
            app.push_log(
                LogKind::Warn,
                format!(
                    "Порт {} уже занят — при запуске выбери другой в поле «Порт (--port)» или останови старый llama-server.",
                    app.port
                ),
            );
        }

        Ok(app)
    }

    pub fn focused(&self) -> Item {
        FOCUS_ORDER[self.focus.min(FOCUS_ORDER.len() - 1)]
    }

    pub fn focus_item(&mut self, item: Item) {
        if let Some(index) = FOCUS_ORDER.iter().position(|candidate| *candidate == item) {
            self.focus = index;
            self.dirty = true;
            self.on_focus_changed();
        }
    }

    pub fn push_log(&mut self, kind: LogKind, text: impl Into<String>) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(LogLine { kind, text });
        self.dirty = true;
    }

    fn focus_next(&mut self) {
        self.focus = (self.focus + 1) % FOCUS_ORDER.len();
        self.dirty = true;
        self.on_focus_changed();
    }

    fn focus_previous(&mut self) {
        self.focus = (self.focus + FOCUS_ORDER.len() - 1) % FOCUS_ORDER.len();
        self.dirty = true;
        self.on_focus_changed();
    }

    fn on_focus_changed(&mut self) {
        if self.focused() == Item::Path {
            self.suggestions_dismissed = false;
            self.refresh_suggestions();
        } else {
            self.suggestions_dismissed = true;
        }
    }

    /// Открыт ли список найденных моделей под полем пути.
    pub fn suggestions_visible(&self) -> bool {
        self.focused() == Item::Path
            && !self.suggestions_dismissed
            && !self.model_path.trim().is_empty()
    }

    pub fn model_index_loading(&self) -> bool {
        self.model_index.loading()
    }

    fn refresh_suggestions(&mut self) {
        self.suggestions = models::search(self.model_index.files(), &self.model_path);
        if self.suggestions.is_empty() {
            self.suggestion_index = 0;
        } else {
            self.suggestion_index = self.suggestion_index.min(self.suggestions.len() - 1);
        }
        self.dirty = true;
    }

    fn accept_suggestion(&mut self, index: usize) {
        let Some(path) = self.suggestions.get(index) else {
            return;
        };
        self.model_path = path.to_string_lossy().into_owned();
        self.path_cursor = self.model_path.chars().count();
        self.suggestions_dismissed = true;
        self.dirty = true;
        self.sync_command_with_field(Item::Path);
        self.mark_settings_dirty();
    }

    fn after_text_edit(&mut self) {
        let item = self.focused();
        if item == Item::Path {
            self.suggestions_dismissed = false;
            self.refresh_suggestions();
        }
        self.sync_command_with_field(item);
        self.mark_settings_dirty();
    }

    fn mark_settings_dirty(&mut self) {
        self.settings_dirty = true;
        self.settings_changed_at = Some(Instant::now());
    }

    fn settings_snapshot(&self) -> config::Settings {
        config::Settings {
            model_path: self.model_path.clone(),
            host: self.host.clone(),
            port: self.port,
            ngl: self.ngl,
            n_cpu_moe: self.n_cpu_moe,
            context: self.context,
            threads: self.threads,
            flash_attn: self.flash_attn,
            no_reasoning: self.no_reasoning,
            command: self.command_override.clone(),
        }
    }

    fn save_settings(&mut self) {
        if !self.settings_dirty {
            return;
        }
        if let Err(error) = self.settings_snapshot().save() {
            self.push_log(
                LogKind::Warn,
                format!("Не удалось сохранить настройки: {error}"),
            );
        }
        self.settings_dirty = false;
        self.settings_changed_at = None;
    }

    fn copy_logs(&mut self) {
        if self.logs.is_empty() {
            self.push_log(LogKind::Warn, "Логов пока нет — копировать нечего.");
            return;
        }
        let lines: Vec<&str> = self.logs.iter().map(|line| line.text.as_str()).collect();
        self.clipboard = Some(lines.join("\n"));
    }

    fn open_command_editor(&mut self) {
        let text = self
            .command_override
            .clone()
            .unwrap_or_else(|| self.command_preview());
        self.command_cursor = text.chars().count();
        self.command_edit = Some(text);
        self.dirty = true;
    }

    fn apply_command_edit(&mut self) {
        let Some(text) = self.command_edit.take() else {
            return;
        };
        let text = text.trim().to_owned();
        let manual = !text.is_empty();
        if manual {
            self.sync_from_command(&text);
        }
        self.command_override = if manual { Some(text) } else { None };
        self.mark_settings_dirty();
        self.dirty = true;
        self.push_log(
            LogKind::Info,
            if manual {
                "Команда запуска задана вручную (F8 — изменить, Ctrl+U — сбросить)."
            } else {
                "Команда запуска снова собирается автоматически из полей."
            },
        );
    }

    /// Переносит параметры из ручной команды в поля панели, чтобы адрес,
    /// порт и галочки в интерфейсе совпадали с тем, что реально запускается.
    /// Возвращает `true`, если хотя бы одно поле изменилось.
    fn sync_from_command(&mut self, command: &str) -> bool {
        let parsed = parse_command_settings(command);
        let mut updates: Vec<String> = Vec::new();

        if let Some(path) = parsed.model_path {
            if self.model_path != path {
                self.model_path = path;
                self.path_cursor = self.model_path.chars().count();
                self.suggestions_dismissed = true;
                updates.push("модель".to_owned());
            }
        }
        if let Some(host) = parsed.host {
            if self.host != host {
                self.host = host;
                self.host_cursor = self.host.chars().count();
                updates.push(format!("адрес {}", self.host));
            }
        }
        if let Some(port) = parsed.port {
            if self.port != port {
                self.port = port;
                updates.push(format!("порт {port}"));
            }
        }
        if let Some(ngl) = parsed.ngl {
            if self.ngl != ngl {
                self.ngl = ngl;
                updates.push(format!("слоёв GPU {ngl}"));
            }
        }
        if let Some(layers) = parsed.n_cpu_moe {
            if self.n_cpu_moe != layers {
                self.n_cpu_moe = layers;
                updates.push(format!("экспертов MoE {layers}"));
            }
        }
        if let Some(context) = parsed.context {
            if self.context != context {
                self.context = context;
                updates.push(format!("контекст {context}"));
            }
        }
        if let Some(threads) = parsed.threads {
            if self.threads != threads {
                self.threads = threads;
                updates.push(format!("потоков {threads}"));
            }
        }
        if let Some(enabled) = parsed.flash_attn {
            if self.flash_attn != enabled {
                self.flash_attn = enabled;
                updates.push(format!(
                    "Flash Attention {}",
                    if enabled { "вкл" } else { "выкл" }
                ));
            }
        }
        if let Some(enabled) = parsed.no_reasoning {
            if self.no_reasoning != enabled {
                self.no_reasoning = enabled;
                updates.push(format!(
                    "без раздумий {}",
                    if enabled { "вкл" } else { "выкл" }
                ));
            }
        }

        if !updates.is_empty() {
            self.push_log(
                LogKind::Info,
                format!(
                    "Настройки синхронизированы с командой: {}.",
                    updates.join(", ")
                ),
            );
        }
        !updates.is_empty()
    }

    /// Обратная синхронизация: если включена ручная команда и это команда
    /// llama.cpp, обновляем в ней флаг изменённого поля, не трогая остальное.
    fn sync_command_with_field(&mut self, item: Item) {
        let Some(command) = self.command_override.clone() else {
            return;
        };
        let mut tokens = shell_words(&command);
        let Some(program) = tokens.first() else {
            return;
        };
        let program = program.rsplit('/').next().unwrap_or(program);
        if !program.contains("llama") {
            return;
        }

        let changed = match item {
            Item::Path => {
                set_flag_value(&mut tokens, &["--model", "-m"], "--model", &self.model_path);
                true
            }
            Item::Host | Item::Network => {
                set_flag_value(&mut tokens, &["--host"], "--host", &self.host);
                true
            }
            Item::Port => {
                set_flag_value(&mut tokens, &["--port"], "--port", &self.port.to_string());
                true
            }
            Item::Ngl => {
                set_flag_value(
                    &mut tokens,
                    &["-ngl", "--gpu-layers", "--n-gpu-layers"],
                    "-ngl",
                    &self.ngl.to_string(),
                );
                true
            }
            Item::NCpuMoe => {
                set_flag_value(
                    &mut tokens,
                    &["-ncmoe", "--n-cpu-moe"],
                    "--n-cpu-moe",
                    &self.n_cpu_moe.to_string(),
                );
                true
            }
            Item::Ctx => {
                set_flag_value(
                    &mut tokens,
                    &["-c", "--ctx-size"],
                    "-c",
                    &self.context.to_string(),
                );
                true
            }
            Item::Threads => {
                set_flag_value(
                    &mut tokens,
                    &["-t", "--threads"],
                    "-t",
                    &self.threads.to_string(),
                );
                true
            }
            Item::Flash => {
                set_flag_value(
                    &mut tokens,
                    &["-fa", "--flash-attn"],
                    "-fa",
                    if self.flash_attn { "on" } else { "off" },
                );
                true
            }
            Item::NoReasoning => {
                if self.no_reasoning {
                    set_flag_present(&mut tokens, "--no-reasoning-preserve");
                } else {
                    remove_flag(&mut tokens, "--no-reasoning-preserve");
                }
                true
            }
            Item::Start | Item::Stop | Item::Command => false,
        };

        if !changed {
            return;
        }
        let rendered = tokens
            .iter()
            .map(|token| shell_quote(token))
            .collect::<Vec<_>>()
            .join(" ");
        if rendered != command {
            self.command_override = Some(rendered);
        }
    }

    fn editor_insert(&mut self, text: &str) {
        let Some(edit) = self.command_edit.as_mut() else {
            return;
        };
        let count = edit.chars().count();
        let room = MAX_TEXT_CHARS.saturating_sub(count);
        for ch in text.chars().filter(|ch| !ch.is_control()).take(room) {
            let byte = char_to_byte(edit, self.command_cursor);
            edit.insert(byte, ch);
            self.command_cursor += 1;
        }
        self.dirty = true;
    }

    fn editor_backspace(&mut self) {
        let Some(edit) = self.command_edit.as_mut() else {
            return;
        };
        if self.command_cursor == 0 {
            return;
        }
        let start = char_to_byte(edit, self.command_cursor - 1);
        let end = char_to_byte(edit, self.command_cursor);
        edit.replace_range(start..end, "");
        self.command_cursor -= 1;
        self.dirty = true;
    }

    fn editor_delete(&mut self) {
        let Some(edit) = self.command_edit.as_mut() else {
            return;
        };
        if self.command_cursor >= edit.chars().count() {
            return;
        }
        let start = char_to_byte(edit, self.command_cursor);
        let end = char_to_byte(edit, self.command_cursor + 1);
        edit.replace_range(start..end, "");
        self.dirty = true;
    }

    fn editor_move(&mut self, direction: i32) {
        let Some(edit) = self.command_edit.as_ref() else {
            return;
        };
        let length = edit.chars().count();
        if direction < 0 {
            self.command_cursor = self.command_cursor.saturating_sub(1);
        } else {
            self.command_cursor = (self.command_cursor + 1).min(length);
        }
        self.dirty = true;
    }

    fn editor_move_to(&mut self, end: bool) {
        let Some(edit) = self.command_edit.as_ref() else {
            return;
        };
        self.command_cursor = if end { edit.chars().count() } else { 0 };
        self.dirty = true;
    }

    fn adjust(&mut self, item: Item, direction: i32) {
        let up = direction > 0;
        match item {
            Item::Ngl => {
                self.ngl = step_value(self.ngl, up, 1, 0, 999);
            }
            Item::NCpuMoe => {
                self.n_cpu_moe = step_value(self.n_cpu_moe, up, 1, 0, 999);
            }
            Item::Ctx => {
                self.context = step_value(self.context, up, 1_024, 512, 131_072);
            }
            Item::Threads => {
                self.threads = step_value(self.threads, up, 1, 1, 32);
            }
            Item::Port => {
                let port = step_value(u32::from(self.port), up, 1, 1024, 65_535);
                self.port = port as u16;
            }
            _ => return,
        }
        self.sync_command_with_field(item);
        self.dirty = true;
        self.mark_settings_dirty();
    }

    fn activate_focused(&mut self) {
        match self.focused() {
            Item::Flash => {
                self.flash_attn = !self.flash_attn;
                self.dirty = true;
                self.sync_command_with_field(Item::Flash);
                self.mark_settings_dirty();
            }
            Item::NoReasoning => {
                self.no_reasoning = !self.no_reasoning;
                self.dirty = true;
                self.sync_command_with_field(Item::NoReasoning);
                self.mark_settings_dirty();
            }
            Item::Network => self.toggle_network(),
            Item::Start => self.launch(),
            Item::Stop => self.stop(),
            Item::Command => self.open_command_editor(),
            Item::Path
            | Item::Host
            | Item::Ngl
            | Item::NCpuMoe
            | Item::Ctx
            | Item::Threads
            | Item::Port => {
                self.focus_next();
            }
        }
    }

    fn launch(&mut self) {
        if self.phase != ServerPhase::Stopped {
            self.push_log(
                LogKind::Warn,
                "Сервер уже запущен. Сначала останови его (F6).",
            );
            return;
        }

        let custom = self.command_override.clone();
        let manual = custom.as_deref().map(parse_command_settings);
        let ngl = manual
            .as_ref()
            .and_then(|parsed| parsed.ngl)
            .unwrap_or(self.ngl);

        // Второй llama-server на 8 ГБ VRAM почти гарантированно упадёт с
        // cudaMalloc out of memory. Лучше сказать об этом до запуска.
        let others = running_llama_servers();
        if !others.is_empty() {
            self.push_log(
                LogKind::Warn,
                format!(
                    "Уже запущен llama-server: {}. Он может занимать VRAM. Если запуск упадёт с cudaMalloc out of memory — останови его: systemctl --user stop llama-server или kill PID.",
                    others.join(", ")
                ),
            );
        }
        if ngl > 0 {
            if let Some(gpu) = self
                .metrics
                .as_ref()
                .and_then(|metrics| metrics.gpu.as_ref())
            {
                let free = gpu.vram_total.saturating_sub(gpu.vram_used);
                if gpu.vram_total > 0 && free < gpu.vram_total / 3 {
                    self.push_log(
                        LogKind::Warn,
                        format!(
                            "Свободно {} МБ VRAM из {} МБ. Для {} слоёв на GPU может не хватить — уменьши -ngl или освободи видеопамять.",
                            free / 1024 / 1024,
                            gpu.vram_total / 1024 / 1024,
                            ngl
                        ),
                    );
                }
            }
        }
        if let Some(port) = manual.as_ref().and_then(|parsed| parsed.port) {
            let host = manual
                .as_ref()
                .and_then(|parsed| parsed.host.as_deref())
                .unwrap_or_else(|| self.host.trim());
            if port_in_use(host, port) {
                self.push_log(
                    LogKind::Warn,
                    format!(
                        "Порт {port} уже занят — команда может не запуститься. Останови старый сервер или поменяй --port."
                    ),
                );
            }
        }

        let mut model_text = String::new();
        if custom.is_none() {
            let raw_path = self.model_path.trim();
            if raw_path.is_empty() {
                self.focus_item(Item::Path);
                self.push_log(
                    LogKind::Error,
                    "Не указан файл модели. Нажми на поле пути слева и вставь путь к .gguf.",
                );
                return;
            }

            let model = server::expand_tilde(raw_path);
            if !model.is_file() {
                self.focus_item(Item::Path);
                self.push_log(
                    LogKind::Error,
                    format!("Файл модели не найден: {}", model.display()),
                );
                return;
            }
            let is_gguf = model
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"));
            if !is_gguf {
                self.focus_item(Item::Path);
                self.push_log(
                    LogKind::Error,
                    "Файл должен иметь расширение .gguf. Проверь путь к модели.",
                );
                return;
            }

            if self.host.trim().is_empty() {
                self.focus_item(Item::Host);
                self.push_log(
                    LogKind::Error,
                    "Адрес сервера пустой. Впиши 0.0.0.0 или 127.0.0.1.",
                );
                return;
            }

            if port_in_use(self.host.trim(), self.port) {
                self.focus_item(Item::Port);
                self.push_log(
                    LogKind::Error,
                    format!(
                        "Порт {} уже занят — вероятно, работает другой llama-server. Останови его или выбери порт в поле «Порт (--port)».",
                        self.port
                    ),
                );
                return;
            }

            if !self.server_found {
                // Пользователь мог установить llama.cpp уже после запуска панели.
                let binary = server::locate_server();
                self.server_found = binary.available;
                self.server_bin = binary;
            }
            if !self.server_found {
                self.push_log(
                    LogKind::Error,
                    "llama.cpp не найден. Установи llama-server или unified llama либо задай LLAMA_SERVER_BIN и перезапусти панель.",
                );
                return;
            }

            model_text = model.to_string_lossy().into_owned();
        }

        let config = LaunchConfig {
            model_path: model_text,
            ngl: self.ngl,
            n_cpu_moe: self.n_cpu_moe,
            context: self.context,
            threads: self.threads,
            host: self.host.trim().to_owned(),
            port: self.port,
            flash_attn: self.flash_attn,
            no_reasoning_preserve: self.no_reasoning,
        };
        let command = custom
            .clone()
            .unwrap_or_else(|| config.display_command(&self.server_bin));

        self.logs.clear();
        self.log_scroll = 0;
        self.phase = ServerPhase::Starting;
        self.pid = None;
        self.started_at = None;
        self.dirty = true;

        self.push_log(
            LogKind::Info,
            if custom.is_some() {
                "Запускаю команду, заданную вручную…"
            } else {
                "Запускаю сервер llama.cpp с настройками из левой панели…"
            },
        );
        self.push_log(LogKind::Out, format!("$ {command}"));

        if !self.server.launch(config, self.server_bin.clone(), custom) {
            self.phase = ServerPhase::Stopped;
            self.push_log(
                LogKind::Error,
                "Управляющий поток сервера не отвечает. Перезапусти панель.",
            );
        }
    }

    fn stop(&mut self) {
        match self.phase {
            ServerPhase::Stopped => {
                self.push_log(LogKind::Warn, "Сервер уже остановлен.");
            }
            ServerPhase::Running | ServerPhase::Starting | ServerPhase::Stopping => {
                self.phase = ServerPhase::Stopping;
                self.dirty = true;
                if !self.server.stop() {
                    self.phase = ServerPhase::Stopped;
                    self.push_log(
                        LogKind::Error,
                        "Не удалось связаться с управляющим потоком сервера.",
                    );
                }
            }
        }
    }

    fn poll_background(&mut self) {
        // SIGUSR1/SIGUSR2/SIGWINCH: Omarchy сообщает о смене темы.
        // Даже если палитра не изменилась, сигнал повод перерисовать экран.
        let forced = self.theme_watcher.take_signal();
        if forced {
            self.dirty = true;
        }
        if let Some(palette) = self.theme_watcher.poll(forced) {
            self.theme = palette;
            self.dirty = true;
            let message = if self.theme_watcher.loaded() {
                let name = self
                    .theme_watcher
                    .name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "без имени".to_owned());
                format!("Тема Omarchy: {name}. Палитра обновлена.")
            } else {
                "Файл темы Omarchy недоступен — включена встроенная палитра.".to_owned()
            };
            self.push_log(LogKind::Info, message);
        }

        for _ in 0..512 {
            let Some(event) = self.server.try_event() else {
                break;
            };
            self.handle_server_event(event);
        }

        while let Some(metrics) = self.monitor.try_recv() {
            self.apply_metrics(metrics);
        }

        if self.model_index.poll() {
            self.refresh_suggestions();
            let count = self.model_index.files().len();
            if count == 0 {
                self.push_log(
                    LogKind::Warn,
                    "Модели .gguf в домашнем каталоге не найдены — вставь путь вручную.",
                );
            } else {
                self.push_log(
                    LogKind::Info,
                    format!("Поиск моделей: {count} .gguf в домашнем каталоге."),
                );
            }
        }

        if self.settings_dirty
            && self
                .settings_changed_at
                .is_some_and(|changed| changed.elapsed() >= Duration::from_millis(600))
        {
            self.save_settings();
        }
    }

    fn handle_server_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::Started { pid, command } => {
                self.phase = ServerPhase::Running;
                self.pid = Some(pid);
                self.started_at = Some(Instant::now());
                self.dirty = true;
                self.push_log(
                    LogKind::Info,
                    format!("Сервер запущен. PID {pid}. Команда: {command}"),
                );
                self.push_log(
                    LogKind::Info,
                    format!(
                        "Открой в браузере: {}. Остановить сервер: F6.",
                        self.browser_url()
                    ),
                );
            }
            ServerEvent::Log { stream, line } => {
                let kind = classify_server_log(stream, &line);
                self.push_log(kind, line);
            }
            ServerEvent::Exited {
                code,
                signal,
                success,
                runtime_secs,
                stopped,
            } => {
                self.phase = ServerPhase::Stopped;
                self.pid = None;
                self.started_at = None;
                self.dirty = true;

                let runtime = format_duration(runtime_secs);
                if stopped {
                    self.push_log(
                        LogKind::Info,
                        format!("Сервер остановлен (работал {runtime}). Память освобождена."),
                    );
                } else if success {
                    self.push_log(
                        LogKind::Info,
                        format!(
                            "Сервер завершился сам (код 0, работал {runtime}). Память освобождена."
                        ),
                    );
                } else {
                    let reason = match (code, signal) {
                        (Some(code), _) => format!("код {code}"),
                        (None, Some(9)) => "SIGKILL — вероятно, закончилась память".to_owned(),
                        (None, Some(signal)) => format!("сигнал {signal}"),
                        (None, None) => "причина неизвестна".to_owned(),
                    };
                    self.push_log(
                        LogKind::Error,
                        format!(
                            "llama-server неожиданно завершился ({reason}, работал {runtime})."
                        ),
                    );
                    self.push_log(
                        LogKind::Warn,
                        "Если это нехватка памяти: уменьши -ngl или -c и запусти снова. Подробности — в логах выше.",
                    );
                }
            }
            ServerEvent::Failed(error) => {
                self.phase = ServerPhase::Stopped;
                self.pid = None;
                self.started_at = None;
                self.dirty = true;
                self.push_log(
                    LogKind::Error,
                    format!("Не удалось запустить llama-server: {error}"),
                );
            }
            ServerEvent::Warning(warning) => {
                self.push_log(LogKind::Warn, warning);
            }
        }
    }

    fn apply_metrics(&mut self, metrics: Metrics) {
        let ram_pct = percent(metrics.ram_used, metrics.ram_total);
        let swap_pct = percent(metrics.swap_used, metrics.swap_total);
        let (vram_pct, temp) = metrics
            .gpu
            .as_ref()
            .map(|gpu| {
                (
                    percent(gpu.vram_used, gpu.vram_total),
                    gpu.temperature_c as f32,
                )
            })
            .unwrap_or((0.0, 0.0));

        push_history(&mut self.hist_cpu, metrics.cpu_percent);
        push_history(&mut self.hist_ram, ram_pct);
        push_history(&mut self.hist_swap, swap_pct);
        push_history(&mut self.hist_vram, vram_pct);
        push_history(&mut self.hist_temp, temp);

        self.metrics = Some(metrics);
        self.dirty = true;
    }

    fn active_text(&mut self) -> Option<(&mut String, &mut usize)> {
        match self.focused() {
            Item::Path => Some((&mut self.model_path, &mut self.path_cursor)),
            Item::Host => Some((&mut self.host, &mut self.host_cursor)),
            _ => None,
        }
    }

    fn insert_text(&mut self, text: &str) {
        let Some((value, cursor)) = self.active_text() else {
            return;
        };
        let count = value.chars().count();
        let room = MAX_TEXT_CHARS.saturating_sub(count);
        for ch in text.chars().filter(|ch| !ch.is_control()).take(room) {
            let byte = char_to_byte(value, *cursor);
            value.insert(byte, ch);
            *cursor += 1;
        }
        self.dirty = true;
        self.after_text_edit();
    }

    fn backspace(&mut self) {
        let Some((value, cursor)) = self.active_text() else {
            return;
        };
        if *cursor == 0 {
            return;
        }
        let start = char_to_byte(value, *cursor - 1);
        let end = char_to_byte(value, *cursor);
        value.replace_range(start..end, "");
        *cursor -= 1;
        self.dirty = true;
        self.after_text_edit();
    }

    fn delete_at_cursor(&mut self) {
        let Some((value, cursor)) = self.active_text() else {
            return;
        };
        if *cursor >= value.chars().count() {
            return;
        }
        let start = char_to_byte(value, *cursor);
        let end = char_to_byte(value, *cursor + 1);
        value.replace_range(start..end, "");
        self.dirty = true;
        self.after_text_edit();
    }

    fn clear_text(&mut self) {
        let Some((value, cursor)) = self.active_text() else {
            return;
        };
        value.clear();
        *cursor = 0;
        self.dirty = true;
        self.after_text_edit();
    }

    fn move_text_cursor(&mut self, direction: i32) {
        let Some((value, cursor)) = self.active_text() else {
            return;
        };
        let length = value.chars().count();
        if direction < 0 {
            *cursor = cursor.saturating_sub(1);
        } else {
            *cursor = (*cursor + 1).min(length);
        }
        self.dirty = true;
    }

    fn move_text_cursor_to(&mut self, end: bool) {
        let Some((value, cursor)) = self.active_text() else {
            return;
        };
        *cursor = if end { value.chars().count() } else { 0 };
        self.dirty = true;
    }

    fn scroll_logs(&mut self, delta: isize) {
        if delta > 0 {
            self.log_scroll = self.log_scroll.saturating_add(delta as usize);
        } else {
            self.log_scroll = self.log_scroll.saturating_sub((-delta) as usize);
        }
        self.dirty = true;
    }

    fn click(&mut self, target: HitTarget) {
        self.hover = Some(target);
        if let Some(item) = target.item() {
            self.focus_item(item);
        }

        if let Some((item, direction)) = target.step() {
            self.adjust(item, direction);
            return;
        }

        match target {
            HitTarget::Path => {
                self.path_cursor = self.model_path.chars().count();
                self.dirty = true;
            }
            HitTarget::Host => {
                self.host_cursor = self.host.chars().count();
                self.dirty = true;
            }
            HitTarget::Flash => {
                self.flash_attn = !self.flash_attn;
                self.dirty = true;
                self.sync_command_with_field(Item::Flash);
                self.mark_settings_dirty();
            }
            HitTarget::NoReasoning => {
                self.no_reasoning = !self.no_reasoning;
                self.dirty = true;
                self.sync_command_with_field(Item::NoReasoning);
                self.mark_settings_dirty();
            }
            HitTarget::Network => self.toggle_network(),
            HitTarget::OpenBrowser => {
                let url = self.browser_url();
                self.open_url(url);
            }
            HitTarget::OpenPhone => {
                if let Some(url) = self.phone_url() {
                    self.open_url(url);
                }
            }
            HitTarget::Start => self.launch(),
            HitTarget::Stop => self.stop(),
            HitTarget::Command => self.open_command_editor(),
            HitTarget::CopyLogs => self.copy_logs(),
            HitTarget::Suggestion(index) => {
                self.suggestion_index = index;
                self.accept_suggestion(index);
            }
            HitTarget::Ngl
            | HitTarget::NglMinus
            | HitTarget::NglPlus
            | HitTarget::NCpuMoe
            | HitTarget::NCpuMoeMinus
            | HitTarget::NCpuMoePlus
            | HitTarget::Ctx
            | HitTarget::CtxMinus
            | HitTarget::CtxPlus
            | HitTarget::Threads
            | HitTarget::ThreadsMinus
            | HitTarget::ThreadsPlus
            | HitTarget::Port
            | HitTarget::PortMinus
            | HitTarget::PortPlus
            | HitTarget::Cpu
            | HitTarget::Ram
            | HitTarget::Swap
            | HitTarget::Gpu
            | HitTarget::Vram
            | HitTarget::Temp => {}
        }
        self.dirty = true;
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if control && matches!(key.code, KeyCode::Char('q' | 'Q' | 'c' | 'C')) {
            self.quit = true;
            return;
        }
        if matches!(key.code, KeyCode::F(10)) {
            self.quit = true;
            return;
        }

        if self.command_edit.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.command_edit = None;
                    self.dirty = true;
                }
                KeyCode::Enter => self.apply_command_edit(),
                KeyCode::Backspace => self.editor_backspace(),
                KeyCode::Delete => self.editor_delete(),
                KeyCode::Left => self.editor_move(-1),
                KeyCode::Right => self.editor_move(1),
                KeyCode::Home => self.editor_move_to(false),
                KeyCode::End => self.editor_move_to(true),
                KeyCode::Char('u' | 'U') if control => {
                    if let Some(edit) = self.command_edit.as_mut() {
                        edit.clear();
                    }
                    self.command_cursor = 0;
                    self.dirty = true;
                }
                KeyCode::Char(ch) if !control && !alt => {
                    self.editor_insert(&ch.to_string());
                }
                _ => {}
            }
            return;
        }
        if matches!(key.code, KeyCode::F(7)) {
            self.copy_logs();
            return;
        }
        if matches!(key.code, KeyCode::F(8)) {
            self.open_command_editor();
            return;
        }
        if matches!(key.code, KeyCode::F(5)) {
            self.launch();
            return;
        }
        if matches!(key.code, KeyCode::F(6)) {
            self.stop();
            return;
        }

        if self.suggestions_visible() {
            match key.code {
                KeyCode::Esc => {
                    self.suggestions_dismissed = true;
                    self.dirty = true;
                    return;
                }
                KeyCode::Down if !self.suggestions.is_empty() => {
                    if self.suggestion_index + 1 < self.suggestions.len() {
                        self.suggestion_index += 1;
                        self.dirty = true;
                    }
                    return;
                }
                KeyCode::Up if !self.suggestions.is_empty() => {
                    self.suggestion_index = self.suggestion_index.saturating_sub(1);
                    self.dirty = true;
                    return;
                }
                KeyCode::Enter if !self.suggestions.is_empty() => {
                    self.accept_suggestion(self.suggestion_index);
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Tab => self.focus_next(),
            KeyCode::BackTab => self.focus_previous(),
            KeyCode::Up => self.focus_previous(),
            KeyCode::Down => self.focus_next(),
            KeyCode::PageUp => self.scroll_logs(8),
            KeyCode::PageDown => self.scroll_logs(-8),
            KeyCode::Home if self.focused().is_text() => self.move_text_cursor_to(false),
            KeyCode::End if self.focused().is_text() => self.move_text_cursor_to(true),
            KeyCode::Enter => self.activate_focused(),
            KeyCode::Backspace if self.focused().is_text() => {
                if control {
                    self.clear_text();
                } else {
                    self.backspace();
                }
            }
            KeyCode::Delete if self.focused().is_text() => self.delete_at_cursor(),
            KeyCode::Left if self.focused().is_text() => self.move_text_cursor(-1),
            KeyCode::Right if self.focused().is_text() => self.move_text_cursor(1),
            KeyCode::Left if self.focused().is_numeric() => self.adjust(self.focused(), -1),
            KeyCode::Right if self.focused().is_numeric() => self.adjust(self.focused(), 1),
            KeyCode::Char('u' | 'U') if control && self.focused().is_text() => self.clear_text(),
            KeyCode::Char(ch) if !control && !alt => {
                if self.focused().is_text() {
                    self.insert_text(&ch.to_string());
                } else if self.focused().is_numeric() && matches!(ch, '+' | '=' | '-') {
                    let direction = if ch == '-' { -1 } else { 1 };
                    self.adjust(self.focused(), direction);
                } else if ch == ' ' {
                    self.activate_focused();
                }
            }
            _ => {}
        }
    }

    fn handle_paste(&mut self, text: String) {
        if self.command_edit.is_some() {
            self.editor_insert(&text);
            return;
        }
        if !self.focused().is_text() {
            return;
        }
        let trimmed = text.trim();
        let cleaned = if trimmed.len() >= 2 {
            let bytes = trimmed.as_bytes();
            let quoted = (bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'')
                || (bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"');
            if quoted {
                &trimmed[1..trimmed.len() - 1]
            } else {
                trimmed
            }
        } else {
            trimmed
        };
        self.insert_text(cleaned);
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let target = self
            .hits
            .iter()
            .rev()
            .find(|hitbox| rect_contains(hitbox.rect, mouse.column, mouse.row))
            .map(|hitbox| hitbox.target);

        match mouse.kind {
            MouseEventKind::Moved => {
                if self.hover != target {
                    self.hover = target;
                    self.dirty = true;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.hover != target {
                    self.hover = target;
                    self.dirty = true;
                }
                if let Some(target) = target {
                    self.click(target);
                }
            }
            MouseEventKind::ScrollUp if rect_contains(self.log_area, mouse.column, mouse.row) => {
                self.scroll_logs(3);
            }
            MouseEventKind::ScrollDown if rect_contains(self.log_area, mouse.column, mouse.row) => {
                self.scroll_logs(-3);
            }
            _ => {}
        }
    }

    pub fn command_preview(&self) -> String {
        if let Some(custom) = &self.command_override {
            return custom.clone();
        }
        let model = if self.model_path.trim().is_empty() {
            "<путь-к-модели>.gguf".to_owned()
        } else {
            server::expand_tilde(self.model_path.trim())
                .to_string_lossy()
                .into_owned()
        };
        let host = if self.host.trim().is_empty() {
            "<адрес>"
        } else {
            self.host.trim()
        };
        let config = LaunchConfig {
            model_path: model,
            ngl: self.ngl,
            n_cpu_moe: self.n_cpu_moe,
            context: self.context,
            threads: self.threads,
            host: host.to_owned(),
            port: self.port,
            flash_attn: self.flash_attn,
            no_reasoning_preserve: self.no_reasoning,
        };
        config.display_command(&self.server_bin)
    }

    pub fn browser_url(&self) -> String {
        let host = self.host.trim();
        let display_host = match host {
            "" | "0.0.0.0" => "127.0.0.1",
            "::" | "[::]" => "[::1]",
            other => other,
        };
        http_url(display_host, self.port)
    }

    pub fn phone_url(&self) -> Option<String> {
        if self.host.trim() == "0.0.0.0" || self.host.trim() == "::" {
            return self.local_ip.as_deref().map(|ip| http_url(ip, self.port));
        }
        None
    }

    /// Сервер открыт для других устройств в локальной сети.
    pub fn network_open(&self) -> bool {
        matches!(self.host.trim(), "0.0.0.0" | "::")
    }

    fn toggle_network(&mut self) {
        if self.network_open() {
            self.host = "127.0.0.1".to_owned();
            self.push_log(
                LogKind::Info,
                "Доступ с телефона выключен: сервер будет слушать только 127.0.0.1. Изменение применится после перезапуска (F6, затем F5).",
            );
        } else {
            self.host = "0.0.0.0".to_owned();
            match self.phone_url() {
                Some(url) => self.push_log(
                    LogKind::Info,
                    format!(
                        "Доступ с телефона включён: открой на телефоне {url}, если он в той же Wi-Fi. Сервер перезапусти через F6 и F5."
                    ),
                ),
                None => self.push_log(
                    LogKind::Warn,
                    "Доступ с телефона включён (0.0.0.0), но локальный IP не определён. Проверь подключение к Wi-Fi и посмотри адрес через `ip -4 addr`.",
                ),
            }
            if let Some((name, port)) = self.firewall_hint() {
                self.push_log(
                    LogKind::Warn,
                    format!(
                        "Если телефон не подключается, разреши порт {port} в firewall: sudo ufw allow {port}/tcp (сейчас активен {name})."
                    ),
                );
            }
        }
        self.host_cursor = self.host.chars().count();
        self.sync_command_with_field(Item::Host);
        self.mark_settings_dirty();
        self.dirty = true;
    }

    /// Подсказывает про ufw только когда он действительно включён.
    fn firewall_hint(&self) -> Option<(&'static str, u16)> {
        let output = Command::new("ufw").arg("status").output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        if text.contains("Status: active") {
            Some(("ufw", self.port))
        } else {
            None
        }
    }

    fn open_url(&mut self, url: String) {
        match open_in_browser(&url) {
            Ok(()) => self.push_log(LogKind::Info, format!("Открываю в браузере: {url}")),
            Err(error) => self.push_log(
                LogKind::Warn,
                format!("Не удалось открыть браузер ({error}). Ссылка: {url}"),
            ),
        }
        self.dirty = true;
    }

    pub fn uptime(&self) -> Option<Duration> {
        self.started_at.map(|started| started.elapsed())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct CommandSettings {
    model_path: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    ngl: Option<u32>,
    n_cpu_moe: Option<u32>,
    context: Option<u32>,
    threads: Option<u32>,
    flash_attn: Option<bool>,
    no_reasoning: Option<bool>,
}

/// Разбирает ручную команду и вытаскивает из неё знакомые панели флаги.
/// Неизвестные аргументы и произвольный shell-код просто игнорируются.
fn parse_command_settings(command: &str) -> CommandSettings {
    let tokens = shell_words(command);
    let mut settings = CommandSettings::default();
    let mut index = 0;

    while index < tokens.len() {
        let token = &tokens[index];
        let (name, inline) = match token.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value)),
            _ => (token.as_str(), None),
        };

        match name {
            "-m" | "--model" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    settings.model_path = Some(value);
                    index = used;
                }
            }
            "-ngl" | "--gpu-layers" | "--n-gpu-layers" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    if let Ok(ngl) = value.parse() {
                        settings.ngl = Some(ngl);
                        index = used;
                    }
                }
            }
            "-ncmoe" | "--n-cpu-moe" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    if let Ok(layers) = value.parse() {
                        settings.n_cpu_moe = Some(layers);
                        index = used;
                    }
                }
            }
            "-c" | "--ctx-size" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    if let Ok(context) = value.parse() {
                        settings.context = Some(context);
                        index = used;
                    }
                }
            }
            "-t" | "--threads" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    if let Ok(threads) = value.parse() {
                        settings.threads = Some(threads);
                        index = used;
                    }
                }
            }
            "--host" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    settings.host = Some(value);
                    index = used;
                }
            }
            "--port" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    if let Ok(port) = value.parse() {
                        settings.port = Some(port);
                        index = used;
                    }
                }
            }
            "-fa" | "--flash-attn" => {
                if let Some((value, used)) = command_argument(&tokens, index, inline) {
                    if let Some(enabled) = switch_value(&value) {
                        settings.flash_attn = Some(enabled);
                        index = used;
                    }
                }
            }
            "--no-reasoning-preserve" => settings.no_reasoning = Some(true),
            "--reasoning-preserve" => settings.no_reasoning = Some(false),
            _ => {}
        }

        index += 1;
    }

    settings
}

fn command_argument(
    tokens: &[String],
    index: usize,
    inline: Option<&str>,
) -> Option<(String, usize)> {
    if let Some(value) = inline {
        return Some((value.to_owned(), index));
    }
    tokens
        .get(index + 1)
        .map(|value| (value.clone(), index + 1))
}

/// Меняет значение первого найденного флага. Если флага нет, добавляет его
/// в конец команды.
fn set_flag_value(tokens: &mut Vec<String>, names: &[&str], fallback: &str, value: &str) {
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index].clone();
        let (name, inline) = match token.split_once('=') {
            Some((name, _)) if name.starts_with('-') => (name, true),
            _ => (token.as_str(), false),
        };
        if names.contains(&name) {
            if inline {
                tokens[index] = format!("{name}={value}");
            } else if index + 1 < tokens.len() {
                tokens[index + 1] = value.to_owned();
            } else {
                tokens.push(value.to_owned());
            }
            return;
        }
        index += 1;
    }

    tokens.push(fallback.to_owned());
    tokens.push(value.to_owned());
}

fn set_flag_present(tokens: &mut Vec<String>, flag: &str) {
    let prefix = format!("{flag}=");
    if !tokens
        .iter()
        .any(|token| token == flag || token.starts_with(&prefix))
    {
        tokens.push(flag.to_owned());
    }
}

fn remove_flag(tokens: &mut Vec<String>, flag: &str) {
    let prefix = format!("{flag}=");
    tokens.retain(|token| token != flag && !token.starts_with(&prefix));
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    // Оставляем без кавычек только символы, безопасные для sh. Скобки, `$`,
    // `*`, `;`, `|` и прочая пунктуация должна попасть в кавычки, иначе
    // команда сломается при повторном запуске через `sh -c`.
    let safe = value.chars().all(|ch| {
        ch.is_alphanumeric()
            || matches!(
                ch,
                '_' | '-' | '.' | '/' | ':' | '=' | ',' | '@' | '%' | '+' | '~'
            )
    });
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn switch_value(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// Минимальный разбор shell-строки: кавычки, пробелы и экранирование.
/// Переменные и подстановки не раскрываются — панель только читает флаги.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_word = false;
    let mut chars = command.chars();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                has_word = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                has_word = true;
            }
            '\\' if !in_single => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    has_word = true;
                }
            }
            whitespace if whitespace.is_whitespace() && !in_single && !in_double => {
                if has_word {
                    words.push(std::mem::take(&mut current));
                    has_word = false;
                }
            }
            other => {
                current.push(other);
                has_word = true;
            }
        }
    }

    if has_word {
        words.push(current);
    }
    words
}

fn step_value(value: u32, up: bool, step: u32, min: u32, max: u32) -> u32 {
    if up {
        value.saturating_add(step).min(max)
    } else {
        value.saturating_sub(step).max(min)
    }
}

fn percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

fn push_history(history: &mut VecDeque<f32>, value: f32) {
    if history.len() >= HISTORY_LEN {
        history.pop_front();
    }
    history.push_back(value);
}

fn char_to_byte(value: &str, char_index: usize) -> usize {
    value
        .char_indices()
        .nth(char_index)
        .map(|(byte_index, _)| byte_index)
        .unwrap_or(value.len())
}

fn classify_server_log(stream: LogStream, line: &str) -> LogKind {
    if stream == LogStream::System {
        return LogKind::Info;
    }

    let lower = line.to_lowercase();
    if [
        "error",
        "failed",
        "failure",
        "out of memory",
        "oom",
        "panic",
        "abort",
        "cuda error",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        LogKind::Error
    } else if ["warning", "warn", "deprecated"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        LogKind::Warn
    } else if stream == LogStream::Stdout {
        LogKind::Out
    } else {
        LogKind::Err
    }
}

/// Открывает ссылку в браузере, не блокируя интерфейс панели.
/// Сначала пробуем Omarchy, затем обычные xdg-open и gio.
fn open_in_browser(url: &str) -> Result<(), String> {
    let candidates: [(&str, Vec<&str>); 3] = [
        ("omarchy-launch-browser", vec![url]),
        ("xdg-open", vec![url]),
        ("gio", vec!["open", url]),
    ];
    let mut errors = Vec::new();
    for (program, args) in candidates {
        match Command::new(program)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => return Ok(()),
            Err(error) => errors.push(format!("{program}: {error}")),
        }
    }
    Err(errors.join("; "))
}

fn http_url(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

/// Проверяет, слушает ли кто-то порт. Соединение вместо bind: не мешает
/// TIME_WAIT после остановки собственного сервера.
fn running_llama_servers() -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    let own_pid = std::process::id();

    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        let dir = entry.path();
        let Ok(cmdline) = std::fs::read(dir.join("cmdline")) else {
            continue;
        };
        if cmdline.is_empty() {
            continue;
        }
        let args: Vec<String> = cmdline
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        let Some(program) = args.first() else {
            continue;
        };
        let name = program.rsplit('/').next().unwrap_or(program);
        let is_server = name == "llama-server"
            || (name == "llama" && args.iter().skip(1).any(|arg| arg == "serve"));
        if !is_server {
            continue;
        }

        let unit = std::fs::read_to_string(dir.join("cgroup"))
            .ok()
            .and_then(|text| {
                text.lines().find_map(|line| {
                    line.rsplit('/')
                        .next()
                        .filter(|unit| unit.ends_with(".service"))
                        .map(str::to_owned)
                })
            });
        found.push(match unit {
            Some(unit) => format!("PID {pid} ({unit})"),
            None => format!("PID {pid}"),
        });
    }

    found.sort();
    found.dedup();
    found
}

fn port_in_use(host: &str, port: u16) -> bool {
    let target = match host {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "::1",
        other => other,
    };
    let Ok(addresses) = (target, port).to_socket_addrs() else {
        return false;
    };
    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, Duration::from_millis(150)).is_ok())
}

fn detect_local_ip() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // UDP-connect не отправляет пакеты, но помогает узнать адрес локального интерфейса.
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        None
    } else {
        Some(ip.to_string())
    }
}

pub(crate) fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn copy_to_clipboard(text: &str) -> Result<&'static str, String> {
    let tools: [(&str, &[&str]); 3] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    for (program, args) in tools {
        if matches!(write_to_tool(program, args, text), Ok(true)) {
            return Ok(program);
        }
    }

    // Последний шанс — OSC 52: его понимают почти все современные терминалы.
    // Работает даже без X11/Wayland и без установленных утилит.
    let encoded = base64(text.as_bytes());
    let mut stdout = io::stdout().lock();
    write!(stdout, "\x1b]52;c;{encoded}\x07")
        .and_then(|()| stdout.flush())
        .map_err(|error| format!("OSC 52: {error}"))?;
    Ok("OSC 52")
}

fn write_to_tool(program: &str, args: &[&str], text: &str) -> io::Result<bool> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    Ok(child.wait()?.success())
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or(0);
        let c = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(a >> 2) as usize] as char);
        out.push(TABLE[(((a & 0b11) << 4) | (b >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b & 0b1111) << 2) | (c >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(c & 0b11_1111) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
}

fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> io::Result<()> {
    while !app.quit {
        app.poll_background();

        if app.dirty {
            terminal.draw(|frame| ui::draw(frame, app))?;
            app.dirty = false;
        }

        if event::poll(Duration::from_millis(200))? {
            match event::read()? {
                Event::Key(key) => app.handle_key(key),
                Event::Mouse(mouse) => app.handle_mouse(mouse),
                Event::Paste(text) => app.handle_paste(text),
                Event::Resize(_, _) => app.dirty = true,
                _ => {}
            }
        }

        if let Some(text) = app.clipboard.take() {
            let result = copy_to_clipboard(&text);
            let count = text.lines().count();
            match result {
                Ok(method) => app.push_log(
                    LogKind::Info,
                    format!("Скопировано строк лога: {count} ({method})."),
                ),
                Err(error) => app.push_log(
                    LogKind::Warn,
                    format!("Не удалось скопировать логи: {error}"),
                ),
            }
            app.dirty = true;
        }
    }
    app.save_settings();
    Ok(())
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) {
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = terminal.show_cursor();
}

fn install_panic_hook() {
    let original_hook = panic::take_hook();
    panic::set_hook(Box::new(move |panic_info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        original_hook(panic_info);
    }));
}

fn run_app() -> io::Result<()> {
    install_panic_hook();
    enable_raw_mode()?;

    let mut stdout = io::stdout();
    if let Err(error) = execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    ) {
        let _ = disable_raw_mode();
        return Err(error);
    }

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(terminal) => terminal,
        Err(error) => {
            let _ = disable_raw_mode();
            let _ = execute!(
                io::stdout(),
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            return Err(error);
        }
    };
    if let Err(error) = terminal.clear() {
        restore_terminal(&mut terminal);
        return Err(error);
    }

    let mut app = match App::new() {
        Ok(app) => app,
        Err(error) => {
            restore_terminal(&mut terminal);
            return Err(error);
        }
    };

    let result = run(&mut terminal, &mut app);

    // Сначала возвращаем терминал, потом ждём корректного завершения сервера.
    restore_terminal(&mut terminal);
    drop(app);

    result
}

fn main() {
    if let Err(error) = run_app() {
        eprintln!("Ошибка llama-tui: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_matches_rfc_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn base64_handles_cyrillic_and_newlines() {
        assert_eq!(base64("Привет\n".as_bytes()), "0J/RgNC40LLQtdGCCg==");
    }

    #[test]
    fn parses_manual_llama_command() {
        let parsed = super::parse_command_settings(
            "llama serve --model '/home/bl/ai mod/Qwen.gguf' -ngl 12 --n-cpu-moe 90 \
             -c 4096 -t 8 --host 0.0.0.0 --port=9951 -fa on --no-reasoning-preserve",
        );
        assert_eq!(
            parsed.model_path.as_deref(),
            Some("/home/bl/ai mod/Qwen.gguf")
        );
        assert_eq!(parsed.ngl, Some(12));
        assert_eq!(parsed.n_cpu_moe, Some(90));
        assert_eq!(parsed.context, Some(4096));
        assert_eq!(parsed.threads, Some(8));
        assert_eq!(parsed.host.as_deref(), Some("0.0.0.0"));
        assert_eq!(parsed.port, Some(9951));
        assert_eq!(parsed.flash_attn, Some(true));
        assert_eq!(parsed.no_reasoning, Some(true));
    }

    #[test]
    fn parses_short_flags_and_escaped_spaces() {
        let parsed = super::parse_command_settings(
            "llama serve -m /home/bl/ai\\ mod/Qwen.gguf -c 2048 -fa off --reasoning-preserve",
        );
        assert_eq!(
            parsed.model_path.as_deref(),
            Some("/home/bl/ai mod/Qwen.gguf")
        );
        assert_eq!(parsed.context, Some(2048));
        assert_eq!(parsed.flash_attn, Some(false));
        assert_eq!(parsed.no_reasoning, Some(false));
        assert_eq!(parsed.port, None);
    }

    #[test]
    fn ignores_commands_without_llama_flags() {
        let parsed = super::parse_command_settings("sleep 30");
        assert_eq!(parsed, super::CommandSettings::default());
    }

    #[test]
    fn rewrites_existing_flags_without_touching_other_arguments() {
        let mut tokens = super::shell_words(
            "llama serve --model old.gguf -ngl 12 --ctx-size 4096 --port=9951 --no-reasoning-preserve",
        );
        super::set_flag_value(&mut tokens, &["--port"], "--port", "9931");
        super::set_flag_value(&mut tokens, &["-ngl", "--n-gpu-layers"], "-ngl", "20");
        super::set_flag_value(&mut tokens, &["-t", "--threads"], "-t", "6");
        let rendered = tokens
            .iter()
            .map(|token| super::shell_quote(token))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            rendered,
            "llama serve --model old.gguf -ngl 20 --ctx-size 4096 --port=9931 --no-reasoning-preserve -t 6"
        );
    }

    #[test]
    fn quotes_paths_with_spaces_when_rendering() {
        assert_eq!(
            super::shell_quote("/home/bl/my model.gguf"),
            "'/home/bl/my model.gguf'"
        );
        assert_eq!(
            super::shell_quote("/home/bl/model.gguf"),
            "/home/bl/model.gguf"
        );
        assert_eq!(super::shell_quote("it's.gguf"), "'it'\\''s.gguf'");
        assert_eq!(
            super::shell_quote("/home/bl/ai_mod(loc)/model.gguf"),
            "'/home/bl/ai_mod(loc)/model.gguf'"
        );
    }
}
