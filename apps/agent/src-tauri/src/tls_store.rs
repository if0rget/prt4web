//! 导入的 HTTPS 证书在磁盘上的存放：`<配置目录>/tls/cert.pem` 与 `key.pem`。
//!
//! - 目录权限 0700，文件创建时即为 0600（unix）。
//! - 读取用户选择的文件时每个最多 1 MiB。
//! - 私钥内容不进入任何错误信息或日志。
//! - 替换是“两段式”的：先把新私钥、新证书写成 `key.pem.new`、`cert.pem.new` 并落盘，
//!   再依次改名 `key.pem.new → key.pem`（提交点）、`cert.pem.new → cert.pem`。
//!   中途崩溃后，下次读取时 [`recover`] 根据残留的 `.new` 文件回滚到旧的一对或完成提交，
//!   因此磁盘上总是旧的一对或新的一对，不会出现不配对的证书和私钥。

use prt_server::{inspect_identity, CertInfo, TlsError, TlsIdentity};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// 证书或私钥文件的大小上限。
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

const CERT: &str = "cert.pem";
const KEY: &str = "key.pem";
const CERT_NEW: &str = "cert.pem.new";
const KEY_NEW: &str = "key.pem.new";

/// 检查用户选择的证书和私钥，通过后保存到 `dir`（替换已有的一对），返回证书摘要。
/// 证书已过期也拒绝。失败时 `dir` 里原有的证书保持不变。
pub fn import(dir: &Path, cert_path: &Path, key_path: &Path) -> Result<CertInfo, String> {
    let id = TlsIdentity {
        cert_pem: read_limited(cert_path, "证书文件")?,
        key_pem: read_limited(key_path, "私钥文件")?,
    };
    let info = inspect_identity(&id).map_err(|e| e.to_string())?;
    if info.expired {
        return Err(format!(
            "{}（到期时间 {}）",
            TlsError::Expired,
            info.not_after
        ));
    }
    create_private_dir(dir).map_err(|e| format!("无法创建证书目录（{}）：{e}", dir.display()))?;
    recover(dir).map_err(save_error)?;
    commit(dir, &id).map_err(save_error)?;
    Ok(info)
}

/// 读取已保存的证书。没有证书时为 `Ok(None)`；证书损坏时为 `Err(原因)`。
/// 证书过期不算错误，只在 [`CertInfo::expired`] 里标出。
pub fn load(dir: &Path) -> Result<Option<(TlsIdentity, CertInfo)>, String> {
    if !dir.is_dir() {
        return Ok(None);
    }
    recover(dir).map_err(|e| format!("无法整理证书目录：{e}"))?;
    let (cert, key) = (dir.join(CERT), dir.join(KEY));
    if !cert.exists() || !key.exists() {
        return Ok(None);
    }
    let id = TlsIdentity {
        cert_pem: read_limited(&cert, "证书文件")?,
        key_pem: read_limited(&key, "私钥文件")?,
    };
    let info = inspect_identity(&id).map_err(|e| e.to_string())?;
    Ok(Some((id, info)))
}

/// 删除已保存的证书和私钥（包括中途残留的临时文件）。没有证书时什么也不做。
pub fn remove(dir: &Path) -> io::Result<()> {
    for name in [CERT_NEW, KEY_NEW, CERT, KEY] {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    sync_dir(dir);
    Ok(())
}

fn save_error(e: io::Error) -> String {
    format!("保存证书失败：{e}")
}

/// 读取用户选择的文件，超过 [`MAX_FILE_BYTES`] 时拒绝。错误信息只含路径，不含文件内容。
fn read_limited(path: &Path, what: &str) -> Result<Vec<u8>, String> {
    let too_big = || format!("{what}太大（超过 1 MiB），请确认选择的是 PEM 格式的{what}");
    let file =
        File::open(path).map_err(|e| format!("无法读取{what}（{}）：{e}", path.display()))?;
    if file.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("无法读取{what}（{}）：{e}", path.display()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_big());
    }
    Ok(bytes)
}

/// 创建 `dir`（上级目录照常创建）；unix 上 `dir` 本身为 0700，已存在时收紧到 0700。
fn create_private_dir(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// 处理上次中断的替换：`key.pem.new` 还在说明没到提交点，删掉暂存文件（保留旧的一对）；
/// 只剩 `cert.pem.new` 说明新私钥已就位，把新证书也改名就位。
fn recover(dir: &Path) -> io::Result<()> {
    let (cert_new, key_new) = (dir.join(CERT_NEW), dir.join(KEY_NEW));
    if key_new.exists() {
        fs::remove_file(&key_new)?;
        if cert_new.exists() {
            fs::remove_file(&cert_new)?;
        }
        sync_dir(dir);
    } else if cert_new.exists() {
        fs::rename(&cert_new, dir.join(CERT))?;
        sync_dir(dir);
    }
    Ok(())
}

fn commit(dir: &Path, id: &TlsIdentity) -> io::Result<()> {
    let staged = write_private(&dir.join(KEY_NEW), &id.key_pem)
        .and_then(|()| write_private(&dir.join(CERT_NEW), &id.cert_pem));
    if let Err(e) = staged {
        let _ = fs::remove_file(dir.join(KEY_NEW));
        let _ = fs::remove_file(dir.join(CERT_NEW));
        return Err(e);
    }
    sync_dir(dir);
    if let Err(e) = fs::rename(dir.join(KEY_NEW), dir.join(KEY)) {
        let _ = fs::remove_file(dir.join(KEY_NEW));
        let _ = fs::remove_file(dir.join(CERT_NEW));
        return Err(e);
    }
    // 已过提交点：只能向前完成。
    fs::rename(dir.join(CERT_NEW), dir.join(CERT))?;
    sync_dir(dir);
    Ok(())
}

/// 新建文件（unix 上创建时即为 0600）并写入、落盘。
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// 让目录里的改名落盘（unix）。失败不影响结果，只是崩溃时可能丢失最近一次改名。
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{date_time_ymd, CertificateParams, KeyPair};
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct Pair {
        cert: String,
        key: String,
    }

    fn pair_with(params: CertificateParams) -> Pair {
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Pair {
            cert: cert.pem(),
            key: key.serialize_pem(),
        }
    }

    fn pair(name: &str) -> Pair {
        pair_with(CertificateParams::new(vec![name.to_string()]).unwrap())
    }

    /// 把 PEM 写到用户“选中”的文件里，返回 (证书路径, 私钥路径)。
    fn chosen(src: &TempDir, cert: &str, key: &str) -> (PathBuf, PathBuf) {
        let c = src.path().join("chosen-cert.pem");
        let k = src.path().join("chosen-key.pem");
        std::fs::write(&c, cert).unwrap();
        std::fs::write(&k, key).unwrap();
        (c, k)
    }

    fn store(root: &TempDir) -> PathBuf {
        root.path().join("config").join("tls")
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = match std::fs::read_dir(dir) {
            Ok(rd) => rd
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        };
        names.sort();
        names
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn valid_import_writes_both_files_private() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let p = pair("print.test");
        let (c, k) = chosen(&src, &p.cert, &p.key);
        let dir = store(&root);
        let info = import(&dir, &c, &k).unwrap();
        assert_eq!(info.dns_names, vec!["print.test".to_string()]);
        assert_eq!(entries(&dir), vec!["cert.pem", "key.pem"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("cert.pem")).unwrap(),
            p.cert
        );
        assert_eq!(std::fs::read_to_string(dir.join("key.pem")).unwrap(), p.key);
        #[cfg(unix)]
        {
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join("cert.pem")), 0o600);
            assert_eq!(mode(&dir.join("key.pem")), 0o600);
        }
        let (id, loaded) = load(&dir).unwrap().unwrap();
        assert_eq!(loaded, info);
        assert_eq!(id.cert_pem, p.cert.as_bytes());
    }

    #[test]
    fn mismatched_key_is_rejected_and_nothing_written() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let (a, b) = (pair("print.test"), pair("print.test"));
        let (c, k) = chosen(&src, &a.cert, &b.key);
        let dir = store(&root);
        let err = import(&dir, &c, &k).unwrap_err();
        assert!(err.contains("不匹配"), "{err}");
        assert!(entries(&dir).is_empty(), "{:?}", entries(&dir));
        assert!(load(&dir).unwrap().is_none());
    }

    #[test]
    fn expired_certificate_is_rejected() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let mut params = CertificateParams::new(vec!["print.test".to_string()]).unwrap();
        params.not_before = date_time_ymd(2000, 1, 1);
        params.not_after = date_time_ymd(2001, 1, 1);
        let p = pair_with(params);
        let (c, k) = chosen(&src, &p.cert, &p.key);
        let dir = store(&root);
        let err = import(&dir, &c, &k).unwrap_err();
        assert!(err.contains("过期"), "{err}");
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn import_replaces_existing_pair() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let dir = store(&root);
        let old = pair("old.test");
        let (c, k) = chosen(&src, &old.cert, &old.key);
        import(&dir, &c, &k).unwrap();

        let new = pair("new.test");
        let (c, k) = chosen(&src, &new.cert, &new.key);
        let info = import(&dir, &c, &k).unwrap();
        assert_eq!(info.dns_names, vec!["new.test".to_string()]);
        assert_eq!(entries(&dir), vec!["cert.pem", "key.pem"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("key.pem")).unwrap(),
            new.key
        );
        assert_eq!(load(&dir).unwrap().unwrap().1, info);

        // 失败的导入不影响已有的证书
        let bad = pair("bad.test");
        let (c, k) = chosen(&src, &bad.cert, &old.key);
        assert!(import(&dir, &c, &k).is_err());
        assert_eq!(load(&dir).unwrap().unwrap().1, info);
        assert_eq!(entries(&dir), vec!["cert.pem", "key.pem"]);
    }

    #[test]
    fn remove_deletes_both_files() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let dir = store(&root);
        let p = pair("print.test");
        let (c, k) = chosen(&src, &p.cert, &p.key);
        import(&dir, &c, &k).unwrap();
        remove(&dir).unwrap();
        assert!(entries(&dir).is_empty());
        assert!(load(&dir).unwrap().is_none());
        // 没有证书时移除也不报错
        remove(&dir).unwrap();
        remove(&root.path().join("missing")).unwrap();
    }

    #[test]
    fn oversized_file_is_rejected() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let p = pair("print.test");
        let padded = format!("{}{}", p.cert, "\n".repeat(MAX_FILE_BYTES as usize));
        let (c, k) = chosen(&src, &padded, &p.key);
        let dir = store(&root);
        let err = import(&dir, &c, &k).unwrap_err();
        assert!(err.contains("太大"), "{err}");
        let (c, k) = chosen(&src, &p.cert, &format!("{}{}", p.key, " ".repeat(2 << 20)));
        assert!(import(&dir, &c, &k).unwrap_err().contains("太大"));
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn encrypted_key_is_rejected() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let p = pair("print.test");
        let key = "-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIBvTBXBgkqhkiG9w0BBQ0wSjApBgkqhkiG9w0BBQwwHAQI\n-----END ENCRYPTED PRIVATE KEY-----\n";
        let (c, k) = chosen(&src, &p.cert, key);
        let dir = store(&root);
        let err = import(&dir, &c, &k).unwrap_err();
        assert!(err.contains("密码"), "{err}");
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn errors_do_not_contain_key_material() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let (a, b) = (pair("print.test"), pair("print.test"));
        let (c, k) = chosen(&src, &a.cert, &b.key);
        let err = import(&store(&root), &c, &k).unwrap_err();
        let body: String = b.key.lines().filter(|l| !l.starts_with("-----")).collect();
        assert!(!err.contains(&body[..16]), "{err}");
    }

    #[test]
    fn missing_file_is_reported() {
        let root = TempDir::new().unwrap();
        let err = import(
            &store(&root),
            &root.path().join("nope.pem"),
            &root.path().join("nope.key"),
        )
        .unwrap_err();
        assert!(err.contains("读取"), "{err}");
    }

    #[test]
    fn interrupted_commit_is_finished_or_rolled_back() {
        let (src, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let dir = store(&root);
        let old = pair("old.test");
        let (c, k) = chosen(&src, &old.cert, &old.key);
        import(&dir, &c, &k).unwrap();
        let new = pair("new.test");

        // 崩溃在暂存阶段（新私钥已写、新证书未写）：保留旧的一对。
        std::fs::write(dir.join("key.pem.new"), &new.key).unwrap();
        let (_, info) = load(&dir).unwrap().unwrap();
        assert_eq!(info.dns_names, vec!["old.test".to_string()]);
        assert_eq!(entries(&dir), vec!["cert.pem", "key.pem"]);

        // 崩溃在两次改名之间（新私钥已就位、新证书还是 .new）：完成提交，得到新的一对。
        std::fs::write(dir.join("key.pem"), &new.key).unwrap();
        std::fs::write(dir.join("cert.pem.new"), &new.cert).unwrap();
        let (_, info) = load(&dir).unwrap().unwrap();
        assert_eq!(info.dns_names, vec!["new.test".to_string()]);
        assert_eq!(entries(&dir), vec!["cert.pem", "key.pem"]);
    }
}
