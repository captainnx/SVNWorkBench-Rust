//! 主窗口：工作副本页（真实 `svn info` / `svn status` / 提交 / 还原 / 删除 / 添加 / 更新）、
//! 后台任务事件接入、认证/证书弹窗、主题系统与自绘改动列表。
//!
//! 仅为测试/嵌入保留 `preview_data` 模式（示例改动、不调用 svn）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cpui::{
    Align, App, Color, FileDialog, FileDialogOutcome, Font, FontWeight, IconName, Key, Locale,
    Options, Rect, Response, Shortcut, Sizing, Style, Theme, Ui, accesskit::Role,
};
use svnwb_config::{
    ConfigStore, RECENT_WC_LIMIT, SAVED_WC_LIMIT, add_saved_wc_path, push_recent_wc_path,
    remove_saved_wc_path,
};
use svnwb_core::auth::{Credential, default_auth_dir, delete_credential, list_credentials};
use svnwb_core::change_list::{ChangeListState, Modifiers};
use svnwb_core::download::LocalKind;
use svnwb_core::encoding::{
    CAT_ENCODING_CHOICES, DiffStats, cat_display, decode_text, diff_stats, truncate_lines,
};
use svnwb_core::revert::{RevertPlan, plan_revert};
use svnwb_core::theme::{Palette, Rgb, THEME_DEFAULT};
use svnwb_core::urlutil::{
    decode_svn_url, is_excluded, join_url, parent_url_within, repo_path_to_url, topmost_paths,
};
use svnwb_core::xml::LogEntry;
use svnwb_svn::command::{ConflictChoice, LogDiffTarget, UpdateDepth};
use svnwb_svn::local::{read_local_kind, read_status_have};
use svnwb_svn::{
    Event as SvnEvent, Hub, HubOptions, LogKind as SvnLogKind, Reply, SvnOp, TaskError,
    TaskErrorKind, TaskResult, resolve_svn_bin,
};

use crate::browser::{
    BrowserItem, BrowserReply, BrowserService, BrowserSortColumn, BrowserSortState, Listing,
    sort_browser_items,
};
use crate::icons::{checkout_row_icon, file_icon, status_icon, theme_icon};

use crate::sample::sample_changes;
use crate::theme::{color, cpui_theme};
use crate::theme_registry::ThemeRegistry;
use crate::widgets::change_list::{self, ChangeListFrame, RowClick};

const WINDOW_WIDTH: f32 = 1120.0;
const WINDOW_HEIGHT: f32 = 780.0;
const WINDOW_TITLE: &str = "SVNWorkBench";
/// 桌面/任务栏应用标识（与 svnworkbench.desktop 文件名一致，配置目录仍用 APP_NAME）。
const APP_ID: &str = "svnworkbench";

/// 结果提示的语义类型（对应状态栏右下角常驻结果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Ok,
    Warn,
    Error,
    Info,
}

/// 运行日志行类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogKind {
    Cmd,
    Ok,
    Err,
    Warn,
    Info,
    Phase,
}

#[derive(Debug, Clone)]
struct LogLine {
    text: String,
    kind: LogKind,
}

/// 对比方式（`ask` / `meld` / `builtin`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffMode {
    Ask,
    Meld,
    Builtin,
}

impl DiffMode {
    const ALL: [(Self, &'static str); 3] = [
        (Self::Ask, "每次询问"),
        (Self::Meld, "总是用 meld"),
        (Self::Builtin, "总是用内置窗口"),
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Ask => "每次询问",
            Self::Meld => "meld",
            Self::Builtin => "内置窗口",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Meld => "meld",
            Self::Builtin => "builtin",
        }
    }

    fn from_key(value: &str) -> Self {
        match value {
            "meld" => Self::Meld,
            "builtin" => Self::Builtin,
            _ => Self::Ask,
        }
    }
}

enum ThemeAction {
    Select(String),
    ReloadCustom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LogRequestTarget {
    Url(String),
    WorkCopy(PathBuf),
}

impl LogRequestTarget {
    fn label(&self) -> String {
        match self {
            Self::Url(url) => short_url(url),
            Self::WorkCopy(wc) => wc
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "工作副本".to_owned()),
        }
    }
}

#[derive(Debug, Clone)]
struct LogViewState {
    entries: Vec<LogEntry>,
    target: LogRequestTarget,
    wc_url: String,
    root: String,
    label: String,
    selected: Option<usize>,
    selected_path: Option<usize>,
    limit: u32,
}

#[derive(Debug, Clone)]
struct CredentialsState {
    items: Vec<Credential>,
    selected: Option<usize>,
    notice: String,
    error: bool,
}

#[derive(Debug, Clone)]
struct DiffViewState {
    title: String,
    lines: Vec<String>,
    stats: DiffStats,
}

#[derive(Debug, Clone)]
struct WorkspaceDialogState {
    wc: String,
    url: String,
    initial_wc: String,
    initial_url: String,
}

#[derive(Debug, Clone)]
struct UpdateToRevState {
    rev: String,
    depth: UpdateDepth,
}

#[derive(Debug, Clone)]
struct CleanupState {
    vacuum_pristines: bool,
}

#[derive(Debug, Clone)]
struct ResolveState {
    choice: ConflictChoice,
    paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WcChangeMode {
    Switch,
    Relocate,
}

#[derive(Debug, Clone)]
struct WcChangeState {
    mode: WcChangeMode,
    url: String,
    from: String,
    to: String,
}

#[derive(Debug, Clone)]
struct BranchTagState {
    from: String,
    to: String,
    message: String,
    switch_after: bool,
}

#[derive(Debug, Clone)]
struct CommandPaletteState {
    query: String,
    selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteCommand {
    Workspace,
    Repository,
    Refresh,
    Update,
    ShowLog,
    UpdateToRevision,
    Cleanup,
    Resolve,
    SwitchRelocate,
    BranchTag,
    Credentials,
    AddWorkingCopy,
    WorkspaceSettings,
    CycleTheme,
}

impl PaletteCommand {
    const ALL: [(Self, IconName, &'static str); 14] = [
        (Self::Workspace, IconName::Files, "转到工作副本"),
        (Self::Repository, IconName::FolderOpen, "打开仓库浏览器"),
        (Self::Refresh, IconName::Refresh, "刷新工作副本状态"),
        (Self::Update, IconName::Sync, "更新工作副本"),
        (Self::ShowLog, IconName::History, "显示提交历史"),
        (
            Self::UpdateToRevision,
            IconName::DownloadLine,
            "更新到版本…",
        ),
        (Self::Cleanup, IconName::Eraser, "清理工作副本…"),
        (Self::Resolve, IconName::Check, "解决冲突…"),
        (
            Self::SwitchRelocate,
            IconName::ArrowLeftRight,
            "切换 / 重定位…",
        ),
        (Self::BranchTag, IconName::GitBranch, "创建分支 / 标签…"),
        (Self::Credentials, IconName::User, "管理登录凭据"),
        (Self::AddWorkingCopy, IconName::FolderPlus, "添加工作副本…"),
        (
            Self::WorkspaceSettings,
            IconName::Wrench,
            "工作副本与仓库设置…",
        ),
        (Self::CycleTheme, IconName::Palette, "切换下一套主题"),
    ];
}

#[derive(Debug, Clone)]
enum DiffAskAction {
    WorkCopy(String),
    LogFile {
        file_url: String,
        rev: String,
        title: String,
    },
}

#[derive(Debug, Clone)]
struct DiffAskState {
    action: DiffAskAction,
    remember: bool,
}

/// 正在等待结果的任务类型（用于把 Done 事件路由回界面状态）。
#[derive(Debug, Clone)]
enum PendingKind {
    Probe {
        origin: ProbeOrigin,
        path: String,
    },
    Status {
        quiet: bool,
    },
    Update,
    Add {
        count: usize,
    },
    Revert,
    Delete,
    Commit,
    Download {
        dst: PathBuf,
        url: String,
        excludes: Vec<String>,
    },
    Export,
    Diff {
        title: String,
    },
    MeldBaseline {
        path: String,
    },
    Log {
        target: LogRequestTarget,
        label: String,
        limit: u32,
    },
    LogDiff {
        title: String,
    },
    MeldPair {
        title: String,
        left_label: String,
        right_label: String,
    },
    UpdateToRevision {
        rev: String,
    },
    Cleanup,
    Resolve {
        count: usize,
    },
    Switch {
        url: String,
    },
    Relocate {
        scope: String,
    },
    BranchTag {
        url: String,
        switch_after: bool,
    },
    ReverseMerge {
        rev: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeOrigin {
    Startup,
    Manual,
    WcPicked,
}

/// 需要用户确认后才会执行的 SVN 操作。
#[derive(Debug, Clone)]
enum ConfirmAction {
    Commit {
        paths: Vec<String>,
        message: String,
    },
    Revert {
        plan: RevertPlan,
    },
    Delete {
        paths: Vec<String>,
    },
    Export {
        url: String,
        dst: PathBuf,
        force: bool,
    },
    DeleteCredentials {
        paths: Vec<PathBuf>,
    },
    ReverseMerge {
        wc: PathBuf,
        url: String,
        rev: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuickCheckAction {
    All,
    None,
    Invert,
    Status(svnwb_core::status::ItemStatus),
}

#[derive(Debug, Clone)]
struct ConfirmDialog {
    action: ConfirmAction,
    title: String,
    body: String,
    ok_text: String,
    danger: bool,
}

#[derive(Debug, Clone)]
enum AskDialog {
    Auth { message: String },
    Cert { message: String },
}

#[derive(Debug, Clone)]
enum DirLoad {
    Loading,
    Loaded(Vec<BrowserItem>),
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserBlankSource {
    Card,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserTreePart {
    Row,
    Label,
    Arrow,
}

#[derive(Debug, Clone, Copy)]
struct BrowserTreeResponses {
    row: Response,
    label: Response,
    arrow: Response,
}

#[derive(Debug, Clone)]
enum BrowserMenuAction {
    Checkout(String),
    Export(String),
    ViewCat(String),
    Refresh(String),
    Copy(String),
    ViewLog(String),
}

#[derive(Debug, Clone)]
enum CheckoutUiAction {
    Select(String),
    Toggle(String),
    Expand(String),
    SelectAll,
    SelectNone,
    Invert,
}

#[derive(Debug, Clone)]
struct CatState {
    url: String,
    raw: Vec<u8>,
    encoding: Option<&'static str>,
    loading: bool,
}

#[derive(Debug, Clone)]
struct CheckoutNode {
    rel: String,
    name: String,
    is_dir: bool,
    url: String,
    children_loaded: bool,
    expanded: bool,
    loading: bool,
    checked: bool,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct CheckoutState {
    url: String,
    dst: String,
    nodes: BTreeMap<String, CheckoutNode>,
    selected: Option<String>,
    loading_root: bool,
    local_kind: LocalKind,
    have: BTreeSet<String>,
    last_dst: String,
    notice: String,
    initial_excludes: Vec<String>,
}

#[derive(Debug, Clone)]
struct CheckoutRow {
    rel: String,
    name: String,
    depth: usize,
    is_dir: bool,
    expanded: bool,
    loading: bool,
    checked: bool,
    error: Option<String>,
}

/// 主应用状态。所有界面状态都由应用持有，主题切换只换颜色、不重建状态。
pub struct WorkbenchApp {
    started_at: Instant,
    trace_startup: bool,
    bench_quit: bool,
    first_frame_seen: bool,
    first_update_seen: bool,
    preview_data: bool,

    hub: Hub,
    pending: Option<PendingKind>,
    url_auto: Option<String>,
    wc_ok_path: Option<String>,
    startup_pending: bool,
    startup_from_config: bool,
    confirm: Option<ConfirmDialog>,
    ask: Option<AskDialog>,
    auth_username: String,
    auth_password: String,
    auth_remember: bool,
    cert_remember: bool,
    close_ask_dialog: bool,

    config: Option<ConfigStore>,
    registry: ThemeRegistry,
    theme_name: String,
    pending_theme: Option<ThemeAction>,

    wc_path: String,
    svn_url: String,
    recent_wc_paths: Vec<String>,
    saved_wc_paths: Vec<String>,
    wc_probe_error: Option<String>,
    commit_message: String,
    trust_cert: bool,

    changes: ChangeListState,
    last_list_response: Option<Response>,
    context_row: Option<usize>,
    context_target: Option<Response>,
    diff_mode: DiffMode,
    commit_dialog_open: bool,

    browser: BrowserService,
    browser_open: bool,
    browser_url_input: String,
    browser_root_url: String,
    browser_url: String,
    browser_items: Vec<BrowserItem>,
    browser_dirs: BTreeMap<String, DirLoad>,
    browser_collection_roots: BTreeSet<String>,
    browser_expanded: BTreeSet<String>,
    browser_selected: Option<String>,
    browser_loading: bool,
    browser_error: Option<String>,
    browser_pending: usize,
    browser_pending_recent: Option<String>,
    browser_recent: Vec<String>,
    browser_sort: Option<BrowserSortState>,
    browser_ctx_url: Option<String>,
    browser_row_resp: BTreeMap<String, Response>,
    browser_tree_ctx_url: Option<String>,
    browser_tree_ctx_part: BrowserTreePart,
    browser_tree_resp: BTreeMap<String, BrowserTreeResponses>,
    browser_blank_ctx: Option<BrowserBlankSource>,
    browser_card_resp: Option<Response>,
    browser_list_resp: Option<Response>,
    export_url: Option<String>,
    export_name: String,
    checkout: Option<CheckoutState>,
    cat: Option<CatState>,
    log_view: Option<LogViewState>,
    log_ctx_path: Option<usize>,
    diff_view: Option<DiffViewState>,
    diff_ask: Option<DiffAskState>,
    log_limit: String,
    temp_counter: u64,
    credentials: Option<CredentialsState>,
    auth_dir: PathBuf,
    update_to_rev: Option<UpdateToRevState>,
    cleanup_dialog: Option<CleanupState>,
    resolve_dialog: Option<ResolveState>,
    wc_change: Option<WcChangeState>,
    branch_tag: Option<BranchTagState>,
    command_palette: Option<CommandPaletteState>,
    workspace_dialog: Option<WorkspaceDialogState>,

    log_expanded: bool,
    log_auto_open: bool,
    log_lines: Vec<LogLine>,
    status_text: String,
    toast: Option<(String, NoticeKind)>,
}

impl WorkbenchApp {
    /// 创建应用：加载配置与自定义主题；命令行传入的工作副本目录优先于配置。
    pub fn new(started_at: Instant, initial_wc: Option<String>) -> Self {
        let registry = ThemeRegistry::load();
        let (config, load_error) = match ConfigStore::try_load() {
            Ok(store) => (Some(store), None),
            Err(err) => (None, Some(err.to_string())),
        };
        let env_theme = std::env::var("SVNWB_THEME").unwrap_or_default();
        let requested = if registry.contains(&env_theme) {
            env_theme
        } else {
            config
                .as_ref()
                .map(|store| store.settings().theme.clone())
                .unwrap_or_default()
        };
        let mut app = Self::with_config(started_at, initial_wc, registry, requested, config);
        if let Some(err) = load_error {
            app.append_log(LogKind::Warn, format!("读取配置失败，使用默认值: {err}"));
        }
        app
    }

    /// 用指定主题注册表与可选配置存储创建应用（真实模式；测试可继续
    /// `.with_preview_data()` 使用示例改动，`.with_hub()` 注入任务层）。
    pub fn with_config(
        started_at: Instant,
        initial_wc: Option<String>,
        registry: ThemeRegistry,
        requested_theme: String,
        mut config: Option<ConfigStore>,
    ) -> Self {
        let cli_wc = initial_wc
            .map(|wc| wc.trim().to_owned())
            .filter(|wc| !wc.is_empty());
        let saved_theme = config
            .as_ref()
            .map(|store| store.settings().theme.clone())
            .unwrap_or_default();
        let theme_name = if registry.contains(&requested_theme) {
            requested_theme
        } else if registry.contains(&saved_theme) {
            saved_theme
        } else {
            THEME_DEFAULT.to_owned()
        };

        let mut wc_path = String::new();
        let mut svn_url = String::new();
        if let Some(wc) = &cli_wc {
            wc_path = wc.clone();
        } else if let Some(store) = &config {
            wc_path = store.settings().dst.clone();
            svn_url = store.settings().svn_url.clone();
        }
        // 配置里的工作副本必须真实存在；失效路径连同残留地址一起清掉并回写。
        if cli_wc.is_none() && !wc_path.is_empty() && !resolve_wc_path(&wc_path).is_dir() {
            wc_path.clear();
            svn_url.clear();
            if let Some(store) = &mut config {
                let excludes = store.settings().excludes.clone();
                if let Err(err) = store.update_fields("", "", &excludes) {
                    eprintln!("SVNWorkBench: 清理失效工作副本配置失败: {err}");
                }
            }
        }
        let url_auto = if svn_url.is_empty() {
            None
        } else {
            Some(svn_url.clone())
        };
        let trust_cert = config
            .as_ref()
            .is_some_and(|store| store.settings().trust_server_cert);
        let diff_mode = config
            .as_ref()
            .map(|store| DiffMode::from_key(&store.settings().diff_tool))
            .unwrap_or(DiffMode::Ask);
        let svn_bin = resolve_svn_bin();
        let hub = Hub::new(HubOptions {
            trust_server_cert: trust_cert,
            svn_bin: svn_bin.clone(),
        });
        let startup_pending = !wc_path.is_empty();
        let startup_from_config = cli_wc.is_none() && !wc_path.is_empty();
        let browser_recent = config
            .as_ref()
            .map(|store| store.settings().recent_repo_urls.clone())
            .unwrap_or_default();
        let recent_wc_paths = config
            .as_ref()
            .map(|store| store.settings().recent_wc_paths.clone())
            .unwrap_or_default();
        let mut saved_wc_paths = config
            .as_ref()
            .map(|store| store.settings().saved_wc_paths.clone())
            .unwrap_or_default();
        if saved_wc_paths.is_empty() {
            for path in &recent_wc_paths {
                saved_wc_paths = add_saved_wc_path(&saved_wc_paths, path, SAVED_WC_LIMIT);
            }
        }
        if !wc_path.trim().is_empty() {
            saved_wc_paths = add_saved_wc_path(&saved_wc_paths, &wc_path, SAVED_WC_LIMIT);
        }

        Self {
            started_at,
            trace_startup: std::env::var_os("SVNWB_TRACE_STARTUP").is_some(),
            bench_quit: std::env::var_os("SVNWB_BENCH_QUIT").is_some(),
            first_frame_seen: false,
            first_update_seen: false,
            preview_data: false,
            hub,
            pending: None,
            url_auto,
            wc_ok_path: None,
            startup_pending,
            startup_from_config,
            confirm: None,
            ask: None,
            auth_username: String::new(),
            auth_password: String::new(),
            auth_remember: false,
            cert_remember: false,
            close_ask_dialog: false,
            config,
            registry,
            theme_name,
            pending_theme: None,
            wc_path,
            svn_url,
            recent_wc_paths,
            saved_wc_paths,
            wc_probe_error: None,
            commit_message: String::new(),
            trust_cert,
            changes: ChangeListState::new(),
            last_list_response: None,
            context_row: None,
            context_target: None,
            diff_mode,
            commit_dialog_open: false,
            browser: BrowserService::with_svn_bin(svn_bin),
            browser_open: false,
            browser_url_input: String::new(),
            browser_root_url: String::new(),
            browser_url: String::new(),
            browser_items: Vec::new(),
            browser_dirs: BTreeMap::new(),
            browser_collection_roots: BTreeSet::new(),
            browser_expanded: BTreeSet::new(),
            browser_selected: None,
            browser_loading: false,
            browser_error: None,
            browser_pending: 0,
            browser_pending_recent: None,
            browser_recent,
            browser_sort: None,
            browser_ctx_url: None,
            browser_row_resp: BTreeMap::new(),
            browser_tree_ctx_url: None,
            browser_tree_ctx_part: BrowserTreePart::Row,
            browser_tree_resp: BTreeMap::new(),
            browser_blank_ctx: None,
            browser_card_resp: None,
            browser_list_resp: None,
            export_url: None,
            export_name: String::new(),
            checkout: None,
            cat: None,
            log_view: None,
            log_ctx_path: None,
            diff_view: None,
            diff_ask: None,
            log_limit: "50".into(),
            temp_counter: 0,
            credentials: None,
            auth_dir: default_auth_dir(),
            update_to_rev: None,
            cleanup_dialog: None,
            resolve_dialog: None,
            wc_change: None,
            branch_tag: None,
            command_palette: None,
            workspace_dialog: None,
            log_expanded: false,
            log_auto_open: false,
            log_lines: initial_log_lines(),
            status_text: "就绪".into(),
            toast: None,
        }
    }

    /// 注入自定义 Hub（测试用假/真实 svn）。
    pub fn with_hub(mut self, hub: Hub) -> Self {
        let svn_bin = hub.options().svn_bin.clone();
        self.hub = hub;
        self.browser = BrowserService::with_options(svn_bin, self.auth_dir.clone());
        self
    }

    /// 覆盖 svn 凭据缓存目录（测试隔离真实的 ~/.subversion）。
    pub fn with_auth_dir(mut self, auth_dir: PathBuf) -> Self {
        let svn_bin = self.hub.options().svn_bin.clone();
        self.hub.set_auth_dir(auth_dir.clone());
        self.browser = BrowserService::with_options(svn_bin, auth_dir.clone());
        self.auth_dir = auth_dir;
        self
    }

    /// 使用示例改动数据（不调用 svn），保留阶段 1 的列表/弹窗交互测试路径。
    pub fn with_preview_data(mut self) -> Self {
        self.preview_data = true;
        self.startup_pending = false;
        self.startup_from_config = false;
        self.changes.reset(sample_changes());
        self
    }

    /// 用指定主题注册表与初始主题创建预览模式应用，不读写磁盘配置（测试/嵌入用）。
    pub fn with_registry(
        started_at: Instant,
        initial_wc: Option<String>,
        registry: ThemeRegistry,
        requested_theme: String,
    ) -> Self {
        Self::with_config(started_at, initial_wc, registry, requested_theme, None)
            .with_preview_data()
    }

    /// 当前主题名。
    pub fn theme_name(&self) -> &str {
        &self.theme_name
    }

    /// 当前改动列表状态（测试/只读检查）。
    pub fn change_list(&self) -> &ChangeListState {
        &self.changes
    }

    /// 当前提交说明输入内容。
    pub fn commit_message(&self) -> &str {
        &self.commit_message
    }

    /// 当前状态栏左侧文本。
    pub fn status_text(&self) -> &str {
        &self.status_text
    }

    /// 运行日志栏当前是否展开（测试/只读检查）。
    pub fn log_panel_expanded(&self) -> bool {
        self.log_expanded
    }

    /// 当前界面运行日志文本（不含磁盘文件，仅内存事件）。
    pub fn log_text(&self) -> String {
        self.log_lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 状态栏右下角常驻结果文本（没有时为 `None`）。
    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(message, _)| message.as_str())
    }

    /// 当前对比方式（`ask` / `meld` / `builtin`）。
    pub fn diff_tool(&self) -> &'static str {
        self.diff_mode.key()
    }

    fn persist_theme(&mut self) {
        let name = self.theme_name.clone();
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_theme(&name)
        {
            self.append_log(LogKind::Warn, format!("保存主题设置失败: {err}"));
            self.toast = Some((format!("保存主题设置失败：{err}"), NoticeKind::Warn));
        }
    }

    fn persist_trust(&mut self) {
        let trust = self.trust_cert;
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_trust_server_cert(trust)
        {
            self.append_log(LogKind::Warn, format!("保存证书信任设置失败: {err}"));
            self.toast = Some((format!("保存证书信任设置失败：{err}"), NoticeKind::Warn));
        }
    }

    fn persist_diff_tool(&mut self, tool: &str) {
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_diff_tool(tool)
        {
            self.append_log(LogKind::Warn, format!("保存对比方式失败: {err}"));
            self.toast = Some((format!("保存对比方式失败：{err}"), NoticeKind::Warn));
        }
    }

    fn apply_diff_mode(&mut self, mode: DiffMode) {
        self.diff_mode = mode;
        self.persist_diff_tool(mode.key());
        self.status_text = format!("对比方式：{}", mode.label());
    }

    /// 按当前主题生成 CPUI 主题（用于启动 `Options::themes`）。
    pub fn initial_theme(&self) -> Theme {
        cpui_theme(&self.current_palette())
    }

    /// 当前主题的语义色板。
    pub fn current_palette(&self) -> Palette {
        self.registry.palette(&self.theme_name)
    }

    fn append_log(&mut self, kind: LogKind, text: impl Into<String>) {
        let text = text.into();
        for line in text.lines() {
            self.log_lines.push(LogLine {
                text: line.to_owned(),
                kind,
            });
        }
        if self.log_lines.len() > 2000 {
            let excess = self.log_lines.len() - 2000;
            self.log_lines.drain(..excess);
        }
    }

    /// 状态栏右下角常驻结果 + 日志（失败/信息通知不弹阻塞框）。
    fn notify(&mut self, kind: NoticeKind, text: impl Into<String>) {
        let text = text.into();
        let first = text.lines().next().unwrap_or("").to_owned();
        self.toast = Some((first, kind));
        let log_kind = match kind {
            NoticeKind::Ok => LogKind::Ok,
            NoticeKind::Warn => LogKind::Warn,
            NoticeKind::Error => LogKind::Err,
            NoticeKind::Info => LogKind::Info,
        };
        self.append_log(log_kind, text);
    }

    /// 当前 SVN 地址（只读）。
    pub fn svn_url(&self) -> &str {
        &self.svn_url
    }

    /// 当前工作副本路径输入（只读）。
    pub fn wc_path(&self) -> &str {
        &self.wc_path
    }

    /// 最近使用的工作副本路径（最新在前）。
    pub fn recent_wc_paths(&self) -> &[String] {
        &self.recent_wc_paths
    }

    /// 已保存的多工作副本列表（供侧栏与顶栏切换）。
    pub fn saved_wc_paths(&self) -> &[String] {
        &self.saved_wc_paths
    }

    /// 注入多工作副本列表（测试用）。
    pub fn with_saved_wc_paths(mut self, paths: Vec<String>) -> Self {
        let mut next = Vec::new();
        for path in paths {
            next = add_saved_wc_path(&next, &path, SAVED_WC_LIMIT);
        }
        if !self.wc_path.trim().is_empty() {
            next = add_saved_wc_path(&next, &self.wc_path, SAVED_WC_LIMIT);
        }
        self.saved_wc_paths = next;
        self
    }

    /// 后台任务是否正在运行。
    pub fn hub_busy(&self) -> bool {
        self.hub.is_busy() || self.pending.is_some()
    }

    /// 浏览服务是否有未完成的读取请求。
    pub fn browser_busy(&self) -> bool {
        self.browser_pending > 0 || self.browser.is_busy()
    }

    /// 仓库浏览页是否打开。
    pub fn browser_open(&self) -> bool {
        self.browser_open
    }

    /// 当前仓库浏览右侧列表条目（名称, 是否目录），按当前排序状态排列。
    pub fn browser_item_names(&self) -> Vec<(String, bool)> {
        self.sorted_browser_items()
            .into_iter()
            .map(|item| {
                let is_dir = item.is_dir();
                (item.name, is_dir)
            })
            .collect()
    }

    /// 提交历史弹窗是否打开。
    pub fn log_open(&self) -> bool {
        self.log_view.is_some()
    }

    /// 提交历史里的版本号列表（最新在前）。
    pub fn log_revisions(&self) -> Vec<String> {
        self.log_view
            .as_ref()
            .map(|log| {
                log.entries
                    .iter()
                    .map(|entry| entry.revision.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 提交历史当前选中版本在改动文件列表里选中的文件路径。
    pub fn log_selected_path(&self) -> Option<String> {
        let log = self.log_view.as_ref()?;
        let entry = log.entries.get(log.selected?)?;
        let path = entry.paths.get(log.selected_path?)?;
        Some(path.path.clone())
    }

    /// 内置差异窗口是否打开。
    pub fn diff_view_open(&self) -> bool {
        self.diff_view.is_some()
    }

    /// 内置差异窗口标题。
    pub fn diff_view_title(&self) -> Option<&str> {
        self.diff_view.as_ref().map(|view| view.title.as_str())
    }

    /// 内置差异窗口内容行。
    pub fn diff_lines(&self) -> Vec<String> {
        self.diff_view
            .as_ref()
            .map(|view| view.lines.clone())
            .unwrap_or_default()
    }

    /// 对比方式询问弹窗是否打开。
    pub fn diff_ask_open(&self) -> bool {
        self.diff_ask.is_some()
    }

    /// 登录凭据弹窗是否打开。
    pub fn credentials_open(&self) -> bool {
        self.credentials.is_some()
    }

    /// 凭据弹窗当前列出的缓存文件名。
    pub fn credential_files(&self) -> Vec<String> {
        self.credentials
            .as_ref()
            .map(|state| state.items.iter().map(|item| item.file.clone()).collect())
            .unwrap_or_default()
    }

    /// 凭据弹窗当前提示文本。
    pub fn credentials_notice(&self) -> Option<&str> {
        self.credentials.as_ref().map(|state| state.notice.as_str())
    }

    /// 命令面板是否打开。
    pub fn command_palette_open(&self) -> bool {
        self.command_palette.is_some()
    }

    /// 新工作流弹窗当前是否打开（测试/检查）。
    pub fn workflow_dialog_open(&self) -> Option<&'static str> {
        if self.update_to_rev.is_some() {
            Some("update_to_rev")
        } else if self.cleanup_dialog.is_some() {
            Some("cleanup")
        } else if self.resolve_dialog.is_some() {
            Some("resolve")
        } else if self.wc_change.is_some() {
            Some("wc_change")
        } else if self.branch_tag.is_some() {
            Some("branch_tag")
        } else if self.workspace_dialog.is_some() {
            Some("workspace")
        } else {
            None
        }
    }

    fn current_wc(&self) -> Option<PathBuf> {
        let trimmed = self.wc_path.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(resolve_wc_path(trimmed))
        }
    }

    fn wc_abs_string(&self) -> String {
        self.current_wc()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// 正在运行/等待决策时拦截新的用户操作（只弹状态栏提示，不弹阻塞框）。
    fn busy_block(&mut self) -> bool {
        if self.preview_data {
            return false;
        }
        if self.hub.is_busy() || self.pending.is_some() || self.ask.is_some() {
            self.notify(NoticeKind::Warn, "已有任务在运行，请先等待完成或取消");
            true
        } else {
            false
        }
    }

    fn clear_workspace_changes(&mut self) {
        self.changes.reset(Vec::new());
        self.last_list_response = None;
        self.context_row = None;
        self.context_target = None;
    }

    fn record_recent_wc(&mut self, path: &str) {
        self.add_saved_wc(path);
        let next = push_recent_wc_path(&self.recent_wc_paths, path, RECENT_WC_LIMIT);
        if next == self.recent_wc_paths {
            return;
        }
        self.recent_wc_paths = next.clone();
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_recent_wc_paths(&next)
        {
            self.append_log(LogKind::Warn, format!("保存最近工作副本记录失败: {err}"));
        }
    }

    fn add_saved_wc(&mut self, path: &str) {
        let next = add_saved_wc_path(&self.saved_wc_paths, path, SAVED_WC_LIMIT);
        if next == self.saved_wc_paths {
            return;
        }
        self.saved_wc_paths = next.clone();
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_saved_wc_paths(&next)
        {
            self.append_log(LogKind::Warn, format!("保存工作副本列表失败: {err}"));
        }
    }

    fn remove_saved_wc(&mut self, path: &str) {
        let next = remove_saved_wc_path(&self.saved_wc_paths, path);
        if next == self.saved_wc_paths {
            return;
        }
        self.saved_wc_paths = next.clone();
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_saved_wc_paths(&next)
        {
            self.append_log(LogKind::Warn, format!("更新工作副本列表失败: {err}"));
        }
        let removing_active = normalize_wc_key(&self.wc_path) == normalize_wc_key(path);
        if removing_active {
            if let Some(fallback) = self.saved_wc_paths.first().cloned() {
                self.switch_working_copy(fallback, false);
            } else {
                self.wc_path.clear();
                self.svn_url.clear();
                self.url_auto = None;
                self.wc_ok_path = None;
                self.wc_probe_error = None;
                self.clear_workspace_changes();
                self.save_wc_fields();
                self.reset_browser_for_wc_change();
                self.status_text = "就绪".into();
            }
        }
        self.notify(NoticeKind::Info, "已从工作副本列表移除（本地目录未删除）");
    }

    fn clear_recent_wc_history(&mut self) {
        self.recent_wc_paths.clear();
        if let Some(config) = &mut self.config
            && let Err(err) = config.clear_recent_wc_paths()
        {
            self.append_log(LogKind::Warn, format!("清除最近工作副本记录失败: {err}"));
        }
        self.status_text = "已清除最近工作副本记录".into();
    }

    /// 切换到指定工作副本：清空旧地址/改动列表后重新探测并刷新。
    fn switch_working_copy(&mut self, path: String, focus_workspace: bool) {
        let trimmed = path.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let same_wc = normalize_wc_key(&self.wc_path) == normalize_wc_key(&trimmed);
        if self.preview_data {
            self.wc_path = trimmed.clone();
            self.add_saved_wc(&trimmed);
            if focus_workspace {
                self.browser_open = false;
            }
            self.status_text = format!("已切换工作副本：{trimmed}");
            self.notify(NoticeKind::Info, format!("预览：切换到工作副本 {trimmed}"));
            return;
        }
        if same_wc && self.wc_ok_path.is_some() {
            if focus_workspace {
                self.browser_open = false;
            }
            return;
        }
        if self.busy_block() {
            return;
        }
        let abs = resolve_wc_path(&trimmed);
        if !abs.is_dir() {
            self.notify(NoticeKind::Warn, format!("工作副本目录不存在: {trimmed}"));
            let remaining_recent: Vec<String> = self
                .recent_wc_paths
                .iter()
                .filter(|recent| normalize_wc_key(recent) != normalize_wc_key(&trimmed))
                .cloned()
                .collect();
            self.recent_wc_paths = remaining_recent.clone();
            let remaining_saved = remove_saved_wc_path(&self.saved_wc_paths, &trimmed);
            self.saved_wc_paths = remaining_saved.clone();
            if let Some(config) = &mut self.config {
                let _ = config.set_recent_wc_paths(&remaining_recent);
                let _ = config.set_saved_wc_paths(&remaining_saved);
            }
            return;
        }
        if focus_workspace {
            self.browser_open = false;
        }
        self.wc_path = trimmed.clone();
        self.add_saved_wc(&trimmed);
        self.svn_url.clear();
        self.url_auto = None;
        self.wc_ok_path = None;
        self.wc_probe_error = None;
        self.clear_workspace_changes();
        self.save_wc_fields();
        self.reset_browser_for_wc_change();
        self.start_probe(ProbeOrigin::Manual);
    }

    /// 从最近工作副本列表快速切换：清空旧地址/改动列表后重新探测并刷新。
    fn switch_working_copy_to_recent(&mut self, path: String) {
        self.switch_working_copy(path, true);
    }

    fn open_add_wc_picker(ui: &mut Ui<'_>) {
        ui.show_file_dialog(
            "add_wc_folder",
            FileDialog::open_folder().title("选择要添加的工作副本目录"),
        );
    }

    fn save_wc_fields(&mut self) {
        let url = self.svn_url.trim().to_owned();
        let wc = self.wc_path.trim().to_owned();
        if let Some(config) = &mut self.config {
            let excludes = config.settings().excludes.clone();
            if let Err(err) = config.update_fields(&url, &wc, &excludes) {
                self.append_log(LogKind::Warn, format!("保存配置失败: {err}"));
                self.toast = Some((format!("保存配置失败：{err}"), NoticeKind::Warn));
            }
        }
    }

    fn start_op(&mut self, op: SvnOp, pending: PendingKind) -> bool {
        let label = op.mode_label();
        match self.hub.start(op) {
            Ok(_run_id) => {
                self.pending = Some(pending);
                self.status_text = format!("运行中：{label}");
                self.note_svn_task_started();
                true
            }
            Err(err) => {
                self.notify(NoticeKind::Warn, err.to_string());
                false
            }
        }
    }

    /// 反查工作副本地址（`svn info --xml`）。成功后由 `on_task_done` 自动刷新改动列表。
    fn start_probe(&mut self, origin: ProbeOrigin) {
        if self.preview_data {
            return;
        }
        let Some(abs) = self.current_wc() else {
            if matches!(origin, ProbeOrigin::Manual | ProbeOrigin::WcPicked) {
                self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            }
            return;
        };
        if !abs.is_dir() {
            if origin == ProbeOrigin::Startup && self.startup_from_config {
                self.wc_path.clear();
                self.svn_url.clear();
                self.url_auto = None;
                self.wc_ok_path = None;
                self.save_wc_fields();
            } else {
                self.notify(
                    NoticeKind::Warn,
                    format!("工作副本目录不存在: {}", abs.display()),
                );
            }
            return;
        }
        if self.busy_block() {
            return;
        }
        let path = abs.to_string_lossy().into_owned();
        let _ = self.start_op(
            SvnOp::Info {
                target: path.clone(),
            },
            PendingKind::Probe { origin, path },
        );
    }

    fn start_status(&mut self, quiet: bool) {
        if self.preview_data {
            return;
        }
        let Some(wc) = self.current_wc() else {
            if !quiet {
                self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            }
            return;
        };
        if self.hub.is_busy() || self.ask.is_some() {
            self.append_log(LogKind::Warn, "自动刷新被跳过：已有任务在运行");
            return;
        }
        if let Err(err) = self.hub.start(SvnOp::Status { wc }) {
            self.append_log(LogKind::Warn, format!("启动状态刷新失败: {err}"));
            return;
        }
        self.pending = Some(PendingKind::Status { quiet });
        self.note_svn_task_started();
    }

    /// 启动 SVN 命令时自动展开运行日志栏；若用户已手动展开则保持不动。
    fn note_svn_task_started(&mut self) {
        if !self.log_expanded {
            self.log_expanded = true;
            self.log_auto_open = true;
        }
    }

    /// 手动开合运行日志栏：清除自动折叠标记，之后任务结束不再自动改变。
    fn toggle_log_panel_manual(&mut self) {
        self.log_expanded = !self.log_expanded;
        self.log_auto_open = false;
    }

    /// 全部任务链结束后，仅折叠由任务自动展开的日志栏。
    fn maybe_collapse_svn_log(&mut self) {
        if self.log_auto_open && !self.preview_data && !self.hub.is_busy() && self.pending.is_none()
        {
            self.log_expanded = false;
            self.log_auto_open = false;
        }
    }

    fn startup_refresh(&mut self) {
        if self.preview_data || self.wc_path.trim().is_empty() {
            return;
        }
        let Some(abs) = self.current_wc() else {
            return;
        };
        if !abs.is_dir() {
            if self.startup_from_config {
                self.wc_path.clear();
                self.svn_url.clear();
                self.url_auto = None;
                self.wc_ok_path = None;
                self.save_wc_fields();
            } else {
                self.notify(
                    NoticeKind::Warn,
                    format!("工作副本目录不存在: {}", abs.display()),
                );
            }
            return;
        }
        let origin = if self.startup_from_config {
            ProbeOrigin::Startup
        } else {
            ProbeOrigin::WcPicked
        };
        self.start_probe(origin);
    }

    fn on_refresh_clicked(&mut self) {
        if self.preview_data {
            if self.wc_path.trim().is_empty() {
                self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            } else {
                self.notify(
                    NoticeKind::Info,
                    "阶段 1 预览：阶段 2 接入 svn info 反查与 svn status 刷新",
                );
            }
            return;
        }
        self.start_probe(ProbeOrigin::Manual);
    }

    fn on_add_clicked(&mut self) {
        if self.preview_data {
            self.preview_checked_action("加入版本控制");
            return;
        }
        if self.busy_block() {
            return;
        }
        let paths: Vec<String> = self
            .changes
            .checked_paths()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if paths.is_empty() {
            self.notify(NoticeKind::Warn, "请先勾选要加入版本控制的条目");
            return;
        }
        let Some(wc) = self.current_wc() else {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        };
        let count = paths.len();
        let _ = self.start_op(SvnOp::Add { wc, paths }, PendingKind::Add { count });
    }

    fn on_delete_clicked(&mut self) {
        if self.preview_data {
            self.preview_checked_action("删除");
            return;
        }
        if self.busy_block() {
            return;
        }
        let paths: Vec<String> = self
            .changes
            .checked_paths()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if paths.is_empty() {
            self.notify(NoticeKind::Warn, "请先勾选要删除的条目");
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        let body = format!(
            "将删除以下 {} 个条目：\n{}\n\n未版本控制/忽略的条目会直接从磁盘删除；已纳入版本控制的条目会被标记删除，提交后从仓库移除。",
            paths.len(),
            paths.join("\n")
        );
        self.confirm = Some(ConfirmDialog {
            action: ConfirmAction::Delete { paths },
            title: "删除所选".into(),
            body,
            ok_text: "确认删除".into(),
            danger: true,
        });
    }

    fn on_revert_clicked(&mut self) {
        if self.preview_data {
            self.preview_checked_action("还原");
            return;
        }
        if self.busy_block() {
            return;
        }
        let entries: Vec<_> = self
            .changes
            .checked()
            .iter()
            .filter_map(|&row| self.changes.items().get(row).cloned())
            .collect();
        if entries.is_empty() {
            self.notify(NoticeKind::Warn, "请先勾选要恢复的条目");
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        let plan = plan_revert(entries.iter());
        let count = entries.len();
        let mut body = format!(
            "将丢弃以下 {} 项的本地修改，且不可撤销：\n{}",
            count,
            entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        if !plan.deep_roots.is_empty() {
            body.push_str("\n\n新增/删除/缺失的条目若为目录，会连同其下的条目一起恢复。");
        }
        self.confirm = Some(ConfirmDialog {
            action: ConfirmAction::Revert { plan },
            title: "恢复所选".into(),
            body,
            ok_text: "确认恢复".into(),
            danger: false,
        });
    }

    fn on_update_clicked(&mut self) {
        if self.preview_data {
            self.notify(
                NoticeKind::Info,
                "阶段 1 预览：更新工作副本将在阶段 3 接入 svn update",
            );
            return;
        }
        if self.busy_block() {
            return;
        }
        let Some(wc) = self.current_wc() else {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        };
        if !wc.is_dir() {
            self.notify(
                NoticeKind::Warn,
                format!("工作副本目录不存在: {}", wc.display()),
            );
            return;
        }
        let _ = self.start_op(SvnOp::Update { wc }, PendingKind::Update);
    }

    fn on_commit_clicked(&mut self) {
        if self.busy_block() {
            return;
        }
        let paths: Vec<String> = self
            .changes
            .checked_paths()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if paths.is_empty() {
            self.notify(NoticeKind::Warn, "请先勾选要提交的条目（默认一条都不勾选）");
            return;
        }
        let message = self.commit_message.trim().to_owned();
        if message.is_empty() {
            self.notify(NoticeKind::Error, "请填写提交说明");
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        let body = format!(
            "将提交以下 {} 个条目：\n{}\n\n提交说明：\n{}",
            paths.len(),
            paths.join("\n"),
            message
        );
        self.confirm = Some(ConfirmDialog {
            action: ConfirmAction::Commit { paths, message },
            title: "确认提交".into(),
            body,
            ok_text: "确认提交".into(),
            danger: false,
        });
    }

    fn execute_confirm(&mut self, action: ConfirmAction) {
        if let ConfirmAction::DeleteCredentials { paths } = action {
            let mut deleted = 0usize;
            let mut failed = Vec::new();
            for path in &paths {
                match delete_credential(path) {
                    Ok(()) => deleted += 1,
                    Err(err) => failed.push(format!(
                        "{}（{err}）",
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string())
                    )),
                }
            }
            let items = list_credentials(&self.auth_dir);
            let count = items.len();
            let notice = if failed.is_empty() {
                format!("已删除 {deleted} 条缓存的登录凭据（剩余 {count} 条）")
            } else {
                format!("已删除 {deleted} 条，失败：{}", failed.join("；"))
            };
            let error = !failed.is_empty();
            if let Some(state) = &mut self.credentials {
                state.items = items;
                state.selected = None;
                state.notice = notice.clone();
                state.error = error;
            }
            self.append_log(
                if error { LogKind::Warn } else { LogKind::Info },
                notice.clone(),
            );
            self.status_text = format!("就绪 · {notice}");
            return;
        }
        if let ConfirmAction::ReverseMerge { wc, url, rev } = action {
            self.start_op(
                SvnOp::ReverseMerge {
                    wc,
                    url,
                    rev: rev.clone(),
                },
                PendingKind::ReverseMerge { rev },
            );
            return;
        }
        let Some(wc) = self.current_wc() else {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        };
        match action {
            ConfirmAction::Commit { paths, message } => {
                let _ = self.start_op(SvnOp::Commit { wc, message, paths }, PendingKind::Commit);
            }
            ConfirmAction::Revert { plan } => {
                let _ = self.start_op(
                    SvnOp::Revert {
                        wc,
                        shallow: plan.shallow,
                        deep_roots: plan.deep_roots,
                    },
                    PendingKind::Revert,
                );
            }
            ConfirmAction::Delete { paths } => {
                let _ = self.start_op(SvnOp::Delete { wc, paths }, PendingKind::Delete);
            }
            ConfirmAction::Export { url, dst, force } => {
                self.start_export(url, dst, force);
            }
            ConfirmAction::DeleteCredentials { .. } | ConfirmAction::ReverseMerge { .. } => {
                unreachable!()
            }
        }
    }

    fn push_svn_log(&mut self, kind: SvnLogKind, text: &str) {
        let kind = match kind {
            SvnLogKind::Cmd => LogKind::Cmd,
            SvnLogKind::Ok => LogKind::Ok,
            SvnLogKind::Err => LogKind::Err,
            SvnLogKind::Warn => LogKind::Warn,
            SvnLogKind::Info => LogKind::Info,
            SvnLogKind::Phase => LogKind::Phase,
        };
        self.append_log(kind, text);
    }

    fn drain_hub_events(&mut self) {
        if self.preview_data {
            return;
        }
        while let Some(event) = self.hub.try_recv() {
            match event {
                SvnEvent::Log { text, kind, .. } => self.push_svn_log(kind, &text),
                SvnEvent::AskAuth { message, .. } => {
                    self.ask = Some(AskDialog::Auth { message });
                    self.auth_username.clear();
                    self.auth_password.clear();
                    self.auth_remember = false;
                }
                SvnEvent::AskCert { message, .. } => {
                    self.ask = Some(AskDialog::Cert { message });
                    self.cert_remember = false;
                }
                SvnEvent::Done { result, .. } => {
                    if self.ask.take().is_some() {
                        self.close_ask_dialog = true;
                    }
                    self.on_task_done(result);
                }
            }
        }
    }

    fn on_task_done(&mut self, result: Result<TaskResult, TaskError>) {
        let pending = self.pending.take();
        match result {
            Ok(value) => self.on_task_success(pending, value),
            Err(err) => self.on_task_error(pending, err),
        }
        self.maybe_collapse_svn_log();
    }

    fn on_task_error(&mut self, pending: Option<PendingKind>, err: TaskError) {
        if err.kind == TaskErrorKind::Cancelled {
            self.toast = Some(("任务已取消".into(), NoticeKind::Warn));
            self.status_text = "就绪 · 任务已取消".into();
            return;
        }
        if let Some(PendingKind::Probe { origin, path }) = pending
            && self.wc_abs_string() == path
        {
            if self.wc_ok_path.as_deref() == Some(path.as_str()) {
                self.wc_ok_path = None;
            }
            if origin == ProbeOrigin::Startup && self.startup_from_config {
                // 配置里带出的路径已失效：不显示、不刷新、不落盘。
                self.wc_path.clear();
                self.svn_url.clear();
                self.url_auto = None;
                self.wc_ok_path = None;
                self.wc_probe_error = None;
                self.clear_workspace_changes();
                self.save_wc_fields();
                self.status_text = "就绪 · 已清理失效的工作副本配置".into();
                return;
            }
            if matches!(origin, ProbeOrigin::Manual | ProbeOrigin::WcPicked) {
                let detail = err.message.lines().last().unwrap_or("").trim();
                let message = if detail.is_empty() {
                    "该目录不是 SVN 工作副本".to_owned()
                } else {
                    format!("该目录不是 SVN 工作副本（{detail}）")
                };
                self.clear_workspace_changes();
                self.wc_probe_error = Some(message.clone());
                self.toast = Some((message, NoticeKind::Warn));
                self.status_text = "就绪 · 不是 SVN 工作副本".into();
                return;
            }
        }
        self.toast = Some((
            err.message.lines().next().unwrap_or("任务失败").to_owned(),
            NoticeKind::Error,
        ));
        self.status_text = "就绪 · 任务失败（详情见运行日志）".into();
    }

    fn on_task_success(&mut self, pending: Option<PendingKind>, value: TaskResult) {
        match (pending, value) {
            (Some(PendingKind::Probe { origin, path }), TaskResult::Info(info)) => {
                self.on_probe_success(origin, path, info);
            }
            (Some(PendingKind::Status { quiet }), TaskResult::Status(items)) => {
                let items: Vec<_> = items
                    .into_iter()
                    .filter(|item| item.status != svnwb_core::status::ItemStatus::Ignored)
                    .collect();
                let count = items.len();
                self.changes.reset(items);
                self.context_row = None;
                self.context_target = None;
                self.wc_probe_error = None;
                self.status_text = match (quiet, count) {
                    (true, 0) => "就绪 · 工作副本干净".into(),
                    (true, n) => format!("就绪 · {n} 项本地改动"),
                    (false, 0) => "已刷新 · 工作副本干净".into(),
                    (false, n) => format!("已刷新 · {n} 项本地改动"),
                };
            }
            (Some(PendingKind::Update), TaskResult::Updated) => {
                self.notify(NoticeKind::Ok, "更新完成");
                self.start_status(true);
            }
            (Some(PendingKind::Add { count }), TaskResult::Completed) => {
                self.notify(NoticeKind::Ok, format!("已加入版本控制（{count} 项）"));
                self.start_status(true);
            }
            (Some(PendingKind::Revert), TaskResult::Completed) => {
                self.notify(NoticeKind::Ok, "已恢复所选条目");
                self.start_status(true);
            }
            (Some(PendingKind::Delete), TaskResult::Completed) => {
                self.notify(NoticeKind::Ok, "已删除所选条目");
                self.start_status(true);
            }
            (Some(PendingKind::Commit), TaskResult::Committed { revision }) => {
                match revision {
                    Some(rev) => {
                        self.notify(NoticeKind::Ok, format!("提交完成，新版本 r{rev}"));
                    }
                    None => self.notify(NoticeKind::Ok, "没有需要提交的改动"),
                }
                self.commit_message.clear();
                self.start_status(true);
            }
            (Some(PendingKind::Diff { title }), TaskResult::Diff { lines, stats }) => {
                self.status_text = format!("就绪 · 差异对比：{title}");
                self.open_diff_view(title, lines, stats);
            }
            (Some(PendingKind::MeldBaseline { path }), TaskResult::Cat { path: left }) => {
                let local = self
                    .current_wc()
                    .map(|wc| wc.join(&path))
                    .filter(|file| file.is_file());
                let (right, has_local) = match local {
                    Some(file) => (file, true),
                    None => {
                        let empty = self.temp_file("empty", &path);
                        let _ = std::fs::write(&empty, b"");
                        (empty, false)
                    }
                };
                let name = meld_file_name(&path);
                let left_label = format!("旧版（BASE）· {name}");
                let right_label = if has_local {
                    format!("新版（本地）· {name}")
                } else {
                    format!("新版（本地缺失）· {name}")
                };
                self.launch_meld(left, right, &path, &left_label, &right_label);
            }
            (
                Some(PendingKind::Log {
                    target,
                    label,
                    limit,
                }),
                TaskResult::Log {
                    entries,
                    wc_url,
                    root,
                },
            ) => {
                let count = entries.len();
                let selected = (!entries.is_empty()).then_some(0);
                self.log_view = Some(LogViewState {
                    entries,
                    target,
                    wc_url,
                    root,
                    label,
                    selected,
                    selected_path: None,
                    limit,
                });
                self.log_limit = limit.to_string();
                self.status_text = format!("就绪 · 已读取 {count} 条提交历史");
            }
            (Some(PendingKind::LogDiff { title }), TaskResult::Diff { lines, stats }) => {
                self.status_text = format!("就绪 · 差异对比：{title}");
                self.open_diff_view(title, lines, stats);
            }
            (
                Some(PendingKind::MeldPair {
                    title,
                    left_label,
                    right_label,
                }),
                TaskResult::Pair { left, right },
            ) => {
                self.launch_meld(left, right, &title, &left_label, &right_label);
            }
            (
                Some(PendingKind::Download { dst, url, excludes }),
                TaskResult::Downloaded { updated, .. },
            ) => {
                // 检出/更新成功：回写地址与本地目录，收起仓库浏览回到工作台并刷新。
                self.checkout = None;
                self.browser_open = false;
                self.svn_url = url.clone();
                self.url_auto = Some(url.clone());
                self.wc_path = dst.display().to_string();
                self.wc_ok_path = Some(
                    resolve_wc_path(&self.wc_path)
                        .to_string_lossy()
                        .into_owned(),
                );
                let ws = self.wc_path.clone();
                if let Some(config) = &mut self.config
                    && let Err(err) = config.update_fields(&url, &ws, &excludes)
                {
                    self.append_log(LogKind::Warn, format!("保存配置失败: {err}"));
                }
                let recent_path = resolve_wc_path(&ws).to_string_lossy().into_owned();
                self.record_recent_wc(&recent_path);
                self.notify(
                    NoticeKind::Ok,
                    if updated {
                        "更新完成，已按所选条目对齐工作副本"
                    } else {
                        "下载完成"
                    },
                );
                self.start_status(true);
            }
            (Some(PendingKind::UpdateToRevision { rev }), TaskResult::Updated) => {
                self.update_to_rev = None;
                self.notify(NoticeKind::Ok, format!("已更新到版本 r{rev}"));
                self.start_status(true);
            }
            (Some(PendingKind::Cleanup), TaskResult::Completed) => {
                self.cleanup_dialog = None;
                self.notify(NoticeKind::Ok, "清理工作副本完成");
                self.start_status(true);
            }
            (Some(PendingKind::Resolve { count }), TaskResult::Completed) => {
                self.resolve_dialog = None;
                self.notify(NoticeKind::Ok, format!("已解决 {count} 项冲突（待提交）"));
                self.start_status(true);
            }
            (Some(PendingKind::Switch { url }), TaskResult::Completed) => {
                self.wc_change = None;
                self.svn_url = url.clone();
                self.url_auto = Some(url.clone());
                self.wc_ok_path = None;
                self.notify(NoticeKind::Ok, format!("已切换到 {}", short_url(&url)));
                self.record_recent(&url);
                self.start_probe(ProbeOrigin::Manual);
            }
            (Some(PendingKind::Relocate { scope }), TaskResult::Completed) => {
                self.wc_change = None;
                self.svn_url.clear();
                self.url_auto = None;
                self.wc_ok_path = None;
                self.notify(NoticeKind::Ok, format!("已重定位到 {scope}"));
                self.start_probe(ProbeOrigin::Manual);
            }
            (
                Some(PendingKind::BranchTag { url, switch_after }),
                TaskResult::Committed { revision },
            ) => {
                self.branch_tag = None;
                let rev = revision.map(|r| format!(" r{r}")).unwrap_or_default();
                if switch_after {
                    self.notify(NoticeKind::Ok, format!("已创建分支/标签{rev}，正在切换…"));
                    let wc = self.current_wc().unwrap_or_default();
                    let _ = self.start_op(
                        SvnOp::Switch {
                            wc,
                            url: url.clone(),
                        },
                        PendingKind::Switch { url },
                    );
                } else {
                    self.notify(NoticeKind::Ok, format!("已创建分支/标签{rev}"));
                }
            }
            (Some(PendingKind::ReverseMerge { rev }), TaskResult::Completed) => {
                self.notify(
                    NoticeKind::Ok,
                    format!("已撤销 r{rev} 的改动（本地待提交）"),
                );
                self.start_status(true);
            }
            (Some(PendingKind::Export), TaskResult::Exported(path)) => {
                self.notify(NoticeKind::Ok, format!("导出完成：{}", path.display()));
            }
            (_, other) => {
                self.append_log(LogKind::Warn, format!("收到未预期的任务结果: {other:?}"));
            }
        }
    }

    fn on_probe_success(&mut self, origin: ProbeOrigin, path: String, info: svnwb_core::xml::Info) {
        // 结果过期（用户已改路径或清空）：丢弃。
        if self.wc_abs_string() != path {
            return;
        }
        let fetched = decode_svn_url(&info.url);
        let changed = self.wc_ok_path.as_deref() != Some(path.as_str());
        let manual = matches!(origin, ProbeOrigin::Manual | ProbeOrigin::WcPicked);
        let previous_url = self.svn_url.clone();
        let current_url = self.svn_url.trim().to_owned();
        if current_url.is_empty() || self.url_auto.as_deref() == Some(current_url.as_str()) {
            self.svn_url = fetched.clone();
            self.url_auto = Some(fetched);
            if manual {
                self.notify(NoticeKind::Ok, "已按工作副本读取 SVN 地址");
            }
        } else if manual {
            self.notify(
                NoticeKind::Warn,
                format!("工作副本地址为 {}（已保留你填写的地址）", fetched),
            );
        }
        self.wc_ok_path = Some(path.clone());
        self.wc_probe_error = None;
        self.record_recent_wc(&path);
        self.save_wc_fields();
        // 工作副本/地址变化（设置保存、切换、重定位、清理配置等）后，仓库浏览必须换到新地址并重新读取。
        if origin != ProbeOrigin::Startup || self.svn_url != previous_url {
            let target = self.svn_url.trim().trim_end_matches('/').to_owned();
            self.reset_browser_for_wc_change();
            if self.browser_open && !target.is_empty() {
                self.browser_go(target, false);
            }
        }
        if manual || origin == ProbeOrigin::Startup || changed {
            self.start_status(origin == ProbeOrigin::Startup);
        }
    }

    fn on_cancel_clicked(&mut self) {
        if self.preview_data {
            self.notify(NoticeKind::Info, "阶段 1 没有正在运行的任务");
            return;
        }
        if self.hub.is_busy() {
            self.hub.cancel();
            self.status_text = "正在取消任务…".into();
        }
    }

    // ---------------- 仓库浏览 / 检出 / 查看内容 ----------------

    fn clear_browser_menus(&mut self) {
        self.browser_ctx_url = None;
        self.browser_tree_ctx_url = None;
        self.browser_tree_ctx_part = BrowserTreePart::Row;
        self.browser_blank_ctx = None;
    }

    fn reset_browser_context(&mut self) {
        self.clear_browser_menus();
        self.browser_row_resp.clear();
        self.browser_tree_resp.clear();
        self.browser_card_resp = None;
        self.browser_list_resp = None;
    }

    fn browser_parent_url(&self) -> Option<String> {
        parent_url_within(&self.browser_url, &self.browser_root_url)
    }

    fn sorted_browser_items(&self) -> Vec<BrowserItem> {
        let mut items = self.browser_items.clone();
        if let Some(sort) = self.browser_sort {
            sort_browser_items(&mut items, sort);
        }
        items
    }

    fn toggle_browser_sort(&mut self, column: BrowserSortColumn) {
        self.browser_sort = Some(match self.browser_sort {
            Some(state) if state.column == column => BrowserSortState {
                column,
                ascending: !state.ascending,
            },
            _ => BrowserSortState {
                column,
                ascending: true,
            },
        });
    }

    /// 仓库浏览列标签：点击切换升/降序，活动列显示箭头。
    fn browser_sort_header(
        ui: &mut Ui<'_>,
        palette: &Palette,
        label: &str,
        width: Sizing,
        column: BrowserSortColumn,
        current: Option<BrowserSortState>,
    ) -> bool {
        let palette = palette.clone();
        let active = current.filter(|state| state.column == column);
        let description = match active {
            Some(state) if state.ascending => "当前升序，点击切换为降序",
            Some(_) => "当前降序，点击切换为升序",
            None => "点击按此列升序排序",
        };
        ui.canvas(width, 30.0)
            .aria_role(Role::Button)
            .aria_label(label)
            .aria_description(description)
            .paint(move |p| {
                let (w, h) = p.size();
                let hovered = p.response().hovered();
                if hovered && w > 2.0 {
                    p.rounded(
                        Rect::new(0.0, 2.0, w - 2.0, (h - 4.0).max(0.0)),
                        5.0,
                        color(palette.hover_bg),
                    );
                }
                let font = Font::ui(13.5).weight(if active.is_some() {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                });
                let text_color = if active.is_some() || hovered {
                    palette.text
                } else {
                    palette.dim
                };
                p.text(font, (0.0, (h - 18.0) / 2.0), label, color(text_color));
                if let Some(state) = active {
                    let text_width = p.measure(font, label);
                    p.icon(
                        if state.ascending {
                            IconName::ArrowUp
                        } else {
                            IconName::ArrowDown
                        },
                        Rect::new(text_width + 4.0, (h - 12.0) / 2.0, 12.0, 12.0),
                        color(if hovered {
                            palette.accent
                        } else {
                            palette.muted
                        }),
                    );
                }
            })
            .clicked()
    }

    fn record_recent(&mut self, url: &str) {
        let next = svnwb_core::urlutil::push_recent_url(
            &self.browser_recent,
            url,
            svnwb_core::urlutil::RECENT_URL_LIMIT,
        );
        self.browser_recent = next.clone();
        if let Some(config) = &mut self.config
            && let Err(err) = config.set_recent_urls(&next)
        {
            self.append_log(LogKind::Warn, format!("保存最近地址失败: {err}"));
        }
    }

    fn open_browser(&mut self) {
        if self.preview_data {
            self.notify(NoticeKind::Info, "阶段 1 预览：仓库浏览器将在阶段 4 接入");
            return;
        }
        self.browser_open = true;
        let url = self.svn_url.trim().trim_end_matches('/').to_owned();
        if url.is_empty() {
            if self.browser_url.is_empty() {
                self.browser_error = Some("请在地址栏填写 SVN 地址后点“转到”".into());
            }
            return;
        }
        if self.browser_root_url != url || self.browser_url != url {
            self.browser_go(url, false);
        }
    }

    fn browser_go(&mut self, url: String, record_recent: bool) {
        let url = url.trim().trim_end_matches('/').to_owned();
        if url.is_empty() {
            self.browser_error = Some("请填写 SVN 地址".into());
            return;
        }
        self.browser_root_url = url.clone();
        self.browser_url = url.clone();
        self.browser_url_input = decode_svn_url(&url);
        self.browser_dirs.clear();
        self.browser_expanded.clear();
        self.browser_collection_roots.clear();
        self.reset_browser_context();
        self.browser_selected = None;
        self.browser_items.clear();
        self.browser_error = None;
        self.browser_loading = true;
        self.browser_pending_recent = if record_recent {
            Some(url.clone())
        } else {
            None
        };
        self.browser_dirs.insert(url.clone(), DirLoad::Loading);
        self.browser_request_list(&url);
    }

    fn browser_request_list(&mut self, url: &str) {
        self.browser_pending += 1;
        self.browser.list(url, self.trust_cert);
    }

    fn browser_ensure_loaded(&mut self, url: &str) {
        if matches!(
            self.browser_dirs.get(url),
            Some(DirLoad::Loaded(_) | DirLoad::Loading)
        ) {
            return;
        }
        self.browser_dirs.insert(url.to_owned(), DirLoad::Loading);
        self.browser_request_list(url);
    }

    fn browser_navigate_dir(&mut self, url: &str) {
        self.browser_url = url.to_owned();
        self.browser_url_input = decode_svn_url(url);
        self.browser_selected = Some(url.to_owned());
        self.reset_browser_context();
        self.browser_error = None;
        if let Some(DirLoad::Loaded(items)) = self.browser_dirs.get(url) {
            self.browser_items = items.clone();
            self.browser_loading = false;
        } else {
            self.browser_items.clear();
            self.browser_loading = true;
            if !matches!(self.browser_dirs.get(url), Some(DirLoad::Loading)) {
                self.browser_dirs.insert(url.to_owned(), DirLoad::Loading);
                self.browser_request_list(url);
            }
        }
    }

    fn browser_refresh_url(&mut self, url: &str) {
        self.browser_dirs.insert(url.to_owned(), DirLoad::Loading);
        self.browser_request_list(url);
        if url == self.browser_url {
            self.browser_loading = true;
            self.browser_error = None;
        }
    }

    fn browser_tree_rows(&self) -> Vec<(String, String, usize, bool, bool, bool)> {
        // (url, label, depth, expanded, loading, is_collection)
        let mut rows = Vec::new();
        let root = self.browser_root_url.clone();
        if root.is_empty() {
            return rows;
        }
        let root_label = if self.browser_collection_roots.contains(&root) {
            "仓库列表".to_owned()
        } else {
            let tail = root
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(&root);
            let decoded = decode_svn_url(tail);
            if decoded.is_empty() {
                root.clone()
            } else {
                decoded
            }
        };
        fn walk(
            state: &WorkbenchApp,
            url: &str,
            label: &str,
            depth: usize,
            rows: &mut Vec<(String, String, usize, bool, bool, bool)>,
        ) {
            let expanded = state.browser_expanded.contains(url);
            let loading = matches!(state.browser_dirs.get(url), Some(DirLoad::Loading));
            let collection = state.browser_collection_roots.contains(url);
            rows.push((
                url.to_owned(),
                label.to_owned(),
                depth,
                expanded,
                loading,
                collection,
            ));
            if !expanded {
                return;
            }
            if let Some(DirLoad::Loaded(items)) = state.browser_dirs.get(url) {
                let mut dirs: Vec<&BrowserItem> = items.iter().filter(|i| i.is_dir()).collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));
                for item in dirs {
                    walk(state, &item.url, &item.name, depth + 1, rows);
                }
            }
        }
        walk(self, &root, &root_label, 0, &mut rows);
        rows
    }

    fn drain_browser_events(&mut self) {
        if self.preview_data {
            return;
        }
        while let Some(reply) = self.browser.try_recv() {
            self.browser_pending = self.browser_pending.saturating_sub(1);
            match reply {
                BrowserReply::Listed { url, result } => {
                    let for_checkout = self.checkout.as_ref().is_some_and(|state| {
                        state.url == url || state.nodes.values().any(|n| n.url == url)
                    });
                    if for_checkout {
                        self.on_checkout_listing(&url, result);
                    } else {
                        self.on_browser_listing(&url, result);
                    }
                }
                BrowserReply::Cat { url, result } => match result {
                    Ok(raw) => {
                        if let Some(cat) = &mut self.cat
                            && cat.url == url
                        {
                            cat.raw = raw;
                            cat.loading = false;
                        }
                    }
                    Err(err) => {
                        if self.cat.as_ref().is_some_and(|cat| cat.url == url) {
                            self.cat = None;
                        }
                        let first = err.lines().next().unwrap_or("读取内容失败").to_owned();
                        self.toast = Some((first, NoticeKind::Error));
                        self.append_log(LogKind::Err, err);
                    }
                },
            }
        }
    }

    fn on_browser_listing(&mut self, url: &str, result: Result<Listing, String>) {
        let go_pending = self.browser_pending_recent.as_deref() == Some(url);
        match result {
            Ok(listing) => {
                if listing.collection {
                    self.browser_collection_roots.insert(url.to_owned());
                }
                self.browser_dirs
                    .insert(url.to_owned(), DirLoad::Loaded(listing.items.clone()));
                if url == self.browser_url {
                    self.browser_items = listing.items;
                    self.browser_loading = false;
                    self.browser_error = None;
                }
                if go_pending {
                    self.browser_pending_recent = None;
                    self.record_recent(url);
                }
            }
            Err(err) => {
                self.browser_dirs.insert(url.to_owned(), DirLoad::Failed);
                if url == self.browser_url {
                    self.browser_items.clear();
                    self.browser_loading = false;
                    self.browser_error = Some(err);
                }
                if go_pending {
                    self.browser_pending_recent = None;
                }
            }
        }
    }

    fn on_browser_action(&mut self, ui: &mut Ui<'_>, action: BrowserMenuAction) {
        match action {
            BrowserMenuAction::Checkout(url) => self.open_checkout(url),
            BrowserMenuAction::Export(url) => self.start_export_pick(ui, url),
            BrowserMenuAction::ViewCat(url) => self.open_cat(url),
            BrowserMenuAction::Refresh(url) => self.browser_refresh_url(&url),
            BrowserMenuAction::Copy(url) => {
                let decoded = decode_svn_url(&url);
                ui.copy_text(&decoded);
                self.status_text = format!("已复制地址：{decoded}");
            }
            BrowserMenuAction::ViewLog(url) => {
                self.open_log_for_url(url);
            }
        }
    }

    fn start_export_pick(&mut self, ui: &mut Ui<'_>, url: String) {
        if self.browser_collection_roots.contains(&url) {
            self.notify(NoticeKind::Warn, "仓库集合根不是具体仓库，不能导出");
            return;
        }
        let tail = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("export");
        let name = decode_svn_url(tail);
        self.export_name = if name.is_empty() {
            "export".into()
        } else {
            name
        };
        self.export_url = Some(url);
        ui.show_file_dialog(
            "export_parent",
            FileDialog::open_folder().title("导出到文件夹"),
        );
    }

    fn start_export(&mut self, url: String, dst: PathBuf, force: bool) {
        let _ = self.start_op(SvnOp::Export { url, dst, force }, PendingKind::Export);
    }

    fn open_cat(&mut self, url: String) {
        if self.browser_collection_roots.contains(&url) {
            return;
        }
        self.cat = Some(CatState {
            url: url.clone(),
            raw: Vec::new(),
            encoding: None,
            loading: true,
        });
        self.browser_pending += 1;
        self.browser.cat(&url, self.trust_cert);
    }

    fn open_checkout(&mut self, url: String) {
        if self.browser_collection_roots.contains(&url) || self.preview_data {
            self.notify(NoticeKind::Warn, "仓库集合根不是具体仓库，不能直接检出");
            return;
        }
        if self.busy_block() {
            return;
        }
        let initial_excludes = self
            .config
            .as_ref()
            .map(|c| c.settings().excludes.clone())
            .unwrap_or_default();
        self.checkout = Some(CheckoutState {
            url: url.clone(),
            dst: String::new(),
            nodes: BTreeMap::new(),
            selected: None,
            loading_root: true,
            local_kind: LocalKind::None,
            have: BTreeSet::new(),
            last_dst: String::new(),
            notice: "正在读取目录…".into(),
            initial_excludes,
        });
        self.browser_pending += 1;
        self.browser.list(&url, self.trust_cert);
    }

    fn on_checkout_listing(&mut self, url: &str, result: Result<Listing, String>) {
        let Some(state) = &mut self.checkout else {
            return;
        };
        let is_root = state.url == url;
        let parent_rel = if is_root {
            String::new()
        } else {
            state
                .nodes
                .values()
                .find(|node| node.url == url)
                .map(|node| node.rel.clone())
                .unwrap_or_default()
        };
        if is_root {
            state.loading_root = false;
        } else if let Some(node) = state.nodes.get_mut(&parent_rel) {
            node.loading = false;
        }
        match result {
            Ok(listing) => {
                let same = state.local_kind == LocalKind::Same;
                for item in listing.items {
                    let rel = if is_root {
                        item.name.clone()
                    } else {
                        format!("{parent_rel}/{}", item.name)
                    };
                    if state.nodes.contains_key(&rel) {
                        continue;
                    }
                    let checked = if same {
                        state.have.contains(&rel)
                    } else {
                        !is_excluded(&rel, &state.initial_excludes)
                    };
                    let is_dir = item.is_dir();
                    state.nodes.insert(
                        rel.clone(),
                        CheckoutNode {
                            rel,
                            name: item.name,
                            is_dir,
                            url: item.url,
                            children_loaded: true,
                            expanded: false,
                            loading: false,
                            checked,
                            error: None,
                        },
                    );
                }
                if is_root {
                    state.notice = if state.nodes.is_empty() {
                        "（空目录）".into()
                    } else {
                        String::new()
                    };
                }
            }
            Err(err) => {
                if let Some(node) = state.nodes.get_mut(&parent_rel) {
                    node.error = Some(first_line(&err));
                    node.children_loaded = false;
                }
                if is_root {
                    state.notice = first_line(&err);
                }
            }
        }
    }

    fn refresh_checkout_local(&mut self, state: &mut CheckoutState) {
        let dst = state.dst.trim().to_owned();
        if dst == state.last_dst {
            return;
        }
        state.last_dst = dst.clone();
        state.have.clear();
        if dst.is_empty() {
            state.local_kind = LocalKind::None;
            state.notice = "请填写本地目录".into();
            return;
        }
        let path = resolve_wc_path(&dst);
        let svn_bin = self.hub.options().svn_bin.as_str();
        let kind = read_local_kind(&state.url, &path, svn_bin);
        state.local_kind = kind;
        state.notice = match kind {
            LocalKind::None => "目标目录不存在，将开始首次检出".into(),
            LocalKind::Fresh => "目标目录为空，将开始首次检出".into(),
            LocalKind::Same => match read_status_have(&path, svn_bin) {
                Some(have) => {
                    state.have = have;
                    // 已加载节点按本地是否存在重算勾选。
                    let have_snapshot = state.have.clone();
                    for node in state.nodes.values_mut() {
                        node.checked = have_snapshot.contains(&node.rel);
                    }
                    "目标已是同源工作副本：将更新到所选".into()
                }
                None => "目标已是同源工作副本，但读取本地排除状态失败".into(),
            },
            LocalKind::Other => "目标目录已是其他来源的工作副本，不能覆盖".into(),
            LocalKind::Unknown => "目标目录非空且不是 SVN 工作副本，无法检出".into(),
            LocalKind::File => "本地目录路径已被文件占用".into(),
        };
    }

    fn checkout_rows(state: &CheckoutState) -> Vec<CheckoutRow> {
        fn parent_of(rel: &str) -> &str {
            rel.rsplit_once('/').map_or("", |(parent, _)| parent)
        }
        fn walk(state: &CheckoutState, parent: &str, depth: usize, rows: &mut Vec<CheckoutRow>) {
            let mut children: Vec<&CheckoutNode> = state
                .nodes
                .values()
                .filter(|node| parent_of(&node.rel) == parent)
                .collect();
            children.sort_by(|a, b| {
                (u8::from(!a.is_dir), a.name.as_str()).cmp(&(u8::from(!b.is_dir), b.name.as_str()))
            });
            for node in children {
                rows.push(CheckoutRow {
                    rel: node.rel.clone(),
                    name: node.name.clone(),
                    depth,
                    is_dir: node.is_dir,
                    expanded: node.expanded,
                    loading: node.loading,
                    checked: node.checked,
                    error: node.error.clone(),
                });
                if node.is_dir && node.expanded && node.children_loaded {
                    let depth = depth + 1;
                    walk(state, &node.rel, depth, rows);
                }
            }
        }
        let mut rows = Vec::new();
        walk(state, "", 0, &mut rows);
        rows
    }

    fn apply_checkout_toggle(state: &mut CheckoutState, rel: &str) -> Option<String> {
        let node = state.nodes.get(rel)?.clone();
        let new_state = !node.checked;
        let prefix = format!("{rel}/");
        for (key, item) in state.nodes.iter_mut() {
            if key == rel || key.starts_with(&prefix) {
                item.checked = new_state;
            }
        }
        if new_state {
            // 勾选子节点时向上补齐祖先。
            let mut current = rel;
            while let Some((parent, _)) = current.rsplit_once('/') {
                if let Some(item) = state.nodes.get_mut(parent) {
                    item.checked = true;
                }
                current = parent;
            }
        }
        if new_state && node.is_dir && !node.children_loaded && !node.loading {
            if let Some(item) = state.nodes.get_mut(rel) {
                item.loading = true;
                item.error = None;
            }
            return Some(node.url);
        }
        None
    }

    fn checkout_confirm(&mut self, state: CheckoutState) {
        let dst_text = state.dst.trim().to_owned();
        if dst_text.is_empty() || !state.local_kind.can_proceed() {
            return;
        }
        let dst = resolve_wc_path(&dst_text);
        let unchecked: Vec<String> = state
            .nodes
            .values()
            .filter(|node| !node.checked)
            .map(|node| node.rel.clone())
            .collect();
        let excludes = topmost_paths(unchecked);
        let restore = if state.local_kind == LocalKind::Same {
            let restore_paths: Vec<String> = state
                .nodes
                .values()
                .filter(|node| node.checked && !state.have.contains(&node.rel))
                .map(|node| node.rel.clone())
                .collect();
            topmost_paths(restore_paths)
        } else {
            Vec::new()
        };
        let url = state.url.clone();
        let started = self.start_op(
            SvnOp::Download {
                url: url.clone(),
                dst: dst.clone(),
                excludes: excludes.clone(),
                restore,
            },
            PendingKind::Download { dst, url, excludes },
        );
        if started {
            self.checkout = None;
        }
    }

    // ---------------- 提交历史 / 差异 / meld ----------------

    fn find_meld() -> Option<PathBuf> {
        let paths = std::env::var_os("PATH")?;
        std::env::split_paths(&paths)
            .map(|dir| dir.join("meld"))
            .find(|candidate| candidate.is_file())
    }

    fn temp_file(&mut self, tag: &str, name: &str) -> PathBuf {
        self.temp_counter += 1;
        let dir = std::env::temp_dir().join(format!(
            "SVNWorkBench-{}-tmp",
            svnwb_core::paths::current_user()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let safe = temp_file_basename(name);
        dir.join(format!(
            "{tag}-{}-{}-{safe}",
            std::process::id(),
            self.temp_counter
        ))
    }

    fn effective_diff_tool(&self) -> &'static str {
        match self.diff_mode {
            DiffMode::Builtin => "builtin",
            DiffMode::Meld => {
                if Self::find_meld().is_some() {
                    "meld"
                } else {
                    "builtin"
                }
            }
            DiffMode::Ask => {
                if Self::find_meld().is_some() {
                    "ask"
                } else {
                    "builtin"
                }
            }
        }
    }

    fn parse_log_limit(&self) -> u32 {
        self.log_limit
            .trim()
            .parse::<u32>()
            .map(|n| n.clamp(1, svnwb_svn::MAX_LOG_LIMIT))
            .unwrap_or(50)
    }

    fn open_credentials(&mut self) {
        let items = list_credentials(&self.auth_dir);
        let count = items.len();
        self.credentials = Some(CredentialsState {
            items,
            selected: None,
            notice: if count == 0 {
                "（没有缓存的登录凭据）".into()
            } else {
                String::new()
            },
            error: false,
        });
    }

    fn open_command_palette(&mut self) {
        self.command_palette = Some(CommandPaletteState {
            query: String::new(),
            selected: 0,
        });
    }

    fn execute_palette_command(&mut self, ui: &mut Ui<'_>, cmd: PaletteCommand) {
        match cmd {
            PaletteCommand::Workspace => self.browser_open = false,
            PaletteCommand::Repository => self.open_browser(),
            PaletteCommand::Refresh => self.on_refresh_clicked(),
            PaletteCommand::Update => self.on_update_clicked(),
            PaletteCommand::ShowLog => self.open_log_for_wc(),
            PaletteCommand::UpdateToRevision => self.open_update_to_revision_dialog(None),
            PaletteCommand::Cleanup => self.open_cleanup_dialog(),
            PaletteCommand::Resolve => self.open_resolve_dialog(),
            PaletteCommand::SwitchRelocate => self.open_wc_change_dialog(),
            PaletteCommand::BranchTag => self.open_branch_tag_dialog(),
            PaletteCommand::Credentials => self.open_credentials(),
            PaletteCommand::AddWorkingCopy => Self::open_add_wc_picker(ui),
            PaletteCommand::WorkspaceSettings => self.open_workspace_dialog(),
            PaletteCommand::CycleTheme => {
                let infos: Vec<String> =
                    self.registry.infos().into_iter().map(|i| i.name).collect();
                if !infos.is_empty() {
                    let idx = infos
                        .iter()
                        .position(|name| name == &self.theme_name)
                        .unwrap_or(0);
                    let next = infos[(idx + 1) % infos.len()].clone();
                    self.queue_theme_action(ui, ThemeAction::Select(next));
                }
            }
        }
    }

    fn open_workspace_dialog(&mut self) {
        self.workspace_dialog = Some(WorkspaceDialogState {
            wc: self.wc_path.clone(),
            url: self.svn_url.clone(),
            initial_wc: self.wc_path.clone(),
            initial_url: self.svn_url.clone(),
        });
    }

    /// 工作副本切换后清空仓库浏览缓存，避免继续显示旧仓库内容。
    fn reset_browser_for_wc_change(&mut self) {
        self.browser_root_url.clear();
        self.browser_url.clear();
        self.browser_url_input = decode_svn_url(self.svn_url.trim());
        self.browser_items.clear();
        self.browser_dirs.clear();
        self.browser_collection_roots.clear();
        self.browser_expanded.clear();
        self.browser_selected = None;
        self.browser_loading = false;
        self.browser_error = None;
        self.browser_sort = None;
        self.reset_browser_context();
        self.browser_pending_recent = None;
    }

    fn open_update_to_revision_dialog(&mut self, rev: Option<String>) {
        if self.busy_block() {
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        self.update_to_rev = Some(UpdateToRevState {
            rev: rev.unwrap_or_else(|| "HEAD".into()),
            depth: UpdateDepth::Infinity,
        });
    }

    fn open_cleanup_dialog(&mut self) {
        if self.busy_block() {
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        self.cleanup_dialog = Some(CleanupState {
            vacuum_pristines: false,
        });
    }

    fn open_resolve_dialog(&mut self) {
        if self.busy_block() {
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        let paths: Vec<String> = self
            .changes
            .items()
            .iter()
            .filter(|item| item.status == svnwb_core::status::ItemStatus::Conflicted)
            .map(|item| item.path.clone())
            .collect();
        if paths.is_empty() {
            self.notify(NoticeKind::Info, "当前列表没有冲突条目");
            return;
        }
        self.resolve_dialog = Some(ResolveState {
            choice: ConflictChoice::Working,
            paths,
        });
    }

    fn open_wc_change_dialog(&mut self) {
        if self.busy_block() {
            return;
        }
        if self.current_wc().is_none() {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        }
        self.wc_change = Some(WcChangeState {
            mode: WcChangeMode::Switch,
            url: self.svn_url.clone(),
            from: self.svn_url.clone(),
            to: String::new(),
        });
    }

    fn open_branch_tag_dialog(&mut self) {
        if self.busy_block() {
            return;
        }
        let from = if !self.svn_url.trim().is_empty() {
            self.svn_url.trim().to_owned()
        } else {
            self.browser_url.trim().to_owned()
        };
        if from.is_empty() {
            self.notify(NoticeKind::Warn, "请先填写或读取 SVN 地址");
            return;
        }
        let to = if from.ends_with("/trunk") {
            format!("{}/branches/", from.trim_end_matches("/trunk"))
        } else {
            format!("{}-branch", from.trim_end_matches('/'))
        };
        self.branch_tag = Some(BranchTagState {
            from,
            to,
            message: String::new(),
            switch_after: false,
        });
    }

    fn request_reverse_merge(&mut self, url: String, rev: String) {
        let Some(wc) = self.current_wc() else {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        };
        if self.busy_block() {
            return;
        }
        let body = format!(
            "将把 r{rev} 的改动反向合并到本地工作副本：\n{url}\n\n\n此操作只修改本地文件，不会直接提交。\n合并完成后请检查改动并提交，或使用“还原”放弃。"
        );
        self.confirm = Some(ConfirmDialog {
            action: ConfirmAction::ReverseMerge { wc, url, rev },
            title: "撤销版本改动".into(),
            body,
            ok_text: "确认撤销".into(),
            danger: true,
        });
    }

    fn open_diff_view(&mut self, title: String, lines: Vec<String>, stats: DiffStats) {
        self.diff_view = Some(DiffViewState {
            title,
            lines,
            stats,
        });
    }

    fn open_new_file_diff(&mut self, path: &str) {
        let Some(wc) = self.current_wc() else {
            return;
        };
        let local = wc.join(path);
        let raw = std::fs::read(&local).unwrap_or_default();
        let decoded = decode_text(&raw);
        if decoded.binary {
            self.open_diff_view(
                format!("{path}（新增文件）"),
                vec!["（二进制文件，不显示差异）".to_owned()],
                DiffStats::default(),
            );
            return;
        }
        let text = decoded.text.replace("\r\n", "\n").replace('\r', "\n");
        let mut body: Vec<&str> = text.split('\n').collect();
        if body.last().is_some_and(|line| line.is_empty()) {
            body.pop();
        }
        let mut lines = vec![
            format!("Index: {path}"),
            "===================================================================".to_owned(),
            "--- (revision 0)".to_owned(),
            "+++ (working copy)".to_owned(),
            format!("@@ -0,0 +1,{} @@", body.len()),
        ];
        lines.extend(body.iter().map(|line| format!("+{line}")));
        let stats = diff_stats(&lines);
        self.open_diff_view(format!("{path}（新增文件）"), lines, stats);
    }

    fn launch_meld(
        &mut self,
        left: PathBuf,
        right: PathBuf,
        title: &str,
        left_label: &str,
        right_label: &str,
    ) {
        let mut command = meld_command(&left, &right, left_label, right_label);
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.append_log(
                    LogKind::Info,
                    format!(
                        "启动 meld 对比: [{left_label}] {} <-> [{right_label}] {}（{title}）",
                        left.display(),
                        right.display()
                    ),
                );
                self.notify(NoticeKind::Ok, "已启动 meld 对比");
            }
            Err(err) => {
                self.notify(NoticeKind::Error, format!("启动 meld 失败：{err}"));
            }
        }
    }

    /// 改动列表某一行的对比入口：mode_override = Some("meld") / Some("builtin") 或按配置决定。
    fn start_workcopy_diff(&mut self, row: usize, mode_override: Option<&str>) {
        let Some(entry) = self.changes.items().get(row).cloned() else {
            return;
        };
        let tool = match mode_override {
            Some(mode) => mode,
            None => self.effective_diff_tool(),
        };
        if tool == "ask" {
            self.diff_ask = Some(DiffAskState {
                action: DiffAskAction::WorkCopy(entry.path),
                remember: false,
            });
            return;
        }
        let is_new = matches!(
            entry.status,
            svnwb_core::status::ItemStatus::Unversioned
                | svnwb_core::status::ItemStatus::Ignored
                | svnwb_core::status::ItemStatus::Added
        );
        if tool == "meld" && Self::find_meld().is_some() {
            let Some(wc) = self.current_wc() else {
                self.notify(NoticeKind::Warn, "请先填写工作副本路径");
                return;
            };
            let local = wc.join(&entry.path);
            if is_new {
                let left = self.temp_file("empty", &entry.path);
                let _ = std::fs::write(&left, b"");
                let (right, has_local) = if local.is_file() {
                    (local, true)
                } else {
                    let empty = self.temp_file("empty", &entry.path);
                    let _ = std::fs::write(&empty, b"");
                    (empty, false)
                };
                let name = meld_file_name(&entry.path);
                let left_label = format!("旧版（空）· {name}");
                let right_label = if has_local {
                    format!("新版（本地）· {name}")
                } else {
                    format!("新版（本地缺失）· {name}")
                };
                self.launch_meld(left, right, &entry.path, &left_label, &right_label);
            } else {
                if self.busy_block() {
                    return;
                }
                let out = self.temp_file("base", &entry.path);
                let _ = self.start_op(
                    SvnOp::Cat {
                        wc,
                        path: entry.path.clone(),
                        out,
                    },
                    PendingKind::MeldBaseline {
                        path: entry.path.clone(),
                    },
                );
            }
            return;
        }
        if is_new {
            self.open_new_file_diff(&entry.path);
            return;
        }
        if self.busy_block() {
            return;
        }
        let Some(wc) = self.current_wc() else {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径");
            return;
        };
        let path = entry.path.clone();
        let _ = self.start_op(
            SvnOp::Diff {
                wc,
                path: Some(path.clone()),
            },
            PendingKind::Diff { title: path },
        );
    }

    fn start_log(&mut self, target: LogRequestTarget, label: String, limit: u32) {
        if self.busy_block() {
            return;
        }
        self.log_ctx_path = None;
        let source = match &target {
            LogRequestTarget::Url(url) => svnwb_svn::LogSource::Url(url.clone()),
            LogRequestTarget::WorkCopy(wc) => svnwb_svn::LogSource::WorkCopy(wc.clone()),
        };
        let _ = self.start_op(
            SvnOp::Log { source, limit },
            PendingKind::Log {
                target,
                label,
                limit,
            },
        );
    }

    fn open_log_for_wc(&mut self) {
        let limit = self.parse_log_limit();
        if let Some(wc) = self.current_wc()
            && wc.is_dir()
        {
            let label = LogRequestTarget::WorkCopy(wc.clone()).label();
            self.start_log(LogRequestTarget::WorkCopy(wc), label, limit);
        } else if !self.svn_url.trim().is_empty() {
            let url = self.svn_url.trim().trim_end_matches('/').to_owned();
            let label = short_url(&url);
            self.start_log(LogRequestTarget::Url(url), label, limit);
        } else {
            self.notify(NoticeKind::Warn, "请先填写工作副本路径或 SVN 地址");
        }
    }

    fn open_log_for_url(&mut self, url: String) {
        if self.browser_collection_roots.contains(&url) {
            self.notify(NoticeKind::Warn, "仓库集合根不是具体仓库，不能查看提交记录");
            return;
        }
        let limit = self.parse_log_limit();
        let label = short_url(&url);
        self.start_log(LogRequestTarget::Url(url), label, limit);
    }

    fn view_log_for_path(&mut self, path: Option<&str>) {
        if let Some(path) = path
            && let Some(entry) = self.changes.items().iter().find(|item| item.path == path)
            && !matches!(
                entry.status,
                svnwb_core::status::ItemStatus::Unversioned
                    | svnwb_core::status::ItemStatus::Ignored
                    | svnwb_core::status::ItemStatus::Added
            )
            && !self.svn_url.trim().is_empty()
        {
            let url = join_url(self.svn_url.trim(), path);
            self.open_log_for_url(url);
            return;
        }
        self.open_log_for_wc();
    }

    fn start_log_whole_diff(&mut self, log: &LogViewState, entry_idx: usize) {
        let Some(entry) = log.entries.get(entry_idx) else {
            return;
        };
        let rev = entry.revision.clone();
        let prev = rev
            .parse::<u64>()
            .map(|n| n.saturating_sub(1).to_string())
            .unwrap_or_else(|_| "0".into());
        let title = format!("r{rev} 相比上一版本 r{prev}");
        let target = match &log.target {
            LogRequestTarget::Url(url) => LogDiffTarget::Whole {
                url: Some(url.clone()),
                wc: None,
            },
            LogRequestTarget::WorkCopy(wc) => LogDiffTarget::Whole {
                url: None,
                wc: Some(wc.clone()),
            },
        };
        if self.busy_block() {
            return;
        }
        let _ = self.start_op(
            SvnOp::LogDiff { rev, target },
            PendingKind::LogDiff {
                title: title.clone(),
            },
        );
    }

    fn start_log_file_diff(&mut self, file_url: String, rev: String, title: String, mode: &str) {
        if self.busy_block() {
            return;
        }
        if mode == "meld" && Self::find_meld().is_some() {
            let prev = rev
                .parse::<u64>()
                .map(|n| n.saturating_sub(1).to_string())
                .unwrap_or_else(|_| "0".into());
            let name = short_url(&file_url);
            let left_label = format!("旧版 r{prev} · {name}");
            let right_label = format!("新版 r{rev} · {name}");
            let left = self.temp_file(&format!("r{prev}"), &name);
            let right = self.temp_file(&format!("r{rev}"), &name);
            let _ = self.start_op(
                SvnOp::MeldPair {
                    url: file_url,
                    rev,
                    left,
                    right,
                },
                PendingKind::MeldPair {
                    title,
                    left_label,
                    right_label,
                },
            );
        } else {
            let _ = self.start_op(
                SvnOp::LogDiff {
                    rev,
                    target: LogDiffTarget::File(file_url),
                },
                PendingKind::LogDiff { title },
            );
        }
    }

    fn compare_log_selected(
        &mut self,
        log: &LogViewState,
        file_clicked: bool,
        tool_override: Option<&str>,
    ) {
        let Some(entry_idx) = log.selected else {
            self.notify(NoticeKind::Warn, "请先选中要对比的版本");
            return;
        };
        if file_clicked
            && let Some(path_idx) = log.selected_path
            && let Some(entry) = log.entries.get(entry_idx)
            && let Some(path) = entry.paths.get(path_idx)
        {
            let file_url = repo_path_to_url(&log.root, &path.path);
            if file_url.is_empty() {
                self.notify(NoticeKind::Info, "未能取得仓库根地址，降级为整版本对比");
                self.start_log_whole_diff(log, entry_idx);
                return;
            }
            let prev = entry
                .revision
                .parse::<u64>()
                .map(|n| n.saturating_sub(1).to_string())
                .unwrap_or_else(|_| "0".into());
            let title = format!(
                "r{} 相比上一版本 r{prev} · {}",
                entry.revision,
                path.path.trim_start_matches('/')
            );
            let tool = tool_override.unwrap_or_else(|| self.effective_diff_tool());
            match tool {
                "meld" => self.start_log_file_diff(file_url, entry.revision.clone(), title, "meld"),
                "ask" => {
                    self.diff_ask = Some(DiffAskState {
                        action: DiffAskAction::LogFile {
                            file_url,
                            rev: entry.revision.clone(),
                            title,
                        },
                        remember: false,
                    });
                }
                _ => self.start_log_file_diff(file_url, entry.revision.clone(), title, "builtin"),
            }
            return;
        }
        // 整版本对比始终用内置差异窗口，不询问 meld。
        self.start_log_whole_diff(log, entry_idx);
    }

    /// 选定主题后先挂起，在下一帧开头应用：避免在菜单项事件尚未收尾时 `set_theme`
    /// 触发重入，导致下拉菜单关不掉。
    fn queue_theme_action(&mut self, ui: &mut Ui<'_>, action: ThemeAction) {
        self.pending_theme = Some(action);
        ui.request_repaint();
    }

    fn commit_theme_action(&mut self, ui: &mut Ui<'_>, action: ThemeAction) {
        match action {
            ThemeAction::Select(name) => {
                if !self.registry.contains(&name) {
                    return;
                }
                self.theme_name = name.clone();
                ui.set_theme(cpui_theme(&self.current_palette()));
                self.status_text =
                    format!("已切换主题为“{name}” · 输入、选区、勾选与滚动位置保持不变");
                self.append_log(LogKind::Info, format!("切换主题: {name}"));
            }
            ThemeAction::ReloadCustom => {
                self.registry = ThemeRegistry::load();
                if !self.registry.contains(&self.theme_name) {
                    self.theme_name = THEME_DEFAULT.to_owned();
                }
                ui.set_theme(cpui_theme(&self.current_palette()));
                let count = self.registry.custom().len();
                let errors = self.registry.errors().to_vec();
                if errors.is_empty() {
                    self.status_text = format!("已重新加载自定义主题：共 {count} 套");
                } else {
                    for err in &errors {
                        self.append_log(LogKind::Warn, format!("自定义主题加载失败: {err}"));
                    }
                    self.toast = Some((
                        format!("自定义主题 {count} 套可用，{} 个文件加载失败", errors.len()),
                        NoticeKind::Warn,
                    ));
                    self.status_text = format!("自定义主题已重新加载（{count} 套可用）");
                }
                self.append_log(LogKind::Info, format!("重新加载自定义主题：{count} 套可用"));
            }
        }
        self.persist_theme();
        ui.request_repaint();
    }

    fn handle_file_dialogs(&mut self, ui: &mut Ui<'_>) {
        match ui.file_dialog_outcome("wc_folder") {
            Some(FileDialogOutcome::Chosen(paths)) => {
                if let Some(path) = paths.first() {
                    self.wc_path = path.display().to_string();
                    if let Some(state) = &mut self.workspace_dialog {
                        state.wc = self.wc_path.clone();
                    } else if self.preview_data {
                        self.status_text =
                            "已选择工作副本目录（预览模式；真实模式会自动反查地址）".into();
                        self.append_log(LogKind::Info, format!("选择目录: {}", path.display()));
                    } else {
                        self.wc_ok_path = None;
                        self.wc_probe_error = None;
                        self.clear_workspace_changes();
                        self.append_log(LogKind::Info, format!("选择目录: {}", path.display()));
                        self.start_probe(ProbeOrigin::WcPicked);
                    }
                    ui.request_repaint();
                }
            }
            Some(FileDialogOutcome::Unavailable) => {
                self.notify(
                    NoticeKind::Warn,
                    "系统没有可用的目录选择对话框（需要 xdg-desktop-portal / zenity / kdialog）；可直接手动输入路径",
                );
                ui.request_repaint();
            }
            _ => {}
        }
        match ui.file_dialog_outcome("add_wc_folder") {
            Some(FileDialogOutcome::Chosen(paths)) => {
                if let Some(path) = paths.first() {
                    let chosen = path.display().to_string();
                    self.append_log(LogKind::Info, format!("添加工作副本: {chosen}"));
                    self.add_saved_wc(&chosen);
                    self.switch_working_copy(chosen, true);
                    ui.request_repaint();
                }
            }
            Some(FileDialogOutcome::Unavailable) => {
                self.notify(
                    NoticeKind::Warn,
                    "系统没有可用的目录选择对话框；可在「工作副本与仓库设置」中手动输入路径",
                );
                ui.request_repaint();
            }
            _ => {}
        }
        match ui.file_dialog_outcome("export_parent") {
            Some(FileDialogOutcome::Chosen(paths)) => {
                if let (Some(parent), Some(url)) = (paths.first(), self.export_url.take()) {
                    let dst = parent.join(self.export_name.trim());
                    if dst.exists() {
                        self.confirm = Some(ConfirmDialog {
                            action: ConfirmAction::Export {
                                url,
                                dst: dst.clone(),
                                force: true,
                            },
                            title: "目标已存在".into(),
                            body: format!(
                                "目标已存在：{}\n\n确认后使用 --force 导出，仅覆盖同名文件，目标里的其他文件保留。",
                                dst.display()
                            ),
                            ok_text: "覆盖导出".into(),
                            danger: true,
                        });
                    } else {
                        self.start_export(url, dst, false);
                    }
                }
                ui.request_repaint();
            }
            Some(FileDialogOutcome::Unavailable) => {
                self.export_url = None;
                self.notify(
                    NoticeKind::Warn,
                    "系统没有可用的文件夹选择对话框，无法选择导出位置",
                );
                ui.request_repaint();
            }
            Some(FileDialogOutcome::Cancelled) => {
                self.export_url = None;
            }
            _ => {}
        }
    }

    fn draw_top_bar(&mut self, ui: &mut Ui<'_>, palette: &Palette) -> Option<ThemeAction> {
        let mut action = None;
        let mut toggle_trust = false;
        let mut more_action: Option<&'static str> = None;
        let mut switch_wc: Option<String> = None;
        let mut add_wc_picker = false;
        ui.row()
            .w_fill()
            .h(48.0)
            .px(12.0)
            .gap(6.0)
            .items_center()
            .bg(color(palette.frame_bg))
            .children(|ui| {
                // 品牌标识：圆角小块 + 分支图标
                let p_brand = palette.clone();
                ui.canvas(26.0, 26.0).paint(move |p| {
                    p.rounded(
                        Rect::new(0.0, 0.0, 26.0, 26.0),
                        7.0,
                        color(p_brand.accent_fill),
                    );
                    p.icon(
                        IconName::Worktree,
                        Rect::new(5.5, 5.5, 15.0, 15.0),
                        color(p_brand.on_accent),
                    );
                });
                ui.text(WINDOW_TITLE)
                    .font_bold()
                    .text_size(16.0)
                    .text_color(color(palette.text));
                ui.text(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .text_size(13.0)
                    .text_color(color(palette.dim));
                ui.spacer();

                // 顶栏多工作副本快速切换下拉按钮
                let saved_list = self.saved_wc_paths.clone();
                let saved_labels = wc_display_labels(&saved_list);
                let current_wc_key = normalize_wc_key(&self.wc_path);
                let switcher_label = if !self.wc_path.trim().is_empty() {
                    let active_name = saved_list
                        .iter()
                        .zip(saved_labels.iter())
                        .find(|(p, _)| normalize_wc_key(p) == current_wc_key)
                        .map(|(_, label)| label.clone())
                        .unwrap_or_else(|| wc_basename(&self.wc_path));
                    if self.saved_wc_paths.len() > 1 {
                        format!("{active_name} ({})", self.saved_wc_paths.len())
                    } else {
                        active_name
                    }
                } else if !self.svn_url.trim().is_empty() {
                    short_url(&self.svn_url)
                } else {
                    "选择工作副本".to_owned()
                };
                let switcher_btn = ui
                    .button(switcher_label)
                    .icon(IconName::Folders)
                    .icon_end(IconName::ChevronDown)
                    .outline()
                    .small()
                    .tooltip("切换工作副本或添加新工作副本")
                    .response();
                let _ = ui
                    .dropdown_menu(&switcher_btn)
                    .align(Align::End)
                    .children(|ui| {
                        if saved_list.is_empty() {
                            ui.menu_item("（尚未添加工作副本）").disabled(true);
                        } else {
                            for (path, label) in saved_list.iter().zip(saved_labels.iter()) {
                                let is_current = normalize_wc_key(path) == current_wc_key;
                                let text = format!("{label}  ·  {path}");
                                let item = ui.menu_item(text).icon(if is_current {
                                    IconName::Check
                                } else {
                                    IconName::FolderOpen
                                });
                                if item.clicked() {
                                    switch_wc = Some(path.clone());
                                }
                            }
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item("添加工作副本…")
                            .icon(IconName::FolderPlus)
                            .clicked()
                        {
                            add_wc_picker = true;
                        }
                        if ui
                            .menu_item("工作副本与仓库设置…")
                            .icon(IconName::Wrench)
                            .clicked()
                        {
                            more_action = Some("workspace_settings");
                        }
                    });

                if ui
                    .button("刷新")
                    .icon(IconName::Refresh)
                    .ghost()
                    .icon_only()
                    .tooltip(if self.browser_open {
                        "刷新当前仓库目录"
                    } else {
                        "刷新工作副本（svn info + status）"
                    })
                    .clicked()
                {
                    if self.browser_open && !self.browser_url.trim().is_empty() {
                        let url = self.browser_url.clone();
                        self.browser_refresh_url(&url);
                    } else {
                        self.on_refresh_clicked();
                    }
                }
                if ui
                    .button("命令面板")
                    .icon(IconName::Search)
                    .ghost()
                    .icon_only()
                    .tooltip("命令面板 (Ctrl+K)")
                    .clicked()
                {
                    self.open_command_palette();
                }

                let theme_button = ui
                    .button(format!("主题 · {}", self.theme_name))
                    .icon(theme_icon(palette.dark))
                    .ghost()
                    .icon_only()
                    .tooltip("切换主题")
                    .response();
                let _ = ui
                    .dropdown_menu(&theme_button)
                    .align(Align::End)
                    .children(|ui| {
                        let infos = self.registry.infos();
                        for info in infos {
                            let label = if info.custom {
                                format!("{}（自定义）", info.name)
                            } else {
                                info.name.clone()
                            };
                            let item = ui.menu_item(label).icon(if self.theme_name == info.name {
                                IconName::Check
                            } else {
                                theme_icon(info.dark)
                            });
                            if item.clicked() {
                                action = Some(ThemeAction::Select(info.name.clone()));
                            }
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item("重新加载自定义主题")
                            .icon(IconName::RotateCcw)
                            .clicked()
                        {
                            action = Some(ThemeAction::ReloadCustom);
                        }
                        let errors = self.registry.errors().len();
                        if errors > 0 {
                            ui.menu_item(format!("{errors} 个自定义主题加载失败"))
                                .disabled(true);
                        }
                        ui.menu_item(format!(
                            "自定义主题目录：{}",
                            svnwb_core::paths::themes_dir().display()
                        ))
                        .disabled(true);
                    });

                if ui
                    .button("账号管理")
                    .icon(IconName::User)
                    .ghost()
                    .icon_only()
                    .tooltip("SVN 登录凭据管理")
                    .clicked()
                {
                    self.open_credentials();
                }

                let more_btn = ui
                    .button("更多操作")
                    .icon(IconName::More)
                    .ghost()
                    .icon_only()
                    .tooltip("更多操作")
                    .response();
                let trust = self.trust_cert;
                let _ = ui
                    .dropdown_menu(&more_btn)
                    .align(Align::End)
                    .children(|ui| {
                        if ui
                            .menu_item("更新到版本…")
                            .icon(IconName::DownloadLine)
                            .clicked()
                        {
                            more_action = Some("update_rev");
                        }
                        if ui
                            .menu_item("切换 / 重定位…")
                            .icon(IconName::ArrowLeftRight)
                            .clicked()
                        {
                            more_action = Some("switch");
                        }
                        if ui
                            .menu_item("创建分支 / 标签…")
                            .icon(IconName::GitBranch)
                            .clicked()
                        {
                            more_action = Some("branch");
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item("工作副本与仓库设置…")
                            .icon(IconName::Wrench)
                            .clicked()
                        {
                            more_action = Some("workspace_settings");
                        }
                        if ui
                            .menu_item("清理工作副本…")
                            .icon(IconName::Eraser)
                            .clicked()
                        {
                            more_action = Some("cleanup");
                        }
                        if ui.menu_item("解决冲突…").icon(IconName::Check).clicked() {
                            more_action = Some("resolve");
                        }
                        ui.menu_separator();
                        let trust_label = if trust {
                            "已信任自签名证书（点击取消）"
                        } else {
                            "信任自签名证书"
                        };
                        if ui
                            .menu_item(trust_label)
                            .icon(if trust {
                                IconName::ShieldCheck
                            } else {
                                IconName::Shield
                            })
                            .clicked()
                        {
                            toggle_trust = true;
                        }
                        if ui
                            .menu_item(if self.log_expanded {
                                "收起运行日志"
                            } else {
                                "展开运行日志"
                            })
                            .icon(IconName::PanelBottom)
                            .clicked()
                        {
                            more_action = Some("toggle_log");
                        }
                    });
            });
        if toggle_trust {
            self.trust_cert = !self.trust_cert;
            self.hub.set_trust_server_cert(self.trust_cert);
            self.persist_trust();
        }
        if add_wc_picker {
            Self::open_add_wc_picker(ui);
        }
        if let Some(path) = switch_wc {
            self.switch_working_copy(path, false);
        }
        match more_action {
            Some("update_rev") => self.open_update_to_revision_dialog(None),
            Some("switch") => self.open_wc_change_dialog(),
            Some("branch") => self.open_branch_tag_dialog(),
            Some("cleanup") => self.open_cleanup_dialog(),
            Some("resolve") => self.open_resolve_dialog(),
            Some("toggle_log") => self.toggle_log_panel_manual(),
            Some("workspace_settings") => self.open_workspace_dialog(),
            _ => {}
        }
        action
    }

    /// 侧栏自绘项（图标 + 文字 + 可选计数），左侧对齐，整体注册为按钮。
    fn sidebar_item(
        ui: &mut Ui<'_>,
        palette: &Palette,
        icon: IconName,
        label: &str,
        badge: Option<usize>,
        active: bool,
    ) -> bool {
        let palette = palette.clone();
        let label = label.to_owned();
        let response = ui
            .canvas(Sizing::FILL, 34.0)
            .aria_role(Role::Button)
            .aria_label(label.as_str())
            .paint(move |p| {
                let (w, h) = p.size();
                let hovered = p.response().hovered();
                if active || hovered {
                    let bg = if active {
                        palette.up_cur_bg
                    } else {
                        palette.hover_bg
                    };
                    p.rounded(Rect::new(0.0, 0.0, w, h), 7.0, color(bg));
                }
                let icon_color = if active {
                    palette.accent
                } else if hovered {
                    palette.text
                } else {
                    palette.muted.mix(palette.text, 0.30)
                };
                p.icon(
                    icon,
                    Rect::new(10.0, (h - 17.0) / 2.0, 17.0, 17.0),
                    color(icon_color),
                );
                let font = Font::ui(15.0).weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                });
                p.text(font, (36.0, (h - 20.0) / 2.0), &label, color(palette.text));
                if let Some(count) = badge {
                    let text = count.to_string();
                    let f = Font::ui(13.0);
                    let tw = p.measure(f, &text);
                    let bw = (tw + 14.0).max(22.0);
                    let bx = w - bw - 8.0;
                    p.rounded(
                        Rect::new(bx, (h - 20.0) / 2.0, bw, 20.0),
                        10.0,
                        color(palette.head_bg),
                    );
                    p.text(
                        f,
                        (bx + (bw - tw) / 2.0, (h - 17.0) / 2.0),
                        text,
                        color(palette.muted),
                    );
                }
            });
        response.clicked()
    }

    fn section_label(ui: &mut Ui<'_>, palette: &Palette, text: &str) {
        ui.text(text).text_size(13.0).text_color(color(palette.dim));
    }

    fn draw_sidebar(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let wc_name = if self.wc_path.trim().is_empty() {
            "尚未设置工作副本".to_owned()
        } else {
            let path = PathBuf::from(self.wc_path.trim());
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.wc_path.trim().to_owned())
        };
        let repo_title = if self.svn_url.trim().is_empty() {
            "未读取 SVN 地址".to_owned()
        } else {
            short_url(&self.svn_url)
        };
        let change_count = self.changes.len();
        let browser_open = self.browser_open;
        let mut open_log = false;
        let mut toggle_trust = false;
        let mut open_settings = false;
        let mut add_wc_picker = false;
        let mut switch_wc: Option<String> = None;
        let mut remove_wc: Option<String> = None;
        let saved_list = self.saved_wc_paths.clone();
        let saved_labels = wc_display_labels(&saved_list);
        let current_wc_key = normalize_wc_key(&self.wc_path);

        ui.column()
            .w(220.0)
            .h_fill()
            .bg(color(palette.card_bg))
            .border(1.0, color(palette.border))
            .rounded(12.0)
            .p(10.0)
            .gap(3.0)
            .children(|ui| {
                // 仓库标识
                ui.row()
                    .w_fill()
                    .gap(8.0)
                    .items_center()
                    .pb(6.0)
                    .children(|ui| {
                        let p_icon = palette.clone();
                        ui.canvas(34.0, 34.0).paint(move |p| {
                            p.rounded(
                                Rect::new(0.0, 0.0, 34.0, 34.0),
                                9.0,
                                color(p_icon.accent_fill),
                            );
                            p.icon(
                                IconName::FolderOpen,
                                Rect::new(8.0, 8.0, 18.0, 18.0),
                                color(p_icon.on_accent),
                            );
                        });
                        ui.column().w_fill().gap(1.0).children(|ui| {
                            ui.text(repo_title.as_str())
                                .font_bold()
                                .text_size(15.0)
                                .text_color(color(palette.text))
                                .truncate();
                            ui.text(wc_name.as_str())
                                .text_size(13.5)
                                .text_color(color(palette.muted))
                                .truncate();
                        });
                        if ui
                            .button("工作副本设置")
                            .icon(IconName::Edit)
                            .ghost()
                            .small()
                            .icon_only()
                            .tooltip("更改工作副本或 SVN 地址")
                            .clicked()
                        {
                            open_settings = true;
                        }
                    });
                ui.separator();
                Self::section_label(ui, palette, "导航");
                if Self::sidebar_item(
                    ui,
                    palette,
                    IconName::Files,
                    "工作副本",
                    Some(change_count),
                    !browser_open,
                ) {
                    self.browser_open = false;
                }
                if Self::sidebar_item(
                    ui,
                    palette,
                    IconName::FolderOpen,
                    "仓库浏览",
                    None,
                    browser_open,
                ) {
                    self.open_browser();
                }
                if Self::sidebar_item(ui, palette, IconName::History, "显示日志", None, false) {
                    open_log = true;
                }
                ui.container(Style::column().h(4.0)).children(|_| {});
                ui.row().w_fill().items_center().children(|ui| {
                    Self::section_label(ui, palette, "工作副本列表");
                    ui.spacer();
                    if ui
                        .button("添加工作副本")
                        .icon(IconName::Plus)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip("添加工作副本目录")
                        .clicked()
                    {
                        add_wc_picker = true;
                    }
                });
                if saved_list.is_empty() {
                    if Self::sidebar_item(
                        ui,
                        palette,
                        IconName::FolderPlus,
                        "添加工作副本…",
                        None,
                        false,
                    ) {
                        add_wc_picker = true;
                    }
                } else {
                    ui.scroll().w_fill().max_h(132.0).gap(2.0).children(|ui| {
                        for (path, label) in saved_list.iter().zip(saved_labels.iter()) {
                            let is_active = normalize_wc_key(path) == current_wc_key;
                            ui.row().w_fill().gap(2.0).items_center().children(|ui| {
                                let p_row = palette.clone();
                                let row_label = label.clone();
                                let paint_label = truncate_chars(&row_label, 18);
                                let row_resp = ui
                                    .canvas(Sizing::FILL, 30.0)
                                    .aria_role(Role::Button)
                                    .aria_label(row_label.as_str())
                                    .paint(move |p| {
                                        let (w, h) = p.size();
                                        let hovered = p.response().hovered();
                                        if is_active || hovered {
                                            let bg = if is_active {
                                                p_row.up_cur_bg
                                            } else {
                                                p_row.hover_bg
                                            };
                                            p.rounded(Rect::new(0.0, 0.0, w, h), 6.0, color(bg));
                                        }
                                        let icon = if is_active {
                                            IconName::FolderOpen
                                        } else {
                                            IconName::Folder
                                        };
                                        let icon_color = if is_active {
                                            p_row.accent
                                        } else if hovered {
                                            p_row.text
                                        } else {
                                            p_row.muted
                                        };
                                        p.icon(
                                            icon,
                                            Rect::new(8.0, (h - 15.0) / 2.0, 15.0, 15.0),
                                            color(icon_color),
                                        );
                                        let font = Font::ui(14.0).weight(if is_active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        });
                                        p.text(
                                            font,
                                            (29.0, (h - 18.0) / 2.0),
                                            &paint_label,
                                            color(p_row.text),
                                        );
                                    });
                                ui.tooltip(&row_resp, path.as_str());
                                if row_resp.clicked() {
                                    switch_wc = Some(path.clone());
                                }
                                if ui
                                    .button(format!("移除工作副本 {label}"))
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip("从列表移除（不删除本地目录）")
                                    .clicked()
                                {
                                    remove_wc = Some(path.clone());
                                }
                            });
                        }
                    });
                }
                ui.container(Style::column().h(4.0)).children(|_| {});
                Self::section_label(ui, palette, "快速操作");
                if Self::sidebar_item(ui, palette, IconName::Sync, "更新", None, false) {
                    self.on_update_clicked();
                }
                if Self::sidebar_item(ui, palette, IconName::FilePlus, "添加", None, false) {
                    self.on_add_clicked();
                }
                if Self::sidebar_item(ui, palette, IconName::Rollback, "还原", None, false) {
                    self.on_revert_clicked();
                }
                if Self::sidebar_item(ui, palette, IconName::Trash, "删除", None, false) {
                    self.on_delete_clicked();
                }
                ui.spacer();
                ui.separator();
                if ui
                    .checkbox(&mut self.trust_cert, "信任自签名证书")
                    .changed()
                {
                    toggle_trust = true;
                }
                ui.text("极简主题 · 简洁工作台")
                    .text_size(12.0)
                    .text_color(color(palette.dim));
            });
        if toggle_trust {
            self.hub.set_trust_server_cert(self.trust_cert);
            self.persist_trust();
        }
        if open_log {
            if self.preview_data {
                self.notify(NoticeKind::Info, "阶段 1 预览：提交历史窗口");
            } else {
                self.open_log_for_wc();
            }
        }
        if open_settings {
            self.open_workspace_dialog();
        }
        if add_wc_picker {
            Self::open_add_wc_picker(ui);
        }
        if let Some(path) = switch_wc {
            self.switch_working_copy(path, true);
        }
        if let Some(path) = remove_wc {
            self.remove_saved_wc(&path);
        }
    }

    fn draw_list_header(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let checked = self.changes.checked_count();
        let total = self.changes.len();
        ui.row()
            .w_fill()
            .h(30.0)
            .px(6.0)
            .gap(0.0)
            .items_center()
            .children(|ui| {
                ui.text("勾选")
                    .w(change_list::STATUS_X)
                    .text_size(13.5)
                    .text_color(color(palette.dim));
                ui.text("状态 · 修订")
                    .w(change_list::STATUS_WIDTH + change_list::REV_WIDTH)
                    .text_size(13.5)
                    .text_color(color(palette.dim));
                ui.text(format!("路径 · 已勾选 {checked} / {total}"))
                    .text_size(13.5)
                    .text_color(color(palette.dim));
            });
    }

    fn draw_log_panel(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        ui.column().w_fill().gap(4.0).children(|ui| {
            ui.row()
                .w_fill()
                .h(30.0)
                .gap(6.0)
                .items_center()
                .children(|ui| {
                    let arrow = if self.log_expanded { "▾" } else { "▸" };
                    if ui
                        .button(format!("{arrow} 运行日志 · {} 行", self.log_lines.len()))
                        .ghost()
                        .small()
                        .clicked()
                    {
                        self.toggle_log_panel_manual();
                    }
                    ui.text("执行 SVN 命令时自动展开，完成后自动折叠")
                        .text_size(13.5)
                        .text_color(color(palette.dim));
                    ui.spacer();
                    if ui
                        .button("清空显示")
                        .icon(IconName::Eraser)
                        .ghost()
                        .small()
                        .clicked()
                    {
                        self.log_lines.clear();
                        self.status_text = "已清空日志显示".into();
                    }
                });

            if self.log_expanded {
                let palette_snapshot = palette.clone();
                ui.column()
                    .w_fill()
                    .bg(color(palette.head_bg))
                    .rounded(8.0)
                    .p(8.0)
                    .gap(2.0)
                    .children(|ui| {
                        let start = self.log_lines.len().saturating_sub(8);
                        if self.log_lines[start..].is_empty() {
                            ui.text("（暂无日志）")
                                .mono()
                                .text_size(13.5)
                                .text_color(color(palette_snapshot.muted));
                        }
                        for line in &self.log_lines[start..] {
                            let c = log_color(line.kind, &palette_snapshot);
                            ui.text(&line.text)
                                .mono()
                                .text_size(13.5)
                                .text_color(c)
                                .truncate();
                        }
                    });
            }
        });
    }

    fn draw_commit_composer(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let checked = self.changes.checked_count();
        let total = self.changes.len();
        ui.column()
            .w_fill()
            .bg(color(palette.head_bg))
            .rounded(10.0)
            .p(10.0)
            .gap(2.0)
            .children(|ui| {
                ui.text("提交说明")
                    .text_size(13.0)
                    .text_color(color(palette.muted));
                ui.row().w_fill().gap(10.0).items_center().children(|ui| {
                    let _ = ui
                        .text_input(&mut self.commit_message)
                        .w_fill()
                        .aria_label("提交说明")
                        .placeholder("描述本次提交（必填）…");
                    ui.text(format!("已勾选 {checked} / {total}"))
                        .text_size(13.5)
                        .text_color(color(palette.muted));
                    if ui
                        .button("提交")
                        .icon(IconName::Commit)
                        .primary()
                        .w(94.0)
                        .clicked()
                    {
                        if self.preview_data {
                            if checked == 0 {
                                self.notify(
                                    NoticeKind::Warn,
                                    "请先勾选要提交的条目（默认一条都不勾选）",
                                );
                            } else if self.commit_message.trim().is_empty() {
                                self.notify(NoticeKind::Error, "请填写提交说明");
                            } else {
                                self.commit_dialog_open = true;
                                ui.open_dialog("commit_confirm");
                            }
                        } else {
                            self.on_commit_clicked();
                        }
                    }
                });
            });
    }

    fn draw_workspace(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        ui.column().w_fill().h_fill().gap(10.0).children(|ui| {
            // 页头 + 快速勾选
            let status_counts: Vec<(svnwb_core::status::ItemStatus, usize)> = {
                let items = self.changes.items();
                svnwb_core::status::ItemStatus::SORTED
                    .iter()
                    .filter_map(|&status| {
                        let count = items.iter().filter(|item| item.status == status).count();
                        (count > 0).then_some((status, count))
                    })
                    .collect()
            };
            let mut quick_action: Option<QuickCheckAction> = None;
            let mut recent_wc_switch: Option<String> = None;
            let mut clear_recent_wc = false;
            ui.row().w_fill().gap(8.0).items_center().children(|ui| {
                ui.column().w_fill().gap(2.0).children(|ui| {
                    ui.text("本地改动")
                        .font_bold()
                        .text_size(20.0)
                        .text_color(color(palette.text));
                    let subtitle = if self.wc_path.trim().is_empty() {
                        "尚未选择工作副本".to_owned()
                    } else {
                        self.wc_path.trim().to_owned()
                    };
                    ui.text(subtitle)
                        .mono()
                        .text_size(13.5)
                        .text_color(color(palette.muted))
                        .truncate();
                });
                let recent_wc_list = self.recent_wc_paths.clone();
                let current_wc = self.wc_path.trim().to_owned();
                let recent_wc_btn = ui
                    .button("最近")
                    .icon(IconName::History)
                    .outline()
                    .small()
                    .tooltip("最近使用的工作副本")
                    .response();
                let _ = ui
                    .dropdown_menu(&recent_wc_btn)
                    .align(Align::End)
                    .children(|ui| {
                        if recent_wc_list.is_empty() {
                            ui.menu_item("（没有最近记录）").disabled(true);
                        } else {
                            for path in &recent_wc_list {
                                let is_current = path.trim() == current_wc;
                                let item = ui.menu_item(path.as_str()).icon(if is_current {
                                    IconName::Check
                                } else {
                                    IconName::FolderOpen
                                });
                                if item.clicked() {
                                    recent_wc_switch = Some(path.clone());
                                }
                            }
                            ui.menu_separator();
                            if ui.menu_item("清除最近记录").icon(IconName::Trash).clicked() {
                                clear_recent_wc = true;
                            }
                        }
                    });
                let quick_btn = ui
                    .button("快速勾选")
                    .icon(IconName::SquareCheck)
                    .outline()
                    .small()
                    .tooltip("按状态快速勾选、全选或反选")
                    .response();
                let counts = status_counts.clone();
                let has_items = !self.changes.is_empty();
                let _ = ui
                    .dropdown_menu(&quick_btn)
                    .align(Align::End)
                    .children(|ui| {
                        if ui
                            .menu_item("全部勾选")
                            .icon(IconName::Check)
                            .disabled(!has_items)
                            .clicked()
                        {
                            quick_action = Some(QuickCheckAction::All);
                        }
                        if ui
                            .menu_item("全部取消")
                            .icon(IconName::Minus)
                            .disabled(!has_items)
                            .clicked()
                        {
                            quick_action = Some(QuickCheckAction::None);
                        }
                        if ui
                            .menu_item("反选")
                            .icon(IconName::ArrowLeftRight)
                            .disabled(!has_items)
                            .clicked()
                        {
                            quick_action = Some(QuickCheckAction::Invert);
                        }
                        if !counts.is_empty() {
                            ui.menu_separator();
                            ui.menu_item("按状态勾选").disabled(true);
                            for (status, count) in &counts {
                                let label = status
                                    .label()
                                    .split_once(' ')
                                    .map_or(status.label().to_owned(), |(_, name)| name.to_owned());
                                if ui
                                    .menu_item(format!("勾选{label}（{count} 项）"))
                                    .icon(status_icon(*status))
                                    .clicked()
                                {
                                    quick_action = Some(QuickCheckAction::Status(*status));
                                }
                            }
                        }
                    });
            });
            if clear_recent_wc {
                self.clear_recent_wc_history();
            }
            if let Some(path) = recent_wc_switch {
                self.switch_working_copy_to_recent(path);
            }
            if let Some(action) = quick_action {
                match action {
                    QuickCheckAction::All => {
                        self.changes.check_all();
                        self.status_text = format!("已勾选全部 {} 项", self.changes.len());
                    }
                    QuickCheckAction::None => {
                        self.changes.uncheck_all();
                        self.status_text = "已取消全部勾选".into();
                    }
                    QuickCheckAction::Invert => {
                        self.changes.invert_checked();
                        self.status_text =
                            format!("已反选：当前勾选 {} 项", self.changes.checked_count());
                    }
                    QuickCheckAction::Status(status) => {
                        let count = self.changes.check_status(status);
                        let label = status
                            .label()
                            .split_once(' ')
                            .map_or(status.label().to_owned(), |(_, name)| name.to_owned());
                        self.status_text = format!("已勾选{label}：{count} 项");
                    }
                }
            }

            // 改动列表卡片
            ui.column()
                .w_fill()
                .h_fill()
                .bg(color(palette.popup_bg))
                .border(1.0, color(palette.border))
                .rounded(10.0)
                .pt(6.0)
                .gap(0.0)
                .children(|ui| {
                    self.draw_list_header(ui, palette);
                    let mut pending_frame: Option<ChangeListFrame> = None;
                    if self.changes.is_empty() {
                        ui.container(
                            Style::column()
                                .fill()
                                .items_center()
                                .justify_center()
                                .gap(6.0),
                        )
                        .children(|ui| {
                            if let Some(err) = &self.wc_probe_error {
                                ui.icon(IconName::Alert)
                                    .size(34.0)
                                    .text_color(color(palette.error));
                                ui.text("当前路径不是 SVN 工作副本")
                                    .font_bold()
                                    .text_size(16.0)
                                    .text_color(color(palette.text));
                                ui.text(err.as_str())
                                    .text_size(14.0)
                                    .text_color(color(palette.muted))
                                    .truncate();
                            } else {
                                ui.icon(IconName::Check)
                                    .size(34.0)
                                    .text_color(color(palette.success));
                                ui.text("工作副本干净")
                                    .font_bold()
                                    .text_size(16.0)
                                    .text_color(color(palette.text));
                                ui.text("没有本地改动，一切已提交")
                                    .text_size(14.0)
                                    .text_color(color(palette.muted));
                            }
                        });
                    } else {
                        pending_frame = Some(change_list::show(
                            ui,
                            &self.changes,
                            palette,
                            self.context_row,
                        ));
                    }
                    if let Some(frame) = pending_frame {
                        self.apply_change_list_frame(ui, frame);
                    }
                    self.draw_context_menu(ui);
                });

            self.draw_commit_composer(ui, palette);
            self.draw_log_panel(ui, palette);
        });
    }

    fn preview_checked_action(&mut self, action: &str) {
        let count = self.changes.checked_count();
        if count == 0 {
            self.notify(NoticeKind::Warn, "请先勾选要操作的条目（默认一条都不勾选）");
        } else {
            self.notify(
                NoticeKind::Info,
                format!(
                    "阶段 1 预览：将对已勾选的 {count} 项执行“{action}”（阶段 3 接入 svn 命令）"
                ),
            );
        }
    }

    fn apply_change_list_frame(&mut self, ui: &mut Ui<'_>, frame: ChangeListFrame) {
        self.last_list_response = Some(frame.list_response);
        self.changes.set_hover(frame.hovered);

        let mut clicked_list = false;
        if let Some((row, click)) = frame.clicked {
            clicked_list = true;
            match click {
                RowClick::Body(mods) => self.changes.click_body(row, mods),
                RowClick::Checkbox => self.changes.click_checkbox(row),
            }
        }
        if let Some(row) = frame.double_clicked {
            clicked_list = true;
            self.changes.click_body(row, Modifiers::default());
            if self.preview_data {
                if let Some(item) = self.changes.items().get(row) {
                    let path = item.path.clone();
                    self.notify(
                        NoticeKind::Info,
                        format!("阶段 1 预览：双击“{path}”打开差异窗口（阶段 5 接入）"),
                    );
                }
            } else {
                self.start_workcopy_diff(row, None);
            }
        }
        if let Some((row, response)) = frame.secondary {
            clicked_list = true;
            self.changes.right_click_row(row);
            self.context_row = Some(row);
            self.context_target = Some(response);
        } else if self.context_row.is_some() {
            // 菜单要在后续每一帧继续声明；用该行本帧的最新响应，避免旧的
            // `secondary_clicked=true` 让菜单反复“重新打开”。
            self.context_target = frame.context_response;
            if self.context_target.is_none() {
                self.context_row = None;
            }
        }
        if clicked_list {
            ui.clear_focus();
        }
    }

    fn draw_context_menu(&mut self, ui: &mut Ui<'_>) {
        let (Some(row), Some(response)) = (self.context_row, self.context_target) else {
            return;
        };
        // 菜单开合有过渡动画：`children` 在首帧/淡出帧可能返回 None，
        // 不能据此立刻清空目标响应，否则菜单会在下一帧前被撤销。
        let _ = self.show_context_menu(ui, row, &response);
    }

    /// 声明右键菜单；返回菜单是否仍在显示（下一帧继续声明，关闭后清空状态）。
    fn show_context_menu(&mut self, ui: &mut Ui<'_>, row: usize, response: &Response) -> bool {
        let path = self
            .changes
            .items()
            .get(row)
            .map(|item| item.path.clone())
            .unwrap_or_default();
        let preview = self.preview_data;
        ui.context_menu(response)
            .children(|ui| {
                if ui.menu_item("用 meld 对比").clicked() {
                    if preview {
                        self.notify(
                            NoticeKind::Info,
                            format!("阶段 1 预览：用 meld 对比“{path}”（阶段 5 接入）"),
                        );
                    } else {
                        self.start_workcopy_diff(row, Some("meld"));
                    }
                }
                if ui.menu_item("用内置窗口对比").clicked() {
                    if preview {
                        self.notify(
                            NoticeKind::Info,
                            format!("阶段 1 预览：用内置窗口对比“{path}”（阶段 5 接入）"),
                        );
                    } else {
                        self.start_workcopy_diff(row, Some("builtin"));
                    }
                }
                if ui.menu_item("查看提交历史").clicked() {
                    if preview {
                        self.notify(
                            NoticeKind::Info,
                            format!("阶段 1 预览：查看“{path}”的提交历史（阶段 5 接入）"),
                        );
                    } else {
                        let path_opt = path.clone();
                        self.view_log_for_path(Some(&path_opt));
                    }
                }
                ui.menu_separator();
                if ui.menu_item("勾选所选条目").clicked() {
                    self.changes.set_selection_checked(true);
                }
                if ui.menu_item("取消勾选所选条目").clicked() {
                    self.changes.set_selection_checked(false);
                }
                ui.menu_separator();
                if ui.menu_item("更新").icon(IconName::Sync).clicked() {
                    self.on_update_clicked();
                }
                if ui.menu_item("添加").icon(IconName::FilePlus).clicked() {
                    self.on_add_clicked();
                }
                if ui.menu_item("还原").icon(IconName::Rollback).clicked() {
                    self.on_revert_clicked();
                }
                if ui.menu_item("删除").icon(IconName::Trash).clicked() {
                    self.on_delete_clicked();
                }
                ui.menu_separator();
                let _ = ui.submenu("对比方式").children(|ui| {
                    for (mode, label) in DiffMode::ALL {
                        let item = ui.menu_item(label);
                        let item = if self.diff_mode == mode {
                            item.icon(IconName::Check)
                        } else {
                            item
                        };
                        if item.clicked() {
                            self.apply_diff_mode(mode);
                        }
                    }
                });
            })
            .is_some()
    }

    fn draw_commit_dialog(&mut self, ui: &mut Ui<'_>) {
        if !self.preview_data || !self.commit_dialog_open {
            return;
        }
        let paths: Vec<String> = self
            .changes
            .checked_paths()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let message = self.commit_message.clone();
        let count = paths.len();
        let palette = self.current_palette();
        let mut confirm = false;
        let mut cancel = false;

        let _ = ui
            .dialog("commit_confirm")
            .w(620.0)
            .title("确认提交")
            .children(|ui| {
                ui.text(format!(
                    "将提交以下 {count} 个条目（阶段 1 只演示确认流程，不会调用 svn）："
                ))
                .text_color(color(palette.text));
                ui.scroll()
                    .w_fill()
                    .max_h(132.0)
                    .bg(color(palette.surface))
                    .border(1.0, color(palette.border))
                    .rounded(8.0)
                    .p(8.0)
                    .gap(2.0)
                    .children(|ui| {
                        for path in &paths {
                            ui.text(path)
                                .mono()
                                .text_size(14.0)
                                .text_color(color(palette.text))
                                .truncate();
                        }
                    });
                ui.text("提交说明")
                    .text_sm()
                    .text_color(color(palette.muted));
                let mut readonly = message.clone();
                let _ = ui.textarea(&mut readonly).read_only().mono();
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    if ui.button("确认提交（演示）").primary().clicked() {
                        confirm = true;
                    }
                });
            });

        let dismissed = ui.dialog_dismissed("commit_confirm");
        if confirm || cancel || dismissed {
            ui.close_dialog("commit_confirm");
            self.commit_dialog_open = false;
            if confirm {
                self.notify(
                    NoticeKind::Ok,
                    format!("演示：已确认提交 {count} 个条目（阶段 3 接入 svn commit）"),
                );
            } else if cancel || dismissed {
                self.status_text = "已取消提交".into();
            }
            ui.request_repaint();
        }
    }

    fn browser_selected_item(&self) -> Option<BrowserItem> {
        let selected = self.browser_selected.as_deref()?;
        if let Some(item) = self.browser_items.iter().find(|i| i.url == selected) {
            return Some(item.clone());
        }
        for load in self.browser_dirs.values() {
            if let DirLoad::Loaded(items) = load
                && let Some(item) = items.iter().find(|i| i.url == selected)
            {
                return Some(item.clone());
            }
        }
        None
    }

    fn draw_repo_browser(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let mismatch_url = self.browser_url.clone();
        let parent_url = self.browser_parent_url();
        let current_collection_root = self
            .browser_collection_roots
            .contains(self.browser_url.trim_end_matches('/'));
        ui.column().w_fill().h_fill().gap(10.0).children(|ui| {
            // 页头
            ui.row().w_fill().gap(8.0).items_center().children(|ui| {
                ui.text("仓库浏览")
                    .font_bold()
                    .text_size(20.0)
                    .text_color(color(palette.text));
                if !self.browser_url.trim().is_empty() {
                    ui.text(short_url(&self.browser_url))
                        .mono()
                        .text_size(13.5)
                        .text_color(color(palette.muted))
                        .truncate();
                }
                ui.spacer();
                if current_collection_root {
                    ui.row()
                        .h(22.0)
                        .px(8.0)
                        .items_center()
                        .bg(color(palette.head_bg))
                        .rounded(6.0)
                        .children(|ui| {
                            ui.text("仓库集合根")
                                .text_size(13.0)
                                .text_color(color(palette.warning));
                        });
                }
            });

            // 地址栏
            let mut go = false;
            let mut go_from_recent: Option<String> = None;
            let mut clear_recent = false;
            let mut recent_btn_resp: Option<Response> = None;
            let ((), address_row) = ui
                .row()
                .w_fill()
                .gap(6.0)
                .items_center()
                .children_with_response(|ui| {
                    let input = ui
                        .text_input(&mut self.browser_url_input)
                        .icon(IconName::FolderOpen)
                        .w_fill()
                        .aria_label("仓库地址")
                        .placeholder("https://svn.example.com/repos/project/trunk");
                    if input.response().submitted() {
                        go = true;
                    }
                    if ui
                        .button("转到")
                        .icon(IconName::ArrowRight)
                        .primary()
                        .clicked()
                    {
                        go = true;
                    }
                    recent_btn_resp = Some(
                        ui.button("最近")
                            .icon(IconName::History)
                            .outline()
                            .response(),
                    );
                });
            if let Some(recent_btn) = recent_btn_resp {
                // 下拉框左缘与地址输入框外框（整行起点）对齐，右缘与「最近」按钮对齐。
                let recent_menu_width =
                    (recent_btn.rect().right() - address_row.rect().x).max(192.0);
                let recent = self.browser_recent.clone();
                let _ = ui
                    .dropdown_menu(&recent_btn)
                    .align(Align::End)
                    .w(recent_menu_width)
                    .children(|ui| {
                        if recent.is_empty() {
                            ui.menu_item("（没有最近记录）").disabled(true);
                        } else {
                            for url in &recent {
                                if ui
                                    .menu_item(url.as_str())
                                    .icon(IconName::FolderOpen)
                                    .clicked()
                                {
                                    go_from_recent = Some(url.clone());
                                }
                            }
                            ui.menu_separator();
                            if ui.menu_item("清除最近记录").icon(IconName::Trash).clicked() {
                                clear_recent = true;
                            }
                        }
                    });
            }
            if go {
                let url = self.browser_url_input.clone();
                self.browser_go(url, true);
            } else if let Some(url) = go_from_recent {
                self.browser_url_input = url.clone();
                self.browser_go(url, true);
            }
            if clear_recent {
                self.browser_recent.clear();
                if let Some(config) = &mut self.config {
                    let _ = config.clear_recent_urls();
                }
                self.status_text = "已清除最近浏览记录".into();
            }

            // 选中项操作条
            let selected = self.browser_selected_item();
            let selected_is_collection = selected
                .as_ref()
                .is_some_and(|item| self.browser_collection_roots.contains(&item.url));
            let mut toolbar_action: Option<BrowserMenuAction> = None;
            ui.row().w_fill().gap(6.0).items_center().children(|ui| {
                let item = selected.clone();
                let is_dir = item.as_ref().is_some_and(BrowserItem::is_dir);
                let is_file = item.as_ref().is_some_and(|i| !i.is_dir());
                if ui
                    .button("检出到…")
                    .icon(IconName::DownloadLine)
                    .outline()
                    .small()
                    .disabled(!is_dir || selected_is_collection)
                    .clicked()
                    && let Some(item) = &item
                {
                    toolbar_action = Some(BrowserMenuAction::Checkout(item.url.clone()));
                }
                if ui
                    .button("导出到…")
                    .icon(IconName::UploadLine)
                    .outline()
                    .small()
                    .disabled(item.is_none() || selected_is_collection)
                    .clicked()
                    && let Some(item) = &item
                {
                    toolbar_action = Some(BrowserMenuAction::Export(item.url.clone()));
                }
                if ui
                    .button("查看内容")
                    .icon(IconName::Eye)
                    .outline()
                    .small()
                    .disabled(!is_file || selected_is_collection)
                    .clicked()
                    && let Some(item) = &item
                {
                    toolbar_action = Some(BrowserMenuAction::ViewCat(item.url.clone()));
                }
                let more_actions = ui
                    .button("仓库更多操作")
                    .icon(IconName::More)
                    .outline()
                    .small()
                    .icon_only()
                    .tooltip("刷新节点 / 复制地址")
                    .response();
                let more_item = item.clone();
                let _ = ui
                    .dropdown_menu(&more_actions)
                    .align(Align::Start)
                    .children(|ui| {
                        if ui
                            .menu_item("刷新节点")
                            .icon(IconName::Refresh)
                            .disabled(more_item.is_none())
                            .clicked()
                            && let Some(item) = &more_item
                        {
                            toolbar_action = Some(BrowserMenuAction::Refresh(item.url.clone()));
                        }
                        if ui
                            .menu_item("复制地址")
                            .icon(IconName::Copy)
                            .disabled(more_item.is_none())
                            .clicked()
                            && let Some(item) = &more_item
                        {
                            toolbar_action = Some(BrowserMenuAction::Copy(item.url.clone()));
                        }
                    });
                ui.spacer();
                let hint = if current_collection_root {
                    "集合根：右侧列出服务器索引里的仓库，进入后可浏览/检出"
                } else if item.is_some() {
                    "已选中 · 右键可用更多操作"
                } else {
                    "双击打开 · 首行返回 · 空白右键 · 列名排序"
                };
                ui.text(hint)
                    .text_size(13.0)
                    .text_color(color(palette.dim))
                    .truncate();
            });

            // 左树右列表
            let tree_rows = self.browser_tree_rows();
            let sort_state = self.browser_sort;
            let mut sort_clicked: Option<BrowserSortColumn> = None;
            let mut tree_actions: Vec<(bool, String)> = Vec::new();
            let mut tree_resp: BTreeMap<String, BrowserTreeResponses> = BTreeMap::new();
            let mut tree_ctx_new: Option<(String, BrowserTreePart)> = None;
            let items = self.sorted_browser_items();
            let mut list_actions: Vec<(u8, usize)> = Vec::new();
            let mut row_resp: BTreeMap<String, Response> = BTreeMap::new();
            let mut card_resp: Option<Response> = None;
            let mut list_resp: Option<Response> = None;
            let mut parent_go = false;
            let selected_url = self.browser_selected.clone();
            let loading = self.browser_loading;
            let error = self.browser_error.clone();
            ui.row().w_fill().h_fill().gap(10.0).children(|ui| {
                // 左侧目录树
                ui.column()
                    .w(236.0)
                    .h_fill()
                    .bg(color(palette.popup_bg))
                    .border(1.0, color(palette.border))
                    .rounded(10.0)
                    .p(6.0)
                    .gap(2.0)
                    .children(|ui| {
                        ui.row()
                            .w_fill()
                            .h(24.0)
                            .px(6.0)
                            .gap(6.0)
                            .items_center()
                            .children(|ui| {
                                ui.icon(IconName::ListTree)
                                    .size(13.0)
                                    .text_color(color(palette.dim));
                                ui.text("目录")
                                    .text_size(13.0)
                                    .text_color(color(palette.dim));
                            });
                        if self.browser_root_url.is_empty() {
                            ui.container(
                                Style::column()
                                    .fill()
                                    .items_center()
                                    .justify_center()
                                    .gap(6.0),
                            )
                            .children(|ui| {
                                ui.icon(IconName::FolderOpen)
                                    .size(28.0)
                                    .text_color(color(palette.dim));
                                ui.text("输入地址并点“转到”开始浏览")
                                    .text_size(13.5)
                                    .text_color(color(palette.muted));
                            });
                            return;
                        }
                        if tree_rows.is_empty() {
                            ui.text("（暂无目录）")
                                .text_size(13.5)
                                .text_color(color(palette.muted));
                            return;
                        }
                        let _ = ui
                            .list(tree_rows.len())
                            .row_height(30.0)
                            .fill()
                            .show(|ui, row| {
                                let (url, label, depth, expanded, is_loading, collection) =
                                    &tree_rows[row];
                                let is_current = mismatch_url == *url;
                                let bg = if is_current {
                                    palette.up_cur_bg
                                } else {
                                    palette.popup_bg
                                };
                                let ((arrow_resp, btn_resp), resp) = ui
                                    .row()
                                    .w_fill()
                                    .h(30.0)
                                    .gap(3.0)
                                    .items_center()
                                    .rounded(6.0)
                                    .bg(color(bg))
                                    .children_with_response(|ui| {
                                        ui.container(Style::row().w(*depth as f32 * 13.0))
                                            .children(|_| {});
                                        let arrow_icon = if *is_loading {
                                            IconName::Loader
                                        } else if *expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        };
                                        let arrow_resp = ui
                                            .button(if *expanded { "折叠" } else { "展开" })
                                            .icon(arrow_icon)
                                            .ghost()
                                            .small()
                                            .icon_only()
                                            .tooltip(if *expanded {
                                                "折叠目录"
                                            } else {
                                                "展开目录"
                                            })
                                            .response();
                                        if arrow_resp.secondary_clicked() {
                                            tree_ctx_new =
                                                Some((url.clone(), BrowserTreePart::Arrow));
                                        } else if arrow_resp.clicked() {
                                            tree_actions.push((true, url.clone()));
                                        }
                                        ui.icon(if *expanded {
                                            IconName::FolderOpen
                                        } else {
                                            IconName::Folder
                                        })
                                        .size(15.0)
                                        .text_color(
                                            color(if *collection {
                                                palette.warning
                                            } else if is_current {
                                                palette.accent
                                            } else {
                                                palette.folder
                                            }),
                                        );
                                        let btn =
                                            ui.button(label.as_str()).ghost().small().response();
                                        if btn.secondary_clicked() {
                                            tree_ctx_new =
                                                Some((url.clone(), BrowserTreePart::Label));
                                        } else if btn.clicked() {
                                            if btn.clicks() >= 2 {
                                                tree_actions.push((true, url.clone()));
                                            } else {
                                                tree_actions.push((false, url.clone()));
                                            }
                                        }
                                        (arrow_resp, btn)
                                    });
                                tree_resp.insert(
                                    url.clone(),
                                    BrowserTreeResponses {
                                        row: resp,
                                        label: btn_resp,
                                        arrow: arrow_resp,
                                    },
                                );
                                if resp.secondary_clicked() {
                                    tree_ctx_new = Some((url.clone(), BrowserTreePart::Row));
                                } else if resp.clicked() {
                                    if resp.clicks() >= 2 {
                                        tree_actions.push((true, url.clone()));
                                    } else {
                                        tree_actions.push((false, url.clone()));
                                    }
                                }
                            });
                    });
                // 右侧条目列表
                let ((), right_resp) = ui
                    .column()
                    .w_fill()
                    .h_fill()
                    .bg(color(palette.popup_bg))
                    .border(1.0, color(palette.border))
                    .rounded(10.0)
                    .gap(0.0)
                    .children_with_response(|ui| {
                        ui.row()
                            .w_fill()
                            .h(30.0)
                            .px(8.0)
                            .gap(0.0)
                            .items_center()
                            .children(|ui| {
                                let headers: [(&str, Sizing, BrowserSortColumn); 6] = [
                                    ("名称", Sizing::FILL, BrowserSortColumn::Name),
                                    ("后缀", Sizing::Fixed(52.0), BrowserSortColumn::Suffix),
                                    ("版本", Sizing::Fixed(48.0), BrowserSortColumn::Revision),
                                    ("作者", Sizing::Fixed(86.0), BrowserSortColumn::Author),
                                    ("大小", Sizing::Fixed(68.0), BrowserSortColumn::Size),
                                    ("日期", Sizing::Fixed(136.0), BrowserSortColumn::Date),
                                ];
                                for (label, width, column) in headers {
                                    if Self::browser_sort_header(
                                        ui, palette, label, width, column, sort_state,
                                    ) {
                                        sort_clicked = Some(column);
                                    }
                                }
                            });
                        let parent_enabled = parent_url.is_some();
                        let parent_hover = palette.hover_bg;
                        let ((), parent_resp) = ui
                            .row()
                            .w_fill()
                            .h(34.0)
                            .px(8.0)
                            .gap(0.0)
                            .items_center()
                            .rounded(6.0)
                            .bg(color(palette.popup_bg))
                            .hover(move |style| {
                                if parent_enabled {
                                    style.bg(color(parent_hover))
                                } else {
                                    style
                                }
                            })
                            .children_with_response(|ui| {
                                ui.icon(IconName::ArrowUp).size(16.0).text_color(color(
                                    if parent_enabled {
                                        palette.folder
                                    } else {
                                        palette.dim
                                    },
                                ));
                                ui.container(Style::row().w(6.0)).children(|_| {});
                                ui.text("返回上一层")
                                    .aria_label("返回上一层")
                                    .w_fill()
                                    .text_size(15.0)
                                    .text_color(color(if parent_enabled {
                                        palette.text
                                    } else {
                                        palette.dim
                                    }));
                            });
                        if parent_enabled && parent_resp.clicked() && parent_resp.clicks() >= 2 {
                            parent_go = true;
                        }
                        if let Some(err) = &error {
                            ui.container(Style::column().fill().p(14.0).gap(6.0))
                                .children(|ui| {
                                    ui.icon(IconName::Alert)
                                        .size(28.0)
                                        .text_color(color(palette.error));
                                    ui.text("读取失败")
                                        .font_bold()
                                        .text_color(color(palette.error));
                                    for line in err.lines() {
                                        ui.text(line)
                                            .text_size(13.5)
                                            .text_color(color(palette.muted));
                                    }
                                });
                        } else if loading && items.is_empty() {
                            ui.container(
                                Style::column()
                                    .fill()
                                    .items_center()
                                    .justify_center()
                                    .gap(6.0),
                            )
                            .children(|ui| {
                                ui.icon(IconName::Loader)
                                    .size(28.0)
                                    .text_color(color(palette.muted));
                                ui.text("正在加载目录…")
                                    .text_size(14.0)
                                    .text_color(color(palette.muted));
                            });
                        } else if items.is_empty() {
                            ui.container(
                                Style::column()
                                    .fill()
                                    .items_center()
                                    .justify_center()
                                    .gap(6.0),
                            )
                            .children(|ui| {
                                ui.icon(IconName::Inbox)
                                    .size(30.0)
                                    .text_color(color(palette.dim));
                                ui.text("空目录")
                                    .text_size(14.0)
                                    .text_color(color(palette.muted));
                            });
                        } else {
                            let resp =
                                ui.list(items.len())
                                    .row_height(34.0)
                                    .fill()
                                    .show(|ui, row| {
                                        let item = &items[row];
                                        let is_selected =
                                            selected_url.as_deref() == Some(item.url.as_str());
                                        let bg = if is_selected {
                                            palette.up_cur_bg
                                        } else {
                                            palette.popup_bg
                                        };
                                        let aria_name = if item.is_dir() {
                                            format!("▸ {}", item.name)
                                        } else {
                                            format!("  {}", item.name)
                                        };
                                        let ((), resp) = ui
                                            .row()
                                            .w_fill()
                                            .h(34.0)
                                            .px(8.0)
                                            .gap(0.0)
                                            .items_center()
                                            .rounded(6.0)
                                            .bg(color(bg))
                                            .children_with_response(|ui| {
                                                ui.icon(file_icon(&item.name, item.is_dir()))
                                                    .size(16.0)
                                                    .text_color(color(if item.is_dir() {
                                                        palette.folder
                                                    } else {
                                                        palette.muted
                                                    }));
                                                ui.container(Style::row().w(6.0)).children(|_| {});
                                                ui.text(item.name.as_str())
                                                    .aria_label(aria_name)
                                                    .w_fill()
                                                    .text_size(15.0)
                                                    .text_color(color(palette.text))
                                                    .truncate();
                                                ui.text(svnwb_core::xml::file_suffix(&item.name))
                                                    .w(52.0)
                                                    .text_size(13.5)
                                                    .text_color(color(palette.dim));
                                                ui.text(item.revision.as_str())
                                                    .w(48.0)
                                                    .mono()
                                                    .text_size(13.5)
                                                    .text_color(color(palette.muted));
                                                ui.text(item.author.as_str())
                                                    .w(86.0)
                                                    .text_size(13.5)
                                                    .text_color(color(palette.muted))
                                                    .truncate();
                                                ui.text(svnwb_core::xml::fmt_size(
                                                    (!item.size.is_empty())
                                                        .then_some(item.size.as_str()),
                                                ))
                                                .w(68.0)
                                                .text_size(13.5)
                                                .text_color(color(palette.muted));
                                                ui.text(svnwb_core::xml::fmt_date(&item.date))
                                                    .w(136.0)
                                                    .text_size(13.5)
                                                    .text_color(color(palette.muted))
                                                    .truncate();
                                            });
                                        row_resp.insert(item.url.clone(), resp);
                                        if resp.secondary_clicked() {
                                            list_actions.push((2, row));
                                        } else if resp.clicked() {
                                            if resp.clicks() >= 2 {
                                                list_actions.push((1, row));
                                            } else {
                                                list_actions.push((0, row));
                                            }
                                        }
                                    });
                            list_resp = Some(resp);
                        }
                    });
                card_resp = Some(right_resp);
            });
            self.browser_row_resp = row_resp;
            self.browser_tree_resp = tree_resp;
            self.browser_card_resp = card_resp;
            self.browser_list_resp = list_resp;
            if let Some(column) = sort_clicked {
                self.toggle_browser_sort(column);
                ui.request_repaint();
            }
            // 应用树操作
            for (is_toggle, url) in tree_actions {
                if is_toggle {
                    self.clear_browser_menus();
                    if self.browser_expanded.contains(&url) {
                        self.browser_expanded.remove(&url);
                    } else {
                        self.browser_expanded.insert(url.clone());
                        self.browser_ensure_loaded(&url);
                    }
                } else {
                    self.browser_navigate_dir(&url);
                }
            }
            // 应用列表操作
            let mut ctx_new: Option<String> = None;
            let mut open_item: Option<BrowserItem> = None;
            let mut select_url: Option<String> = None;
            for (kind, row) in list_actions {
                if let Some(item) = items.get(row) {
                    match kind {
                        0 => select_url = Some(item.url.clone()),
                        1 => open_item = Some(item.clone()),
                        _ => ctx_new = Some(item.url.clone()),
                    }
                }
            }
            let tree_ctx_opened = tree_ctx_new.is_some();
            let list_ctx_opened = ctx_new.is_some();
            if let Some((url, part)) = tree_ctx_new {
                self.clear_browser_menus();
                self.browser_tree_ctx_url = Some(url);
                self.browser_tree_ctx_part = part;
            }
            if let Some(url) = select_url {
                self.browser_selected = Some(url);
                self.clear_browser_menus();
            }
            if let Some(url) = ctx_new {
                self.clear_browser_menus();
                self.browser_selected = Some(url.clone());
                self.browser_ctx_url = Some(url);
            }
            if let Some(item) = open_item {
                if item.is_dir() {
                    self.browser_navigate_dir(&item.url);
                } else {
                    self.open_cat(item.url.clone());
                }
            }
            if parent_go && let Some(parent) = parent_url.as_deref() {
                self.browser_navigate_dir(parent);
            }
            if !tree_ctx_opened && !list_ctx_opened {
                if list_resp.is_some_and(|resp| resp.secondary_clicked()) {
                    self.clear_browser_menus();
                    self.browser_blank_ctx = Some(BrowserBlankSource::List);
                } else if card_resp.is_some_and(|resp| resp.secondary_clicked()) {
                    self.clear_browser_menus();
                    self.browser_blank_ctx = Some(BrowserBlankSource::Card);
                }
            }
            // 左侧目录树右键菜单
            if let Some(ctx_url) = self.browser_tree_ctx_url.clone() {
                let part = self.browser_tree_ctx_part;
                let resp = self
                    .browser_tree_resp
                    .get(&ctx_url)
                    .map(|responses| match part {
                        BrowserTreePart::Row => responses.row,
                        BrowserTreePart::Label => responses.label,
                        BrowserTreePart::Arrow => responses.arrow,
                    });
                if let Some(resp) = resp {
                    let is_collection = self.browser_collection_roots.contains(&ctx_url);
                    let mut menu_action: Option<BrowserMenuAction> = None;
                    let menu = ui.context_menu(&resp).children(|ui| {
                        if !is_collection
                            && ui
                                .menu_item("检出到…")
                                .icon(IconName::DownloadLine)
                                .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Checkout(ctx_url.clone()));
                        }
                        if !is_collection
                            && ui.menu_item("导出到…").icon(IconName::UploadLine).clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Export(ctx_url.clone()));
                        }
                        if ui
                            .menu_item("查看提交记录")
                            .icon(IconName::History)
                            .disabled(is_collection)
                            .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::ViewLog(ctx_url.clone()));
                        }
                        ui.menu_separator();
                        if ui.menu_item("刷新此节点").icon(IconName::Refresh).clicked() {
                            menu_action = Some(BrowserMenuAction::Refresh(ctx_url.clone()));
                        }
                        if ui.menu_item("复制地址").icon(IconName::Copy).clicked() {
                            menu_action = Some(BrowserMenuAction::Copy(ctx_url.clone()));
                        }
                    });
                    if let Some(action) = menu_action {
                        self.clear_browser_menus();
                        self.on_browser_action(ui, action);
                    } else {
                        let _ = menu;
                    }
                } else {
                    self.browser_tree_ctx_url = None;
                }
            }
            // 右侧条目行右键菜单（每帧用该行最新响应继续声明）
            if let Some(ctx_url) = self.browser_ctx_url.clone() {
                if let Some(resp) = self.browser_row_resp.get(&ctx_url).copied() {
                    let is_collection = self.browser_collection_roots.contains(&ctx_url);
                    let is_dir = self
                        .browser_items
                        .iter()
                        .find(|i| i.url == ctx_url)
                        .map(BrowserItem::is_dir)
                        .unwrap_or(true);
                    let mut menu_action: Option<BrowserMenuAction> = None;
                    let menu = ui.context_menu(&resp).children(|ui| {
                        if is_dir
                            && !is_collection
                            && ui
                                .menu_item("检出到…")
                                .icon(IconName::DownloadLine)
                                .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Checkout(ctx_url.clone()));
                        }
                        if !is_collection
                            && ui.menu_item("导出到…").icon(IconName::UploadLine).clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Export(ctx_url.clone()));
                        }
                        if !is_dir
                            && !is_collection
                            && ui.menu_item("查看内容").icon(IconName::Eye).clicked()
                        {
                            menu_action = Some(BrowserMenuAction::ViewCat(ctx_url.clone()));
                        }
                        if ui
                            .menu_item("查看提交记录")
                            .icon(IconName::History)
                            .disabled(is_collection)
                            .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::ViewLog(ctx_url.clone()));
                        }
                        ui.menu_separator();
                        if is_dir && ui.menu_item("刷新此节点").icon(IconName::Refresh).clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Refresh(ctx_url.clone()));
                        }
                        if ui.menu_item("复制地址").icon(IconName::Copy).clicked() {
                            menu_action = Some(BrowserMenuAction::Copy(ctx_url.clone()));
                        }
                    });
                    if let Some(action) = menu_action {
                        self.clear_browser_menus();
                        self.on_browser_action(ui, action);
                    } else {
                        let _ = menu;
                    }
                } else {
                    self.browser_ctx_url = None;
                }
            }
            // 右侧列表空白区域右键菜单
            if let Some(source) = self.browser_blank_ctx {
                let target = match source {
                    BrowserBlankSource::Card => self.browser_card_resp,
                    BrowserBlankSource::List => self.browser_list_resp,
                };
                if let Some(resp) = target {
                    let parent = self.browser_parent_url();
                    let url = self.browser_url.clone();
                    let is_collection_root = self
                        .browser_collection_roots
                        .contains(url.trim_end_matches('/'));
                    let mut menu_action: Option<BrowserMenuAction> = None;
                    let mut go_parent = false;
                    let menu = ui.context_menu(&resp).children(|ui| {
                        if ui
                            .menu_item("返回上一层")
                            .icon(IconName::ArrowUp)
                            .disabled(parent.is_none())
                            .clicked()
                        {
                            go_parent = true;
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item("查看提交记录")
                            .icon(IconName::History)
                            .disabled(url.is_empty() || is_collection_root)
                            .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::ViewLog(url.clone()));
                        }
                        if ui
                            .menu_item("刷新当前目录")
                            .icon(IconName::Refresh)
                            .disabled(url.is_empty())
                            .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Refresh(url.clone()));
                        }
                        if ui
                            .menu_item("复制当前地址")
                            .icon(IconName::Copy)
                            .disabled(url.is_empty())
                            .clicked()
                        {
                            menu_action = Some(BrowserMenuAction::Copy(url.clone()));
                        }
                    });
                    if go_parent {
                        self.clear_browser_menus();
                        if let Some(parent) = parent.as_deref() {
                            self.browser_navigate_dir(parent);
                        }
                    } else if let Some(action) = menu_action {
                        self.clear_browser_menus();
                        self.on_browser_action(ui, action);
                    } else {
                        let _ = menu;
                    }
                } else {
                    self.browser_blank_ctx = None;
                }
            }
            if let Some(action) = toolbar_action {
                self.on_browser_action(ui, action);
            }
            self.draw_log_panel(ui, palette);
        });
    }

    /// 检出内容树的自绘复选框：20px 方框 + 28px 命中区，避免小字号字符发虚。
    fn checkout_checkbox(ui: &mut Ui<'_>, checked: bool, palette: &Palette, row_bg: Rgb) -> bool {
        let palette = palette.clone();
        let aria = if checked { "☑" } else { "☐" };
        ui.canvas(28.0, 28.0)
            .aria_role(Role::Button)
            .aria_label(aria)
            .paint(move |p| {
                let (w, h) = p.size();
                let hovered = p.response().hovered();
                let side = 20.0;
                let x = (w - side) / 2.0;
                let y = (h - side) / 2.0;
                let rect = Rect::new(x, y, side, side);
                if checked {
                    let fill = if hovered {
                        palette.accent_fill_hover
                    } else {
                        palette.accent_fill
                    };
                    p.rounded(rect, 5.0, color(fill));
                    let tick = color(palette.on_accent);
                    p.line((x + 4.8, y + 10.2), (x + 8.6, y + 14.0), 2.4, tick);
                    p.line((x + 8.6, y + 14.0), (x + 15.2, y + 6.0), 2.4, tick);
                } else {
                    let border = if hovered {
                        palette.accent
                    } else {
                        palette.border_strong
                    };
                    p.rounded(rect, 5.0, color(border));
                    p.rounded(
                        Rect::new(x + 1.8, y + 1.8, side - 3.6, side - 3.6),
                        3.6,
                        color(row_bg),
                    );
                }
            })
            .clicked()
    }

    fn draw_checkout_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.checkout.take() else {
            return;
        };
        self.refresh_checkout_local(&mut state);
        let key = "checkout";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let rows = Self::checkout_rows(&state);
        let mut cancel = false;
        let mut confirm = false;
        let mut pending_urls: Vec<String> = Vec::new();
        let mut changed = false;
        let palette = palette.clone();
        let title = format!("检出 / 更新 · {}", short_url(&state.url));
        let _ = ui.dialog(key).w(780.0).title(title).children(|ui| {
            ui.text(decode_svn_url(&state.url))
                .text_sm()
                .text_color(color(palette.muted))
                .truncate();
            ui.row().w_fill().gap(8.0).items_center().children(|ui| {
                ui.text("本地目录").text_color(color(palette.text));
                let _ = ui
                    .text_input(&mut state.dst)
                    .w_fill()
                    .aria_label("本地目录")
                    .placeholder("/path/to/local/checkout");
            });
            let notice_color = match state.local_kind {
                LocalKind::Other | LocalKind::Unknown | LocalKind::File => palette.tree.deleted,
                LocalKind::Same => palette.log.info,
                _ => palette.muted,
            };
            ui.text(state.notice.as_str())
                .text_sm()
                .text_color(color(notice_color));
            let mut bulk: Option<CheckoutUiAction> = None;
            ui.row().w_fill().gap(6.0).items_center().children(|ui| {
                if ui.button("全部勾选").outline().small().clicked() {
                    bulk = Some(CheckoutUiAction::SelectAll);
                }
                if ui.button("全部取消").outline().small().clicked() {
                    bulk = Some(CheckoutUiAction::SelectNone);
                }
                if ui.button("反选").outline().small().clicked() {
                    bulk = Some(CheckoutUiAction::Invert);
                }
                ui.spacer();
                let total = state.nodes.len();
                let checked = state.nodes.values().filter(|n| n.checked).count();
                ui.text(format!("已勾选 {checked}/{total}"))
                    .text_sm()
                    .text_color(color(palette.muted));
            });
            ui.column()
                .w_fill()
                .h(300.0)
                .bg(color(palette.surface))
                .border(1.0, color(palette.border))
                .rounded(8.0)
                .children(|ui| {
                    if state.loading_root && rows.is_empty() {
                        ui.container(Style::column().fill().p(10.0)).children(|ui| {
                            ui.text("（加载中…）").text_color(color(palette.muted));
                        });
                        return;
                    }
                    if rows.is_empty() {
                        ui.container(Style::column().fill().p(10.0)).children(|ui| {
                            ui.text("（空目录）").text_color(color(palette.muted));
                        });
                        return;
                    }
                    let rows_snapshot = rows.clone();
                    let mut actions: Vec<CheckoutUiAction> = Vec::new();
                    let _ = ui
                        .list(rows_snapshot.len())
                        .row_height(34.0)
                        .fill()
                        .show(|ui, idx| {
                            let row = &rows_snapshot[idx];
                            let selected = state.selected.as_deref() == Some(row.rel.as_str());
                            let bg = if selected {
                                palette.up_cur_bg
                            } else {
                                palette.surface
                            };
                            let mut do_select = false;
                            let mut do_toggle = false;
                            let mut do_expand = false;
                            ui.row()
                                .w_fill()
                                .h(34.0)
                                .gap(4.0)
                                .items_center()
                                .bg(color(bg))
                                .children(|ui| {
                                    ui.container(Style::row().w(row.depth as f32 * 14.0 + 4.0))
                                        .children(|_| {});
                                    if row.is_dir {
                                        let arrow = if row.loading {
                                            "…"
                                        } else if row.expanded {
                                            "▾"
                                        } else {
                                            "▸"
                                        };
                                        if ui.button(arrow).ghost().small().clicked() {
                                            do_expand = true;
                                        }
                                    } else {
                                        ui.container(Style::row().w(22.0)).children(|_| {});
                                    }
                                    if Self::checkout_checkbox(ui, row.checked, &palette, bg) {
                                        do_toggle = true;
                                    }
                                    ui.icon(checkout_row_icon(&row.name, row.is_dir, row.expanded))
                                        .size(16.0)
                                        .text_color(color(if row.is_dir {
                                            palette.folder
                                        } else {
                                            palette.muted
                                        }));
                                    let label = if row.loading {
                                        "（加载中…）".to_owned()
                                    } else if row.error.is_some() {
                                        format!("{}（读取失败）", row.name)
                                    } else if row.is_dir {
                                        format!("{}/", row.name)
                                    } else {
                                        row.name.clone()
                                    };
                                    let response = ui.button(label).ghost().small().response();
                                    if response.clicked() {
                                        if response.clicks() >= 2 && row.is_dir {
                                            do_expand = true;
                                        } else {
                                            do_select = true;
                                        }
                                    }
                                });
                            if do_toggle {
                                actions.push(CheckoutUiAction::Toggle(row.rel.clone()));
                            } else if do_expand {
                                actions.push(CheckoutUiAction::Expand(row.rel.clone()));
                            } else if do_select {
                                actions.push(CheckoutUiAction::Select(row.rel.clone()));
                            }
                        });
                    for action in actions {
                        changed = true;
                        match action {
                            CheckoutUiAction::Select(rel) => state.selected = Some(rel),
                            CheckoutUiAction::Toggle(rel) => {
                                if let Some(url) = Self::apply_checkout_toggle(&mut state, &rel) {
                                    pending_urls.push(url);
                                }
                            }
                            CheckoutUiAction::Expand(rel) => {
                                if let Some(node) = state.nodes.get_mut(&rel) {
                                    node.expanded = !node.expanded;
                                    if node.expanded
                                        && node.is_dir
                                        && !node.children_loaded
                                        && !node.loading
                                    {
                                        node.loading = true;
                                        node.error = None;
                                        let url = node.url.clone();
                                        pending_urls.push(url);
                                    }
                                }
                            }
                            CheckoutUiAction::SelectAll
                            | CheckoutUiAction::SelectNone
                            | CheckoutUiAction::Invert => {}
                        }
                    }
                    if let Some(action) = bulk {
                        changed = true;
                        match action {
                            CheckoutUiAction::SelectAll => {
                                for node in state.nodes.values_mut() {
                                    node.checked = true;
                                }
                            }
                            CheckoutUiAction::SelectNone => {
                                for node in state.nodes.values_mut() {
                                    node.checked = false;
                                }
                            }
                            CheckoutUiAction::Invert => {
                                for node in state.nodes.values_mut() {
                                    node.checked = !node.checked;
                                }
                            }
                            _ => {}
                        }
                    }
                });
            ui.row().w_fill().gap(8.0).items_center().children(|ui| {
                ui.text("勾选=下载，取消勾选=排除；单击只选中，点复选框或展开箭头")
                    .text_sm()
                    .text_color(color(palette.muted))
                    .truncate();
                ui.spacer();
            });
            let can_confirm = state.local_kind.can_proceed() && !state.dst.trim().is_empty();
            ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                if ui.button("取消").outline().clicked() {
                    cancel = true;
                }
                let label = if state.local_kind.is_update() {
                    "更新到所选"
                } else {
                    "开始下载"
                };
                if ui.button(label).primary().disabled(!can_confirm).clicked() {
                    confirm = true;
                }
            });
        });
        let dismissed = ui.dialog_dismissed(key);
        if confirm || cancel || dismissed {
            ui.close_dialog(key);
            if confirm {
                self.checkout = None;
                self.checkout_confirm(state);
            } else {
                self.checkout = None;
                self.status_text = "已取消检出/更新".into();
            }
            ui.request_repaint();
            return;
        }
        for url in pending_urls {
            self.browser_pending += 1;
            self.browser.list(&url, self.trust_cert);
        }
        if changed {
            ui.request_repaint();
        }
        self.checkout = Some(state);
    }

    fn draw_cat_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut cat) = self.cat.take() else {
            return;
        };
        let key = "cat_view";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let palette = self.current_palette();
        let (text, _enc, note, _binary) = cat_display(&cat.raw, cat.encoding);
        let mut shown = if cat.loading {
            "正在读取…".to_owned()
        } else {
            text
        };
        let mut close = false;
        let mut encoding_choice: Option<Option<&'static str>> = None;
        let tail = short_url(&cat.url);
        let title = format!("查看内容 · {tail}");
        let _ = ui.dialog(key).w(880.0).title(title).children(|ui| {
            ui.text(decode_svn_url(&cat.url))
                .mono()
                .text_size(14.0)
                .text_color(color(palette.muted))
                .truncate();
            let _ = ui
                .textarea(&mut shown)
                .read_only()
                .mono()
                .no_wrap()
                .multiline(20)
                .w_fill();
            ui.row().w_fill().gap(8.0).items_center().children(|ui| {
                ui.text(note.as_str())
                    .text_sm()
                    .text_color(color(palette.muted))
                    .truncate();
                let enc_btn = ui.button("编码").outline().small().response();
                let current = cat.encoding;
                let _ = ui.dropdown_menu(&enc_btn).align(Align::End).children(|ui| {
                    let auto = ui.menu_item("自动识别");
                    let auto = if current.is_none() {
                        auto.icon(IconName::Check)
                    } else {
                        auto
                    };
                    if auto.clicked() {
                        encoding_choice = Some(None);
                    }
                    for (enc_key, label) in CAT_ENCODING_CHOICES {
                        let item = ui.menu_item(label);
                        let item = if current == Some(enc_key) {
                            item.icon(IconName::Check)
                        } else {
                            item
                        };
                        if item.clicked() {
                            encoding_choice = Some(Some(enc_key));
                        }
                    }
                });
                if ui.button("关闭").primary().small().clicked() {
                    close = true;
                }
            });
        });
        let dismissed = ui.dialog_dismissed(key);
        if close || dismissed {
            ui.close_dialog(key);
            self.cat = None;
            ui.request_repaint();
            return;
        }
        if let Some(choice) = encoding_choice {
            cat.encoding = choice;
            ui.request_repaint();
        }
        self.cat = Some(cat);
    }

    fn draw_diff_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(diff) = self.diff_view.take() else {
            return;
        };
        let key = "diff_view";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let palette = self.current_palette();
        let lines = diff.lines.clone();
        let (shown, total) = truncate_lines(&lines, 20_000);
        let shown: Vec<String> = shown.to_vec();
        let truncated = total > shown.len();
        let mut close = false;
        let mut copy = false;
        let title = format!("差异对比 · {}", diff.title);
        let _ = ui.dialog(key).w(920.0).title(title).children(|ui| {
            ui.row().w_fill().gap(10.0).items_center().children(|ui| {
                ui.row()
                    .h(22.0)
                    .px(7.0)
                    .gap(4.0)
                    .items_center()
                    .bg(color(palette.tree_bg.added))
                    .rounded(5.0)
                    .children(|ui| {
                        ui.icon(IconName::Plus)
                            .size(12.0)
                            .text_color(color(palette.diff.added_fg));
                        ui.text(format!("+{}", diff.stats.added))
                            .mono()
                            .text_size(13.5)
                            .text_color(color(palette.diff.added_fg));
                    });
                ui.row()
                    .h(22.0)
                    .px(7.0)
                    .gap(4.0)
                    .items_center()
                    .bg(color(palette.tree_bg.deleted))
                    .rounded(5.0)
                    .children(|ui| {
                        ui.icon(IconName::Minus)
                            .size(12.0)
                            .text_color(color(palette.tree.deleted));
                        ui.text(format!("-{}", diff.stats.removed))
                            .mono()
                            .text_size(13.5)
                            .text_color(color(palette.tree.deleted));
                    });
                ui.text(format!("{} 个变更块", diff.stats.hunks))
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                ui.spacer();
                ui.text(format!("共 {} 行", total))
                    .text_size(13.0)
                    .text_color(color(palette.dim));
            });
            if shown.is_empty() {
                ui.container(
                    Style::column()
                        .w_fill()
                        .h(240.0)
                        .items_center()
                        .justify_center(),
                )
                .children(|ui| {
                    ui.icon(IconName::Check)
                        .size(28.0)
                        .text_color(color(palette.success));
                    ui.text("（没有差异）")
                        .text_size(14.5)
                        .text_color(color(palette.muted));
                });
            } else {
                let shown_for = shown.clone();
                let palette_rows = palette.clone();
                ui.column()
                    .w_fill()
                    .bg(color(palette.head_bg))
                    .border(1.0, color(palette.border))
                    .rounded(8.0)
                    .children(|ui| {
                        let _ = ui.list(shown_for.len()).row_height(24.0).h(440.0).show(
                            move |ui, row| {
                                let line = &shown_for[row];
                                let is_meta = line.starts_with("+++")
                                    || line.starts_with("---")
                                    || line.starts_with("Index:")
                                    || line.starts_with("====")
                                    || line.starts_with("Property changes");
                                let (bg, fg) = if is_meta {
                                    (palette_rows.head_bg, palette_rows.diff.meta_fg)
                                } else if line.starts_with("@@") {
                                    (palette_rows.head_bg, palette_rows.diff.hunk_fg)
                                } else if line.starts_with('+') {
                                    (palette_rows.diff.added_bg, palette_rows.diff.added_fg)
                                } else if line.starts_with('-') {
                                    (palette_rows.diff.deleted_bg, palette_rows.diff.deleted_fg)
                                } else {
                                    (palette_rows.head_bg, palette_rows.text)
                                };
                                ui.row()
                                    .w_fill()
                                    .h(24.0)
                                    .px(8.0)
                                    .items_center()
                                    .bg(color(bg))
                                    .children(|ui| {
                                        ui.text(line.as_str())
                                            .mono()
                                            .text_size(13.5)
                                            .text_color(color(fg))
                                            .truncate();
                                    });
                            },
                        );
                    });
            }
            if truncated {
                ui.text(format!("差异过大，仅显示前 20000 行（共 {total} 行）"))
                    .text_size(13.5)
                    .text_color(color(palette.tree.conflicted));
            }
            ui.row().w_fill().items_center().gap(8.0).children(|ui| {
                ui.text("差异正文按文件段自动识别编码")
                    .text_size(13.0)
                    .text_color(color(palette.dim));
                ui.spacer();
                if ui
                    .button("复制全部")
                    .icon(IconName::Copy)
                    .outline()
                    .clicked()
                {
                    copy = true;
                }
                if ui.button("关闭").icon(IconName::Close).primary().clicked() {
                    close = true;
                }
            });
        });
        if copy {
            ui.copy_text(lines.join("\n"));
            self.status_text = "已复制差异内容".into();
        }
        let dismissed = ui.dialog_dismissed(key);
        if close || dismissed {
            ui.close_dialog(key);
            self.diff_view = None;
            ui.request_repaint();
        } else {
            self.diff_view = Some(diff);
            if copy {
                ui.request_repaint();
            }
        }
    }

    fn draw_diff_ask_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut ask) = self.diff_ask.take() else {
            return;
        };
        let key = "diff_ask";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut choice: Option<&'static str> = None;
        let mut cancel = false;
        let _ = ui
            .dialog(key)
            .w(560.0)
            .title("选择对比方式")
            .children(|ui| {
                ui.text("检测到已安装 meld，请选择本次对比方式：");
                ui.checkbox(&mut ask.remember, "记住我的选择");
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    if ui.button("用内置窗口对比").outline().clicked() {
                        choice = Some("builtin");
                    }
                    if ui.button("用 meld 对比").primary().clicked() {
                        choice = Some("meld");
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if cancel || dismissed {
            ui.close_dialog(key);
            self.status_text = "已取消对比".into();
            ui.request_repaint();
            return;
        }
        if let Some(chosen) = choice {
            ui.close_dialog(key);
            if ask.remember {
                self.diff_mode = if chosen == "meld" {
                    DiffMode::Meld
                } else {
                    DiffMode::Builtin
                };
                self.persist_diff_tool(self.diff_mode.key());
            }
            match &ask.action {
                DiffAskAction::WorkCopy(path) => {
                    let path = path.clone();
                    if let Some(row) = self
                        .changes
                        .items()
                        .iter()
                        .position(|item| item.path == path)
                    {
                        self.start_workcopy_diff(row, Some(chosen));
                    }
                }
                DiffAskAction::LogFile {
                    file_url,
                    rev,
                    title,
                } => {
                    let (file_url, rev, title) = (file_url.clone(), rev.clone(), title.clone());
                    self.start_log_file_diff(file_url, rev, title, chosen);
                }
            }
            ui.request_repaint();
        } else {
            self.diff_ask = Some(ask);
        }
    }

    fn draw_log_dialog(&mut self, ui: &mut Ui<'_>) {
        // 从提交历史打开对比时保留历史弹窗状态；对比窗口/选择对比方式显示期间暂不绘制，
        // 关闭对比窗口后历史弹窗自动恢复，并保留原选中项。
        let log_compare_pending = matches!(
            self.pending,
            Some(PendingKind::LogDiff { .. } | PendingKind::MeldPair { .. })
        );
        if self.diff_view.is_some() || self.diff_ask.is_some() || log_compare_pending {
            return;
        }
        let Some(mut log) = self.log_view.take() else {
            return;
        };
        let key = "log_view";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let palette = self.current_palette();
        let entries = log.entries.clone();
        let selected = log.selected;
        let selected_path = log.selected_path;
        let mut select_entry: Option<usize> = None;
        let mut select_path: Option<usize> = None;
        let mut compare_whole = false;
        let mut compare_file = false;
        let mut refresh = false;
        let mut close = false;
        let mut update_selected = false;
        let mut revert_selected = false;
        let mut path_resp_map: BTreeMap<usize, Response> = BTreeMap::new();
        let mut path_ctx_new: Option<usize> = None;
        let mut ctx_tool_override: Option<&'static str> = None;
        let mut ctx_mode_pick: Option<DiffMode> = None;
        let title = format!("提交历史 · {}", log.label);
        let source_url = log.wc_url.clone();
        let _ = ui.dialog(key).w(880.0).title(title).children(|ui| {
            if !source_url.is_empty() {
                ui.text(source_url.as_str())
                    .mono()
                    .text_size(13.0)
                    .text_color(color(palette.muted))
                    .truncate();
            }
            ui.row().w_fill().gap(8.0).items_center().children(|ui| {
                ui.text("条数").text_sm().text_color(color(palette.muted));
                let _ = ui
                    .text_input(&mut self.log_limit)
                    .w(64.0)
                    .aria_label("日志条数");
                if ui.button("刷新").outline().small().clicked() {
                    refresh = true;
                }
                ui.spacer();
                ui.text(format!(
                    "{} 条提交 · 最多 {} 条 · 最新在前",
                    entries.len(),
                    log.limit
                ))
                .text_sm()
                .text_color(color(palette.muted));
            });
            ui.column()
                .w_fill()
                .h(190.0)
                .bg(color(palette.head_bg))
                .border(1.0, color(palette.border))
                .rounded(8.0)
                .children(|ui| {
                    if entries.is_empty() {
                        ui.container(Style::column().fill().p(8.0)).children(|ui| {
                            ui.text("（没有提交历史）").text_color(color(palette.muted));
                        });
                        return;
                    }
                    let entries_for = entries.clone();
                    let _ = ui
                        .list(entries_for.len())
                        .row_height(32.0)
                        .fill()
                        .show(|ui, row| {
                            let entry = &entries_for[row];
                            let bg = if selected == Some(row) {
                                palette.up_cur_bg
                            } else {
                                palette.head_bg
                            };
                            let first = entry.message.lines().next().unwrap_or("");
                            let date = svnwb_core::xml::fmt_date(&entry.date);
                            let line = format!(
                                "r{}  {}  {}  {}",
                                entry.revision,
                                entry.author,
                                date,
                                first
                            );
                            let ((), resp) = ui
                                .row()
                                .w_fill()
                                .h(32.0)
                                .px(8.0)
                                .gap(8.0)
                                .items_center()
                                .rounded(6.0)
                                .bg(color(bg))
                                .children_with_response(|ui| {
                                    ui.icon(IconName::Commit)
                                        .size(16.0)
                                        .text_color(color(if selected == Some(row) {
                                            palette.accent
                                        } else {
                                            palette.muted
                                        }));
                                    ui.text(line)
                                        .mono()
                                        .text_size(14.0)
                                        .text_color(color(palette.text))
                                        .truncate();
                                });
                            if resp.clicked() {
                                select_entry = Some(row);
                                if resp.clicks() >= 2 {
                                    compare_whole = true;
                                }
                            }
                        });
                });
            let current = select_entry.or(selected);
            let msg = current
                .and_then(|idx| entries.get(idx))
                .map(|e| e.message.clone())
                .unwrap_or_default();
            let mut msg_shown = if msg.is_empty() {
                "（无提交说明）".to_owned()
            } else {
                msg
            };
            ui.text("提交说明")
                .text_sm()
                .text_color(color(palette.muted));
            let _ = ui
                .textarea(&mut msg_shown)
                .read_only()
                .mono()
                .multiline(3)
                .w_fill();
            ui.text("改动文件")
                .text_sm()
                .text_color(color(palette.muted));
            ui.column()
                .w_fill()
                .h(116.0)
                .bg(color(palette.head_bg))
                .border(1.0, color(palette.border))
                .rounded(8.0)
                .children(|ui| {
                    let paths = current
                        .and_then(|idx| entries.get(idx))
                        .map(|e| e.paths.clone())
                        .unwrap_or_default();
                    if paths.is_empty() {
                        ui.container(Style::column().fill().p(8.0)).children(|ui| {
                            ui.text("（无改动文件）").text_color(color(palette.muted));
                        });
                        return;
                    }
                    let shown_selected = select_entry.is_none() && selected_path.is_some();
                    let sel_path = if shown_selected { selected_path } else { None };
                    let _ = ui
                        .list(paths.len())
                        .row_height(28.0)
                        .fill()
                        .show(|ui, row| {
                            let path = &paths[row];
                            let bg = if sel_path == Some(row) {
                                palette.up_cur_bg
                            } else {
                                palette.head_bg
                            };
                            let ((), resp) = ui
                                .row()
                                .w_fill()
                                .h(28.0)
                                .px(8.0)
                                .items_center()
                                .rounded(5.0)
                                .bg(color(bg))
                                .children_with_response(|ui| {
                                    ui.text(format!("{} {}", path.action, path.path))
                                        .mono()
                                        .text_size(14.0)
                                        .text_color(color(palette.text))
                                        .truncate();
                                });
                            path_resp_map.insert(row, resp);
                            if resp.secondary_clicked() {
                                path_ctx_new = Some(row);
                            } else if resp.clicked() {
                                select_path = Some(row);
                                if resp.clicks() >= 2 {
                                    compare_file = true;
                                }
                            }
                        });
                });
            ui.row().w_fill().gap(6.0).items_center().children(|ui| {
                let has_wc = self.current_wc().is_some();
                if ui
                    .button("更新到该版本")
                    .icon(IconName::DownloadLine)
                    .outline()
                    .small()
                    .disabled(selected.is_none() || !has_wc)
                    .clicked()
                {
                    update_selected = true;
                }
                if ui
                    .button("撤销此版本改动")
                    .icon(IconName::Rollback)
                    .outline()
                    .small()
                    .disabled(selected.is_none() || !has_wc)
                    .clicked()
                {
                    revert_selected = true;
                }
                ui.spacer();
                if ui.button("关闭").outline().clicked() {
                    close = true;
                }
                if ui.button("对比改动").primary().clicked() {
                    if select_entry.is_none() && (select_path.is_some() || selected_path.is_some())
                    {
                        compare_file = true;
                    } else {
                        compare_whole = true;
                    }
                }
            });
            ui.text(
                "双击版本对比上一版本；选中文件行双击或点“对比改动”按对比方式比较单文件；也可更新到该版本或撤销该版本改动",
            )
            .text_size(13.0)
            .text_color(color(palette.muted))
            .truncate();
        });
        let dismissed = ui.dialog_dismissed(key);
        if let Some(idx) = select_entry {
            log.selected = Some(idx);
            log.selected_path = None;
            self.log_ctx_path = None;
        }
        if let Some(idx) = select_path {
            log.selected_path = Some(idx);
            self.log_ctx_path = None;
        }
        if let Some(row) = path_ctx_new {
            self.log_ctx_path = Some(row);
            log.selected_path = Some(row);
        }
        // 改动文件行右键菜单：可直接对比，或修改并记住全局对比方式。
        if let Some(row) = self.log_ctx_path {
            if let Some(resp) = path_resp_map.get(&row).copied() {
                let current_mode = self.diff_mode;
                let menu = ui.context_menu(&resp).children(|ui| {
                    if ui
                        .menu_item("用 meld 对比")
                        .icon(IconName::ArrowLeftRight)
                        .clicked()
                    {
                        ctx_tool_override = Some("meld");
                    }
                    if ui.menu_item("用内置窗口对比").icon(IconName::Eye).clicked() {
                        ctx_tool_override = Some("builtin");
                    }
                    ui.menu_separator();
                    let _ = ui.submenu("对比方式").children(|ui| {
                        for (mode, label) in DiffMode::ALL {
                            let item = ui.menu_item(label);
                            let item = if current_mode == mode {
                                item.icon(IconName::Check)
                            } else {
                                item
                            };
                            if item.clicked() {
                                ctx_mode_pick = Some(mode);
                            }
                        }
                    });
                });
                if ctx_mode_pick.is_none() && ctx_tool_override.is_none() {
                    let _ = menu;
                }
            } else {
                self.log_ctx_path = None;
            }
        }
        if let Some(mode) = ctx_mode_pick {
            self.apply_diff_mode(mode);
            self.log_ctx_path = None;
            self.log_view = Some(log);
            ui.request_repaint();
            return;
        }
        if let Some(tool) = ctx_tool_override {
            self.log_ctx_path = None;
            let log_snapshot = log.clone();
            self.log_view = Some(log);
            self.compare_log_selected(&log_snapshot, true, Some(tool));
            ui.request_repaint();
            return;
        }
        if update_selected || revert_selected {
            let rev = log
                .selected
                .and_then(|idx| log.entries.get(idx))
                .map(|entry| entry.revision.clone())
                .unwrap_or_default();
            let target_url = match &log.target {
                LogRequestTarget::Url(url) => url.clone(),
                LogRequestTarget::WorkCopy(_) => log.wc_url.clone(),
            };
            ui.close_dialog(key);
            self.log_view = None;
            self.log_ctx_path = None;
            if rev.is_empty() {
                self.notify(NoticeKind::Warn, "请先选中一个版本");
            } else if update_selected {
                self.open_update_to_revision_dialog(Some(rev));
            } else {
                self.request_reverse_merge(target_url, rev);
            }
            ui.request_repaint();
            return;
        }
        if close || dismissed {
            ui.close_dialog(key);
            self.log_view = None;
            self.log_ctx_path = None;
            ui.request_repaint();
            return;
        }
        if refresh {
            ui.close_dialog(key);
            self.log_view = None;
            self.log_ctx_path = None;
            let limit = self.parse_log_limit();
            self.start_log(log.target.clone(), log.label.clone(), limit);
            ui.request_repaint();
            return;
        }
        if compare_whole {
            self.log_ctx_path = None;
            if let Some(idx) = log.selected {
                let log_snapshot = log.clone();
                self.log_view = Some(log);
                self.start_log_whole_diff(&log_snapshot, idx);
            } else {
                self.log_view = Some(log);
                self.notify(NoticeKind::Warn, "请先选中要对比的版本");
            }
            ui.request_repaint();
            return;
        }
        if compare_file {
            self.log_ctx_path = None;
            let log_snapshot = log.clone();
            self.log_view = Some(log);
            self.compare_log_selected(&log_snapshot, true, None);
            ui.request_repaint();
            return;
        }
        self.log_view = Some(log);
        if select_entry.is_some() || select_path.is_some() {
            ui.request_repaint();
        }
    }

    fn draw_command_palette(&mut self, ui: &mut Ui<'_>) {
        let Some(mut state) = self.command_palette.take() else {
            return;
        };
        let key = "command_palette";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let palette = self.current_palette();
        let mut chosen: Option<PaletteCommand> = None;
        let close = false;
        let mut move_down = false;
        let mut move_up = false;
        let mut submitted = false;
        let _ = ui.dialog(key).w(640.0).title("命令面板").children(|ui| {
            let input = ui
                .text_input(&mut state.query)
                .w_fill()
                .aria_label("搜索命令")
                .placeholder("搜索命令或操作（例如：更新、日志、分支）…")
                .autofocus();
            let input_resp = input.response();
            if input_resp.submitted() {
                submitted = true;
            }
            if input_resp.changed() {
                state.selected = 0;
            }
            if ui.key_pressed(Key::Down) {
                move_down = true;
            }
            if ui.key_pressed(Key::Up) {
                move_up = true;
            }
            let query = state.query.trim().to_lowercase();
            let filtered: Vec<(PaletteCommand, IconName, &'static str)> = PaletteCommand::ALL
                .iter()
                .filter(|(_, _, title)| query.is_empty() || title.to_lowercase().contains(&query))
                .map(|(cmd, icon, title)| (*cmd, *icon, *title))
                .collect();
            if filtered.is_empty() {
                ui.container(Style::column().w_fill().p(12.0).items_center())
                    .children(|ui| {
                        ui.text("没有匹配的命令")
                            .text_size(14.5)
                            .text_color(color(palette.muted));
                    });
                return;
            }
            if move_down {
                state.selected = (state.selected + 1) % filtered.len();
            }
            if move_up {
                state.selected = (state.selected + filtered.len() - 1) % filtered.len();
            }
            state.selected = state.selected.min(filtered.len() - 1);
            if submitted {
                chosen = Some(filtered[state.selected].0);
            }
            let selected_idx = state.selected;
            let palette_rows = palette.clone();
            let _ = ui
                .list(filtered.len())
                .row_height(38.0)
                .h(320.0)
                .show(|ui, row| {
                    let (cmd, icon, title) = filtered[row];
                    let selected = row == selected_idx;
                    let bg = if selected {
                        palette_rows.up_cur_bg
                    } else {
                        palette_rows.popup_bg
                    };
                    let ((), resp) = ui
                        .row()
                        .w_fill()
                        .h(38.0)
                        .px(8.0)
                        .gap(10.0)
                        .items_center()
                        .rounded(6.0)
                        .bg(color(bg))
                        .children_with_response(|ui| {
                            ui.icon(icon).size(18.0).text_color(color(if selected {
                                palette_rows.accent
                            } else {
                                palette_rows.muted
                            }));
                            ui.text(title)
                                .text_size(15.0)
                                .text_color(color(palette_rows.text));
                        });
                    if resp.clicked() {
                        chosen = Some(cmd);
                    }
                });
            ui.text("↑↓ 选择 · Enter 执行 · Esc 关闭")
                .text_size(13.0)
                .text_color(color(palette.dim));
        });
        let dismissed = ui.dialog_dismissed(key);
        if dismissed || close {
            ui.close_dialog(key);
            self.command_palette = None;
            ui.request_repaint();
            return;
        }
        if let Some(cmd) = chosen {
            ui.close_dialog(key);
            self.command_palette = None;
            self.execute_palette_command(ui, cmd);
            ui.request_repaint();
            return;
        }
        self.command_palette = Some(state);
        if move_down || move_up || submitted {
            ui.request_repaint();
        }
    }

    fn draw_workspace_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.workspace_dialog.take() else {
            return;
        };
        let key = "workspace_dialog";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut cancel = false;
        let mut submit = false;
        let mut browse = false;
        let mut clear_recent_wc = false;
        let mut pick_recent_wc: Option<String> = None;
        let mut recent_btn_resp: Option<Response> = None;
        let recent_wc_list = self.recent_wc_paths.clone();
        let _ = ui
            .dialog(key)
            .w(620.0)
            .title("工作副本与仓库")
            .children(|ui| {
                ui.text("选择本地工作副本目录，保存后会自动执行 svn info 反查地址并刷新状态。")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                ui.text("工作副本路径")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                let ((), wc_row) = ui
                    .row()
                    .w_fill()
                    .gap(6.0)
                    .items_center()
                    .children_with_response(|ui| {
                        let _ = ui
                            .text_input(&mut state.wc)
                            .w_fill()
                            .aria_label("工作副本")
                            .placeholder("/path/to/working-copy")
                            .autofocus();
                        if ui
                            .button("浏览")
                            .icon(IconName::FolderOpen)
                            .outline()
                            .small()
                            .clicked()
                        {
                            browse = true;
                        }
                        recent_btn_resp = Some(
                            ui.button("最近使用")
                                .icon(IconName::History)
                                .outline()
                                .small()
                                .tooltip("选择最近使用的工作副本")
                                .response(),
                        );
                    });
                if let Some(recent_btn) = recent_btn_resp {
                    let menu_width = (recent_btn.rect().right() - wc_row.rect().x).max(192.0);
                    let current_wc = state.wc.trim().to_owned();
                    let _ = ui
                        .dropdown_menu(&recent_btn)
                        .align(Align::End)
                        .w(menu_width)
                        .children(|ui| {
                            if recent_wc_list.is_empty() {
                                ui.menu_item("（没有最近记录）").disabled(true);
                            } else {
                                for path in &recent_wc_list {
                                    let is_current = path.trim() == current_wc;
                                    let item = ui.menu_item(path.as_str()).icon(if is_current {
                                        IconName::Check
                                    } else {
                                        IconName::FolderOpen
                                    });
                                    if item.clicked() {
                                        pick_recent_wc = Some(path.clone());
                                    }
                                }
                                ui.menu_separator();
                                if ui.menu_item("清除最近记录").icon(IconName::Trash).clicked()
                                {
                                    clear_recent_wc = true;
                                }
                            }
                        });
                }
                if let Some(path) = pick_recent_wc {
                    state.wc = path;
                    state.url.clear();
                    ui.request_repaint();
                }
                ui.text("SVN 地址（留空则由工作副本自动读取）")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                let _ = ui
                    .text_input(&mut state.url)
                    .w_fill()
                    .aria_label("SVN 地址")
                    .placeholder("https://svn.example.com/repos/project/trunk");
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    if ui.button("保存并刷新").primary().clicked() {
                        submit = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if clear_recent_wc {
            self.clear_recent_wc_history();
            self.workspace_dialog = Some(state);
            ui.request_repaint();
            return;
        }
        if browse {
            ui.show_file_dialog(
                "wc_folder",
                FileDialog::open_folder().title("选择工作副本目录"),
            );
            self.workspace_dialog = Some(state);
            ui.request_repaint();
            return;
        }
        if cancel || dismissed {
            ui.close_dialog(key);
            self.workspace_dialog = None;
            ui.request_repaint();
            return;
        }
        if submit {
            let wc = state.wc.trim().to_owned();
            let raw_url = state.url.trim().to_owned();
            let wc_changed = wc != state.initial_wc.trim();
            let url_edited = raw_url != state.initial_url.trim();
            // 改工作副本且未手动改地址时，清空地址由新工作副本自动反查，避免沿用旧仓库地址。
            let url = if wc_changed && !url_edited {
                String::new()
            } else {
                raw_url
            };
            if !wc.is_empty() && !resolve_wc_path(&wc).is_dir() {
                self.notify(NoticeKind::Warn, format!("工作副本目录不存在: {wc}"));
                self.workspace_dialog = Some(state);
                return;
            }
            let actual_wc_changed = wc != self.wc_path.trim();
            self.wc_path = wc;
            self.svn_url = url;
            self.url_auto = None;
            self.wc_ok_path = None;
            self.wc_probe_error = None;
            if wc_changed || actual_wc_changed {
                self.clear_workspace_changes();
            }
            if !self.wc_path.trim().is_empty() {
                let saved = self.wc_path.clone();
                self.add_saved_wc(&saved);
            }
            self.save_wc_fields();
            self.reset_browser_for_wc_change();
            ui.close_dialog(key);
            self.workspace_dialog = None;
            if self.preview_data {
                self.status_text = "已保存工作副本设置".into();
            } else if self.wc_path.trim().is_empty() {
                self.status_text = "就绪".into();
            } else {
                self.start_probe(ProbeOrigin::Manual);
            }
            ui.request_repaint();
            return;
        }
        self.workspace_dialog = Some(state);
    }

    fn draw_update_to_revision_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.update_to_rev.take() else {
            return;
        };
        let key = "update_to_rev";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut cancel = false;
        let mut submit = false;
        let _ = ui.dialog(key).w(560.0).title("更新到版本").children(|ui| {
            ui.text("将工作副本更新到指定版本（HEAD 或具体版本号），并限制递归深度。")
                .text_size(14.0)
                .text_color(color(palette.muted));
            ui.text("版本（HEAD 或版本号）")
                .text_size(13.5)
                .text_color(color(palette.muted));
            let _ = ui
                .text_input(&mut state.rev)
                .w_fill()
                .aria_label("版本")
                .placeholder("HEAD 或 1234")
                .autofocus();
            let depth_btn = ui
                .button(format!("更新深度 · {}", state.depth.label()))
                .icon(IconName::ChevronUpDown)
                .outline()
                .w_fill()
                .response();
            let _ = ui.dropdown_menu(&depth_btn).children(|ui| {
                for (depth, _) in UpdateDepth::ALL {
                    let item = ui.menu_item(depth.label());
                    let item = if state.depth == depth {
                        item.icon(IconName::Check)
                    } else {
                        item
                    };
                    if item.clicked() {
                        state.depth = depth;
                    }
                }
            });
            ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                if ui.button("取消").outline().clicked() {
                    cancel = true;
                }
                if ui
                    .button("更新到版本")
                    .primary()
                    .disabled(state.rev.trim().is_empty())
                    .clicked()
                {
                    submit = true;
                }
            });
        });
        let dismissed = ui.dialog_dismissed(key);
        if cancel || dismissed {
            ui.close_dialog(key);
            self.update_to_rev = None;
            self.status_text = "已取消更新到版本".into();
            ui.request_repaint();
            return;
        }
        if submit {
            let wc = self.current_wc().unwrap_or_default();
            let rev = state.rev.trim().to_uppercase();
            let op = SvnOp::UpdateToRevision {
                wc,
                rev: rev.clone(),
                depth: state.depth,
            };
            if let Err(err) = op.validate() {
                self.notify(NoticeKind::Warn, err);
                self.update_to_rev = Some(state);
                return;
            }
            if self.preview_data {
                self.notify(NoticeKind::Info, format!("预览：更新到版本 r{rev}"));
                self.update_to_rev = None;
            } else {
                ui.close_dialog(key);
                self.update_to_rev = Some(state);
                if self.start_op(op, PendingKind::UpdateToRevision { rev }) {
                    self.update_to_rev = None;
                }
            }
            ui.request_repaint();
            return;
        }
        self.update_to_rev = Some(state);
    }

    fn draw_cleanup_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.cleanup_dialog.take() else {
            return;
        };
        let key = "cleanup";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut cancel = false;
        let mut submit = false;
        let _ = ui
            .dialog(key)
            .w(560.0)
            .title("清理工作副本")
            .children(|ui| {
                ui.text("清理会移除工作副本中的锁、未完成的临时操作并恢复中断的事务。")
                    .text_size(14.0)
                    .text_color(color(palette.muted));
                ui.checkbox(
                    &mut state.vacuum_pristines,
                    "同时压缩原始副本（--vacuum-pristines）",
                );
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    if ui.button("开始清理").primary().clicked() {
                        submit = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if cancel || dismissed {
            ui.close_dialog(key);
            self.cleanup_dialog = None;
            ui.request_repaint();
            return;
        }
        if submit {
            if self.preview_data {
                self.notify(NoticeKind::Info, "预览：清理工作副本");
                self.cleanup_dialog = None;
            } else {
                ui.close_dialog(key);
                let wc = self.current_wc().unwrap_or_default();
                self.cleanup_dialog = Some(state.clone());
                if self.start_op(
                    SvnOp::Cleanup {
                        wc,
                        vacuum_pristines: state.vacuum_pristines,
                    },
                    PendingKind::Cleanup,
                ) {
                    self.cleanup_dialog = None;
                }
            }
            ui.request_repaint();
            return;
        }
        self.cleanup_dialog = Some(state);
    }

    fn draw_resolve_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.resolve_dialog.take() else {
            return;
        };
        let key = "resolve";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut cancel = false;
        let mut submit = false;
        let _ = ui.dialog(key).w(640.0).title("解决冲突").children(|ui| {
            ui.text(format!("发现 {} 个冲突条目：", state.paths.len()))
                .text_size(14.0)
                .text_color(color(palette.muted));
            ui.column()
                .w_fill()
                .max_h(140.0)
                .bg(color(palette.head_bg))
                .rounded(8.0)
                .p(8.0)
                .gap(2.0)
                .children(|ui| {
                    for path in &state.paths {
                        ui.text(path.as_str())
                            .mono()
                            .text_size(13.5)
                            .text_color(color(palette.text))
                            .truncate();
                    }
                });
            ui.text("选择处理方式")
                .text_size(13.5)
                .text_color(color(palette.muted));
            for (choice, label) in ConflictChoice::ALL {
                ui.radio(
                    &mut state.choice,
                    choice,
                    format!("{} · {}", choice.arg(), label),
                );
            }
            ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                if ui.button("取消").outline().clicked() {
                    cancel = true;
                }
                if ui.button("标记为已解决").primary().clicked() {
                    submit = true;
                }
            });
        });
        let dismissed = ui.dialog_dismissed(key);
        if cancel || dismissed {
            ui.close_dialog(key);
            self.resolve_dialog = None;
            ui.request_repaint();
            return;
        }
        if submit {
            if self.preview_data {
                self.notify(NoticeKind::Info, "预览：解决冲突");
                self.resolve_dialog = None;
            } else {
                ui.close_dialog(key);
                let wc = self.current_wc().unwrap_or_default();
                let count = state.paths.len();
                let op = SvnOp::Resolve {
                    wc,
                    paths: state.paths.clone(),
                    accept: state.choice,
                };
                self.resolve_dialog = Some(state);
                if self.start_op(op, PendingKind::Resolve { count }) {
                    self.resolve_dialog = None;
                }
            }
            ui.request_repaint();
            return;
        }
        self.resolve_dialog = Some(state);
    }

    fn draw_wc_change_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.wc_change.take() else {
            return;
        };
        let key = "wc_change";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut cancel = false;
        let mut submit = false;
        let _ = ui
            .dialog(key)
            .w(640.0)
            .title("切换 / 重定位工作副本")
            .children(|ui| {
                ui.row().w_fill().gap(8.0).children(|ui| {
                    ui.radio(&mut state.mode, WcChangeMode::Switch, "切换（Switch）");
                    ui.radio(
                        &mut state.mode,
                        WcChangeMode::Relocate,
                        "重定位（Relocate）",
                    );
                });
                match state.mode {
                    WcChangeMode::Switch => {
                        ui.text(
                            "把工作副本切换到同一仓库中的另一个分支或标签（保留本地未提交修改）。",
                        )
                        .text_size(13.5)
                        .text_color(color(palette.muted));
                        ui.text("目标地址")
                            .text_size(13.5)
                            .text_color(color(palette.muted));
                        let _ = ui
                            .text_input(&mut state.url)
                            .w_fill()
                            .aria_label("目标地址")
                            .placeholder("https://svn.example.com/repos/project/branches/feature")
                            .autofocus();
                    }
                    WcChangeMode::Relocate => {
                        ui.text("仓库整体搬迁后，只修改工作副本记录的仓库根地址，不下载新内容。")
                            .text_size(13.5)
                            .text_color(color(palette.muted));
                        ui.text("原地址")
                            .text_size(13.5)
                            .text_color(color(palette.muted));
                        let _ = ui
                            .text_input(&mut state.from)
                            .w_fill()
                            .aria_label("原地址")
                            .placeholder("https://old.example.com/repos");
                        ui.text("新地址")
                            .text_size(13.5)
                            .text_color(color(palette.muted));
                        let _ = ui
                            .text_input(&mut state.to)
                            .w_fill()
                            .aria_label("新地址")
                            .placeholder("https://new.example.com/repos");
                    }
                }
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    let label = match state.mode {
                        WcChangeMode::Switch => "执行切换",
                        WcChangeMode::Relocate => "执行重定位",
                    };
                    if ui.button(label).primary().clicked() {
                        submit = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if cancel || dismissed {
            ui.close_dialog(key);
            self.wc_change = None;
            ui.request_repaint();
            return;
        }
        if submit {
            let wc = self.current_wc().unwrap_or_default();
            let result = match state.mode {
                WcChangeMode::Switch => {
                    let url = state.url.trim().to_owned();
                    let op = SvnOp::Switch {
                        wc: wc.clone(),
                        url: url.clone(),
                    };
                    op.validate().map(|_| (op, PendingKind::Switch { url }))
                }
                WcChangeMode::Relocate => {
                    let from = state.from.trim().to_owned();
                    let to = state.to.trim().to_owned();
                    let op = SvnOp::Relocate {
                        wc,
                        from,
                        to: to.clone(),
                    };
                    op.validate()
                        .map(|_| (op, PendingKind::Relocate { scope: to }))
                }
            };
            match result {
                Err(err) => {
                    self.notify(NoticeKind::Warn, err);
                    self.wc_change = Some(state);
                    return;
                }
                Ok((op, _pending)) if self.preview_data => {
                    self.notify(NoticeKind::Info, format!("预览：{}", op.mode_label()));
                    self.wc_change = None;
                }
                Ok((op, pending)) => {
                    ui.close_dialog(key);
                    self.wc_change = Some(state);
                    if self.start_op(op, pending) {
                        self.wc_change = None;
                    }
                }
            }
            ui.request_repaint();
            return;
        }
        self.wc_change = Some(state);
    }

    fn draw_branch_tag_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.branch_tag.take() else {
            return;
        };
        let key = "branch_tag";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut cancel = false;
        let mut submit = false;
        let _ = ui
            .dialog(key)
            .w(680.0)
            .title("创建分支 / 标签")
            .children(|ui| {
                ui.text("在仓库内由源地址直接复制出新分支或标签（服务器端创建提交）。")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                ui.text("源地址")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                let _ = ui
                    .text_input(&mut state.from)
                    .w_fill()
                    .aria_label("源地址")
                    .placeholder("https://svn.example.com/repos/project/trunk");
                ui.text("目标地址")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                let _ = ui
                    .text_input(&mut state.to)
                    .w_fill()
                    .aria_label("目标地址")
                    .placeholder("https://svn.example.com/repos/project/branches/feature")
                    .autofocus();
                ui.text("提交说明")
                    .text_size(13.5)
                    .text_color(color(palette.muted));
                let _ = ui
                    .text_input(&mut state.message)
                    .w_fill()
                    .aria_label("分支提交说明")
                    .placeholder("创建分支/标签的说明");
                ui.checkbox(&mut state.switch_after, "创建后切换工作副本到新地址");
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    if ui.button("创建").primary().clicked() {
                        submit = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if cancel || dismissed {
            ui.close_dialog(key);
            self.branch_tag = None;
            ui.request_repaint();
            return;
        }
        if submit {
            let from = state.from.trim().to_owned();
            let to = state.to.trim().to_owned();
            let message = state.message.trim().to_owned();
            let op = SvnOp::BranchTag {
                from,
                to: to.clone(),
                message,
            };
            if let Err(err) = op.validate() {
                self.notify(NoticeKind::Warn, err);
                self.branch_tag = Some(state);
                return;
            }
            if self.preview_data {
                self.notify(NoticeKind::Info, "预览：创建分支/标签");
                self.branch_tag = None;
            } else {
                ui.close_dialog(key);
                let switch_after = state.switch_after;
                self.branch_tag = Some(state);
                if self.start_op(
                    op,
                    PendingKind::BranchTag {
                        url: to,
                        switch_after,
                    },
                ) {
                    self.branch_tag = None;
                }
            }
            ui.request_repaint();
            return;
        }
        self.branch_tag = Some(state);
    }

    fn draw_credentials_dialog(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let Some(mut state) = self.credentials.take() else {
            return;
        };
        let key = "credentials";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let palette = palette.clone();
        let auth_dir = self.auth_dir.display().to_string();
        let mut close = false;
        let mut refresh = false;
        let mut delete = false;
        let mut select: Option<usize> = None;
        let _ = ui
            .dialog(key)
            .w(780.0)
            .title("SVN 登录凭据")
            .children(|ui| {
                ui.text(format!("缓存目录: {auth_dir}"))
                    .text_sm()
                    .text_color(color(palette.muted))
                    .truncate();
                ui.text("选中后点“删除所选…”；删除后 svn 下次连接会重新询问用户名/密码")
                    .text_sm()
                    .text_color(color(palette.muted))
                    .truncate();
                ui.row()
                    .w_fill()
                    .h(28.0)
                    .px(8.0)
                    .items_center()
                    .children(|ui| {
                        ui.text("用户名")
                            .w(110.0)
                            .text_sm()
                            .text_color(color(palette.muted));
                        ui.text("凭据名称")
                            .w_fill()
                            .text_sm()
                            .text_color(color(palette.muted));
                        ui.text("缓存文件")
                            .w(130.0)
                            .text_sm()
                            .text_color(color(palette.muted));
                    });
                ui.column()
                    .w_fill()
                    .h(280.0)
                    .bg(color(palette.surface))
                    .border(1.0, color(palette.border))
                    .rounded(8.0)
                    .children(|ui| {
                        if state.items.is_empty() {
                            ui.container(Style::column().fill().p(10.0)).children(|ui| {
                                ui.text("（没有缓存的登录凭据）")
                                    .text_color(color(palette.muted));
                            });
                            return;
                        }
                        let items = state.items.clone();
                        let selected = state.selected;
                        let _ = ui
                            .list(items.len())
                            .row_height(32.0)
                            .fill()
                            .show(|ui, row| {
                                let item = &items[row];
                                let bg = if selected == Some(row) {
                                    palette.up_cur_bg
                                } else {
                                    palette.surface
                                };
                                let ((), resp) = ui
                                    .row()
                                    .w_fill()
                                    .h(32.0)
                                    .px(8.0)
                                    .items_center()
                                    .bg(color(bg))
                                    .children_with_response(|ui| {
                                        let user = if item.username.is_empty() {
                                            "（未记录）"
                                        } else {
                                            item.username.as_str()
                                        };
                                        ui.text(user)
                                            .w(110.0)
                                            .text_sm()
                                            .text_color(color(palette.text))
                                            .truncate();
                                        ui.text(item.name.as_str())
                                            .w_fill()
                                            .text_sm()
                                            .text_color(color(palette.text))
                                            .truncate();
                                        ui.text(item.file.as_str())
                                            .w(130.0)
                                            .mono()
                                            .text_size(13.5)
                                            .text_color(color(palette.muted))
                                            .truncate();
                                    });
                                if resp.clicked() {
                                    select = Some(row);
                                }
                            });
                    });
                let notice_color = if state.error {
                    palette.tree.deleted
                } else {
                    palette.muted
                };
                ui.text(state.notice.as_str())
                    .text_sm()
                    .text_color(color(notice_color))
                    .truncate();
                ui.row().w_fill().items_center().gap(8.0).children(|ui| {
                    if ui.button("刷新").outline().clicked() {
                        refresh = true;
                    }
                    ui.spacer();
                    if ui.button("关闭").outline().clicked() {
                        close = true;
                    }
                    if ui
                        .button("删除所选…")
                        .danger()
                        .disabled(state.selected.is_none())
                        .clicked()
                    {
                        delete = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if let Some(idx) = select {
            state.selected = Some(idx);
            state.error = false;
        }
        if refresh {
            state.items = list_credentials(&self.auth_dir);
            if state.selected.is_some_and(|idx| idx >= state.items.len()) {
                state.selected = None;
            }
            state.notice = format!("已刷新（{} 条缓存凭据）", state.items.len());
            state.error = false;
            ui.request_repaint();
        }
        if delete
            && let Some(index) = state.selected
            && let Some(item) = state.items.get(index).cloned()
        {
            let count = 1;
            let body = format!(
                "将删除以下 {count} 条缓存的登录凭据：\n{}\n\n删除后 svn 下次连接会重新询问用户名/密码。",
                item.name
            );
            self.credentials = Some(state);
            self.confirm = Some(ConfirmDialog {
                action: ConfirmAction::DeleteCredentials {
                    paths: vec![item.path],
                },
                title: "删除登录凭据".into(),
                body,
                ok_text: "确认删除".into(),
                danger: true,
            });
            ui.request_repaint();
            return;
        }
        if close || dismissed {
            ui.close_dialog(key);
            self.credentials = None;
            ui.request_repaint();
            return;
        }
        self.credentials = Some(state);
        if select.is_some() || refresh {
            ui.request_repaint();
        }
    }

    /// 真实模式的确认对话框（提交/还原/删除）。
    fn draw_real_confirm_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(confirm) = self.confirm.clone() else {
            return;
        };
        let key = "confirm_action";
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let palette = self.current_palette();
        let mut ok = false;
        let mut cancel = false;
        let _ = ui
            .dialog(key)
            .w(620.0)
            .title(confirm.title.as_str())
            .children(|ui| {
                ui.scroll()
                    .w_fill()
                    .max_h(220.0)
                    .bg(color(palette.surface))
                    .border(1.0, color(palette.border))
                    .rounded(8.0)
                    .p(8.0)
                    .gap(2.0)
                    .children(|ui| {
                        for line in confirm.body.lines() {
                            ui.text(line)
                                .text_size(15.0)
                                .text_color(color(palette.text));
                        }
                    });
                ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    let button = ui.button(confirm.ok_text.as_str());
                    let button = if confirm.danger {
                        button.danger()
                    } else {
                        button.primary()
                    };
                    if button.clicked() {
                        ok = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(key);
        if ok || cancel || dismissed {
            ui.close_dialog(key);
            let dialog = self.confirm.take();
            if ok {
                if let Some(dialog) = dialog {
                    self.execute_confirm(dialog.action);
                }
            } else {
                self.status_text = "已取消操作".into();
            }
            ui.request_repaint();
        }
    }

    /// 认证 / 证书弹窗（窗口内模态，后台任务等待答复）。
    fn draw_ask_dialog(&mut self, ui: &mut Ui<'_>) {
        if self.close_ask_dialog {
            ui.close_dialog("ask_auth");
            ui.close_dialog("ask_cert");
            self.close_ask_dialog = false;
        }
        let Some(ask) = self.ask.clone() else {
            return;
        };
        let palette = self.current_palette();
        let (key, title) = match &ask {
            AskDialog::Auth { .. } => ("ask_auth", "需要 SVN 身份验证"),
            AskDialog::Cert { .. } => ("ask_cert", "需要信任服务器证书"),
        };
        if !ui.is_dialog_open(key) {
            ui.open_dialog(key);
        }
        let mut ok = false;
        let mut cancel = false;
        match &ask {
            AskDialog::Auth { message } => {
                let details = tail_message(message, 6);
                let _ = ui.dialog(key).w(580.0).title(title).children(|ui| {
                    ui.scroll()
                        .w_fill()
                        .max_h(150.0)
                        .bg(color(palette.surface))
                        .border(1.0, color(palette.border))
                        .rounded(8.0)
                        .p(8.0)
                        .gap(2.0)
                        .children(|ui| {
                            for line in details.lines() {
                                ui.text(line)
                                    .mono()
                                    .text_size(14.0)
                                    .text_color(color(palette.muted))
                                    .truncate();
                            }
                        });
                    ui.text("用户名").text_sm().text_color(color(palette.muted));
                    let _ = ui
                        .text_input(&mut self.auth_username)
                        .w_fill()
                        .aria_label("用户名")
                        .autofocus();
                    ui.text("密码").text_sm().text_color(color(palette.muted));
                    let _ = ui
                        .text_input(&mut self.auth_password)
                        .w_fill()
                        .aria_label("密码")
                        .password()
                        .revealable();
                    ui.checkbox(
                        &mut self.auth_remember,
                        "让 svn 记住密码（明文缓存在 ~/.subversion）",
                    );
                    ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                        if ui.button("取消").outline().clicked() {
                            cancel = true;
                        }
                        if ui.button("确定").primary().clicked() {
                            ok = true;
                        }
                    });
                });
            }
            AskDialog::Cert { message } => {
                let details = tail_message(message, 6);
                let _ = ui.dialog(key).w(580.0).title(title).children(|ui| {
                    ui.text("服务器的 SSL 证书无法通过校验：")
                        .text_color(color(palette.text));
                    ui.scroll()
                        .w_fill()
                        .max_h(150.0)
                        .bg(color(palette.surface))
                        .border(1.0, color(palette.border))
                        .rounded(8.0)
                        .p(8.0)
                        .gap(2.0)
                        .children(|ui| {
                            for line in details.lines() {
                                ui.text(line)
                                    .mono()
                                    .text_size(14.0)
                                    .text_color(color(palette.muted))
                                    .truncate();
                            }
                        });
                    ui.checkbox(&mut self.cert_remember, "记住此选择（后续自动信任）");
                    ui.row().w_fill().justify_end().gap(8.0).children(|ui| {
                        if ui.button("取消").outline().clicked() {
                            cancel = true;
                        }
                        if ui.button("信任并重试").primary().clicked() {
                            ok = true;
                        }
                    });
                });
            }
        }
        let dismissed = ui.dialog_dismissed(key);
        if ok || cancel || dismissed {
            ui.close_dialog(key);
            let ask = self.ask.take();
            if ok {
                match ask {
                    Some(AskDialog::Auth { .. }) => {
                        let username = self.auth_username.trim().to_owned();
                        let password = std::mem::take(&mut self.auth_password);
                        let remember = self.auth_remember;
                        let _ = self.hub.respond(Reply::Auth {
                            username,
                            password,
                            remember,
                        });
                        self.append_log(LogKind::Info, "已提交 SVN 身份验证信息（密码不写入日志）");
                        self.status_text = "运行中：继续验证…".into();
                    }
                    Some(AskDialog::Cert { .. }) => {
                        if self.cert_remember {
                            self.trust_cert = true;
                            self.persist_trust();
                            self.hub.set_trust_server_cert(true);
                        }
                        let _ = self.hub.respond(Reply::Cert { accept: true });
                        self.append_log(LogKind::Info, "已信任服务器证书并重试");
                        self.status_text = "运行中：继续验证…".into();
                    }
                    None => {}
                }
            } else {
                self.auth_password.clear();
                let _ = self.hub.respond(Reply::Cancel);
                self.append_log(LogKind::Info, "已取消身份验证/证书确认");
                self.status_text = "正在取消任务…".into();
            }
            ui.request_repaint();
        }
    }

    fn handle_list_keys(&mut self, ui: &mut Ui<'_>) {
        if self.commit_dialog_open
            || self.confirm.is_some()
            || self.ask.is_some()
            || self.checkout.is_some()
            || self.cat.is_some()
            || self.log_view.is_some()
            || self.diff_view.is_some()
            || self.diff_ask.is_some()
            || self.credentials.is_some()
            || self.update_to_rev.is_some()
            || self.cleanup_dialog.is_some()
            || self.resolve_dialog.is_some()
            || self.wc_change.is_some()
            || self.branch_tag.is_some()
            || self.workspace_dialog.is_some()
            || self.command_palette.is_some()
            || self.browser_open
            || self.changes.is_empty()
        {
            return;
        }
        let extend = ui.input().shift;
        let page = 10_isize;
        let mut moved: Option<usize> = None;

        if ui.key_pressed(Key::Down) {
            moved = self.changes.move_cursor(1, false, false, extend);
        } else if ui.key_pressed(Key::Up) {
            moved = self.changes.move_cursor(-1, false, false, extend);
        } else if ui.key_pressed(Key::PageDown) {
            moved = self.changes.move_cursor(page, false, false, extend);
        } else if ui.key_pressed(Key::PageUp) {
            moved = self.changes.move_cursor(-page, false, false, extend);
        } else if ui.key_pressed(Key::Home) {
            moved = self.changes.move_cursor(0, true, false, extend);
        } else if ui.key_pressed(Key::End) {
            moved = self.changes.move_cursor(0, false, true, extend);
        } else if ui.key_pressed(Key::Space) {
            self.changes.toggle_space();
            ui.clear_focus();
        } else if ui.shortcut_pressed(Shortcut::command('a')) {
            self.changes.select_all();
            ui.clear_focus();
        }

        if let Some(row) = moved {
            ui.clear_focus();
            if let Some(list) = self.last_list_response {
                ui.scroll_to_row(&list, row);
            }
        }
    }

    fn draw_status_bar(&mut self, ui: &mut Ui<'_>, palette: &Palette) {
        let toast = self.toast.clone();
        ui.row()
            .w_fill()
            .h(36.0)
            .px(12.0)
            .gap(8.0)
            .items_center()
            .bg(color(palette.frame_bg))
            .children(|ui| {
                let dot_color = toast
                    .as_ref()
                    .map_or(palette.muted, |(_, kind)| notice_color(*kind, palette));
                ui.canvas(8.0, 8.0).paint(move |p| {
                    p.rounded(Rect::new(0.0, 0.0, 8.0, 8.0), 4.0, color(dot_color));
                });
                ui.text(&self.status_text)
                    .text_size(13.5)
                    .text_color(color(palette.muted))
                    .truncate();
                ui.spacer();
                if let Some((message, kind)) = &toast {
                    let notice_rgb = notice_color(*kind, palette);
                    let palette_bg = palette.head_bg;
                    ui.row()
                        .h(22.0)
                        .px(8.0)
                        .gap(5.0)
                        .items_center()
                        .bg(color(palette_bg))
                        .rounded(6.0)
                        .children(|ui| {
                            ui.icon(match kind {
                                NoticeKind::Ok => IconName::Check,
                                NoticeKind::Warn => IconName::Warning,
                                NoticeKind::Error => IconName::Error,
                                NoticeKind::Info => IconName::Info,
                            })
                            .size(12.0)
                            .text_color(color(notice_rgb));
                            ui.text(message.as_str())
                                .text_size(13.5)
                                .text_color(color(notice_rgb))
                                .truncate();
                        });
                }
                if ui
                    .button("取消任务")
                    .icon(IconName::Close)
                    .outline()
                    .small()
                    .disabled(!self.busy_hint())
                    .clicked()
                {
                    self.on_cancel_clicked();
                }
            });
    }

    fn busy_hint(&self) -> bool {
        if self.preview_data {
            false
        } else {
            self.hub.is_busy()
        }
    }
}

impl App for WorkbenchApp {
    fn update(&mut self, app: &mut cpui::AppControl<'_>) {
        if !self.first_update_seen {
            self.first_update_seen = true;
            if self.trace_startup {
                eprintln!(
                    "SVNWB_FIRST_UPDATE_MS={:.2}",
                    self.started_at.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
        // 与默认实现一致：最后一个窗口关闭后退出。
        if app.windows().is_empty() {
            app.quit();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.first_frame_seen {
            self.first_frame_seen = true;
            if self.trace_startup {
                eprintln!(
                    "SVNWB_FIRST_FRAME_MS={:.2}",
                    self.started_at.elapsed().as_secs_f64() * 1000.0
                );
            }
        }

        // 先收取后台任务与浏览事件（日志 / 认证证书请求 / 完成 / 目录 / 文件内容），再绘制本帧。
        self.drain_hub_events();
        self.drain_browser_events();
        self.handle_file_dialogs(ui);
        if let Some(action) = self.pending_theme.take() {
            self.commit_theme_action(ui, action);
        }

        let initial_palette = self.current_palette();
        let any_modal = self.commit_dialog_open
            || self.confirm.is_some()
            || self.ask.is_some()
            || self.checkout.is_some()
            || self.cat.is_some()
            || self.log_view.is_some()
            || self.diff_view.is_some()
            || self.diff_ask.is_some()
            || self.credentials.is_some()
            || self.update_to_rev.is_some()
            || self.cleanup_dialog.is_some()
            || self.resolve_dialog.is_some()
            || self.wc_change.is_some()
            || self.branch_tag.is_some()
            || self.workspace_dialog.is_some();
        if !any_modal
            && self.command_palette.is_none()
            && ui.shortcut_pressed(Shortcut::command('k'))
        {
            self.open_command_palette();
        }
        ui.column()
            .fill()
            .bg(color(initial_palette.frame_bg))
            .children(|ui| {
                let palette = self.current_palette();
                if let Some(action) = self.draw_top_bar(ui, &palette) {
                    self.queue_theme_action(ui, action);
                }
                ui.row()
                    .w_fill()
                    .h_fill()
                    .px(10.0)
                    .pb(6.0)
                    .gap(10.0)
                    .children(|ui| {
                        self.draw_sidebar(ui, &palette);
                        ui.column()
                            .w_fill()
                            .h_fill()
                            .bg(color(palette.card_bg))
                            .border(1.0, color(palette.border))
                            .rounded(12.0)
                            .children(|ui| {
                                ui.column()
                                    .w_fill()
                                    .h_fill()
                                    .p(14.0)
                                    .gap(10.0)
                                    .children(|ui| {
                                        if self.browser_open {
                                            self.draw_repo_browser(ui, &palette);
                                        } else {
                                            self.draw_workspace(ui, &palette);
                                        }
                                    });
                            });
                    });
                self.draw_ask_dialog(ui);
                self.draw_checkout_dialog(ui, &palette);
                self.draw_cat_dialog(ui);
                self.draw_diff_ask_dialog(ui);
                self.draw_log_dialog(ui);
                self.draw_diff_dialog(ui);
                self.draw_credentials_dialog(ui, &palette);
                self.draw_update_to_revision_dialog(ui, &palette);
                self.draw_cleanup_dialog(ui, &palette);
                self.draw_resolve_dialog(ui, &palette);
                self.draw_wc_change_dialog(ui, &palette);
                self.draw_branch_tag_dialog(ui, &palette);
                self.draw_workspace_dialog(ui, &palette);
                self.draw_command_palette(ui);
                self.draw_real_confirm_dialog(ui);
                self.draw_commit_dialog(ui);
                self.handle_list_keys(ui);
                self.draw_status_bar(ui, &palette);
            });

        // 启动后的首次反查放在首帧绘制之后，不拖慢冷启动。
        if self.startup_pending {
            self.startup_pending = false;
            self.startup_refresh();
        }
        if !self.preview_data
            && (self.hub.is_busy()
                || self.pending.is_some()
                || self.ask.is_some()
                || self.browser_pending > 0
                || self.browser.is_busy())
        {
            // 后台任务运行期间每 50ms 唤醒一次界面收取事件（空闲时不重绘）。
            ui.request_repaint_after(Duration::from_millis(50));
        }

        if self.bench_quit {
            ui.quit();
        }
    }
}

/// 构建启动选项（字体、应用标识、窗口尺寸、初始主题、中文内置文案）。
pub fn options(theme: Theme) -> Options {
    Options::new(WINDOW_TITLE)
        .size(WINDOW_WIDTH, WINDOW_HEIGHT)
        .min_size(780.0, 560.0)
        .app_id(APP_ID)
        .icon(app_icon())
        .locale(Locale::zh_cn())
        .themes(theme, theme)
        .mono_font(cpui::FontSpec::Name("Noto Sans Mono CJK SC".into()))
        .mono_font(cpui::FontSpec::Name("Sarasa Mono SC".into()))
        .mono_font(cpui::FontSpec::Name("WenQuanYi Zen Hei Mono".into()))
        .mono_font(cpui::FontSpec::Name("DejaVu Sans Mono".into()))
        .mono_font(cpui::FontSpec::Name("Noto Sans Mono".into()))
        .mono_font(cpui::FontSpec::Name("Liberation Mono".into()))
}

fn normalize_wc_key(path: &str) -> String {
    let mut trimmed = path.trim().to_owned();
    while trimmed.len() > 1 && trimmed.ends_with('/') {
        trimmed.pop();
    }
    trimmed
}

fn wc_basename(path: &str) -> String {
    let key = normalize_wc_key(path);
    if key.is_empty() {
        return "工作副本".to_owned();
    }
    Path::new(&key)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or(key)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn wc_display_labels(paths: &[String]) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let bases: Vec<String> = paths.iter().map(|p| wc_basename(p)).collect();
    for base in &bases {
        *counts.entry(base.clone()).or_insert(0) += 1;
    }
    paths
        .iter()
        .zip(bases)
        .map(|(path, base)| {
            if counts.get(&base).copied().unwrap_or(0) > 1 {
                let key = normalize_wc_key(path);
                let parent = Path::new(&key)
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !parent.is_empty() {
                    return format!("{base} · {parent}");
                }
            }
            base
        })
        .collect()
}

/// meld 显示用简短文件名（只取路径最后一段，避免整条路径/长标题占满窗口）。
fn meld_file_name(path: &str) -> String {
    let base = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(path);
    let decoded = decode_svn_url(base);
    if decoded.is_empty() {
        path.to_owned()
    } else {
        decoded
    }
}

/// 临时对比文件的安全短文件名：只保留文件名本体并限制长度。
fn temp_file_basename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or("file");
    let safe = svnwb_core::urlutil::safe_filename(base);
    if safe.chars().count() > 48 {
        safe.chars().take(48).collect()
    } else {
        safe
    }
}

/// 构造带左右标签的 meld 文件对比命令，明确标出旧版/新版。
fn meld_command(
    left: &std::path::Path,
    right: &std::path::Path,
    left_label: &str,
    right_label: &str,
) -> std::process::Command {
    let mut command = std::process::Command::new("meld");
    command
        .arg("--label")
        .arg(left_label)
        .arg("--label")
        .arg(right_label)
        .arg(left)
        .arg(right)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    command
}

/// 内嵌窗口/任务栏图标（128×128 PNG，同一套图标也用于桌面文件与打包产物）。
fn app_icon() -> cpui::Bitmap {
    cpui::Bitmap::from_png(include_bytes!("../../../assets/svnworkbench-128.png"))
        .expect("embedded application icon is a valid PNG")
}

fn notice_color(kind: NoticeKind, palette: &Palette) -> Rgb {
    match kind {
        NoticeKind::Ok => palette.tree.added,
        NoticeKind::Warn => palette.tree.conflicted,
        NoticeKind::Error => palette.tree.deleted,
        NoticeKind::Info => palette.log.info,
    }
}

fn log_color(kind: LogKind, palette: &Palette) -> Color {
    let rgb = match kind {
        LogKind::Cmd => palette.log.cmd,
        LogKind::Ok => palette.log.ok,
        LogKind::Err => palette.log.err,
        LogKind::Warn => palette.log.warn,
        LogKind::Info => palette.log.info,
        LogKind::Phase => palette.text,
    };
    color(rgb)
}

fn resolve_wc_path(input: &str) -> PathBuf {
    let trimmed = input.trim();
    if (trimmed == "~" || trimmed.starts_with("~/"))
        && let Ok(home) = std::env::var("HOME")
    {
        let rest = trimmed.strip_prefix("~/").unwrap_or("");
        if rest.is_empty() {
            return PathBuf::from(home);
        }
        return PathBuf::from(home).join(rest);
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

fn initial_log_lines() -> Vec<LogLine> {
    vec![
        LogLine {
            text: "SVNWorkBench 阶段 3 · 工作副本页".into(),
            kind: LogKind::Phase,
        },
        LogLine {
            text: "$ svn --version --quiet   # 命令层已就绪，按需调用系统 svn".into(),
            kind: LogKind::Cmd,
        },
        LogLine {
            text: "启动后自动反查工作副本地址，再刷新本地改动".into(),
            kind: LogKind::Info,
        },
        LogLine {
            text: "运行 SVN 命令时运行日志自动展开，完成后自动折叠".into(),
            kind: LogKind::Info,
        },
    ]
}

/// 取文本末尾若干非空行（认证/证书弹窗展示 svn 错误摘要）。
fn first_line(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn short_url(url: &str) -> String {
    let tail = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
    let decoded = decode_svn_url(tail);
    if decoded.is_empty() {
        url.to_owned()
    } else {
        decoded
    }
}

fn tail_message(message: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() <= max_lines {
        lines.join("\n")
    } else {
        lines[lines.len() - max_lines..].join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use svnwb_core::status::ItemStatus;

    #[test]
    fn notice_color_keeps_semantics_across_themes() {
        let light = svnwb_core::theme::palette_for("晴昼");
        assert_eq!(notice_color(NoticeKind::Ok, &light), light.tree.added);
        assert_eq!(notice_color(NoticeKind::Error, &light), light.tree.deleted);
        let dark = svnwb_core::theme::palette_for("夜航");
        assert_ne!(notice_color(NoticeKind::Ok, &dark), light.tree.added);
        assert_ne!(notice_color(NoticeKind::Error, &dark), light.tree.deleted);
    }

    #[test]
    fn log_colors_follow_palette() {
        let p = svnwb_core::theme::palette_for("晴昼");
        assert_eq!(log_color(LogKind::Cmd, &p), color(p.log.cmd));
        assert_eq!(log_color(LogKind::Warn, &p), color(p.log.warn));
    }

    #[test]
    fn sample_data_covers_all_primary_statuses() {
        let items = sample_changes();
        let statuses: Vec<ItemStatus> = items.iter().map(|i| i.status).collect();
        assert!(statuses.contains(&ItemStatus::Modified));
        assert!(statuses.contains(&ItemStatus::Added));
        assert!(statuses.contains(&ItemStatus::Deleted));
        assert!(statuses.contains(&ItemStatus::Conflicted));
        assert!(statuses.contains(&ItemStatus::Missing));
        assert!(statuses.contains(&ItemStatus::Unversioned));
        assert!(statuses.contains(&ItemStatus::Ignored));
        assert_eq!(items.last().unwrap().status, ItemStatus::Unversioned);
    }

    #[test]
    fn font_stack_prefers_cjk_mono_then_fallbacks() {
        // options() 在无显示环境下也能构造；这里只验证配置值不依赖图形初始化。
        let p = svnwb_core::theme::palette_for("晴昼");
        let opts = options(cpui_theme(&p));
        assert_eq!(opts.title, "SVNWorkBench");
        assert_eq!(opts.app_id.as_deref(), Some(APP_ID));
        assert_eq!(opts.icon.as_ref().map(|icon| icon.size()), Some((128, 128)));
        assert!(opts.fonts.mono.len() >= 4);
    }

    #[test]
    fn app_icon_is_embedded_128px_png() {
        assert_eq!(app_icon().size(), (128, 128));
    }

    #[test]
    fn meld_labels_identify_old_and_new_and_temp_name_is_short() {
        let args: Vec<String> = meld_command(
            std::path::Path::new("/tmp/old-a.txt"),
            std::path::Path::new("/tmp/new-a.txt"),
            "旧版（BASE）· a.txt",
            "新版（本地）· a.txt",
        )
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert_eq!(
            args,
            vec![
                "--label",
                "旧版（BASE）· a.txt",
                "--label",
                "新版（本地）· a.txt",
                "/tmp/old-a.txt",
                "/tmp/new-a.txt",
            ]
        );
        assert_eq!(temp_file_basename("crates/svnwb-app/src/app.rs"), "app.rs");
        let long = format!("{}.txt", "非常长的文件名".repeat(20));
        assert!(temp_file_basename(&long).chars().count() <= 48);
    }

    #[test]
    fn diff_mode_labels_are_chinese() {
        assert_eq!(DiffMode::Ask.label(), "每次询问");
        assert_eq!(DiffMode::Meld.label(), "meld");
        assert_eq!(DiffMode::Builtin.label(), "内置窗口");
    }
}
