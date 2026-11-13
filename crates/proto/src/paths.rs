use std::path::PathBuf;

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// `~/.config/sp-rs` — конфиг и токены.
pub fn config_dir() -> PathBuf {
    if let Ok(p) = std::env::var("SP_CONFIG_DIR") {
        return PathBuf::from(p);
    }
    home().join(".config").join("sp-rs")
}

/// `~/Library/Caches/sp-rs` — сокет, логи, кэш аудио и библиотеки.
pub fn cache_dir() -> PathBuf {
    if let Ok(p) = std::env::var("SP_CACHE_DIR") {
        return PathBuf::from(p);
    }
    dirs::cache_dir()
        .unwrap_or_else(|| home().join(".cache"))
        .join("sp-rs")
}

pub fn socket_path() -> PathBuf {
    cache_dir().join("sp.sock")
}

pub fn log_path() -> PathBuf {
    cache_dir().join("daemon.log")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}
