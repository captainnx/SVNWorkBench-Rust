//! 配置持久化：单文件 `_settings.json`，默认在 `~/.config/SVNWorkBench/`。
//!
//! 与原 SVNWorkBench 兼容：字段名、默认值、规范化规则、旧版 `configs/_settings.json`
//! 一次性迁移（只补空字段、旧文件原样保留），写入采用“同目录临时文件 + fsync + rename”原子替换。

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use svnwb_core::paths::{APP_NAME, config_dir, subversion_auth_dir, themes_dir};
use svnwb_core::theme::{THEME_DEFAULT, migrate_legacy_theme_name};
use svnwb_core::urlutil::{
    RECENT_URL_LIMIT, clean_excludes, decode_svn_url, normalize_recent_urls, push_recent_url,
};

/// 配置文件名。
pub const SETTINGS_FILE: &str = "_settings.json";

/// 最近使用的工作副本路径最多保留条数。
pub const RECENT_WC_LIMIT: usize = 10;

/// 已保存的多工作副本列表最多保留条数。
pub const SAVED_WC_LIMIT: usize = 30;

/// 规范化最近工作副本路径：去空、去尾部斜杠、去重并限制条数。
pub fn normalize_recent_wc_paths(values: &[String], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in values {
        let mut path = raw.trim();
        while path.len() > 1 && path.ends_with('/') {
            path = &path[..path.len() - 1];
        }
        if path.is_empty() || !seen.insert(path.to_owned()) {
            continue;
        }
        out.push(path.to_owned());
        if limit > 0 && out.len() >= limit {
            break;
        }
    }
    out
}

/// 把最近使用的工作副本路径放到最前并截断。
pub fn push_recent_wc_path(values: &[String], path: &str, limit: usize) -> Vec<String> {
    let current = normalize_recent_wc_paths(values, limit);
    let mut normalized = path.trim().to_owned();
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    if normalized.is_empty() {
        return current;
    }
    let mut next = Vec::with_capacity(current.len() + 1);
    next.push(normalized);
    next.extend(current);
    normalize_recent_wc_paths(&next, limit)
}

/// 向已保存工作副本列表追加一项（保持原有顺序，去重并限制条数）。
pub fn add_saved_wc_path(values: &[String], path: &str, limit: usize) -> Vec<String> {
    let mut current = normalize_recent_wc_paths(values, limit);
    let mut normalized = path.trim().to_owned();
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    if normalized.is_empty() || current.iter().any(|item| item == &normalized) {
        return current;
    }
    current.push(normalized);
    normalize_recent_wc_paths(&current, limit)
}

/// 从已保存工作副本列表移除指定路径。
pub fn remove_saved_wc_path(values: &[String], path: &str) -> Vec<String> {
    let mut target = path.trim().to_owned();
    while target.len() > 1 && target.ends_with('/') {
        target.pop();
    }
    normalize_recent_wc_paths(values, 0)
        .into_iter()
        .filter(|item| item != &target)
        .collect()
}

/// 配置错误（仅 I/O）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

impl From<std::io::Error> for ConfigError {
    fn from(err: std::io::Error) -> Self {
        Self(err.to_string())
    }
}

/// 配置内容（与 Python 版 `_settings.json` 字段一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub svn_url: String,
    pub dst: String,
    pub excludes: Vec<String>,
    pub trust_server_cert: bool,
    /// `ask` / `meld` / `builtin`
    pub diff_tool: String,
    pub theme: String,
    pub recent_repo_urls: Vec<String>,
    pub recent_wc_paths: Vec<String>,
    pub saved_wc_paths: Vec<String>,
    pub migrated: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            svn_url: String::new(),
            dst: String::new(),
            excludes: Vec::new(),
            trust_server_cert: false,
            diff_tool: "ask".to_owned(),
            theme: THEME_DEFAULT.to_owned(),
            recent_repo_urls: Vec::new(),
            recent_wc_paths: Vec::new(),
            saved_wc_paths: Vec::new(),
            migrated: false,
        }
    }
}

fn normalize_theme_setting(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 32 || trimmed.chars().any(char::is_control) {
        THEME_DEFAULT.to_owned()
    } else if let Some(mapped) = migrate_legacy_theme_name(trimmed) {
        mapped.to_owned()
    } else {
        trimmed.to_owned()
    }
}

impl Settings {
    /// 按原版 `_normalize()` 规范化各字段（保留自定义主题名，合法性由界面结合主题注册表判定）。
    pub fn normalize(&mut self) {
        self.svn_url = decode_svn_url(self.svn_url.trim());
        self.dst = self.dst.trim().to_owned();
        self.excludes = clean_excludes(&self.excludes);
        let diff_tool = self.diff_tool.trim();
        self.diff_tool = match diff_tool {
            "ask" | "meld" | "builtin" => diff_tool.to_owned(),
            _ => "ask".to_owned(),
        };
        self.theme = normalize_theme_setting(&self.theme);
        self.recent_repo_urls = normalize_recent_urls(&self.recent_repo_urls, RECENT_URL_LIMIT);
        self.recent_wc_paths = normalize_recent_wc_paths(&self.recent_wc_paths, RECENT_WC_LIMIT);
        self.saved_wc_paths = normalize_recent_wc_paths(&self.saved_wc_paths, SAVED_WC_LIMIT);
    }
}

/// 旧版配置迁移源：`SVNWB_LEGACY_SETTINGS` 优先；否则可执行文件旁 `configs/_settings.json`。
pub fn legacy_settings_path() -> PathBuf {
    if let Some(path) = std::env::var_os("SVNWB_LEGACY_SETTINGS").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join("configs").join(SETTINGS_FILE))
        })
        .unwrap_or_else(|| PathBuf::from("configs").join(SETTINGS_FILE))
}

/// 默认配置目录（`SVNWB_CONFIG_DIR` / XDG / `~/.config/SVNWorkBench`）。
pub fn default_config_dir() -> PathBuf {
    config_dir()
}

/// 默认旧配置迁移源。
pub fn default_legacy_path() -> PathBuf {
    legacy_settings_path()
}

fn read_settings_lenient(path: &Path) -> Option<Settings> {
    let text = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    if !value.is_object() {
        return None;
    }
    // 逐个字段宽松读取：单个字段类型不对时用默认值，不拖垮整份配置。
    let mut settings = Settings::default();
    if let Some(v) = value.get("svn_url").and_then(|v| v.as_str()) {
        settings.svn_url = v.to_owned();
    }
    if let Some(v) = value.get("dst").and_then(|v| v.as_str()) {
        settings.dst = v.to_owned();
    }
    if let Some(items) = value.get("excludes").and_then(|v| v.as_array()) {
        settings.excludes = items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
    }
    if let Some(v) = value.get("trust_server_cert").and_then(|v| v.as_bool()) {
        settings.trust_server_cert = v;
    }
    if let Some(v) = value.get("diff_tool").and_then(|v| v.as_str()) {
        settings.diff_tool = v.to_owned();
    }
    if let Some(v) = value.get("theme").and_then(|v| v.as_str()) {
        settings.theme = v.to_owned();
    }
    if let Some(items) = value.get("recent_repo_urls").and_then(|v| v.as_array()) {
        settings.recent_repo_urls = items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
    }
    if let Some(items) = value.get("recent_wc_paths").and_then(|v| v.as_array()) {
        settings.recent_wc_paths = items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
    }
    if let Some(items) = value.get("saved_wc_paths").and_then(|v| v.as_array()) {
        settings.saved_wc_paths = items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
    }
    if let Some(v) = value.get("migrated").and_then(|v| v.as_bool()) {
        settings.migrated = v;
    }
    Some(settings)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(SETTINGS_FILE);
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// 单文件配置存储。
#[derive(Debug, Clone)]
pub struct ConfigStore {
    dir: PathBuf,
    settings_path: PathBuf,
    legacy_path: PathBuf,
    settings: Settings,
}

impl ConfigStore {
    /// 只指定配置目录、不读取磁盘（默认值 + 默认迁移源 `<dir>/../configs` 不自动猜测，需显式传入）。
    pub fn with_dir(dir: impl Into<PathBuf>, legacy_path: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            settings_path: dir.join(SETTINGS_FILE),
            dir,
            legacy_path: legacy_path.into(),
            settings: Settings::default(),
        }
    }

    /// 从指定目录加载配置，并按需执行一次性旧配置迁移。
    pub fn load_from(dir: &Path, legacy_path: &Path) -> Result<Self, ConfigError> {
        fs::create_dir_all(dir)?;
        let settings_path = dir.join(SETTINGS_FILE);
        let mut store = Self {
            dir: dir.to_path_buf(),
            settings_path,
            legacy_path: legacy_path.to_path_buf(),
            settings: Settings::default(),
        };
        if let Some(loaded) = read_settings_lenient(&store.settings_path) {
            store.settings = loaded;
        }
        store.settings.normalize();
        store.migrate()?;
        store.settings.normalize();
        Ok(store)
    }

    /// 使用环境约定路径加载（`SVNWB_CONFIG_DIR` / XDG，`SVNWB_LEGACY_SETTINGS` 或可执行文件旁）。
    pub fn try_load() -> Result<Self, ConfigError> {
        Self::load_from(&default_config_dir(), &legacy_settings_path())
    }

    /// 同 [`Self::try_load`]，失败时回退默认值（不中断启动）。
    pub fn load() -> Self {
        Self::try_load()
            .unwrap_or_else(|_| Self::with_dir(default_config_dir(), legacy_settings_path()))
    }

    fn migrate(&mut self) -> Result<(), ConfigError> {
        if self.settings.migrated {
            return Ok(());
        }
        if let Some(data) = read_settings_lenient(&self.legacy_path) {
            if self.settings.svn_url.is_empty() {
                self.settings.svn_url = decode_svn_url(data.svn_url.trim());
            }
            if self.settings.dst.is_empty() {
                self.settings.dst = data.dst.trim().to_owned();
            }
            if self.settings.excludes.is_empty() {
                self.settings.excludes = clean_excludes(&data.excludes);
            }
            if data.trust_server_cert {
                self.settings.trust_server_cert = true;
            }
        }
        self.settings.migrated = true;
        self.save()
    }

    /// 当前配置目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 配置文件路径。
    pub fn settings_path(&self) -> &Path {
        &self.settings_path
    }

    /// 只读配置。
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// 原子写入当前配置。
    pub fn save(&self) -> Result<(), ConfigError> {
        let mut text = serde_json::to_string_pretty(&self.settings)
            .map_err(|err| ConfigError(format!("序列化配置失败: {err}")))?;
        text.push('\n');
        write_atomic(&self.settings_path, text.as_bytes())
    }

    /// 写回工作副本三项（检出/更新成功或反查成功后调用）。
    pub fn update_fields(
        &mut self,
        svn_url: &str,
        dst: &str,
        excludes: &[String],
    ) -> Result<(), ConfigError> {
        self.settings.svn_url = decode_svn_url(svn_url.trim());
        self.settings.dst = dst.trim().to_owned();
        self.settings.excludes = clean_excludes(excludes);
        self.save()
    }

    /// 设置主题名并落盘。
    pub fn set_theme(&mut self, theme: &str) -> Result<(), ConfigError> {
        self.settings.theme = normalize_theme_setting(theme);
        self.save()
    }

    /// 设置对比方式（ask / meld / builtin）并落盘。
    pub fn set_diff_tool(&mut self, tool: &str) -> Result<(), ConfigError> {
        self.settings.diff_tool = match tool.trim() {
            "meld" => "meld".to_owned(),
            "builtin" => "builtin".to_owned(),
            _ => "ask".to_owned(),
        };
        self.save()
    }

    /// 设置是否信任服务器证书并落盘。
    pub fn set_trust_server_cert(&mut self, trust: bool) -> Result<(), ConfigError> {
        self.settings.trust_server_cert = trust;
        self.save()
    }

    /// 设置最近浏览地址（规范化、去重、最多 10 条）并落盘。
    pub fn set_recent_urls(&mut self, urls: &[String]) -> Result<(), ConfigError> {
        self.settings.recent_repo_urls = normalize_recent_urls(urls, RECENT_URL_LIMIT);
        self.save()
    }

    /// 把一次成功浏览的地址放到最近列表最前并落盘。
    pub fn push_recent_url(&mut self, url: &str) -> Result<(), ConfigError> {
        self.settings.recent_repo_urls =
            push_recent_url(&self.settings.recent_repo_urls, url, RECENT_URL_LIMIT);
        self.save()
    }

    /// 清空最近浏览地址并落盘。
    pub fn clear_recent_urls(&mut self) -> Result<(), ConfigError> {
        self.settings.recent_repo_urls.clear();
        self.save()
    }

    /// 设置最近使用的工作副本路径并落盘。
    pub fn set_recent_wc_paths(&mut self, paths: &[String]) -> Result<(), ConfigError> {
        self.settings.recent_wc_paths = normalize_recent_wc_paths(paths, RECENT_WC_LIMIT);
        self.save()
    }

    /// 把一次成功切换的工作副本路径放到最近列表最前并落盘。
    pub fn push_recent_wc_path(&mut self, path: &str) -> Result<(), ConfigError> {
        self.settings.recent_wc_paths =
            push_recent_wc_path(&self.settings.recent_wc_paths, path, RECENT_WC_LIMIT);
        self.save()
    }

    /// 清空最近使用的工作副本路径并落盘。
    pub fn clear_recent_wc_paths(&mut self) -> Result<(), ConfigError> {
        self.settings.recent_wc_paths.clear();
        self.save()
    }

    /// 设置已保存的多工作副本列表并落盘。
    pub fn set_saved_wc_paths(&mut self, paths: &[String]) -> Result<(), ConfigError> {
        self.settings.saved_wc_paths = normalize_recent_wc_paths(paths, SAVED_WC_LIMIT);
        self.save()
    }

    /// 向已保存的多工作副本列表追加一条路径并落盘。
    pub fn add_saved_wc_path(&mut self, path: &str) -> Result<(), ConfigError> {
        self.settings.saved_wc_paths =
            add_saved_wc_path(&self.settings.saved_wc_paths, path, SAVED_WC_LIMIT);
        self.save()
    }

    /// 从已保存的多工作副本列表移除一条路径并落盘。
    pub fn remove_saved_wc_path(&mut self, path: &str) -> Result<(), ConfigError> {
        self.settings.saved_wc_paths = remove_saved_wc_path(&self.settings.saved_wc_paths, path);
        self.save()
    }
}

/// 常用路径一览（供界面显示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub auth_dir: PathBuf,
    pub app_name: &'static str,
}

/// 当前环境下的配置/主题/凭据路径。
pub fn app_paths() -> AppPaths {
    AppPaths {
        config_dir: config_dir(),
        themes_dir: themes_dir(),
        auth_dir: subversion_auth_dir(),
        app_name: APP_NAME,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "svnwb-config-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_original() {
        let settings = Settings::default();
        assert_eq!(settings.svn_url, "");
        assert_eq!(settings.dst, "");
        assert!(settings.excludes.is_empty());
        assert!(!settings.trust_server_cert);
        assert_eq!(settings.diff_tool, "ask");
        assert_eq!(settings.theme, "晴昼");
        assert!(settings.recent_repo_urls.is_empty());
        assert!(settings.recent_wc_paths.is_empty());
        assert!(settings.saved_wc_paths.is_empty());
        assert!(!settings.migrated);
    }

    #[test]
    fn first_load_creates_file_with_migrated_flag_and_defaults() {
        let dir = temp_dir("first");
        let legacy = dir.join("legacy.json");
        let store = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert!(store.settings_path().exists());
        assert!(store.settings().migrated);
        let raw = fs::read_to_string(store.settings_path()).unwrap();
        assert!(raw.contains("\"theme\": \"晴昼\""));
        assert!(raw.contains("\"diff_tool\": \"ask\""));
        assert!(!dir.join("_settings.json.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_roundtrip_preserves_chinese_and_normalizes() {
        let dir = temp_dir("roundtrip");
        let legacy = dir.join("legacy.json");
        let mut store = ConfigStore::load_from(&dir, &legacy).unwrap();
        store
            .update_fields(
                "https://example.com/svn/%E4%B8%AD%E6%96%87/",
                " /home/u/wc ",
                &[" lib/Win/ ".to_owned(), "lib/Win".to_owned(), "".to_owned()],
            )
            .unwrap();
        store.set_theme("深空").unwrap(); // 旧内置名迁移为 夜航
        store.set_diff_tool("meld").unwrap();
        store.set_trust_server_cert(true).unwrap();
        store
            .set_recent_urls(&[
                "https://example.com/svn/%E4%B8%AD/".to_owned(),
                "https://example.com/svn/中".to_owned(),
                "https://example.com/svn/other/".to_owned(),
            ])
            .unwrap();

        let loaded = ConfigStore::load_from(&dir, &legacy).unwrap();
        let s = loaded.settings();
        assert_eq!(s.svn_url, "https://example.com/svn/中文/");
        assert_eq!(s.dst, "/home/u/wc");
        assert_eq!(s.excludes, vec!["lib/Win"]);
        assert_eq!(s.theme, "夜航");
        assert_eq!(s.diff_tool, "meld");
        assert!(s.trust_server_cert);
        assert_eq!(
            s.recent_repo_urls,
            vec![
                "https://example.com/svn/中",
                "https://example.com/svn/other"
            ]
        );
        assert!(!dir.join("_settings.json.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_values_are_normalized() {
        let mut settings = Settings {
            svn_url: "  https://x/%E4%B8%AD/  ".into(),
            dst: "  /w  ".into(),
            excludes: vec![" a//b/ ".into(), "a/b".into()],
            trust_server_cert: false,
            diff_tool: "weird".into(),
            theme: "   ".into(),
            recent_repo_urls: (0..15).map(|i| format!("https://x/{i}/")).collect(),
            recent_wc_paths: (0..15).map(|i| format!("/tmp/wc{i}/")).collect(),
            saved_wc_paths: vec![" /tmp/p1/ ".into(), "/tmp/p1".into(), "/tmp/p2".into()],
            migrated: true,
        };
        settings.normalize();
        assert_eq!(settings.svn_url, "https://x/中/");
        assert_eq!(settings.dst, "/w");
        assert_eq!(settings.excludes, vec!["a/b"]);
        assert_eq!(settings.diff_tool, "ask");
        assert_eq!(settings.theme, "晴昼");
        assert_eq!(settings.recent_repo_urls.len(), 10);
        assert_eq!(settings.recent_repo_urls[0], "https://x/0");
        assert_eq!(settings.recent_wc_paths.len(), 10);
        assert_eq!(settings.recent_wc_paths[0], "/tmp/wc0");
        assert_eq!(settings.saved_wc_paths, vec!["/tmp/p1", "/tmp/p2"]);
    }

    #[test]
    fn custom_theme_name_is_kept() {
        let dir = temp_dir("custom-theme");
        let legacy = dir.join("legacy.json");
        let mut store = ConfigStore::load_from(&dir, &legacy).unwrap();
        store.set_theme("樱雾").unwrap();
        let loaded = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert_eq!(loaded.settings().theme, "樱雾");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_migration_is_one_time_and_keeps_old_file() {
        let dir = temp_dir("migrate");
        let legacy = dir.join("configs/_settings.json");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(
            &legacy,
            r#"{"svn_url":"https://x/%E4%B8%AD/trunk","dst":"/old/wc","excludes":["lib/Win","lib/Win/"],"trust_server_cert":true,"theme":"极光"}"#,
        )
        .unwrap();
        let before = fs::read(&legacy).unwrap();

        // 目标里已有 dst，迁移只补空字段。
        let cfg_dir = dir.join("cfg");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join(SETTINGS_FILE),
            r#"{"dst":"/new/wc","excludes":["docs"]}"#,
        )
        .unwrap();
        let store = ConfigStore::load_from(&cfg_dir, &legacy).unwrap();
        let s = store.settings();
        assert!(s.migrated);
        assert_eq!(s.svn_url, "https://x/中/trunk");
        assert_eq!(s.dst, "/new/wc");
        assert_eq!(s.excludes, vec!["docs"]);
        assert!(s.trust_server_cert);
        assert_eq!(s.theme, "晴昼");

        // 旧文件不被修改。
        assert_eq!(fs::read(&legacy).unwrap(), before);

        // 修改旧文件后再次加载：migrated=true，不再读取旧文件。
        fs::write(&legacy, r#"{"svn_url":"https://changed/trunk"}"#).unwrap();
        let again = ConfigStore::load_from(&cfg_dir, &legacy).unwrap();
        assert_eq!(again.settings().svn_url, "https://x/中/trunk");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_or_non_object_json_falls_back_to_defaults() {
        let dir = temp_dir("broken");
        let legacy = dir.join("legacy.json");
        fs::write(dir.join(SETTINGS_FILE), "{ not json").unwrap();
        let store = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert_eq!(store.settings().theme, "晴昼");
        assert!(store.settings().migrated);

        fs::write(dir.join(SETTINGS_FILE), "[1,2,3]").unwrap();
        let store = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert_eq!(store.settings().diff_tool, "ask");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_object_uses_defaults_for_missing_fields() {
        let dir = temp_dir("partial");
        let legacy = dir.join("legacy.json");
        fs::write(
            dir.join(SETTINGS_FILE),
            r#"{"theme":"暖阳","migrated":true,"unknown_field":123}"#,
        )
        .unwrap();
        let store = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert_eq!(store.settings().theme, "晴昼");
        assert_eq!(store.settings().diff_tool, "ask");
        // 旧版暗色名迁移为 夜航；新主题名原样保留。
        fs::write(
            dir.join(SETTINGS_FILE),
            r#"{"theme":"深空","migrated":true}"#,
        )
        .unwrap();
        assert_eq!(
            ConfigStore::load_from(&dir, &legacy)
                .unwrap()
                .settings()
                .theme,
            "夜航"
        );
        assert!(!store.settings().trust_server_cert);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_wc_paths_push_clear_and_truncate() {
        let dir = temp_dir("recent-wc");
        let legacy = dir.join("legacy.json");
        let mut store = ConfigStore::load_from(&dir, &legacy).unwrap();
        for i in 0..12 {
            store.push_recent_wc_path(&format!("/tmp/wc{i}/")).unwrap();
        }
        assert_eq!(store.settings().recent_wc_paths.len(), 10);
        assert_eq!(store.settings().recent_wc_paths[0], "/tmp/wc11");
        store.push_recent_wc_path("/tmp/wc5").unwrap();
        assert_eq!(store.settings().recent_wc_paths[0], "/tmp/wc5");
        assert_eq!(store.settings().recent_wc_paths.len(), 10);
        let loaded = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert_eq!(loaded.settings().recent_wc_paths[0], "/tmp/wc5");
        store.clear_recent_wc_paths().unwrap();
        assert!(store.settings().recent_wc_paths.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_url_push_clear_and_truncate() {
        let dir = temp_dir("recent");
        let legacy = dir.join("legacy.json");
        let mut store = ConfigStore::load_from(&dir, &legacy).unwrap();
        for i in 0..12 {
            store.push_recent_url(&format!("https://x/r{i}/")).unwrap();
        }
        assert_eq!(store.settings().recent_repo_urls.len(), 10);
        assert_eq!(store.settings().recent_repo_urls[0], "https://x/r11");
        store.push_recent_url("https://x/r5").unwrap();
        assert_eq!(store.settings().recent_repo_urls[0], "https://x/r5");
        assert_eq!(store.settings().recent_repo_urls.len(), 10);
        store.clear_recent_urls().unwrap();
        assert!(store.settings().recent_repo_urls.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_wc_paths_add_dedup_and_remove() {
        let dir = temp_dir("saved-wc");
        let legacy = dir.join("legacy.json");
        let mut store = ConfigStore::load_from(&dir, &legacy).unwrap();
        store.add_saved_wc_path("/tmp/proj-a/").unwrap();
        store.add_saved_wc_path("/tmp/proj-b").unwrap();
        store.add_saved_wc_path("/tmp/proj-a").unwrap();
        assert_eq!(
            store.settings().saved_wc_paths,
            vec!["/tmp/proj-a", "/tmp/proj-b"]
        );
        let loaded = ConfigStore::load_from(&dir, &legacy).unwrap();
        assert_eq!(
            loaded.settings().saved_wc_paths,
            vec!["/tmp/proj-a", "/tmp/proj-b"]
        );
        store.remove_saved_wc_path("/tmp/proj-a/").unwrap();
        assert_eq!(store.settings().saved_wc_paths, vec!["/tmp/proj-b"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
