//! Фоновый индекс `.gguf` в домашнем каталоге и поиск по имени.
//!
//! Индекс строится один раз в отдельном потоке: обход домашнего каталога
//! может быть долгим, но интерфейс не должен ждать. Поиск затем работает
//! по готовому списку и не трогает диск.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

const MAX_FILES: usize = 4_000;
const MAX_DEPTH: usize = 12;
const MAX_SUGGESTIONS: usize = 200;

/// Каталоги, в которых заведомо нет моделей, зато много файлов.
const SKIP_DIRS: [&str; 14] = [
    ".cargo",
    ".git",
    ".mozilla",
    ".npm",
    ".rustup",
    ".steam",
    ".thunderbird",
    ".venv",
    "Steam",
    "Trash",
    "__pycache__",
    "node_modules",
    "snap",
    "target",
];

pub struct ModelIndex {
    receiver: Option<Receiver<Vec<PathBuf>>>,
    files: Vec<PathBuf>,
}

impl ModelIndex {
    pub fn start() -> Self {
        let (sender, receiver) = mpsc::channel();
        let root = std::env::var_os("HOME").map(PathBuf::from);

        let spawned = thread::Builder::new()
            .name("llama-models".to_owned())
            .spawn(move || {
                let files = root.map(|root| scan(&root)).unwrap_or_default();
                let _ = sender.send(files);
            });

        Self {
            receiver: match spawned {
                Ok(_) => Some(receiver),
                Err(_) => None,
            },
            files: Vec::new(),
        }
    }

    /// Забирает готовый индекс. Возвращает `true`, если список обновился.
    pub fn poll(&mut self) -> bool {
        let Some(receiver) = &self.receiver else {
            return false;
        };
        match receiver.try_recv() {
            Ok(files) => {
                self.files = files;
                self.receiver = None;
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                false
            }
        }
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn loading(&self) -> bool {
        self.receiver.is_some()
    }
}

/// Ищет модели по подстроке пути. Чем раньше совпадение в имени файла,
/// тем выше результат. Несколько слов ищутся независимо.
pub fn search(files: &[PathBuf], query: &str) -> Vec<PathBuf> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let tokens: Vec<&str> = query.split_whitespace().collect();

    let mut found: Vec<(u8, String, &PathBuf)> = files
        .iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().to_lowercase();
            let full = path.to_string_lossy().to_lowercase();
            if !tokens.iter().all(|token| full.contains(token)) {
                return None;
            }
            let score = if name.starts_with(&query) {
                0
            } else if name.contains(&query) {
                1
            } else {
                2
            };
            Some((score, name, path))
        })
        .collect();

    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    found
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(_, _, path)| path.clone())
        .collect()
}

/// Сокращает путь для интерфейса: `/home/bl/models` → `~/models`.
pub fn short_path(path: &Path) -> String {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return path.to_string_lossy().into_owned();
    };
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

fn scan(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk(root, 0, &mut found);

    // У одной модели может быть несколько путей (симлинк и оригинал).
    // Оставляем самый короткий — его проще читать.
    let mut unique: HashMap<PathBuf, PathBuf> = HashMap::new();
    for path in found {
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let replace = unique
            .get(&key)
            .is_none_or(|current| path.as_os_str().len() < current.as_os_str().len());
        if replace {
            unique.insert(key, path);
        }
    }

    let mut files: Vec<PathBuf> = unique.into_values().collect();
    files.sort_by(|a, b| {
        let a = a
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let b = b
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        a.cmp(&b).then_with(|| a.len().cmp(&b.len()))
    });
    files
}

fn walk(directory: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || found.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };

    for entry in entries.flatten() {
        if found.len() >= MAX_FILES {
            return;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            let name = path.file_name().and_then(|name| name.to_str());
            if !name.is_some_and(|name| SKIP_DIRS.contains(&name)) {
                walk(&path, depth + 1, found);
            }
        } else if is_model(&path) {
            found.push(path);
        }
    }
}

fn is_model(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_lowercase();
    if !lower.ends_with(".gguf") || lower.starts_with("ggml-vocab") {
        return false;
    }
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/home/bl/Work/ai_mod(loc)/Qwen3.6-35B.gguf"),
            PathBuf::from("/home/bl/models/qwen2.5-7b-instruct.gguf"),
            PathBuf::from("/home/bl/.local/share/llama.cpp/models/Llama-3.2-3B.gguf"),
        ]
    }

    #[test]
    fn finds_by_name_and_ranks_prefix_first() {
        let found = search(&files(), "qwen");
        assert_eq!(found.len(), 2);
        assert!(found[0].ends_with("qwen2.5-7b-instruct.gguf"));
    }

    #[test]
    fn matches_several_words_anywhere_in_path() {
        let found = search(&files(), "llama 3.2");
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("Llama-3.2-3B.gguf"));
    }

    #[test]
    fn empty_query_returns_nothing() {
        assert!(search(&files(), "   ").is_empty());
    }
}
