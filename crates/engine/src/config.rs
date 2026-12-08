use std::fs;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sp_proto::paths;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Client ID своего приложения на developer.spotify.com (нужен для поиска и библиотеки).
    pub client_id: Option<String>,
    /// 96, 160 или 320.
    pub bitrate: u16,
    /// Выравнивание громкости между треками.
    pub normalize: bool,
    /// Лимит кэша аудио на диске, МБ. 0 — без кэша.
    pub audio_cache_mb: u64,
    /// Стартовая громкость 0..=100.
    pub volume: u8,
    /// Быть устройством Spotify Connect (видно в приложении Spotify на телефоне).
    pub connect: bool,
    /// Имя устройства в Spotify Connect. По умолчанию — «sp · имя компьютера».
    pub device_name: Option<String>,
    /// Пресет эквалайзера (`flat`, `bass`, …) или `custom`.
    pub eq_preset: String,
    /// Усиления полос эквалайзера, дБ (60 Гц, 250 Гц, 1 кГц, 4 кГц, 12 кГц).
    pub eq_gains: Vec<f32>,
    /// Мышь в интерфейсе: клик по прогрессу, колёсико.
    pub mouse: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_id: None,
            bitrate: 320,
            normalize: true,
            audio_cache_mb: 2048,
            volume: 70,
            connect: true,
            device_name: None,
            eq_preset: "flat".into(),
            eq_gains: vec![0.0; 5],
            mouse: true,
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = paths::config_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("чтение {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("разбор {}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(paths::config_dir())?;
        let text = toml::to_string_pretty(self)?;
        fs::write(paths::config_file(), text)?;
        Ok(())
    }
}

/// Имя компьютера для Spotify Connect.
pub fn default_device_name() -> String {
    let host = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| std::env::var("HOST").ok());
    match host {
        Some(h) => format!("sp · {h}"),
        None => "sp".into(),
    }
}
