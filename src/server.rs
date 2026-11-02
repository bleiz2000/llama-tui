//! Запуск, остановка и чтение логов `llama-server`.
//!
//! Модуль намеренно не использует async/ tokio: один управляющий поток,
//! два маленьких потока на stdout/stderr и обычные каналы std.

use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};

/// Сколько ждём после SIGINT, прежде чем отправить SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(4);

/// Ограничение на одну строку лога (защита от случайно огромного вывода).
const MAX_LOG_LINE_CHARS: usize = 1_000;

#[derive(Clone, Debug)]
pub struct LaunchConfig {
    pub model_path: String,
    pub ngl: u32,
    pub n_cpu_moe: u32,
    pub context: u32,
    pub threads: u32,
    pub host: String,
    pub port: u16,
    pub flash_attn: bool,
    pub no_reasoning_preserve: bool,
}

impl LaunchConfig {
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![
            "--model".to_owned(),
            self.model_path.clone(),
            "-ngl".to_owned(),
            self.ngl.to_string(),
            "--n-cpu-moe".to_owned(),
            self.n_cpu_moe.to_string(),
            "-c".to_owned(),
            self.context.to_string(),
            "-t".to_owned(),
            self.threads.to_string(),
            "--host".to_owned(),
            self.host.clone(),
            "--port".to_owned(),
            self.port.to_string(),
        ];

        if self.flash_attn {
            // Значение обязательно: иначе llama.cpp съест следующий флаг
            // как аргумент -fa и завершится с ошибкой.
            args.push("-fa".to_owned());
            args.push("on".to_owned());
        }
        if self.no_reasoning_preserve {
            args.push("--no-reasoning-preserve".to_owned());
        }
        args
    }

    pub fn display_command(&self, binary: &ServerBinary) -> String {
        let mut out = shell_quote(&binary.program);
        for prefix in &binary.prefix {
            out.push(' ');
            out.push_str(&shell_quote(prefix));
        }
        for arg in self.args() {
            out.push(' ');
            out.push_str(&shell_quote(&arg));
        }
        out
    }
}

/// Найденный бинарник llama.cpp.
///
/// Unified-сборка (`llama`) запускает сервер подкомандой `serve`, поэтому
/// кроме программы храним аргументы, которые идут перед флагами сервера.
#[derive(Clone, Debug)]
pub struct ServerBinary {
    pub program: String,
    pub prefix: Vec<String>,
    pub available: bool,
}

impl ServerBinary {
    fn new(program: impl Into<String>, prefix: Vec<String>, available: bool) -> Self {
        Self {
            program: program.into(),
            prefix,
            available,
        }
    }

    /// Человекочитаемое имя для логов и подсказок.
    pub fn display(&self) -> String {
        let mut out = self.program.clone();
        for prefix in &self.prefix {
            out.push(' ');
            out.push_str(prefix);
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug)]
pub enum ServerEvent {
    Started {
        pid: u32,
        command: String,
    },
    Log {
        stream: LogStream,
        line: String,
    },
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        success: bool,
        runtime_secs: u64,
        /// Остановку запросил пользователь (F6), а не аварийное завершение.
        stopped: bool,
    },
    Failed(String),
    Warning(String),
}

enum ServerCommand {
    Start {
        config: LaunchConfig,
        binary: ServerBinary,
        custom: Option<String>,
    },
    Stop,
    Shutdown,
}

/// Дешёвый в памяти интерфейс к управляющему потоку.
pub struct ServerHandle {
    commands: mpsc::Sender<ServerCommand>,
    events: Option<Receiver<ServerEvent>>,
    manager: Option<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn start() -> io::Result<Self> {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::sync_channel(512);

        let manager = thread::Builder::new()
            .name("llama-server-manager".to_owned())
            .spawn(move || manager_loop(command_rx, event_tx))?;

        Ok(Self {
            commands: command_tx,
            events: Some(event_rx),
            manager: Some(manager),
        })
    }

    /// Возвращает false, если управляющий поток уже завершился.
    pub fn launch(
        &self,
        config: LaunchConfig,
        binary: ServerBinary,
        custom: Option<String>,
    ) -> bool {
        self.commands
            .send(ServerCommand::Start {
                config,
                binary,
                custom,
            })
            .is_ok()
    }

    pub fn stop(&self) -> bool {
        self.commands.send(ServerCommand::Stop).is_ok()
    }

    pub fn try_event(&self) -> Option<ServerEvent> {
        self.events.as_ref()?.try_recv().ok()
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        // Сначала просим менеджер аккуратно завершить дочерний процесс.
        let _ = self.commands.send(ServerCommand::Shutdown);

        // Закрываем приёмник событий ДО join: если читающие потоки уже
        // заполнили канал, они не должны заблокировать остановку.
        self.events.take();

        if let Some(manager) = self.manager.take() {
            let _ = manager.join();
        }
    }
}

fn manager_loop(commands: Receiver<ServerCommand>, events: SyncSender<ServerEvent>) {
    let mut child: Option<Child> = None;
    let mut started_at: Option<Instant> = None;
    let mut stopping_since: Option<Instant> = None;
    let mut force_kill_sent = false;

    loop {
        match commands.recv_timeout(Duration::from_millis(100)) {
            Ok(ServerCommand::Start {
                config,
                binary,
                custom,
            }) => {
                if child.is_some() {
                    let _ = send_event(
                        &events,
                        ServerEvent::Warning(
                            "Сервер уже запущен. Сначала останови его (F6).".to_owned(),
                        ),
                    );
                    continue;
                }

                match spawn_server(&config, &binary, custom.as_deref()) {
                    Ok(mut spawned) => {
                        let pid = spawned.id();
                        let stdout = spawned.stdout.take();
                        let stderr = spawned.stderr.take();
                        let command = custom.unwrap_or_else(|| config.display_command(&binary));

                        if send_event(
                            &events,
                            ServerEvent::Started {
                                pid,
                                command: command.clone(),
                            },
                        )
                        .is_err()
                        {
                            terminate_child(&mut spawned);
                            return;
                        }

                        if let Some(stdout) = stdout {
                            if let Err(error) =
                                spawn_reader(stdout, LogStream::Stdout, events.clone(), pid)
                            {
                                let _ = send_event(
                                    &events,
                                    ServerEvent::Warning(format!(
                                        "Не удалось читать stdout: {error}"
                                    )),
                                );
                            }
                        }
                        if let Some(stderr) = stderr {
                            if let Err(error) =
                                spawn_reader(stderr, LogStream::Stderr, events.clone(), pid)
                            {
                                let _ = send_event(
                                    &events,
                                    ServerEvent::Warning(format!(
                                        "Не удалось читать stderr: {error}"
                                    )),
                                );
                            }
                        }

                        child = Some(spawned);
                        started_at = Some(Instant::now());
                        stopping_since = None;
                        force_kill_sent = false;
                    }
                    Err(error) => {
                        child = None;
                        started_at = None;
                        stopping_since = None;
                        let _ = send_event(&events, ServerEvent::Failed(error));
                    }
                }
            }
            Ok(ServerCommand::Stop) => {
                if let Some(running) = child.as_mut() {
                    if stopping_since.is_none() {
                        match signal_group(running, libc::SIGINT) {
                            Ok(()) => {
                                let _ = send_event(
                                    &events,
                                    ServerEvent::Log {
                                        stream: LogStream::System,
                                        line: "→ Отправляю SIGINT: аккуратно останавливаю сервер…"
                                            .to_owned(),
                                    },
                                );
                            }
                            Err(error) => {
                                let _ = send_event(
                                    &events,
                                    ServerEvent::Warning(format!(
                                        "Не удалось отправить SIGINT: {error}. Пробую завершить процесс."
                                    )),
                                );
                                let _ = running.kill();
                            }
                        }
                        stopping_since = Some(Instant::now());
                    }
                } else {
                    let _ = send_event(
                        &events,
                        ServerEvent::Warning("Сервер уже остановлен.".to_owned()),
                    );
                }
            }
            Ok(ServerCommand::Shutdown) => {
                if let Some(mut running) = child.take() {
                    terminate_child(&mut running);
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(mut running) = child.take() {
                    terminate_child(&mut running);
                }
                return;
            }
        }

        if let Some(running) = child.as_mut() {
            match running.try_wait() {
                Ok(Some(status)) => {
                    let runtime_secs = started_at
                        .take()
                        .map(|started| started.elapsed().as_secs())
                        .unwrap_or(0);
                    let code = status.code();
                    #[cfg(unix)]
                    let signal = status.signal();
                    #[cfg(not(unix))]
                    let signal = None;

                    let stopped = stopping_since.is_some() || force_kill_sent;
                    child = None;
                    stopping_since = None;
                    force_kill_sent = false;

                    let _ = send_event(
                        &events,
                        ServerEvent::Exited {
                            code,
                            signal,
                            success: status.success(),
                            runtime_secs,
                            stopped,
                        },
                    );
                }
                Ok(None) => {}
                Err(error) => {
                    let stopped = stopping_since.is_some() || force_kill_sent;
                    let _ = send_event(
                        &events,
                        ServerEvent::Warning(format!(
                            "Ошибка ожидания llama-server: {error}. Завершаю процесс."
                        )),
                    );
                    let _ = running.kill();
                    let _ = running.wait();
                    child = None;
                    started_at = None;
                    stopping_since = None;
                    force_kill_sent = false;
                    let _ = send_event(
                        &events,
                        ServerEvent::Exited {
                            code: None,
                            signal: None,
                            success: false,
                            runtime_secs: 0,
                            stopped,
                        },
                    );
                }
            }
        }

        if let Some(since) = stopping_since {
            if child.is_some() && since.elapsed() >= STOP_GRACE && !force_kill_sent {
                if let Some(running) = child.as_mut() {
                    let _ = signal_group(running, libc::SIGKILL);
                    let _ = running.kill();
                }
                force_kill_sent = true;
                let _ = send_event(
                    &events,
                    ServerEvent::Warning(
                        "SIGINT не остановил сервер за 4 секунды — завершил принудительно."
                            .to_owned(),
                    ),
                );
            }
        }
    }
}

fn spawn_server(
    config: &LaunchConfig,
    binary: &ServerBinary,
    custom: Option<&str>,
) -> Result<Child, String> {
    let mut command = if let Some(custom) = custom {
        // Пользовательская команда — как в терминале: кавычки и пайпы работают.
        let mut shell = Command::new("sh");
        shell.arg("-c").arg(custom);
        shell
    } else {
        let model = expand_tilde(&config.model_path);
        let mut generated = Command::new(&binary.program);
        let mut args = config.args();
        // config.args() содержит путь как ввёл пользователь; заменяем только --model.
        if args.len() >= 2 {
            args[1] = model.to_string_lossy().into_owned();
        }
        generated.args(&binary.prefix).args(args);
        generated
    };

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Отдельная группа процессов позволяет SIGINT/SIGKILL дойти и до потомков.
    #[cfg(unix)]
    command.process_group(0);

    command.spawn().map_err(|error| {
        let what = custom
            .map(str::to_owned)
            .unwrap_or_else(|| binary.display());
        format!("не удалось запустить «{what}»: {error}. Проверь команду, PATH и LLAMA_SERVER_BIN.")
    })
}

fn spawn_reader<R: Read + Send + 'static>(
    reader: R,
    stream: LogStream,
    events: SyncSender<ServerEvent>,
    pid: u32,
) -> io::Result<()> {
    thread::Builder::new()
        .name(format!("llama-{stream:?}-{pid}"))
        .spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut buffer = Vec::with_capacity(512);

            loop {
                buffer.clear();
                match reader.read_until(b'\n', &mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {
                        let raw = String::from_utf8_lossy(&buffer);
                        let line = sanitize_line(&raw);
                        let line = truncate_chars(&line, MAX_LOG_LINE_CHARS);
                        if events.send(ServerEvent::Log { stream, line }).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let _ = events.send(ServerEvent::Warning(format!(
                            "Чтение вывода llama-server остановлено: {error}"
                        )));
                        break;
                    }
                }
            }
        })
        .map(|_| ())
}

fn send_event(events: &SyncSender<ServerEvent>, event: ServerEvent) -> Result<(), ()> {
    events.send(event).map_err(|_| ())
}

fn terminate_child(child: &mut Child) {
    if signal_group(child, libc::SIGINT).is_err() {
        let _ = child.kill();
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            _ => break,
        }
    }

    let _ = signal_group(child, libc::SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn signal_group(child: &Child, signal: i32) -> io::Result<()> {
    let pid = child.id();
    let group_result = unsafe { libc::kill(-(pid as i32), signal) };
    if group_result == 0 {
        return Ok(());
    }
    let group_error = io::Error::last_os_error();

    // На случай, если процесс почему-то не стал лидером группы.
    let process_result = unsafe { libc::kill(pid as i32, signal) };
    if process_result == 0 {
        Ok(())
    } else {
        Err(group_error)
    }
}

#[cfg(not(unix))]
fn signal_group(child: &Child, _signal: i32) -> io::Result<()> {
    child.kill()
}

/// Разворачивает `~/...` без внешних крейтов.
pub fn expand_tilde(input: &str) -> PathBuf {
    let trimmed = input.trim();
    if trimmed == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from(trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Ищет сервер llama.cpp: `LLAMA_SERVER_BIN`, затем `llama-server`,
/// затем unified-бинарник `llama` с подкомандой `serve`.
pub fn locate_server() -> ServerBinary {
    if let Some(custom) = std::env::var_os("LLAMA_SERVER_BIN") {
        let custom = custom.to_string_lossy().trim().to_owned();
        if !custom.is_empty() {
            let path = expand_tilde(&custom);
            let found = if path.components().count() == 1 {
                find_in_path(&path).is_some()
            } else {
                is_executable(&path)
            };
            let display = if path.is_absolute() {
                path.to_string_lossy().into_owned()
            } else {
                custom
            };
            return ServerBinary::new(display, Vec::new(), found);
        }
    }

    if find_in_path(Path::new("llama-server")).is_some() {
        return ServerBinary::new("llama-server", Vec::new(), true);
    }

    // У unified-сборки llama.cpp сервер запускается как `llama serve`.
    if find_in_path(Path::new("llama")).is_some_and(|path| supports_serve(&path)) {
        return ServerBinary::new("llama", vec!["serve".to_owned()], true);
    }

    ServerBinary::new("llama-server", Vec::new(), false)
}

/// Проверяет, что бинарник — unified llama.cpp с подкомандой `serve`.
fn supports_serve(path: &Path) -> bool {
    let Ok(output) = Command::new(path)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    else {
        return false;
    };

    let mut help = String::from_utf8_lossy(&output.stdout).into_owned();
    help.push_str(&String::from_utf8_lossy(&output.stderr));
    let help = help.to_ascii_lowercase();
    help.contains("serve") && help.contains("http api")
}

fn find_in_path(name: &Path) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut result: String = text.chars().take(max_chars).collect();
    result.push('…');
    result
}

/// Удаляет ANSI-escape последовательности и управляющие символы.
///
/// Это важно: иначе цветовые коды llama.cpp могут сломать отрисовку ratatui.
pub fn sanitize_line(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len().min(2_048));
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // CSI ... завершается байтом 0x40..=0x7E.
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC ... BEL или ESC \
                    while let Some(next) = chars.next() {
                        if next == '\u{07}' {
                            break;
                        }
                        if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) | None => {}
            },
            '\t' => output.push_str("    "),
            '\r' | '\n' => {}
            other if other.is_control() => {}
            other => output.push(other),
        }
    }

    output
}

fn shell_quote(value: &str) -> String {
    let safe = !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./:=+@%^,".contains(ch));
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> LaunchConfig {
        LaunchConfig {
            model_path: "~/models/test.gguf".to_owned(),
            ngl: 30,
            n_cpu_moe: 99,
            context: 4096,
            threads: 8,
            host: "0.0.0.0".to_owned(),
            port: 8080,
            flash_attn: true,
            no_reasoning_preserve: true,
        }
    }

    #[test]
    fn builds_expected_args() {
        let args = config().args();
        assert_eq!(args[0], "--model");
        assert_eq!(args[2], "-ngl");
        assert_eq!(args[3], "30");
        assert_eq!(args[4], "--n-cpu-moe");
        assert_eq!(args[5], "99");
        assert_eq!(args[10], "--host");
        assert_eq!(args[11], "0.0.0.0");
        assert!(args.iter().any(|arg| arg == "-fa"));
        assert!(args.windows(2).any(|pair| pair == ["-fa", "on"]));
        assert!(args.iter().any(|arg| arg == "--no-reasoning-preserve"));
    }

    #[test]
    fn shows_unified_serve_prefix() {
        let binary = ServerBinary::new("llama", vec!["serve".to_owned()], true);
        let command = config().display_command(&binary);
        assert!(command.starts_with("llama serve --model "), "{command}");
    }

    #[test]
    fn sanitizes_ansi_and_controls() {
        let raw = "\u{1b}[31merror\u{1b}[0m\r\nnext\tline\u{7}";
        assert_eq!(sanitize_line(raw), "errornext    line");
    }

    #[test]
    fn expands_home() {
        // В тестовой среде HOME обычно есть; если нет — проверяем только обычный путь.
        if std::env::var_os("HOME").is_some() {
            let expanded = expand_tilde("~/model.gguf");
            assert!(expanded.ends_with("model.gguf"));
            assert!(!expanded.to_string_lossy().starts_with('~'));
        }
        assert_eq!(
            expand_tilde(" /tmp/model.gguf "),
            PathBuf::from("/tmp/model.gguf")
        );
    }

    #[test]
    fn keeps_regular_command_short() {
        assert_eq!(shell_quote("/tmp/my model.gguf"), "'/tmp/my model.gguf'");
        assert_eq!(shell_quote("127.0.0.1"), "127.0.0.1");
    }
}
