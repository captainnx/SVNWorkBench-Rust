//! 本地目录/工作副本快速判定、逐层下载所需的本机辅助函数。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use svnwb_core::download::{LocalKind, classify_local_kind};
use svnwb_core::xml::{parse_info_url, parse_status_have};

use crate::binary::svn_command;

/// 安全拼接相对路径：拒绝绝对路径、`..` 与根前缀；规范化前后斜杠。
pub fn safe_join(dst: &Path, rel: &str) -> Option<PathBuf> {
    if rel.starts_with('/') || rel.starts_with('\\') {
        return None;
    }
    let mut out = dst.to_path_buf();
    let mut any = false;
    for part in rel.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        out.push(part);
        any = true;
    }
    if any { Some(out) } else { None }
}

/// 相对路径下（跳过隐藏目录）的直接子目录名，已排序。
pub fn local_dirs(root: &Path, rel: &str) -> Vec<String> {
    let base = if rel.is_empty() {
        root.to_path_buf()
    } else {
        match safe_join(root, rel) {
            Some(path) => path,
            None => return Vec::new(),
        }
    };
    let Ok(entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// 快速判定本地目录与远端 URL 关系（只跑 `svn info`，毫秒级；排除状态另行读取）。
pub fn read_local_kind(url: &str, dst: &Path, svn_bin: &str) -> LocalKind {
    if dst.as_os_str().is_empty() {
        return LocalKind::None;
    }
    let Ok(meta) = fs::metadata(dst) else {
        return LocalKind::None;
    };
    if !meta.is_dir() {
        return LocalKind::File;
    }
    let local_url = svn_command(svn_bin)
        .args(["info", "--xml", "--non-interactive"])
        .arg(dst)
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            let url = parse_info_url(&text);
            (!url.is_empty()).then_some(url)
        });
    if let Some(local_url) = local_url {
        return classify_local_kind(url, Some(&local_url), true, true, false);
    }
    let is_empty = fs::read_dir(dst)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false);
    if is_empty {
        LocalKind::Fresh
    } else {
        LocalKind::Unknown
    }
}

/// 读取同源工作副本已下载条目集合（`svn status -v --xml`）；失败返回 None。
pub fn read_status_have(dst: &Path, svn_bin: &str) -> Option<BTreeSet<String>> {
    let out = svn_command(svn_bin)
        .args(["status", "-v", "--xml", "--non-interactive"])
        .current_dir(dst)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_status_have(&String::from_utf8_lossy(&out.stdout), dst)
}

/// 把 `rel` 拼到 `dst` 下并返回存在的路径（用于 exclude/restore 前判断条目在本地是否存在）。
pub fn existing_rel_path(dst: &Path, rel: &str) -> Option<PathBuf> {
    let path = safe_join(dst, rel)?;
    if path.symlink_metadata().is_ok() {
        Some(path)
    } else {
        None
    }
}

/// 判断相对路径是否是普通的安全相对路径（不含 `..`/绝对前缀）；空串视为不安全。
pub fn is_safe_rel(rel: &str) -> bool {
    if rel.trim().is_empty() {
        return false;
    }
    let path = Path::new(rel);
    !path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_rejects_traversal_and_absolute() {
        assert_eq!(
            safe_join(Path::new("/tmp/wc"), "lib/Win"),
            Some(PathBuf::from("/tmp/wc/lib/Win"))
        );
        assert_eq!(
            safe_join(Path::new("/tmp/wc"), "./a//b/"),
            Some(PathBuf::from("/tmp/wc/a/b"))
        );
        assert_eq!(safe_join(Path::new("/tmp/wc"), "../etc"), None);
        assert_eq!(safe_join(Path::new("/tmp/wc"), "a/../../etc"), None);
        assert_eq!(safe_join(Path::new("/tmp/wc"), "/etc/passwd"), None);
        assert_eq!(safe_join(Path::new("/tmp/wc"), ""), None);
    }

    #[test]
    fn is_safe_rel_checks_relative_normal_paths() {
        assert!(is_safe_rel("lib/Win"));
        assert!(is_safe_rel("a/b/c.txt"));
        assert!(!is_safe_rel(""));
        assert!(!is_safe_rel(".."));
        assert!(!is_safe_rel("a/../b"));
        assert!(!is_safe_rel("/abs"));
    }

    #[test]
    fn local_dirs_lists_non_hidden_sorted_dirs() {
        let dir = std::env::temp_dir().join(format!("svnwb-local-dirs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("b")).unwrap();
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::create_dir_all(dir.join(".svn")).unwrap();
        fs::write(dir.join("file.txt"), "x").unwrap();
        assert_eq!(local_dirs(&dir, ""), vec!["a", "b"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
