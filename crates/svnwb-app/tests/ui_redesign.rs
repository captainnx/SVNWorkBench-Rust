//! 重构后的界面：侧栏导航、图标、命令面板与工作流弹窗（无窗口 UI）。

use std::path::Path;
use std::time::{Duration, Instant};

use cpui::Color;
use cpui_test::{Harness, Role, Setup};
use svnwb_app::WorkbenchApp;
use svnwb_app::theme_registry::ThemeRegistry;

fn preview_app(wc: Option<String>) -> WorkbenchApp {
    let registry = ThemeRegistry::load_from_dir(Path::new("/nonexistent-svnwb-themes-for-tests"));
    WorkbenchApp::with_registry(Instant::now(), wc, registry, String::new())
}

fn harness(app: WorkbenchApp) -> Harness<WorkbenchApp> {
    let setup = Setup::new().size(1120, 780).theme(app.initial_theme());
    Harness::with(setup, app)
}

fn settle_ms(harness: &mut Harness<WorkbenchApp>, ms: u64) {
    harness.advance(Duration::from_millis(ms));
}

#[test]
fn shell_exposes_sidebar_icons_and_theme_tokens() {
    let mut h = harness(preview_app(None));
    h.frame();
    // 晴昼 CPUI 主题令牌
    let theme = h.ctx.theme();
    assert_eq!(theme.background, Color::hex(0xe9ebef));
    assert_eq!(theme.surface, Color::hex(0xffffff));
    assert_eq!(theme.accent, Color::hex(0x2b66d2));
    assert_eq!(theme.radius_lg, 12.0);
    assert!(h.app.initial_theme().motion > 0.0);
    // 字体整体放大：正文 15px、小号 13px，避免小字号发虚。
    assert!(theme.font_size >= 15.0, "body font {}", theme.font_size);
    assert!(
        theme.font_size_sm >= 13.0,
        "small font {}",
        theme.font_size_sm
    );
    assert!(
        theme.control_height >= 32.0,
        "control height {}",
        theme.control_height
    );

    for name in [
        "工作副本",
        "仓库浏览",
        "显示日志",
        "更新",
        "添加",
        "还原",
        "删除",
        "刷新",
        "命令面板",
        "主题 · 晴昼",
        "账号管理",
        "更多操作",
        "工作副本设置",
    ] {
        assert!(
            h.find(Role::Button, name).is_some(),
            "缺少侧栏/顶栏入口: {name}"
        );
    }
    assert!(h.find(Role::CheckBox, "信任自签名证书").is_some());
    assert!(h.find(Role::Button, "提交").is_some());
    assert!(h.find(Role::TextInput, "提交说明").is_some());
    assert!(h.find(Role::Button, "日志文件").is_none());
    assert!(h.find(Role::Button, "快速勾选").is_some());
    assert!(h.find(Role::Button, "添加工作副本").is_some());
}

#[test]
fn sidebar_and_topbar_switch_and_remove_multiple_working_copies() {
    let app = preview_app(Some("/tmp/team-a/trunk".into())).with_saved_wc_paths(vec![
        "/tmp/team-a/trunk".into(),
        "/tmp/team-b/trunk".into(),
        "/tmp/docs-repo".into(),
    ]);
    let mut h = harness(app);
    h.frame();

    // 同名目录自动附带父目录名区分，便于识别多个 trunk 工作副本
    assert!(h.find(Role::Button, "trunk · team-a").is_some());
    assert!(h.find(Role::Button, "trunk · team-b").is_some());
    assert!(h.find(Role::Button, "docs-repo").is_some());

    // 点击侧栏条目切换到另一个工作副本
    h.click(Role::Button, "docs-repo");
    h.frame();
    assert_eq!(h.app.wc_path(), "/tmp/docs-repo");

    // 顶栏切换器显示当前工作副本与总数，可下拉切换回第一个工作副本
    h.click(Role::Button, "docs-repo (3)");
    settle_ms(&mut h, 160);
    assert!(h.find(Role::MenuItem, "添加工作副本…").is_some());
    h.click(Role::MenuItem, "trunk · team-b  ·  /tmp/team-b/trunk");
    h.frame();
    assert_eq!(h.app.wc_path(), "/tmp/team-b/trunk");

    // 移除当前激活的工作副本后自动切到剩余列表中的第一项
    h.click(Role::Button, "移除工作副本 trunk · team-b");
    h.frame();
    assert_eq!(h.app.saved_wc_paths().len(), 2);
    assert_eq!(h.app.wc_path(), "/tmp/team-a/trunk");
}

#[test]
fn commit_composer_aligns_input_and_button_on_same_line() {
    let mut h = harness(preview_app(None));
    h.frame();
    let input = h.get(Role::TextInput, "提交说明").rect();
    let button = h.get(Role::Button, "提交").rect();
    let input_center_y = input.y + input.h / 2.0;
    let button_center_y = button.y + button.h / 2.0;
    assert!(
        (input_center_y - button_center_y).abs() <= 1.0,
        "提交说明输入框和提交按钮应在同一水平线: input={input:?} button={button:?}"
    );
}

#[test]
fn command_palette_filters_and_opens_workspace_settings() {
    let mut h = harness(preview_app(None));
    h.frame();
    h.click(Role::Button, "命令面板");
    settle_ms(&mut h, 160);
    assert!(h.app.command_palette_open());
    let palette = h.find(Role::Dialog, "命令面板").unwrap();
    assert!(
        palette.rect().w >= 620.0,
        "命令面板应加宽，实际 {}",
        palette.rect().w
    );
    let input = h.get(Role::TextInput, "搜索命令").center();
    h.click_at(input);
    h.type_text("工作副本");
    settle_ms(&mut h, 80);
    assert!(h.find(Role::Label, "工作副本与仓库设置…").is_some());
    let row = h.get(Role::Label, "工作副本与仓库设置…").center();
    h.click_at(row);
    settle_ms(&mut h, 160);
    assert!(!h.app.command_palette_open());
    assert_eq!(h.app.workflow_dialog_open(), Some("workspace"));
    let workspace = h.find(Role::Dialog, "工作副本与仓库").unwrap();
    assert!(
        workspace.rect().w >= 600.0,
        "工作副本弹窗应加宽，实际 {}",
        workspace.rect().w
    );
    assert!(h.find(Role::TextInput, "工作副本").is_some());
    assert!(h.find(Role::TextInput, "SVN 地址").is_some());

    // 不存在的目录：保持弹窗并给出警告
    let f = h.get(Role::TextInput, "工作副本").center();
    h.click_at(f);
    h.type_text("/definitely/not/here/svnwb");
    h.click(Role::Button, "保存并刷新");
    h.frame();
    assert_eq!(h.app.workflow_dialog_open(), Some("workspace"));
    assert_eq!(
        h.app.toast_text(),
        Some("工作副本目录不存在: /definitely/not/here/svnwb")
    );
    h.click(Role::Button, "取消");
    settle_ms(&mut h, 120);
    assert_eq!(h.app.workflow_dialog_open(), None);
}

#[test]
fn overflow_menu_and_command_palette_open_workflow_dialogs_in_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(preview_app(Some(tmp.path().display().to_string())));
    h.frame();

    // 顶栏“更多操作”菜单
    h.click(Role::Button, "更多操作");
    settle_ms(&mut h, 160);
    for item in [
        "更新到版本…",
        "切换 / 重定位…",
        "创建分支 / 标签…",
        "清理工作副本…",
        "解决冲突…",
        "工作副本与仓库设置…",
    ] {
        assert!(h.find(Role::MenuItem, item).is_some(), "缺少菜单项: {item}");
    }
    assert!(h.find(Role::MenuItem, "日志文件位置").is_none());
    h.click(Role::MenuItem, "更新到版本…");
    settle_ms(&mut h, 160);
    assert_eq!(h.app.workflow_dialog_open(), Some("update_to_rev"));
    let update = h.find(Role::Dialog, "更新到版本").unwrap();
    assert!(
        update.rect().w >= 540.0,
        "更新到版本弹窗应加宽，实际 {}",
        update.rect().w
    );
    h.click(Role::Button, "取消");
    settle_ms(&mut h, 120);
    assert_eq!(h.app.workflow_dialog_open(), None);

    // 命令面板打开“清理工作副本”
    h.click(Role::Button, "命令面板");
    settle_ms(&mut h, 160);
    let input = h.get(Role::TextInput, "搜索命令").center();
    h.click_at(input);
    h.type_text("清理");
    settle_ms(&mut h, 60);
    let row = h.get(Role::Label, "清理工作副本…").center();
    h.click_at(row);
    settle_ms(&mut h, 160);
    assert_eq!(h.app.workflow_dialog_open(), Some("cleanup"));
    let cleanup = h.find(Role::Dialog, "清理工作副本").unwrap();
    assert!(
        cleanup.rect().w >= 540.0,
        "清理弹窗应加宽，实际 {}",
        cleanup.rect().w
    );
    assert!(
        h.find(Role::CheckBox, "同时压缩原始副本（--vacuum-pristines）")
            .is_some()
    );
    h.click(Role::Button, "取消");
    settle_ms(&mut h, 120);

    // 切换 / 重定位弹窗：切换模式与重定位模式字段
    h.click(Role::Button, "更多操作");
    settle_ms(&mut h, 160);
    h.click(Role::MenuItem, "切换 / 重定位…");
    settle_ms(&mut h, 160);
    assert_eq!(h.app.workflow_dialog_open(), Some("wc_change"));
    let wc_change = h.find(Role::Dialog, "切换 / 重定位工作副本").unwrap();
    assert!(
        wc_change.rect().w >= 620.0,
        "切换/重定位弹窗应加宽，实际 {}",
        wc_change.rect().w
    );
    assert!(h.find(Role::TextInput, "目标地址").is_some());
    assert!(h.find(Role::Button, "执行切换").is_some());
    h.click(Role::Button, "取消");
    settle_ms(&mut h, 120);

    assert_eq!(h.app.workflow_dialog_open(), None);
}

#[test]
fn dark_theme_switches_tokens() {
    let mut h = harness(preview_app(None));
    h.frame();
    h.click(Role::Button, "主题 · 晴昼");
    settle_ms(&mut h, 160);
    h.click(Role::MenuItem, "夜航");
    h.settle();
    assert_eq!(h.app.theme_name(), "夜航");
    let theme = h.ctx.theme();
    assert!(theme.is_dark());
    assert_eq!(theme.background, Color::hex(0x15171c));
    assert_eq!(theme.surface, Color::hex(0x23272e));
    assert_eq!(theme.accent, Color::hex(0x3d6fc4));
}

#[test]
fn file_icons_are_used_and_testable() {
    // 确保示例中的多类型文件不会让界面缺少图标映射
    let names = ["a.rs", "b.png", "c.tar.gz", "d.md", "e.json", "f.txt"];
    for name in names {
        let _ = svnwb_app::icons::file_icon(name, false);
    }
    assert_eq!(
        svnwb_app::icons::file_icon("folder", true),
        cpui::IconName::Folder
    );
}

#[test]
fn quick_check_menu_bulk_and_by_status_actions() {
    let mut h = harness(preview_app(None));
    h.frame();
    // 全部勾选
    h.click(Role::Button, "快速勾选");
    settle_ms(&mut h, 160);
    assert!(h.find(Role::MenuItem, "全部勾选").is_some());
    assert!(h.find(Role::MenuItem, "反选").is_some());
    assert!(h.find(Role::MenuItem, "按状态勾选").is_some());
    h.click(Role::MenuItem, "全部勾选");
    settle_ms(&mut h, 60);
    assert_eq!(
        h.app.change_list().checked_count(),
        h.app.change_list().len()
    );

    // 全部取消
    h.click(Role::Button, "快速勾选");
    settle_ms(&mut h, 160);
    h.click(Role::MenuItem, "全部取消");
    settle_ms(&mut h, 60);
    assert_eq!(h.app.change_list().checked_count(), 0);

    // 按状态勾选：未版本控制
    let unversioned_label = format!(
        "勾选未版本控制（{} 项）",
        h.app
            .change_list()
            .items()
            .iter()
            .filter(|item| item.status == svnwb_core::status::ItemStatus::Unversioned)
            .count()
    );
    h.click(Role::Button, "快速勾选");
    settle_ms(&mut h, 160);
    h.click(Role::MenuItem, unversioned_label.as_str());
    settle_ms(&mut h, 60);
    let checked = h.app.change_list().checked_paths();
    assert!(!checked.is_empty());
    assert!(
        checked.iter().all(|path| *path == "notes.txt"),
        "{checked:?}"
    );

    // 按状态勾选：修改（替换上一次勾选）
    let modified_label = format!(
        "勾选修改（{} 项）",
        h.app
            .change_list()
            .items()
            .iter()
            .filter(|item| item.status == svnwb_core::status::ItemStatus::Modified)
            .count()
    );
    h.click(Role::Button, "快速勾选");
    settle_ms(&mut h, 160);
    h.click(Role::MenuItem, modified_label.as_str());
    settle_ms(&mut h, 60);
    let checked = h.app.change_list().checked_paths();
    assert!(
        checked.iter().all(|path| *path != "notes.txt"),
        "{checked:?}"
    );
    assert_eq!(
        checked.len(),
        h.app
            .change_list()
            .items()
            .iter()
            .filter(|item| item.status == svnwb_core::status::ItemStatus::Modified)
            .count()
    );

    // 反选
    let total = h.app.change_list().len();
    let before = h.app.change_list().checked_count();
    h.click(Role::Button, "快速勾选");
    settle_ms(&mut h, 160);
    h.click(Role::MenuItem, "反选");
    settle_ms(&mut h, 60);
    assert_eq!(h.app.change_list().checked_count(), total - before);
}
