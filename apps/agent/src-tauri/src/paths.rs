//! Agent 的配置、缓存、数据目录。默认用系统位置；设置环境变量 `PRT4WEB_HOME`
//! 后全部改到它下面，端到端测试和本地开发可以因此完全不碰用户真实的配置。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// 覆盖用的环境变量名。
pub const HOME_ENV: &str = "PRT4WEB_HOME";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub config: PathBuf,
    pub cache: PathBuf,
    pub data: PathBuf,
}

/// 没有覆盖时原样返回系统目录；有覆盖时必须是绝对路径，三个目录分别是其下的 config、cache、data。
pub fn resolve(home_override: Option<&OsStr>, system: Dirs) -> Result<Dirs, String> {
    let Some(home) = home_override else {
        return Ok(system);
    };
    if home.is_empty() {
        return Err(format!("{HOME_ENV} 不能为空；请设置为一个绝对路径，或删除该环境变量"));
    }
    let home = Path::new(home);
    if !home.is_absolute() {
        return Err(format!(
            "{HOME_ENV} 必须是绝对路径（当前值：{}）",
            home.display()
        ));
    }
    Ok(Dirs {
        config: home.join("config"),
        cache: home.join("cache"),
        data: home.join("data"),
    })
}

/// 创建三个目录（已存在则跳过）。
pub fn create_all(dirs: &Dirs) -> Result<(), String> {
    for dir in [&dirs.config, &dirs.cache, &dirs.data] {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("无法创建目录 {}：{e}", dir.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system() -> Dirs {
        Dirs {
            config: "/sys/config".into(),
            cache: "/sys/cache".into(),
            data: "/sys/data".into(),
        }
    }

    #[test]
    fn without_override_returns_system_dirs_unchanged() {
        assert_eq!(resolve(None, system()).unwrap(), system());
    }

    #[test]
    fn override_puts_three_subdirs_under_home() {
        #[cfg(windows)]
        let home = r"C:\prt-home";
        #[cfg(not(windows))]
        let home = "/tmp/prt-home";
        let d = resolve(Some(OsStr::new(home)), system()).unwrap();
        assert_eq!(d.config, Path::new(home).join("config"));
        assert_eq!(d.cache, Path::new(home).join("cache"));
        assert_eq!(d.data, Path::new(home).join("data"));
    }

    #[test]
    fn relative_override_is_rejected() {
        for v in ["relative/dir", ".", "./x", "~/x"] {
            let e = resolve(Some(OsStr::new(v)), system()).unwrap_err();
            assert!(e.contains("绝对路径"), "{v}: {e}");
        }
    }

    #[test]
    fn empty_override_is_rejected() {
        let e = resolve(Some(OsStr::new("")), system()).unwrap_err();
        assert!(e.contains("不能为空"), "{e}");
    }

    #[test]
    fn create_all_makes_the_directories() {
        let root = std::env::temp_dir().join(format!("prt4web-paths-{}", std::process::id()));
        let d = resolve(Some(root.as_os_str()), system()).unwrap();
        create_all(&d).unwrap();
        create_all(&d).unwrap();
        assert!(d.config.is_dir() && d.cache.is_dir() && d.data.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
