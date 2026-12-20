//! 阶段 3 真实工作副本页集成测试：真实 `svn`/`svnadmin` + Hub + 无窗口 CPUI 交互。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use cpui_test::{Harness, Role, Setup};
use svnwb_app::WorkbenchApp;
use svnwb_app::theme_registry::ThemeRegistry;
use svnwb_config::ConfigStore;
use svnwb_svn::{Hub, HubOptions};

fn have_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn run_svn(cwd: &Path, args: &[&str]) {
    let out = Command::new("svn")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run svn");
    assert!(
        out.status.success(),
        "svn {:?} failed: {}\n{}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn setup_repo(tmp: &Path) -> (PathBuf, String) {
    let repo = tmp.join("repo");
    let status = Command::new("svnadmin")
        .args(["create", repo.to_str().unwrap()])
        .status()
        .expect("svnadmin create");
    assert!(status.success());
    let url = format!("file://{}", repo.display());
    let wc = tmp.join("wc");
    let out = Command::new("svn")
        .args(["checkout", &url, wc.to_str().unwrap()])
        .output()
        .expect("svn checkout");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::write(wc.join("a.txt"), "line1\n").unwrap();
    fs::create_dir(wc.join("sub")).unwrap();
    fs::write(wc.join("sub/b.txt"), "b\n").unwrap();
    run_svn(&wc, &["add", "a.txt", "sub"]);
    run_svn(&wc, &["commit", "-m", "init"]);
    (wc, url)
}

fn build_app(tmp: &Path, wc: Option<&Path>, hub: Hub) -> WorkbenchApp {
    let config_dir = tmp.join("cfg");
    let legacy = tmp.join("legacy.json");
    let store = ConfigStore::load_from(&config_dir, &legacy).expect("config store");
    let registry = ThemeRegistry::load_from_dir(Path::new("/nonexistent-svnwb-themes-for-tests"));
    WorkbenchApp::with_config(
        Instant::now(),
        wc.map(|p| p.display().to_string()),
        registry,
        String::new(),
        Some(store),
    )
    .with_hub(hub)
}

fn hub_for(_tmp: &Path, svn_bin: &str) -> Hub {
    Hub::new(HubOptions {
        trust_server_cert: false,
        svn_bin: svn_bin.to_owned(),
    })
}

fn make_harness(app: WorkbenchApp) -> Harness<WorkbenchApp> {
    let setup = Setup::new().size(1120, 780).theme(app.initial_theme());
    Harness::with(setup, app)
}

fn pump_until(
    harness: &mut Harness<WorkbenchApp>,
    what: &str,
    pred: impl Fn(&WorkbenchApp) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        harness.advance(Duration::from_millis(60));
        if !harness.app.hub_busy() && pred(&harness.app) {
            break;
        }
        if Instant::now() > deadline {
            panic!(
                "timeout waiting for {what}: busy={} status={:?} toast={:?} list={:?}",
                harness.app.hub_busy(),
                harness.app.status_text(),
                harness.app.toast_text(),
                harness
                    .all(Role::ListItem)
                    .iter()
                    .filter_map(|e| e.name().map(str::to_owned))
                    .collect::<Vec<_>>()
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    for _ in 0..3 {
        harness.advance(Duration::from_millis(20));
    }
}

fn row_names(harness: &Harness<WorkbenchApp>) -> Vec<String> {
    harness
        .all(Role::ListItem)
        .into_iter()
        .filter_map(|e| e.name().map(str::to_owned))
        .collect()
}

fn click_row_checkbox(harness: &mut Harness<WorkbenchApp>, name: &str) {
    let rect = harness.get(Role::ListItem, name).rect();
    harness.click_at((rect.x + 24.0, rect.y + rect.h / 2.0));
}

#[test]
fn real_workflow_startup_refresh_add_commit_revert_delete_update() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping real workflow UI test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (wc, url) = setup_repo(tmp.path());
    let hub = hub_for(tmp.path(), "svn");
    let app = build_app(tmp.path(), Some(&wc), hub);
    let mut harness = make_harness(app);
    // 首帧后自动启动 info → status
    assert!(harness.app.hub_busy(), "启动后应自动反查并刷新");
    pump_until(&mut harness, "startup probe+status", |app| {
        app.svn_url() == url && app.status_text().contains("工作副本干净")
    });
    assert!(harness.app.change_list().is_empty());
    let saved =
        ConfigStore::load_from(&tmp.path().join("cfg"), &tmp.path().join("legacy.json")).unwrap();
    assert_eq!(saved.settings().dst, wc.display().to_string());
    assert_eq!(saved.settings().svn_url, url);

    // 空列表点击提交 → 状态栏警告，不弹确认框
    harness.click(Role::Button, "提交");
    harness.frame();
    assert!(harness.find(Role::Dialog, "确认提交").is_none());
    assert_eq!(
        harness.app.toast_text(),
        Some("请先勾选要提交的条目（默认一条都不勾选）")
    );

    // 本地改动：修改 + 未版本控制 + 忽略（*.so）；忽略条目不应出现在本地改动中
    fs::write(wc.join("a.txt"), "line1\nline2\n").unwrap();
    fs::write(wc.join("notes.txt"), "notes\n").unwrap();
    fs::write(wc.join("libfoo.so"), [0u8, 1, 2, 3]).unwrap();
    harness.click(Role::Button, "刷新");
    pump_until(&mut harness, "manual refresh", |app| {
        app.change_list().len() == 2 && app.svn_url() == url
    });
    let names = row_names(&harness);
    assert_eq!(names.len(), 2);
    assert!(
        names[0].contains("M 修改") && names[0].ends_with("a.txt"),
        "{names:?}"
    );
    assert!(
        names[1].contains("? 未版本控制") && names[1].ends_with("notes.txt"),
        "{names:?}"
    );
    assert_eq!(harness.app.change_list().checked_count(), 0);

    // 添加未版本控制文件 notes.txt
    let notes_row = names[1].clone();
    click_row_checkbox(&mut harness, &notes_row);
    harness.click(Role::Button, "添加");
    pump_until(&mut harness, "add", |app| {
        app.toast_text() == Some("已加入版本控制（1 项）")
            && app.status_text().contains("2 项本地改动")
    });
    let names = row_names(&harness);
    assert!(
        names[1].contains("A 新增") && names[1].ends_with("notes.txt"),
        "{names:?}"
    );
    assert_eq!(harness.app.change_list().checked_count(), 0);

    // 勾选 a.txt 与 notes.txt，填写提交说明 → 确认框 → 提交
    let a_row = names[0].clone();
    let notes_row = names[1].clone();
    click_row_checkbox(&mut harness, &a_row);
    click_row_checkbox(&mut harness, &notes_row);
    assert_eq!(harness.app.change_list().checked_count(), 2);
    let commit_input = harness.get(Role::TextInput, "提交说明").center();
    harness.click_at(commit_input);
    harness.type_text("stage3 commit");
    harness.click(Role::Button, "提交");
    harness.frame();
    let confirm = harness.find(Role::Dialog, "确认提交").unwrap();
    assert!(
        confirm.rect().w >= 600.0,
        "真实提交确认弹窗应加宽，实际 {}",
        confirm.rect().w
    );
    assert!(harness.find(Role::Button, "确认提交").is_some());
    harness.click(Role::Button, "确认提交");
    pump_until(&mut harness, "commit", |app| {
        app.change_list().is_empty() && app.commit_message().is_empty()
    });
    assert_eq!(
        harness.app.toast_text(),
        Some("提交完成，新版本 r2"),
        "提交结果应常驻，不被自动状态刷新覆盖"
    );
    assert!(
        harness.app.log_text().contains("提交完成，新版本 r2"),
        "{}",
        harness.app.log_text()
    );

    // 修改 a.txt → 刷新 → 勾选 → 还原（确认框）→ 恢复原内容
    fs::write(wc.join("a.txt"), "line1\nline2\nchanged\n").unwrap();
    harness.click(Role::Button, "刷新");
    pump_until(&mut harness, "refresh after edit", |app| {
        app.change_list().len() == 1
    });
    let names = row_names(&harness);
    let a_row = names[0].clone();
    assert!(a_row.contains("M 修改") && a_row.ends_with("a.txt"));
    click_row_checkbox(&mut harness, &a_row);
    harness.click(Role::Button, "还原");
    harness.frame();
    let revert = harness.find(Role::Dialog, "恢复所选").unwrap();
    assert!(
        revert.rect().w >= 600.0,
        "恢复确认弹窗应加宽，实际 {}",
        revert.rect().w
    );
    harness.click(Role::Button, "确认恢复");
    pump_until(&mut harness, "revert", |app| {
        app.toast_text() == Some("已恢复所选条目") && app.change_list().is_empty()
    });
    assert_eq!(
        fs::read_to_string(wc.join("a.txt")).unwrap(),
        "line1\nline2\n"
    );

    // 删除未版本控制文件 temp_del.txt（确认框，danger 按钮）→ 从磁盘删除
    fs::write(wc.join("temp_del.txt"), "temp\n").unwrap();
    harness.click(Role::Button, "刷新");
    pump_until(&mut harness, "refresh temp file", |app| {
        app.change_list().len() == 1
    });
    let del_row = row_names(&harness)[0].clone();
    click_row_checkbox(&mut harness, &del_row);
    harness.click(Role::Button, "删除");
    harness.frame();
    assert!(harness.find(Role::Dialog, "删除所选").is_some());
    harness.click(Role::Button, "确认删除");
    pump_until(&mut harness, "delete", |app| {
        app.toast_text() == Some("已删除所选条目") && app.change_list().is_empty()
    });
    assert!(!wc.join("temp_del.txt").exists());
    assert!(harness.app.status_text().contains("工作副本干净"));

    // 更新整个工作副本
    harness.click(Role::Button, "更新");
    pump_until(&mut harness, "update", |app| {
        app.toast_text() == Some("更新完成") && app.status_text().contains("工作副本干净")
    });

    // 任务链结束后自动折叠的运行日志仍保留事件；点击折叠标题展开后能看到命令日志
    let log_button = harness
        .all(Role::Button)
        .into_iter()
        .find(|e| e.name().is_some_and(|name| name.contains("运行日志")))
        .expect("log toggle button");
    assert!(log_button.name().is_some_and(|name| name.starts_with("▸")));
    harness.click_at(log_button.center());
    harness.frame();
    assert!(harness.all(Role::Label).iter().any(|e| {
        e.name()
            .is_some_and(|n| n.contains("svn --non-interactive"))
    }));
}

#[test]
fn startup_clears_invalid_saved_workcopy_and_stale_url() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path().join("cfg");
    let legacy = tmp.path().join("legacy.json");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("_settings.json"),
        r#"{"svn_url":"file:///old/repo","dst":"/definitely/not/a/wc","migrated":true}"#,
    )
    .unwrap();
    let store = ConfigStore::load_from(&config_dir, &legacy).unwrap();
    let registry = ThemeRegistry::load_from_dir(Path::new("/nonexistent-svnwb-themes-for-tests"));
    let app = WorkbenchApp::with_config(Instant::now(), None, registry, String::new(), Some(store))
        .with_hub(hub_for(tmp.path(), "svn"));
    assert_eq!(app.wc_path(), "");
    assert_eq!(app.svn_url(), "");
    let reloaded = ConfigStore::load_from(&config_dir, &legacy).unwrap();
    assert_eq!(reloaded.settings().dst, "");
    assert_eq!(reloaded.settings().svn_url, "");
}

#[test]
fn auth_dialog_prompts_and_password_is_not_logged() {
    let tmp = tempfile::tempdir().unwrap();
    let wc = tmp.path().join("wc");
    fs::create_dir_all(&wc).unwrap();
    let script = tmp.path().join("svn-auth");
    fs::write(
        &script,
        r#"#!/bin/sh
if [ "$1" = "help" ]; then exit 0; fi
case " $* " in
  *" status "*) printf '%s\n' '<status></status>'; exit 0 ;;
esac
case " $* " in
  *" --username alice "*"--password secret "*) ;;
  *) printf 'svn: E170001: Authentication error\n' >&2; exit 1 ;;
esac
printf '%s\n' '<?xml version="1.0"?><info><entry kind="dir" path="." revision="1"><url>https://example.com/svn/repo</url><repository><root>https://example.com/svn/repo</root></repository></entry></info>'
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    let hub = hub_for(tmp.path(), &script.display().to_string());
    let app = build_app(tmp.path(), Some(&wc), hub);
    let mut harness = make_harness(app);

    // 启动反查触发认证错误 → 弹窗（轮询事件）
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.advance(Duration::from_millis(60));
        if harness.find(Role::Dialog, "需要 SVN 身份验证").is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "auth dialog did not appear");
        std::thread::sleep(Duration::from_millis(15));
    }
    let auth = harness.find(Role::Dialog, "需要 SVN 身份验证").unwrap();
    assert!(
        auth.rect().w >= 560.0,
        "身份验证弹窗应加宽，实际 {}",
        auth.rect().w
    );
    assert!(harness.find(Role::TextInput, "用户名").is_some());
    assert!(harness.find(Role::PasswordInput, "密码").is_some());
    assert!(
        harness
            .find(
                Role::CheckBox,
                "让 svn 记住密码（明文缓存在 ~/.subversion）"
            )
            .is_some()
    );

    let user = harness.get(Role::TextInput, "用户名").center();
    harness.click_at(user);
    harness.type_text("alice");
    let pass = harness.get(Role::PasswordInput, "密码").center();
    harness.click_at(pass);
    harness.type_text("secret");
    harness.click(Role::Button, "确定");

    pump_until(&mut harness, "auth retry + status", |app| {
        !app.hub_busy()
            && app.svn_url() == "https://example.com/svn/repo"
            && app.status_text().contains("工作副本干净")
    });
    assert!(harness.find(Role::Dialog, "需要 SVN 身份验证").is_none());
    let saved =
        ConfigStore::load_from(&tmp.path().join("cfg"), &tmp.path().join("legacy.json")).unwrap();
    assert_eq!(saved.settings().svn_url, "https://example.com/svn/repo");

    let logs = harness.app.log_text();
    assert!(logs.contains("--username alice"), "{logs}");
    assert!(logs.contains("--password ******"), "{logs}");
    assert!(
        !logs.contains("secret"),
        "password leaked into logs:\n{logs}"
    );
}

fn pump_browser(
    harness: &mut Harness<WorkbenchApp>,
    what: &str,
    pred: impl Fn(&WorkbenchApp) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        harness.advance(Duration::from_millis(60));
        if !harness.app.browser_busy() && pred(&harness.app) {
            break;
        }
        if Instant::now() > deadline {
            panic!(
                "timeout waiting for browser {what}: busy={} items={:?}",
                harness.app.browser_busy(),
                harness.app.browser_item_names()
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    for _ in 0..3 {
        harness.advance(Duration::from_millis(20));
    }
}

#[test]
fn repo_browser_lazy_tree_cat_and_checkout_with_exclusion() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping browser UI test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    assert!(
        Command::new("svnadmin")
            .args(["create", repo.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let url = format!("file://{}", repo.display());
    let seed = tmp.path().join("seed");
    let out = Command::new("svn")
        .args(["checkout", &url, seed.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    fs::write(seed.join("readme.txt"), "hello\n").unwrap();
    fs::create_dir_all(seed.join("docs/sub")).unwrap();
    fs::write(seed.join("docs/guide.md"), "# guide\nline2\n").unwrap();
    fs::write(seed.join("docs/sub/note.txt"), "note\n").unwrap();
    run_svn(&seed, &["add", "readme.txt", "docs"]);
    run_svn(&seed, &["commit", "-m", "seed tree"]);

    let app = build_app(tmp.path(), Some(&seed), hub_for(tmp.path(), "svn"));
    let mut harness = make_harness(app);
    pump_until(&mut harness, "startup", |app| {
        app.svn_url() == url && app.status_text().contains("工作副本干净")
    });

    // 打开仓库浏览：读取根目录，右侧列表显示 docs（目录）与 readme.txt
    harness.click(Role::Button, "仓库浏览");
    pump_browser(&mut harness, "root listing", |app| {
        app.browser_open() && app.browser_item_names().len() == 2
    });
    assert_eq!(
        harness.app.browser_item_names(),
        vec![("docs".to_owned(), true), ("readme.txt".to_owned(), false)]
    );

    // 双击目录 docs → 懒加载其子项
    harness.double_click(Role::Label, "▸ docs");
    pump_browser(&mut harness, "docs listing", |app| {
        app.browser_item_names() == vec![("sub".to_owned(), true), ("guide.md".to_owned(), false)]
    });
    assert!(harness.find(Role::Label, "▸ sub").is_some());
    assert!(harness.find(Role::Label, "  guide.md").is_some());

    // 双击文件 guide.md → 查看内容弹窗（svn cat + 只读等宽文本）
    harness.double_click(Role::Label, "  guide.md");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.advance(Duration::from_millis(60));
        if !harness.app.browser_busy()
            && harness.find(Role::Dialog, "查看内容 · guide.md").is_some()
        {
            break;
        }
        assert!(Instant::now() < deadline, "cat dialog did not appear");
        std::thread::sleep(Duration::from_millis(15));
    }
    let cat_dialog = harness
        .find(Role::Dialog, "查看内容 · guide.md")
        .expect("cat dialog");
    assert!(
        cat_dialog.rect().w >= 860.0,
        "查看内容弹窗应加宽，实际 {}",
        cat_dialog.rect().w
    );
    assert!(harness.find(Role::Label, "共 2 行").is_some());
    assert!(harness.find(Role::Button, "编码").is_some());
    harness.click(Role::Button, "关闭");
    harness.frame();
    assert!(harness.find(Role::Dialog, "查看内容 · guide.md").is_none());

    // 点树根按钮回到仓库根
    harness.click(Role::Button, "repo");
    pump_browser(&mut harness, "root again", |app| {
        app.browser_item_names().len() == 2
    });

    // 选中 docs → 检出到… → 取消勾选 sub → 填本地目录 → 开始下载
    let docs_label = harness.get(Role::Label, "▸ docs").center();
    harness.click_at(docs_label);
    harness.click(Role::Button, "检出到…");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.advance(Duration::from_millis(60));
        if harness.find(Role::Dialog, "检出 / 更新 · docs").is_some()
            && !harness.app.browser_busy()
            && harness
                .all(Role::Button)
                .iter()
                .filter(|b| b.name() == Some("☑"))
                .count()
                == 2
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "checkout dialog did not load rows"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    let checkout_dialog = harness
        .find(Role::Dialog, "检出 / 更新 · docs")
        .expect("checkout dialog");
    assert!(
        checkout_dialog.rect().w >= 760.0,
        "检出弹窗应加宽，实际 {}",
        checkout_dialog.rect().w
    );
    // 批量勾选：全部取消 → 全部勾选 → 取消勾选第一行（目录 sub 排在前）
    let checked_count = |h: &Harness<WorkbenchApp>| {
        h.all(Role::Button)
            .iter()
            .filter(|b| b.name() == Some("☑"))
            .count()
    };
    harness.click(Role::Button, "全部取消");
    harness.advance(Duration::from_millis(30));
    assert_eq!(checked_count(&harness), 0);
    harness.click(Role::Button, "全部勾选");
    harness.advance(Duration::from_millis(30));
    assert_eq!(checked_count(&harness), 2);
    let checked = harness
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("☑"))
        .collect::<Vec<_>>();
    assert_eq!(checked.len(), 2);
    assert!(
        checked[0].rect().w >= 26.0,
        "检出复选框命中区应放大，实际宽 {}",
        checked[0].rect().w
    );
    harness.click_at(checked[0].center());
    harness.advance(Duration::from_millis(30));
    assert_eq!(checked_count(&harness), 1);

    let dst = tmp.path().join("docs-wc");
    let dst_input = harness.get(Role::TextInput, "本地目录").center();
    harness.click_at(dst_input);
    harness.type_text(&dst.display().to_string());
    for _ in 0..4 {
        harness.advance(Duration::from_millis(60));
    }
    let go = harness.get(Role::Button, "开始下载");
    assert!(!go.node.is_disabled(), "填写合法目录后应可点击开始下载");
    harness.click(Role::Button, "开始下载");

    // 下载完成后收起仓库浏览、回到工作台并自动刷新状态
    pump_until(&mut harness, "checkout download", |app| {
        !app.browser_open()
            && app.wc_path() == dst.display().to_string()
            && app.svn_url() == format!("{url}/docs")
            && app.status_text().contains("工作副本干净")
    });
    assert!(dst.join(".svn").exists());
    assert_eq!(
        fs::read_to_string(dst.join("guide.md")).unwrap(),
        "# guide\nline2\n"
    );
    assert!(
        !dst.join("sub").exists(),
        "取消勾选的目录应被 set-depth 排除"
    );

    let saved =
        ConfigStore::load_from(&tmp.path().join("cfg"), &tmp.path().join("legacy.json")).unwrap();
    assert_eq!(saved.settings().dst, dst.display().to_string());
    assert_eq!(saved.settings().svn_url, format!("{url}/docs"));
    assert_eq!(saved.settings().excludes, vec!["sub"]);
}

#[test]
fn repo_browser_parent_row_blank_and_tree_context_actions() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping browser interaction UI test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (wc, url) = setup_repo(tmp.path());
    fs::create_dir(wc.join("empty")).unwrap();
    run_svn(&wc, &["add", "empty"]);
    run_svn(&wc, &["commit", "-m", "add empty dir"]);

    let app = build_app(tmp.path(), Some(&wc), hub_for(tmp.path(), "svn"));
    let mut h = make_harness(app);
    pump_until(&mut h, "startup", |app| {
        app.svn_url() == url && app.status_text().contains("工作副本干净")
    });
    h.click(Role::Button, "仓库浏览");
    pump_browser(&mut h, "root", |app| {
        app.browser_open() && app.browser_item_names().len() == 3
    });
    assert!(h.find(Role::Label, "返回上一层").is_some());

    // “最近”下拉框左缘对齐地址输入框外框，右缘对齐“最近”按钮。
    let title_rect = h.get(Role::Label, "仓库浏览").rect();
    let recent_rect = h.get(Role::Button, "最近").rect();
    h.click(Role::Button, "最近");
    h.advance(Duration::from_millis(160));
    let recent_item = h.get(Role::MenuItem, "（没有最近记录）").rect();
    assert!(
        (recent_item.x - (title_rect.x + 4.0)).abs() <= 4.0,
        "最近下拉左缘应和地址输入框外框对齐: item={recent_item:?} title={title_rect:?}"
    );
    assert!(
        (recent_item.right() - (recent_rect.right() - 4.0)).abs() <= 1.5,
        "最近下拉右缘应和最近按钮对齐: item={recent_item:?} recent={recent_rect:?}"
    );
    h.key(cpui::Key::Escape);
    h.advance(Duration::from_millis(120));

    // 浏览根处双击“返回上一层”不应越出当前浏览根。
    h.double_click(Role::Label, "返回上一层");
    h.advance(Duration::from_millis(80));
    assert_eq!(h.app.browser_item_names().len(), 3);
    assert_eq!(
        h.get(Role::TextInput, "仓库地址").node.value(),
        Some(url.as_str())
    );

    // 非空列表的空白区域同样可以右键刷新当前目录（而不是只在文件/文件夹行上）。
    let parent_rect = h.get(Role::Label, "返回上一层").rect();
    let blank_below_rows = (parent_rect.x + parent_rect.w - 24.0, parent_rect.y + 220.0);
    h.secondary_click_at(blank_below_rows);
    h.advance(Duration::from_millis(140));
    assert!(h.find(Role::MenuItem, "刷新当前目录").is_some());
    assert!(
        h.get(Role::MenuItem, "返回上一层").node.is_disabled(),
        "浏览根处“返回上一层”应禁用"
    );
    h.click(Role::MenuItem, "刷新当前目录");
    pump_browser(&mut h, "blank refresh root", |app| {
        app.browser_open() && app.browser_item_names().len() == 3
    });

    // 点击列标签切换排序方式：升序 → 降序，再按大小排序。
    h.click(Role::Button, "名称");
    h.advance(Duration::from_millis(80));
    assert_eq!(
        h.app.browser_item_names(),
        vec![
            ("a.txt".to_owned(), false),
            ("empty".to_owned(), true),
            ("sub".to_owned(), true),
        ]
    );
    h.click(Role::Button, "名称");
    h.advance(Duration::from_millis(80));
    assert_eq!(
        h.app.browser_item_names(),
        vec![
            ("sub".to_owned(), true),
            ("empty".to_owned(), true),
            ("a.txt".to_owned(), false),
        ]
    );
    h.click(Role::Button, "大小");
    h.advance(Duration::from_millis(80));
    assert_eq!(
        h.app.browser_item_names(),
        vec![
            ("empty".to_owned(), true),
            ("sub".to_owned(), true),
            ("a.txt".to_owned(), false),
        ]
    );
    h.click(Role::Button, "大小");
    h.advance(Duration::from_millis(80));
    assert_eq!(
        h.app.browser_item_names(),
        vec![
            ("a.txt".to_owned(), false),
            ("empty".to_owned(), true),
            ("sub".to_owned(), true),
        ]
    );

    // 空白区域右键 → 查看提交记录，打开当前目录的提交历史。
    h.secondary_click_at(blank_below_rows);
    h.advance(Duration::from_millis(140));
    assert!(h.find(Role::MenuItem, "查看提交记录").is_some());
    h.click(Role::MenuItem, "查看提交记录");
    pump_until(&mut h, "browser blank view log", |app| {
        app.log_open() && !app.hub_busy()
    });
    assert!(h.find(Role::Dialog, "提交历史 · repo").is_some());
    assert!(!h.app.log_revisions().is_empty());
    h.click(Role::Button, "关闭");
    h.frame();
    assert!(!h.app.log_open());

    // 右侧列表双击目录进入 → 双击首行返回上一层。
    h.double_click(Role::Label, "▸ sub");
    pump_browser(&mut h, "sub listing", |app| {
        app.browser_item_names() == vec![("b.txt".to_owned(), false)]
    });
    assert_eq!(
        h.get(Role::TextInput, "仓库地址").node.value(),
        Some(format!("{url}/sub").as_str())
    );
    h.double_click(Role::Label, "返回上一层");
    pump_browser(&mut h, "parent row back to root", |app| {
        app.browser_item_names().len() == 3
    });
    assert_eq!(
        h.get(Role::TextInput, "仓库地址").node.value(),
        Some(url.as_str())
    );

    // 空目录中右键空白区域：弹出当前目录菜单，复制地址后菜单关闭。
    h.double_click(Role::Label, "▸ empty");
    pump_browser(&mut h, "empty listing", |app| {
        app.browser_item_names().is_empty()
    });
    let parent_rect = h.get(Role::Label, "返回上一层").rect();
    let blank = (parent_rect.x + parent_rect.w - 24.0, parent_rect.y + 150.0);
    h.secondary_click_at(blank);
    h.advance(Duration::from_millis(140));
    assert!(h.find(Role::MenuItem, "返回上一层").is_some());
    assert!(h.find(Role::MenuItem, "查看提交记录").is_some());
    assert!(h.find(Role::MenuItem, "刷新当前目录").is_some());
    assert!(h.find(Role::MenuItem, "复制当前地址").is_some());
    h.click(Role::MenuItem, "复制当前地址");
    h.advance(Duration::from_millis(120));
    assert!(h.app.status_text().contains("已复制地址"));
    assert!(h.find(Role::MenuItem, "复制当前地址").is_none());

    // 空白右键菜单同样可以返回上一层。
    h.secondary_click_at(blank);
    h.advance(Duration::from_millis(140));
    h.click(Role::MenuItem, "返回上一层");
    pump_browser(&mut h, "blank menu back to root", |app| {
        app.browser_item_names().len() == 3
    });

    // 左侧目录树：展开后可右键、可双击进入。
    h.click(Role::Button, "展开");
    h.advance(Duration::from_millis(80));
    assert!(h.find(Role::Button, "sub").is_some(), "展开后应显示子目录");
    h.secondary_click(Role::Button, "sub");
    h.advance(Duration::from_millis(140));
    assert!(h.find(Role::MenuItem, "检出到…").is_some());
    assert!(h.find(Role::MenuItem, "查看提交记录").is_some());
    assert!(h.find(Role::MenuItem, "刷新此节点").is_some());
    assert!(h.find(Role::MenuItem, "复制地址").is_some());
    h.click(Role::MenuItem, "刷新此节点");
    pump_browser(&mut h, "tree node refresh", |app| {
        app.browser_open() && app.browser_item_names().len() == 3
    });
    h.double_click(Role::Button, "sub");
    pump_browser(&mut h, "tree double click sub", |app| {
        app.browser_item_names() == vec![("b.txt".to_owned(), false)]
    });
    assert_eq!(
        h.get(Role::TextInput, "仓库地址").node.value(),
        Some(format!("{url}/sub").as_str())
    );
    let folded_arrows = h
        .all(Role::Button)
        .into_iter()
        .filter(|button| button.name() == Some("折叠"))
        .count();
    assert!(
        folded_arrows >= 2,
        "双击左侧目录应展开该目录树节点（折叠按钮数 {folded_arrows}）"
    );
}
fn pump_diff_or_ask(harness: &mut Harness<WorkbenchApp>, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        harness.advance(Duration::from_millis(60));
        if !harness.app.hub_busy() && (harness.app.diff_view_open() || harness.app.diff_ask_open())
        {
            break;
        }
        assert!(Instant::now() < deadline, "timeout waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn choose_builtin_if_asked(harness: &mut Harness<WorkbenchApp>) {
    if harness.app.diff_ask_open() {
        assert!(harness.find(Role::Dialog, "选择对比方式").is_some());
        harness.click(Role::Button, "用内置窗口对比");
        pump_until(harness, "builtin diff", |app| {
            app.diff_view_open() && !app.diff_ask_open()
        });
    }
}

#[test]
fn change_list_diff_log_whole_and_file_diff_workflow() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping log/diff UI test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (wc, url) = setup_repo(tmp.path());
    fs::write(wc.join("a.txt"), "line1\nline2\n").unwrap();
    run_svn(&wc, &["commit", "-m", "second commit"]);
    // 本地未提交修改，供改动列表双击对比
    fs::write(wc.join("a.txt"), "line1\nline2\nlocal change\n").unwrap();

    let app = build_app(tmp.path(), Some(&wc), hub_for(tmp.path(), "svn"));
    let mut harness = make_harness(app);
    pump_until(&mut harness, "startup with local edit", |app| {
        app.svn_url() == url
            && app.change_list().len() == 1
            && app.status_text().contains("1 项本地改动")
    });

    // 双击改动列表行 → 询问弹窗（meld 存在时）或直接内置差异
    let row = row_names(&harness)[0].clone();
    assert!(row.contains("M 修改") && row.ends_with("a.txt"), "{row}");
    harness.double_click(Role::ListItem, &row);
    pump_diff_or_ask(&mut harness, "change list diff");
    choose_builtin_if_asked(&mut harness);
    assert_eq!(harness.app.diff_view_title(), Some("a.txt"));
    let lines = harness.app.diff_lines();
    assert!(
        lines.iter().any(|line| line == "+local change"),
        "{lines:?}"
    );
    let diff_dialog = harness
        .find(Role::Dialog, "差异对比 · a.txt")
        .expect("diff dialog");
    assert!(
        diff_dialog.rect().w >= 900.0,
        "差异对比弹窗应加宽，实际 {}",
        diff_dialog.rect().w
    );
    harness.click(Role::Button, "关闭");
    harness.frame();
    assert!(!harness.app.diff_view_open());

    // 工作副本页“显示日志” → 两条提交（r2、r1 最新在前）
    harness.click(Role::Button, "显示日志");
    pump_until(&mut harness, "log dialog", |app| {
        app.log_open() && app.log_revisions().len() == 2
    });
    assert_eq!(harness.app.log_revisions(), vec!["2", "1"]);
    let log_dialog = harness
        .find(Role::Dialog, "提交历史 · wc")
        .expect("log dialog");
    assert!(
        log_dialog.rect().w >= 860.0,
        "提交历史弹窗应加宽，实际 {}",
        log_dialog.rect().w
    );

    // 未选文件时“对比改动” → 整版本 r2 相比 r1（始终内置）
    harness.click(Role::Button, "对比改动");
    pump_until(&mut harness, "whole log diff", |app| {
        app.diff_view_open() && app.log_open() && !app.hub_busy()
    });
    let title = harness.app.diff_view_title().unwrap_or_default().to_owned();
    assert!(title.contains("r2 相比上一版本 r1"), "{title}");
    let lines = harness.app.diff_lines();
    assert!(lines.iter().any(|line| line == "+line2"), "{lines:?}");
    harness.click(Role::Button, "关闭");
    harness.frame();
    assert!(!harness.app.diff_view_open());
    assert!(harness.app.log_open(), "关闭对比窗口后提交历史状态应保留");
    harness.advance(Duration::from_millis(140));
    assert!(
        harness.find(Role::Dialog, "提交历史 · wc").is_some(),
        "关闭对比窗口后应恢复提交历史弹窗"
    );

    // 历史弹窗恢复后直接选中 r2 的文件行 → “对比改动”走单文件对比
    let path_label = harness
        .all(Role::Label)
        .into_iter()
        .find(|e| e.name().is_some_and(|n| n == "M /a.txt"))
        .expect("log path row label");
    harness.click_at(path_label.center());
    harness.advance(Duration::from_millis(40));
    assert_eq!(harness.app.log_selected_path().as_deref(), Some("/a.txt"));
    harness.click(Role::Button, "对比改动");
    pump_diff_or_ask(&mut harness, "file log diff");
    choose_builtin_if_asked(&mut harness);
    let title = harness.app.diff_view_title().unwrap_or_default().to_owned();
    assert!(
        title.contains("r2 相比上一版本 r1") && title.contains("a.txt"),
        "{title}"
    );
    let lines = harness.app.diff_lines();
    assert!(lines.iter().any(|line| line == "+line2"), "{lines:?}");
    assert!(
        !lines.iter().any(|line| line.contains("b.txt")),
        "单文件对比不应包含其他文件: {lines:?}"
    );
    harness.click(Role::Button, "关闭");
    harness.frame();
    assert!(!harness.app.diff_view_open());
    assert!(
        harness.app.log_open(),
        "关闭单文件对比窗口后提交历史状态也应保留"
    );
    harness.advance(Duration::from_millis(140));
    assert!(harness.find(Role::Dialog, "提交历史 · wc").is_some());
    assert_eq!(harness.app.log_selected_path().as_deref(), Some("/a.txt"));
}

#[test]
fn log_file_context_menu_changes_diff_mode_and_compares() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping log context menu UI test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (wc, url) = setup_repo(tmp.path());
    fs::write(wc.join("a.txt"), "line1\nline2\n").unwrap();
    run_svn(&wc, &["commit", "-m", "second commit"]);

    let app = build_app(tmp.path(), Some(&wc), hub_for(tmp.path(), "svn"));
    let mut h = make_harness(app);
    pump_until(&mut h, "startup", |app| {
        app.svn_url() == url && app.status_text().contains("工作副本干净")
    });
    h.click(Role::Button, "显示日志");
    pump_until(&mut h, "log dialog", |app| {
        app.log_open() && app.log_revisions().len() == 2
    });
    let path_center = |harness: &Harness<WorkbenchApp>| {
        let label = harness
            .all(Role::Label)
            .into_iter()
            .find(|e| e.name().is_some_and(|n| n == "M /a.txt"))
            .expect("log path row label");
        label.center()
    };
    let center = path_center(&h);
    h.click_at(center);
    h.advance(Duration::from_millis(40));
    assert_eq!(h.app.log_selected_path().as_deref(), Some("/a.txt"));

    // 改动文件行右键菜单：直接对比 + 对比方式子菜单
    h.secondary_click_at(center);
    h.advance(Duration::from_millis(140));
    assert!(h.find(Role::MenuItem, "用 meld 对比").is_some());
    assert!(h.find(Role::MenuItem, "用内置窗口对比").is_some());
    assert!(h.find(Role::MenuItem, "对比方式").is_some());
    h.click(Role::MenuItem, "对比方式");
    h.advance(Duration::from_millis(120));
    assert!(h.find(Role::MenuItem, "每次询问").is_some());
    assert!(h.find(Role::MenuItem, "总是用 meld").is_some());
    assert!(h.find(Role::MenuItem, "总是用内置窗口").is_some());
    h.click(Role::MenuItem, "总是用内置窗口");
    h.advance(Duration::from_millis(140));
    assert_eq!(h.app.diff_tool(), "builtin");
    assert!(h.app.log_open());
    let saved =
        ConfigStore::load_from(&tmp.path().join("cfg"), &tmp.path().join("legacy.json")).unwrap();
    assert_eq!(saved.settings().diff_tool, "builtin");

    // 已记住/保存的对比方式仍可通过右键菜单改回“每次询问”
    h.secondary_click_at(path_center(&h));
    h.advance(Duration::from_millis(140));
    h.click(Role::MenuItem, "对比方式");
    h.advance(Duration::from_millis(120));
    h.click(Role::MenuItem, "每次询问");
    h.advance(Duration::from_millis(140));
    assert_eq!(h.app.diff_tool(), "ask");
    assert!(h.app.log_open());
    let saved =
        ConfigStore::load_from(&tmp.path().join("cfg"), &tmp.path().join("legacy.json")).unwrap();
    assert_eq!(saved.settings().diff_tool, "ask");

    // 右键“用内置窗口对比”直接打开单文件差异；关闭后历史弹窗仍保留。
    h.secondary_click_at(path_center(&h));
    h.advance(Duration::from_millis(140));
    h.click(Role::MenuItem, "用内置窗口对比");
    pump_until(&mut h, "log context builtin diff", |app| {
        app.diff_view_open() && app.log_open() && !app.hub_busy()
    });
    let title = h.app.diff_view_title().unwrap_or_default().to_owned();
    assert!(title.contains("a.txt"), "{title}");
    assert!(
        h.app.diff_lines().iter().any(|line| line == "+line2"),
        "{:?}",
        h.app.diff_lines()
    );
    h.click(Role::Button, "关闭");
    h.frame();
    assert!(!h.app.diff_view_open());
    assert!(h.app.log_open());
    h.advance(Duration::from_millis(140));
    assert!(h.find(Role::Dialog, "提交历史 · wc").is_some());
    assert_eq!(h.app.log_selected_path().as_deref(), Some("/a.txt"));
}

#[test]
fn log_panel_auto_expands_during_svn_and_collapses_after_unless_manual() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping log panel auto test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (wc, _url) = setup_repo(tmp.path());
    let app = build_app(tmp.path(), Some(&wc), hub_for(tmp.path(), "svn"));
    let mut harness = make_harness(app);
    pump_until(&mut harness, "startup", |app| {
        app.status_text().contains("工作副本干净") && app.svn_url().starts_with("file://")
    });
    assert!(
        !harness.app.log_panel_expanded(),
        "启动完成后应自动折叠日志栏"
    );

    // 手动展开后执行 SVN 命令：执行期间保持展开，完成后不再自动折叠。
    let log_button = harness
        .all(Role::Button)
        .into_iter()
        .find(|e| e.name().is_some_and(|name| name.contains("运行日志")))
        .expect("log toggle button");
    harness.click_at(log_button.center());
    harness.frame();
    assert!(harness.app.log_panel_expanded());
    harness.click(Role::Button, "刷新");
    assert!(harness.app.log_panel_expanded());
    pump_until(&mut harness, "manual-open refresh", |app| {
        app.svn_url().starts_with("file://") && !app.hub_busy()
    });
    assert!(
        harness.app.log_panel_expanded(),
        "执行前已手动展开的运行日志，完成后应保持展开"
    );

    // 手动收起，再执行 SVN 命令：执行期间自动展开，完成后自动折叠。
    let log_button = harness
        .all(Role::Button)
        .into_iter()
        .find(|e| e.name().is_some_and(|name| name.contains("运行日志")))
        .expect("log toggle button");
    harness.click_at(log_button.center());
    harness.frame();
    assert!(!harness.app.log_panel_expanded());
    harness.click(Role::Button, "更新");
    assert!(
        harness.app.log_panel_expanded(),
        "开始执行 SVN 命令后应自动展开运行日志"
    );
    pump_until(&mut harness, "auto collapse update", |app| {
        app.toast_text() == Some("更新完成")
    });
    assert!(
        !harness.app.log_panel_expanded(),
        "任务全部完成后应自动折叠运行日志"
    );
    assert!(harness.app.log_text().contains("svn --non-interactive"));
    // 不再提供日志文件入口/文件相关按钮
    assert!(harness.find(Role::Button, "日志文件").is_none());
}

#[test]
fn repo_browser_address_bar_decodes_percent_encoded_paths() {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping decoded address UI test: svn/svnadmin not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (wc, url) = setup_repo(tmp.path());
    fs::create_dir_all(wc.join("中文目录")).unwrap();
    fs::write(wc.join("中文目录/说明.txt"), "内容\n").unwrap();
    run_svn(&wc, &["add", "中文目录"]);
    run_svn(&wc, &["commit", "-m", "add chinese dir"]);
    let app = build_app(tmp.path(), Some(&wc), hub_for(tmp.path(), "svn"));
    let mut h = make_harness(app);
    pump_until(&mut h, "startup", |app| {
        app.svn_url() == url && app.status_text().contains("工作副本干净")
    });

    h.click(Role::Button, "仓库浏览");
    pump_until(&mut h, "root list", |app| {
        !app.browser_busy()
            && app
                .browser_item_names()
                .iter()
                .any(|(name, is_dir)| name == "中文目录" && *is_dir)
    });
    // 双击中文目录：内部 URL 仍带 %E4...，地址栏必须显示解码后的中文路径
    h.double_click(Role::Label, "▸ 中文目录");
    pump_until(&mut h, "chinese dir list", |app| {
        !app.browser_busy()
            && app
                .browser_item_names()
                .iter()
                .any(|(name, _)| name == "说明.txt")
    });
    let input = h.get(Role::TextInput, "仓库地址");
    let shown = input.node.value().unwrap_or_default().to_owned();
    assert_eq!(
        shown,
        format!("{url}/中文目录"),
        "地址栏应显示解码后的路径: {shown}"
    );
    assert!(!shown.contains('%'), "地址栏不应包含百分号编码: {shown}");

    // 手动粘贴百分号编码的 URL 点“转到”，地址栏显示解码结果且列表正常读取
    let encoded = format!("{url}/%E4%B8%AD%E6%96%87%E7%9B%AE%E5%BD%95");
    let input_center = h.get(Role::TextInput, "仓库地址").center();
    h.click_at(input_center);
    h.shortcut(cpui::Shortcut::command('a'));
    h.advance(Duration::from_millis(30));
    h.type_text(&encoded);
    h.advance(Duration::from_millis(60));
    h.click(Role::Button, "转到");
    pump_until(&mut h, "encoded go", |app| {
        !app.browser_busy()
            && app
                .browser_item_names()
                .iter()
                .any(|(name, _)| name == "说明.txt")
    });
    let input = h.get(Role::TextInput, "仓库地址");
    let shown = input.node.value().unwrap_or_default().to_owned();
    assert_eq!(
        shown,
        format!("{url}/中文目录"),
        "转到后地址栏应解码: {shown}"
    );
    assert!(
        !shown.contains('%'),
        "转到后地址栏不应包含百分号编码: {shown}"
    );
}
