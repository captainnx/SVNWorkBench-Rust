//! 类型化的 svn 操作、参数构造与输入校验。

use std::path::{Path, PathBuf};

/// `svn log` 的目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogSource {
    WorkCopy(PathBuf),
    Url(String),
}

/// 提交历史版本对比目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogDiffTarget {
    /// 整版本：地址或工作副本（cwd），`svn diff --internal-diff -c N [target]`。
    Whole {
        url: Option<String>,
        wc: Option<PathBuf>,
    },
    /// 单文件：一律按仓库地址，避免本地节点不存在导致 E155010。
    File(String),
}

/// “更新到版本”的深度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateDepth {
    Infinity,
    Immediates,
    Files,
    Empty,
}

impl UpdateDepth {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Infinity, "infinity"),
        (Self::Immediates, "immediates"),
        (Self::Files, "files"),
        (Self::Empty, "empty"),
    ];

    pub fn arg(self) -> &'static str {
        match self {
            Self::Infinity => "infinity",
            Self::Immediates => "immediates",
            Self::Files => "files",
            Self::Empty => "empty",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Infinity => "完整递归（infinity）",
            Self::Immediates => "仅直接子项（immediates）",
            Self::Files => "仅文件（files）",
            Self::Empty => "仅目录本身（empty）",
        }
    }

    pub fn from_arg(value: &str) -> Self {
        match value {
            "immediates" => Self::Immediates,
            "files" => Self::Files,
            "empty" => Self::Empty,
            _ => Self::Infinity,
        }
    }
}

/// 冲突解决方式（`svn resolve --accept`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Working,
    Base,
    MineFull,
    TheirsFull,
    Merged,
}

impl ConflictChoice {
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::Working, "保留当前工作文件并标记已解决"),
        (Self::Base, "回退到基线版本"),
        (Self::MineFull, "采用本地版本（mine-full）"),
        (Self::TheirsFull, "采用仓库版本（theirs-full）"),
        (Self::Merged, "按手工合并结果标记已解决"),
    ];

    pub fn arg(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Base => "base",
            Self::MineFull => "mine-full",
            Self::TheirsFull => "theirs-full",
            Self::Merged => "merged",
        }
    }
}

/// 一次 svn 操作（参数在启动前由 Hub 校验）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvnOp {
    /// `svn info --xml <target>`；target 可以是工作副本路径或 URL。
    Info { target: String },
    /// `svn status --xml`（本地改动，不带 `-u`，不显示忽略的文件和目录）。
    Status { wc: PathBuf },
    /// `svn update`（更新整个工作副本）。
    Update { wc: PathBuf },
    /// `svn add --force --parents <paths>`。
    Add { wc: PathBuf, paths: Vec<String> },
    /// 先 `svn revert --depth=empty <shallow>`，再 `--depth=infinity <deep_roots>`。
    Revert {
        wc: PathBuf,
        shallow: Vec<String>,
        deep_roots: Vec<String>,
    },
    /// `svn delete --force <paths>`。
    Delete { wc: PathBuf, paths: Vec<String> },
    /// `svn commit -m <message> [paths...]`。
    Commit {
        wc: PathBuf,
        message: String,
        paths: Vec<String>,
    },
    /// `svn diff --internal-diff [path]`，原始字节按实际编码解码。
    Diff { wc: PathBuf, path: Option<String> },
    /// `svn cat -r BASE <path>` 写入 `out`（二进制保真）。
    Cat {
        wc: PathBuf,
        path: String,
        out: PathBuf,
    },
    /// `svn log --xml -v -l N -r HEAD:1`，随后 `svn info --xml` 取来源与仓库根。
    Log { source: LogSource, limit: u32 },
    /// `svn list --xml <url>`。
    List { url: String },
    /// `svn export [--force] <url> <dst>`。
    Export {
        url: String,
        dst: PathBuf,
        force: bool,
    },
    /// 检出或更新（逐层 set-depth）：目标不存在/空目录首次检出，同源工作副本增量更新并
    /// 先恢复 `restore` 再排除 `excludes`，异源工作副本拒绝。
    Download {
        url: String,
        dst: PathBuf,
        excludes: Vec<String>,
        restore: Vec<String>,
    },
    /// 某个提交版本与上一版本（`-c N`）的差异，供提交历史版本对比。
    LogDiff { rev: String, target: LogDiffTarget },
    /// 把 rN-1 与 rN 两版原始内容导出到 left/right（meld 左右对比用；缺失侧写空文件）。
    MeldPair {
        url: String,
        rev: String,
        left: PathBuf,
        right: PathBuf,
    },
    /// `svn update -r <rev> --depth <depth>`（更新到指定版本）。
    UpdateToRevision {
        wc: PathBuf,
        rev: String,
        depth: UpdateDepth,
    },
    /// `svn cleanup [--vacuum-pristines]`。
    Cleanup { wc: PathBuf, vacuum_pristines: bool },
    /// `svn resolve --accept <choice> -- <paths>`。
    Resolve {
        wc: PathBuf,
        paths: Vec<String>,
        accept: ConflictChoice,
    },
    /// `svn switch --accept postpone <url>`。
    Switch { wc: PathBuf, url: String },
    /// `svn relocate <from> <to>`。
    Relocate {
        wc: PathBuf,
        from: String,
        to: String,
    },
    /// 仓库内复制（创建分支/标签）：`svn copy --parents <from> <to> -m <message>`。
    BranchTag {
        from: String,
        to: String,
        message: String,
    },
    /// 反向合并某版本：`svn merge --accept postpone -c -<rev> <url>`。
    ReverseMerge {
        wc: PathBuf,
        url: String,
        rev: String,
    },
}

/// `svn log` 默认条数。
pub const DEFAULT_LOG_LIMIT: u32 = 50;
/// `svn log` 条数上限。
pub const MAX_LOG_LIMIT: u32 = 2000;

impl SvnOp {
    /// 界面/模式使用的英文模式键。
    pub fn mode_key(&self) -> &'static str {
        match self {
            Self::Info { .. } => "info",
            Self::Status { .. } => "status",
            Self::Update { .. } => "update",
            Self::Add { .. } => "add",
            Self::Revert { .. } => "revert",
            Self::Delete { .. } => "delete",
            Self::Commit { .. } => "commit",
            Self::Diff { .. } => "diff",
            Self::Cat { .. } => "cat",
            Self::Log { .. } => "log",
            Self::List { .. } => "list",
            Self::Export { .. } => "export",
            Self::Download { .. } => "download",
            Self::LogDiff { .. } => "logdiff",
            Self::MeldPair { .. } => "catpair",
            Self::UpdateToRevision { .. } => "updaterev",
            Self::Cleanup { .. } => "cleanup",
            Self::Resolve { .. } => "resolve",
            Self::Switch { .. } => "switch",
            Self::Relocate { .. } => "relocate",
            Self::BranchTag { .. } => "branchtag",
            Self::ReverseMerge { .. } => "reversemerge",
        }
    }

    /// 中文模式名（与界面文案一致）。
    pub fn mode_label(&self) -> &'static str {
        match self {
            Self::Info { .. } => "读取信息",
            Self::Status { .. } => "读取状态",
            Self::Update { .. } => "更新",
            Self::Add { .. } => "加入版本控制",
            Self::Revert { .. } => "恢复",
            Self::Delete { .. } => "删除",
            Self::Commit { .. } => "提交",
            Self::Diff { .. } => "生成差异",
            Self::Cat { .. } => "准备对比",
            Self::Log { .. } => "读取提交历史",
            Self::List { .. } => "读取目录",
            Self::Export { .. } => "导出",
            Self::Download { .. } => "下载",
            Self::LogDiff { .. } => "生成版本差异",
            Self::MeldPair { .. } => "准备两版内容",
            Self::UpdateToRevision { .. } => "更新到版本",
            Self::Cleanup { .. } => "清理工作副本",
            Self::Resolve { .. } => "解决冲突",
            Self::Switch { .. } => "切换工作副本",
            Self::Relocate { .. } => "重定位工作副本",
            Self::BranchTag { .. } => "创建分支/标签",
            Self::ReverseMerge { .. } => "撤销版本改动",
        }
    }

    /// 目标名（界面与日志显示的简洁名称）。
    pub fn target_name(&self) -> String {
        let from_path = |path: &Path| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "run".to_owned())
        };
        let from_url = |url: &str| {
            let trimmed = url.trim_end_matches('/');
            let tail = trimmed.rsplit('/').next().unwrap_or("");
            let decoded = svnwb_core::urlutil::decode_svn_url(tail);
            if decoded.is_empty() {
                "run".to_owned()
            } else {
                decoded
            }
        };
        let non_empty = |value: String| {
            if value.is_empty() {
                "run".to_owned()
            } else {
                value
            }
        };
        match self {
            Self::Info { target } => {
                if target.contains("://") {
                    non_empty(from_url(target))
                } else {
                    non_empty(from_path(Path::new(target)))
                }
            }
            Self::Status { wc }
            | Self::Update { wc }
            | Self::Add { wc, .. }
            | Self::Revert { wc, .. }
            | Self::Delete { wc, .. }
            | Self::Commit { wc, .. }
            | Self::Diff { wc, .. }
            | Self::Cat { wc, .. }
            | Self::UpdateToRevision { wc, .. }
            | Self::Cleanup { wc, .. }
            | Self::Resolve { wc, .. }
            | Self::Switch { wc, .. }
            | Self::Relocate { wc, .. }
            | Self::ReverseMerge { wc, .. } => non_empty(from_path(wc)),
            Self::Log { source, .. } => match source {
                LogSource::WorkCopy(wc) => non_empty(from_path(wc)),
                LogSource::Url(url) => non_empty(from_url(url)),
            },
            Self::List { url } | Self::Export { url, .. } | Self::Download { url, .. } => {
                non_empty(from_url(url))
            }
            Self::LogDiff { target, .. } => match target {
                LogDiffTarget::Whole { url: Some(url), .. } => non_empty(from_url(url)),
                LogDiffTarget::Whole { wc: Some(wc), .. } => non_empty(from_path(wc)),
                LogDiffTarget::Whole { .. } => "run".to_owned(),
                LogDiffTarget::File(url) => non_empty(from_url(url)),
            },
            Self::MeldPair { url, .. } => non_empty(from_url(url)),
            Self::BranchTag { to, from, .. } => {
                non_empty(from_url(if to.trim().is_empty() { from } else { to }))
            }
        }
    }

    /// 校验输入（失败时不启动任务，直接作为状态栏警告）。
    pub fn validate(&self) -> Result<(), String> {
        let check_wc = |wc: &Path| -> Result<(), String> {
            if wc.as_os_str().is_empty() {
                return Err("请先填写工作副本路径".to_owned());
            }
            if !wc.is_dir() {
                return Err(format!("工作副本目录不存在: {}", wc.display()));
            }
            Ok(())
        };
        match self {
            Self::Info { target } => {
                if target.trim().is_empty() {
                    return Err("请填写 SVN 地址或工作副本路径".to_owned());
                }
            }
            Self::Status { wc } | Self::Update { wc } | Self::Diff { wc, .. } => check_wc(wc)?,
            Self::Add { wc, paths } | Self::Delete { wc, paths } => {
                check_wc(wc)?;
                if paths.is_empty() {
                    return Err("请先勾选要操作的条目".to_owned());
                }
            }
            Self::Revert {
                wc,
                shallow,
                deep_roots,
            } => {
                check_wc(wc)?;
                if shallow.is_empty() && deep_roots.is_empty() {
                    return Err("请先勾选要恢复的条目".to_owned());
                }
            }
            Self::Commit { wc, message, .. } => {
                check_wc(wc)?;
                if message.trim().is_empty() {
                    return Err("请填写提交说明".to_owned());
                }
            }
            Self::Cat { wc, path, out } => {
                check_wc(wc)?;
                if path.trim().is_empty() {
                    return Err("请选择要对比的条目".to_owned());
                }
                if out.as_os_str().is_empty() {
                    return Err("缺少对比基线的输出路径".to_owned());
                }
            }
            Self::Log { source, .. } => match source {
                LogSource::WorkCopy(wc) => check_wc(wc)?,
                LogSource::Url(url) => {
                    if url.trim().is_empty() {
                        return Err("请先指定 SVN 地址或工作副本路径".to_owned());
                    }
                }
            },
            Self::List { url } => {
                if url.trim().is_empty() {
                    return Err("请填写 SVN 地址".to_owned());
                }
            }
            Self::Export { url, dst, .. } => {
                if url.trim().is_empty() {
                    return Err("请先选择要导出的目录或文件".to_owned());
                }
                if dst.as_os_str().is_empty() {
                    return Err("请选择导出到的本地文件夹".to_owned());
                }
            }
            Self::Download { url, dst, .. } => {
                if url.trim().is_empty() {
                    return Err("请填写 SVN 地址".to_owned());
                }
                if dst.as_os_str().is_empty() {
                    return Err("请填写本地目录".to_owned());
                }
                if dst.is_file() {
                    return Err(format!("本地目录路径已被文件占用: {}", dst.display()));
                }
            }
            Self::LogDiff { rev, target } => {
                if rev.trim().is_empty() {
                    return Err("请先选中要对比的版本".to_owned());
                }
                match target {
                    LogDiffTarget::Whole {
                        url: None,
                        wc: None,
                    } => {
                        return Err("请先指定 SVN 地址或工作副本路径".to_owned());
                    }
                    LogDiffTarget::Whole { wc: Some(wc), .. } => check_wc(wc)?,
                    _ => {}
                }
            }
            Self::MeldPair {
                url,
                rev,
                left,
                right,
            } => {
                if url.trim().is_empty() || rev.trim().is_empty() {
                    return Err("缺少版本或地址".to_owned());
                }
                if left.as_os_str().is_empty() || right.as_os_str().is_empty() {
                    return Err("缺少临时输出路径".to_owned());
                }
            }
            Self::UpdateToRevision { wc, rev, .. } => {
                check_wc(wc)?;
                let rev = rev.trim();
                if rev.is_empty() {
                    return Err("请填写要更新到的版本（HEAD 或版本号）".to_owned());
                }
                if rev != "HEAD" && !rev.chars().all(|c| c.is_ascii_digit()) {
                    return Err("版本号必须是 HEAD 或非负整数".to_owned());
                }
            }
            Self::Cleanup { wc, .. } => check_wc(wc)?,
            Self::Resolve { wc, paths, .. } => {
                check_wc(wc)?;
                if paths.is_empty() {
                    return Err("请先勾选要解决冲突的条目".to_owned());
                }
            }
            Self::Switch { wc, url } => {
                check_wc(wc)?;
                if url.trim().is_empty() {
                    return Err("请填写要切换到的 SVN 地址".to_owned());
                }
            }
            Self::Relocate { wc, from, to } => {
                check_wc(wc)?;
                if from.trim().is_empty() || to.trim().is_empty() {
                    return Err("请填写原地址与新地址".to_owned());
                }
                if from.trim() == to.trim() {
                    return Err("原地址与新地址不能相同".to_owned());
                }
            }
            Self::BranchTag { from, to, message } => {
                if from.trim().is_empty() {
                    return Err("请填写源 SVN 地址".to_owned());
                }
                if to.trim().is_empty() {
                    return Err("请填写目标分支/标签地址".to_owned());
                }
                if from.trim() == to.trim() {
                    return Err("目标地址不能与源地址相同".to_owned());
                }
                if message.trim().is_empty() {
                    return Err("请填写提交说明".to_owned());
                }
            }
            Self::ReverseMerge { wc, url, rev } => {
                check_wc(wc)?;
                if url.trim().is_empty() {
                    return Err("缺少要撤销改动的仓库地址".to_owned());
                }
                if rev.trim().is_empty() || !rev.trim().chars().all(|c| c.is_ascii_digit()) {
                    return Err("版本号必须是非负整数".to_owned());
                }
            }
        }
        Ok(())
    }

    /// 单条 svn 命令的基础参数（不含 "svn"、证书、凭据；Revert 在 Runner 里拆成两条）。
    pub fn base_args(&self) -> Vec<String> {
        match self {
            Self::Info { target } => s(&["info", "--xml", target]),
            Self::Status { .. } => s(&["status", "--xml"]),
            Self::Update { .. } => s(&["update"]),
            Self::Add { paths, .. } => {
                let mut args = s(&["add", "--force", "--parents"]);
                args.extend(paths.iter().cloned());
                args
            }
            Self::Revert { .. }
            | Self::Download { .. }
            | Self::LogDiff { .. }
            | Self::MeldPair { .. } => Vec::new(),
            Self::UpdateToRevision { rev, depth, .. } => s(&[
                "update",
                "--accept",
                "postpone",
                "-r",
                rev.trim(),
                &format!("--depth={}", depth.arg()),
            ]),
            Self::Cleanup {
                vacuum_pristines, ..
            } => {
                let mut args = s(&["cleanup"]);
                if *vacuum_pristines {
                    args.push("--vacuum-pristines".to_owned());
                }
                args
            }
            Self::Resolve { paths, accept, .. } => {
                let mut args = s(&["resolve", "--accept", accept.arg(), "--"]);
                args.extend(paths.iter().cloned());
                args
            }
            Self::Switch { url, .. } => s(&["switch", "--accept", "postpone", url.trim()]),
            Self::Relocate { from, to, .. } => s(&["relocate", from.trim(), to.trim()]),
            Self::BranchTag { from, to, message } => {
                s(&["copy", "--parents", from.trim(), to.trim(), "-m", message])
            }
            Self::ReverseMerge { url, rev, .. } => s(&[
                "merge",
                "--accept",
                "postpone",
                "-c",
                &format!("-{}", rev.trim()),
                url.trim(),
            ]),
            Self::Delete { paths, .. } => {
                let mut args = s(&["delete", "--force"]);
                args.extend(paths.iter().cloned());
                args
            }
            Self::Commit { message, paths, .. } => {
                let mut args = s(&["commit", "-m", message]);
                args.extend(paths.iter().cloned());
                args
            }
            Self::Diff { path, .. } => {
                let mut args = s(&["diff", "--internal-diff"]);
                if let Some(path) = path.as_ref().filter(|p| !p.trim().is_empty()) {
                    args.push(path.clone());
                }
                args
            }
            Self::Cat { path, .. } => s(&["cat", "-r", "BASE", path]),
            Self::Log { source, limit } => {
                let limit = if *limit == 0 {
                    DEFAULT_LOG_LIMIT
                } else {
                    (*limit).clamp(1, MAX_LOG_LIMIT)
                };
                let mut args = s(&[
                    "log",
                    "--xml",
                    "-v",
                    "-l",
                    &limit.to_string(),
                    "-r",
                    "HEAD:1",
                ]);
                if let LogSource::Url(url) = source {
                    args.push(url.clone());
                }
                args
            }
            Self::List { url } => s(&["list", "--xml", url]),
            Self::Export { url, dst, force } => {
                let mut args = s(&["export"]);
                if *force {
                    args.push("--force".to_owned());
                }
                args.push(url.clone());
                args.push(dst.to_string_lossy().into_owned());
                args
            }
        }
    }

    /// 命令工作目录。
    pub fn cwd(&self) -> Option<&Path> {
        match self {
            Self::Info { .. }
            | Self::List { .. }
            | Self::Export { .. }
            | Self::Download { .. }
            | Self::LogDiff { .. }
            | Self::MeldPair { .. }
            | Self::BranchTag { .. } => None,
            Self::Status { wc }
            | Self::Update { wc }
            | Self::Add { wc, .. }
            | Self::Revert { wc, .. }
            | Self::Delete { wc, .. }
            | Self::Commit { wc, .. }
            | Self::Diff { wc, .. }
            | Self::Cat { wc, .. }
            | Self::UpdateToRevision { wc, .. }
            | Self::Cleanup { wc, .. }
            | Self::Resolve { wc, .. }
            | Self::Switch { wc, .. }
            | Self::Relocate { wc, .. }
            | Self::ReverseMerge { wc, .. } => Some(wc.as_path()),
            Self::Log { source, .. } => match source {
                LogSource::WorkCopy(wc) => Some(wc.as_path()),
                LogSource::Url(_) => None,
            },
        }
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_wc() -> PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn status_and_add_delete_arguments() {
        let wc = temp_wc();
        let status = SvnOp::Status { wc: wc.clone() };
        assert_eq!(status.base_args(), vec!["status", "--xml"]);
        assert_eq!(status.cwd(), Some(wc.as_path()));
        assert_eq!(status.mode_key(), "status");
        assert_eq!(status.mode_label(), "读取状态");

        let add = SvnOp::Add {
            wc: wc.clone(),
            paths: vec!["a.c".into(), "docs".into()],
        };
        assert_eq!(
            add.base_args(),
            vec!["add", "--force", "--parents", "a.c", "docs"]
        );
        let delete = SvnOp::Delete {
            wc,
            paths: vec!["x.txt".into()],
        };
        assert_eq!(delete.base_args(), vec!["delete", "--force", "x.txt"]);
    }

    #[test]
    fn commit_and_diff_arguments() {
        let wc = temp_wc();
        let commit = SvnOp::Commit {
            wc: wc.clone(),
            message: "修复 问题".into(),
            paths: vec!["src/a.c".into()],
        };
        assert_eq!(
            commit.base_args(),
            vec!["commit", "-m", "修复 问题", "src/a.c"]
        );
        let diff_all = SvnOp::Diff {
            wc: wc.clone(),
            path: None,
        };
        assert_eq!(diff_all.base_args(), vec!["diff", "--internal-diff"]);
        let diff_one = SvnOp::Diff {
            wc,
            path: Some("src/a.c".into()),
        };
        assert_eq!(
            diff_one.base_args(),
            vec!["diff", "--internal-diff", "src/a.c"]
        );
    }

    #[test]
    fn log_arguments_force_head_to_first_and_clamp_limit() {
        let wc = temp_wc();
        let op = SvnOp::Log {
            source: LogSource::WorkCopy(wc.clone()),
            limit: 50,
        };
        assert_eq!(
            op.base_args(),
            vec!["log", "--xml", "-v", "-l", "50", "-r", "HEAD:1"]
        );
        assert_eq!(op.cwd(), Some(wc.as_path()));

        let op = SvnOp::Log {
            source: LogSource::Url("https://x/repo/trunk".into()),
            limit: 0,
        };
        assert_eq!(
            op.base_args(),
            vec![
                "log",
                "--xml",
                "-v",
                "-l",
                "50",
                "-r",
                "HEAD:1",
                "https://x/repo/trunk"
            ]
        );
        assert_eq!(op.cwd(), None);

        let op = SvnOp::Log {
            source: LogSource::Url("https://x/repo".into()),
            limit: 99999,
        };
        assert!(op.base_args().contains(&"2000".to_owned()));
    }

    #[test]
    fn info_list_cat_export_arguments() {
        let wc = temp_wc();
        assert_eq!(
            SvnOp::Info {
                target: "https://x/repo".into()
            }
            .base_args(),
            vec!["info", "--xml", "https://x/repo"]
        );
        assert_eq!(
            SvnOp::List {
                url: "https://x/repo/trunk".into()
            }
            .base_args(),
            vec!["list", "--xml", "https://x/repo/trunk"]
        );
        assert_eq!(
            SvnOp::Cat {
                wc: wc.clone(),
                path: "a.txt".into(),
                out: "/tmp/out".into()
            }
            .base_args(),
            vec!["cat", "-r", "BASE", "a.txt"]
        );
        assert_eq!(
            SvnOp::Export {
                url: "https://x/repo/trunk".into(),
                dst: "/tmp/exp".into(),
                force: true
            }
            .base_args(),
            vec!["export", "--force", "https://x/repo/trunk", "/tmp/exp"]
        );
        let no_force = SvnOp::Export {
            url: "u".into(),
            dst: "d".into(),
            force: false,
        };
        assert_eq!(no_force.base_args(), vec!["export", "u", "d"]);
    }

    #[test]
    fn validation_rejects_empty_and_missing_inputs() {
        let wc = std::env::temp_dir();
        assert!(SvnOp::Status { wc: wc.clone() }.validate().is_ok());
        assert!(SvnOp::Status { wc: PathBuf::new() }.validate().is_err());
        assert!(
            SvnOp::Status {
                wc: "/definitely/not/here".into()
            }
            .validate()
            .unwrap_err()
            .contains("工作副本目录不存在")
        );
        assert_eq!(
            SvnOp::Add {
                wc: wc.clone(),
                paths: vec![]
            }
            .validate()
            .unwrap_err(),
            "请先勾选要操作的条目"
        );
        assert_eq!(
            SvnOp::Revert {
                wc: wc.clone(),
                shallow: vec![],
                deep_roots: vec![]
            }
            .validate()
            .unwrap_err(),
            "请先勾选要恢复的条目"
        );
        assert_eq!(
            SvnOp::Commit {
                wc,
                message: "  ".into(),
                paths: vec![]
            }
            .validate()
            .unwrap_err(),
            "请填写提交说明"
        );
        assert_eq!(
            SvnOp::List { url: " ".into() }.validate().unwrap_err(),
            "请填写 SVN 地址"
        );
        assert!(SvnOp::Info { target: "".into() }.validate().is_err());
        assert!(
            SvnOp::Cat {
                wc: std::env::temp_dir(),
                path: "a".into(),
                out: PathBuf::new()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn target_names_for_logs() {
        assert_eq!(
            SvnOp::Status {
                wc: "/home/u/project".into()
            }
            .target_name(),
            "project"
        );
        assert_eq!(
            SvnOp::List {
                url: "https://x/svn/%E4%B8%AD%E6%96%87/".into()
            }
            .target_name(),
            "中文"
        );
        assert_eq!(
            SvnOp::Info {
                target: "/home/u/wc".into()
            }
            .target_name(),
            "wc"
        );
        assert_eq!(SvnOp::Update { wc: "/".into() }.target_name(), "run");
        assert_eq!(
            SvnOp::Log {
                source: LogSource::Url("https://x/repo/".into()),
                limit: 1
            }
            .target_name(),
            "repo"
        );
    }
}

#[cfg(test)]
mod tortoise_workflow_tests {
    use super::*;

    fn wc() -> PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn update_revision_cleanup_resolve_switch_relocate_arguments() {
        let wc = wc();
        let update = SvnOp::UpdateToRevision {
            wc: wc.clone(),
            rev: "123".into(),
            depth: UpdateDepth::Immediates,
        };
        assert_eq!(
            update.base_args(),
            vec![
                "update",
                "--accept",
                "postpone",
                "-r",
                "123",
                "--depth=immediates"
            ]
        );
        assert!(update.validate().is_ok());
        assert!(
            SvnOp::UpdateToRevision {
                wc: wc.clone(),
                rev: "HEAD~1".into(),
                depth: UpdateDepth::Infinity,
            }
            .validate()
            .is_err()
        );
        assert_eq!(update.mode_key(), "updaterev");

        let cleanup = SvnOp::Cleanup {
            wc: wc.clone(),
            vacuum_pristines: true,
        };
        assert_eq!(cleanup.base_args(), vec!["cleanup", "--vacuum-pristines"]);
        assert_eq!(
            SvnOp::Cleanup {
                wc: wc.clone(),
                vacuum_pristines: false
            }
            .base_args(),
            vec!["cleanup"]
        );

        let resolve = SvnOp::Resolve {
            wc: wc.clone(),
            paths: vec!["a.txt".into(), "b.txt".into()],
            accept: ConflictChoice::MineFull,
        };
        assert_eq!(
            resolve.base_args(),
            vec!["resolve", "--accept", "mine-full", "--", "a.txt", "b.txt"]
        );
        assert!(
            SvnOp::Resolve {
                wc: wc.clone(),
                paths: vec![],
                accept: ConflictChoice::Working,
            }
            .validate()
            .is_err()
        );

        let switch = SvnOp::Switch {
            wc: wc.clone(),
            url: "https://example.com/repo/branch".into(),
        };
        assert_eq!(
            switch.base_args(),
            vec![
                "switch",
                "--accept",
                "postpone",
                "https://example.com/repo/branch"
            ]
        );
        assert!(switch.validate().is_ok());
        assert_eq!(switch.cwd(), Some(wc.as_path()));

        let relocate = SvnOp::Relocate {
            wc: wc.clone(),
            from: "https://old/repo".into(),
            to: "https://new/repo".into(),
        };
        assert_eq!(
            relocate.base_args(),
            vec!["relocate", "https://old/repo", "https://new/repo"]
        );
        assert!(relocate.validate().is_ok());
        assert!(
            SvnOp::Relocate {
                wc: wc.clone(),
                from: "same".into(),
                to: "same".into(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn branch_tag_and_reverse_merge_arguments_and_validation() {
        let wc = wc();
        let branch = SvnOp::BranchTag {
            from: "https://example.com/repo/trunk".into(),
            to: "https://example.com/repo/branches/x".into(),
            message: "branch x".into(),
        };
        assert_eq!(
            branch.base_args(),
            vec![
                "copy",
                "--parents",
                "https://example.com/repo/trunk",
                "https://example.com/repo/branches/x",
                "-m",
                "branch x"
            ]
        );
        assert!(branch.validate().is_ok());
        assert_eq!(branch.cwd(), None);
        assert_eq!(branch.mode_key(), "branchtag");
        assert_eq!(branch.target_name(), "x");
        assert!(
            SvnOp::BranchTag {
                from: "https://a".into(),
                to: "https://a".into(),
                message: "m".into(),
            }
            .validate()
            .is_err()
        );
        assert!(
            SvnOp::BranchTag {
                from: "https://a".into(),
                to: "https://b".into(),
                message: " ".into(),
            }
            .validate()
            .is_err()
        );

        let merge = SvnOp::ReverseMerge {
            wc: wc.clone(),
            url: "https://example.com/repo".into(),
            rev: "42".into(),
        };
        assert_eq!(
            merge.base_args(),
            vec![
                "merge",
                "--accept",
                "postpone",
                "-c",
                "-42",
                "https://example.com/repo"
            ]
        );
        assert!(merge.validate().is_ok());
        assert_eq!(merge.cwd(), Some(wc.as_path()));
        assert!(
            SvnOp::ReverseMerge {
                wc,
                url: "https://example.com/repo".into(),
                rev: "HEAD".into(),
            }
            .validate()
            .is_err()
        );
    }
}
