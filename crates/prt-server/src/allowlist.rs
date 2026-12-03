//! 允许列表：用户同意过的网站来源，保存在一个 JSON 文件里。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Default, Serialize, Deserialize)]
struct AllowlistFile {
    origins: Vec<String>,
}

/// 已授权的来源集合。内存中的集合是权威数据，每次修改后立即整体写盘。
///
/// 来源字符串应当已经规范化（见 [`crate::security::normalize_origin`]），这里只做精确匹配。
pub struct Allowlist {
    path: PathBuf,
    origins: Mutex<BTreeSet<String>>,
}

impl Allowlist {
    /// 读取允许列表文件。文件不存在或内容损坏时当作空列表。
    pub fn load(path: PathBuf) -> Self {
        let origins = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<AllowlistFile>(&bytes).ok())
            .map(|file| file.origins.into_iter().collect())
            .unwrap_or_default();
        Self {
            path,
            origins: Mutex::new(origins),
        }
    }

    pub fn contains(&self, origin: &str) -> bool {
        self.lock().contains(origin)
    }

    /// 加入来源并立即写盘。
    pub fn insert(&self, origin: &str) {
        let mut origins = self.lock();
        if origins.insert(origin.to_string()) {
            self.save(&origins);
        }
    }

    /// 移除来源并立即写盘。
    pub fn remove(&self, origin: &str) {
        let mut origins = self.lock();
        if origins.remove(origin) {
            self.save(&origins);
        }
    }

    /// 按字母序列出全部来源。
    pub fn list(&self) -> Vec<String> {
        self.lock().iter().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        // 持锁期间不会 panic 出半截状态，中毒时继续使用内部数据即可。
        self.origins.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 先写临时文件再改名，避免写到一半留下损坏的文件。调用方持有锁，保证写盘顺序与修改顺序一致。
    fn save(&self, origins: &BTreeSet<String>) {
        let file = AllowlistFile {
            origins: origins.iter().cloned().collect(),
        };
        let result = (|| -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&file)?)?;
            std::fs::rename(&tmp, &self.path)
        })();
        if let Err(e) = result {
            eprintln!("保存允许列表失败（{}）：{e}", self.path.display());
        }
    }
}
