//! 集成 SVN 客户端可执行文件与运行时环境解析。
//!
//! 查找优先级：
//! 1. 环境变量 `SVNWB_SVN_BIN`（显式覆盖，便于测试与自定义）
//! 2. 当前可执行文件旁的内置客户端：
//!    - `<exe_dir>/../Resources/svn/bin/svn`（macOS `.app` bundle）
//!    - `<exe_dir>/svn/bin/svn`（便携目录布局）
//!    - `<exe_dir>/../lib/svnworkbench/svn/bin/svn`（类 Unix 打包布局）
//!    - 非系统 bin 目录下的同级 `<exe_dir>/svn`（如 AppImage 或独立目录）
//! 3. macOS 下若 `PATH` 中无 `svn`，回退探测常见包管理器路径（Homebrew / MacPorts）
//! 4. 默认回退 `"svn"`（交由系统 `PATH` 查找）

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 显式覆盖 `svn` 可执行文件路径的环境变量名。
pub const SVN_BIN_ENV: &str = "SVNWB_SVN_BIN";

#[cfg(windows)]
const SVN_EXE_NAME: &str = "svn.exe";
#[cfg(not(windows))]
const SVN_EXE_NAME: &str = "svn";

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_system_bin_dir(dir: &Path) -> bool {
    matches!(
        dir.to_str(),
        Some("/bin" | "/usr/bin" | "/usr/local/bin" | "/opt/homebrew/bin" | "/opt/local/bin")
    )
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

fn push_candidates_for_exe_dir(out: &mut Vec<PathBuf>, exe_dir: &Path) {
    if let Some(parent) = exe_dir.parent() {
        // macOS .app: Contents/MacOS/svnworkbench -> Contents/Resources/svn/bin/svn
        let mut bundle_svn = parent.to_path_buf();
        bundle_svn.extend(["Resources", "svn", "bin", SVN_EXE_NAME]);
        push_unique(out, bundle_svn);
    }
    // 便携目录布局：<exe_dir>/svn/bin/svn
    push_unique(out, exe_dir.join("svn").join("bin").join(SVN_EXE_NAME));
    if let Some(parent) = exe_dir.parent() {
        // 类 Unix 打包布局：<prefix>/bin/svnworkbench -> <prefix>/lib/svnworkbench/svn/bin/svn
        let parts = ["lib", "svnworkbench", "svn", "bin", SVN_EXE_NAME];
        let mut lib_svn = parent.to_path_buf();
        lib_svn.extend(parts);
        push_unique(out, lib_svn);
    }
    if !is_system_bin_dir(exe_dir) {
        push_unique(out, exe_dir.join(SVN_EXE_NAME));
    }
}

/// 根据可执行文件路径列出所有内置 `svn` 候选位置（按优先级排序）。
pub fn bundled_svn_candidates(current_exe: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(exe_dir) = current_exe.parent() {
        push_candidates_for_exe_dir(&mut candidates, exe_dir);
    }
    if let Ok(real_exe) = fs::canonicalize(current_exe)
        && real_exe != current_exe
        && let Some(real_dir) = real_exe.parent()
    {
        push_candidates_for_exe_dir(&mut candidates, real_dir);
    }
    candidates
}

#[cfg(target_os = "macos")]
fn command_in_path(name: &str, path_env: Option<&OsStr>) -> bool {
    let Some(paths) = path_env else {
        return false;
    };
    std::env::split_paths(paths).any(|dir| is_executable_file(&dir.join(name)))
}

/// 纯函数解析 `svn` 可执行路径（供测试与默认初始化复用）。
pub fn resolve_svn_bin_from(
    env_override: Option<OsString>,
    current_exe: Option<&Path>,
    path_env: Option<&OsStr>,
) -> String {
    if let Some(value) = env_override {
        let text = value.to_string_lossy().trim().to_owned();
        if !text.is_empty() {
            return text;
        }
    }
    if let Some(exe) = current_exe {
        for candidate in bundled_svn_candidates(exe) {
            if is_executable_file(&candidate) {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    #[cfg(target_os = "macos")]
    if !command_in_path(SVN_EXE_NAME, path_env) {
        for fallback in [
            "/opt/homebrew/bin/svn",
            "/usr/local/bin/svn",
            "/opt/local/bin/svn",
        ] {
            if is_executable_file(Path::new(fallback)) {
                return fallback.to_owned();
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path_env;
    SVN_EXE_NAME.to_owned()
}

/// 解析当前环境应使用的 `svn` 可执行文件路径。
pub fn resolve_svn_bin() -> String {
    let exe = std::env::current_exe().ok();
    let path_env = std::env::var_os("PATH");
    resolve_svn_bin_from(
        std::env::var_os(SVN_BIN_ENV),
        exe.as_deref(),
        path_env.as_deref(),
    )
}

/// 查找与指定 `svn` 可执行文件配套的 CA 证书文件（用于内置 OpenSSL 脱离宿主机路径验证 HTTPS）。
pub fn bundled_ca_cert_for(svn_bin: &str) -> Option<PathBuf> {
    let path = Path::new(svn_bin);
    if path.components().count() <= 1 && !path.is_absolute() {
        return None;
    }
    if let Some(bin_dir) = path.parent() {
        if let Some(svn_root) = bin_dir.parent() {
            let etc_cert = svn_root.join("etc").join("cert.pem");
            if etc_cert.is_file() {
                return Some(etc_cert);
            }
            let root_cert = svn_root.join("cert.pem");
            if root_cert.is_file() {
                return Some(root_cert);
            }
        }
        let sibling_cert = bin_dir.join("cert.pem");
        if sibling_cert.is_file() {
            return Some(sibling_cert);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let system_cert = Path::new("/etc/ssl/cert.pem");
        if system_cert.is_file() {
            return Some(system_cert.to_path_buf());
        }
    }
    None
}

/// 构造指向 `svn_bin` 的子进程命令，并在未显式设置 `SSL_CERT_FILE` 时自动补充内置 CA 证书。
pub fn svn_command(svn_bin: &str) -> Command {
    let mut cmd = Command::new(svn_bin);
    let has_cert_env = std::env::var_os("SSL_CERT_FILE").is_some_and(|v| !v.is_empty());
    if !has_cert_env && let Some(cert) = bundled_ca_cert_for(svn_bin) {
        cmd.env("SSL_CERT_FILE", cert);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_executable(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn env_override_takes_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let contents = tmp.path().join("SVNWorkBench.app/Contents");
        let exe = contents.join("MacOS/svnworkbench");
        let bundled = contents.join("Resources/svn/bin").join(SVN_EXE_NAME);
        make_executable(&bundled);

        let custom = OsString::from("/custom/bin/svn");
        let resolved = resolve_svn_bin_from(Some(custom), Some(&exe), None);
        assert_eq!(resolved, "/custom/bin/svn");
    }

    #[test]
    fn finds_macos_app_bundle_svn_and_ca_cert() {
        let tmp = tempfile::tempdir().unwrap();
        let contents = tmp.path().join("SVNWorkBench.app/Contents");
        let exe = contents.join("MacOS/svnworkbench");
        let bundled = contents.join("Resources/svn/bin").join(SVN_EXE_NAME);
        let cert = contents.join("Resources/svn/etc/cert.pem");
        make_executable(&bundled);
        fs::create_dir_all(cert.parent().unwrap()).unwrap();
        fs::write(&cert, "-----BEGIN CERTIFICATE-----\n").unwrap();

        let resolved = resolve_svn_bin_from(None, Some(&exe), None);
        assert_eq!(PathBuf::from(&resolved), bundled);
        assert_eq!(bundled_ca_cert_for(&resolved), Some(cert));
    }

    #[test]
    fn finds_portable_svn_layout_and_ignores_non_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("bin/svnworkbench");
        let portable = tmp.path().join("bin/svn/bin").join(SVN_EXE_NAME);
        let path_env = OsStr::new("/usr/bin");
        fs::create_dir_all(portable.parent().unwrap()).unwrap();
        fs::write(&portable, "not executable").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&portable).unwrap().permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&portable, perms).unwrap();
            let resolved = resolve_svn_bin_from(None, Some(&exe), Some(path_env));
            assert_ne!(PathBuf::from(&resolved), portable);
        }

        make_executable(&portable);
        let resolved = resolve_svn_bin_from(None, Some(&exe), Some(path_env));
        assert_eq!(PathBuf::from(&resolved), portable);
    }

    #[test]
    fn bare_svn_command_does_not_lookup_relative_ca_cert() {
        assert_eq!(bundled_ca_cert_for("svn"), None);
    }
}
