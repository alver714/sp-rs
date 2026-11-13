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
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_id: None,
            bitrate: 320,
            normalize: true,
            audio_cache_mb: 2048,
            volume: 70,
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
