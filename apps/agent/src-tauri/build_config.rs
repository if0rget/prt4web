//! 构建脚本用的 TAURI_CONFIG 补丁。单独成文件，好让 Agent 的单元测试也能编译它（构建脚本本身跑不了测试）。

/// 在已有的 TAURI_CONFIG（JSON 合并补丁，可能没有设置）上加上 `bundle.resources = null`。
/// 已有补丁写的是 `"bundle": null`（整个 bundle 都去掉）时资源清单本来就没了，原样返回。
pub fn without_resources(existing: Option<&str>) -> Result<String, String> {
    use serde_json::{json, Value};
    let mut config = match existing.map(str::trim).filter(|s| !s.is_empty()) {
        None => json!({}),
        Some(text) => serde_json::from_str::<Value>(text).map_err(|e| e.to_string())?,
    };
    let root = config.as_object_mut().ok_or("不是对象")?;
    let bundle = root.entry("bundle").or_insert_with(|| json!({}));
    if bundle.is_null() {
        return Ok(config.to_string());
    }
    bundle.as_object_mut().ok_or("bundle 不是对象")?.insert("resources".into(), Value::Null);
    Ok(config.to_string())
}

#[cfg(test)]
mod tests {
    use super::without_resources;
    use serde_json::{json, Value};

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn no_existing_config() {
        assert_eq!(parse(&without_resources(None).unwrap()), json!({"bundle": {"resources": null}}));
        assert_eq!(parse(&without_resources(Some("  ")).unwrap()), json!({"bundle": {"resources": null}}));
    }

    #[test]
    fn keeps_existing_overrides() {
        let got = without_resources(Some(r#"{"identifier":"x","bundle":{"active":false}}"#)).unwrap();
        assert_eq!(parse(&got), json!({"identifier": "x", "bundle": {"active": false, "resources": null}}));
    }

    #[test]
    fn bundle_null_is_kept_as_is() {
        let got = without_resources(Some(r#"{"bundle":null}"#)).unwrap();
        assert_eq!(parse(&got), json!({"bundle": null}));
    }

    #[test]
    fn rejects_non_objects() {
        assert!(without_resources(Some("[1]")).is_err());
        assert!(without_resources(Some(r#"{"bundle":1}"#)).is_err());
        assert!(without_resources(Some("{")).is_err());
    }
}
