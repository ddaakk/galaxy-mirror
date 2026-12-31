use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::session::Options;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 자동 재연결 대상: 무선 디버깅 GUID 또는 adb 시리얼.
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    /// 마지막으로 연결한 무선 주소(ip:port). mDNS가 막힌 공유기에서 쓴다.
    pub last_addr: Option<String>,
    pub max_size: u32,
    pub mbps: u32,
    pub clipboard_sync: bool,
    pub always_on_top: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_id: None,
            device_name: None,
            last_addr: None,
            max_size: 1920,
            mbps: 8,
            clipboard_sync: true,
            always_on_top: false,
        }
    }
}

impl Config {
    pub fn dir() -> Result<PathBuf> {
        let home = std::env::home_dir().context("홈 폴더를 찾을 수 없습니다")?;
        let dir = home.join("Library/Application Support/galaxy-mirror");
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn load() -> Self {
        let read = || fs::read(Self::dir().ok()?.join("config.json")).ok();
        read().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        fs::write(Self::dir()?.join("config.json"), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn options(&self) -> Options {
        Options { max_size: self.max_size, bit_rate: self.mbps * 1_000_000, clipboard_sync: self.clipboard_sync }
    }
}
