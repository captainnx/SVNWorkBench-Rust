//! 阶段 2 集成测试：真实 `svn` / `svnadmin` 本地 `file://` 仓库，经 Hub 后台任务层跑通核心操作。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use svnwb_core::revert::plan_revert;
use svnwb_core::status::ItemStatus;
use svnwb_svn::{Event, Hub, HubOptions, LogSource, SvnOp, TaskError, TaskResult};

fn have_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn run_svn(cwd: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// 启动任务并泵事件直到 Done，返回（结果、日志路径、全部事件）。
fn run_task(hub: &mut Hub, op: SvnOp) -> (Result<TaskResult, TaskError>, String, Vec<Event>) {
    let run_id = hub.start(op).expect("start task");
    let mut events = Vec::new();
    let mut log_lines: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < deadline, "task {run_id} timed out");
        match hub.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => {
                if let Event::Log { text, .. } = &event {
                    log_lines.push(text.clone());
                }
                events.push(event.clone());
                if let Event::Done {
                    run_id: done_id,
                    result,
                } = event
                    && done_id == run_id
                {
                    return (result, log_lines.join("\n"), events);
                }
            }
            Err(_) => continue,
        }
    }
}

fn expect_ok(hub: &mut Hub, op: SvnOp) -> (TaskResult, String) {
    let (result, log, _events) = run_task(hub, op);
    match result {
        Ok(value) => (value, log),
        Err(err) => panic!("task failed: {err:?}\nlog: {log}"),
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    wc: PathBuf,
    url: String,
    hub: Hub,
}

fn setup_fixture(tag: &str) -> Option<Fixture> {
    if !have_tool("svn") || !have_tool("svnadmin") {
        eprintln!("skipping {tag}: svn/svnadmin not installed");
        return None;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let status = Command::new("svnadmin")
        .args(["create", repo.to_str().unwrap()])
        .status()
        .expect("svnadmin create");
    assert!(status.success());
    let url = format!("file://{}", repo.display());
    let wc = tmp.path().join("wc");
    let out = Command::new("svn")
        .args(["checkout", &url, wc.to_str().unwrap()])
        .output()
        .expect("svn checkout");
    assert!(
        out.status.success(),
        "checkout failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hub = Hub::new(HubOptions::default());
    Some(Fixture {
        _tmp: tmp,
        wc,
        url,
        hub,
    })
}

#[test]
fn info_status_add_commit_update_and_log_flow() {
    let Some(mut fx) = setup_fixture("core") else {
        return;
    };

    // info：工作副本路径 → URL 与仓库根
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Info {
            target: fx.wc.display().to_string(),
        },
    );
    match result {
        TaskResult::Info(info) => {
            assert_eq!(svnwb_core::urlutil::normalize_svn_url(&info.url), fx.url);
            assert_eq!(svnwb_core::urlutil::normalize_svn_url(&info.root), fx.url);
            assert_eq!(info.kind, "dir");
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 初始 status 为空
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    assert_eq!(result, TaskResult::Status(Vec::new()));

    // 添加文件与目录（Hub 的 Add）
    fs::write(fx.wc.join("a.txt"), "line1\nline2\n").unwrap();
    fs::create_dir(fx.wc.join("dir")).unwrap();
    fs::write(fx.wc.join("dir/b.txt"), "b\n").unwrap();
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Add {
            wc: fx.wc.clone(),
            paths: vec!["a.txt".into(), "dir".into()],
        },
    );
    assert_eq!(result, TaskResult::Completed);

    // status：A 新增（带 --no-ignore，未版本控制/忽略在最后）
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!("expected status");
    };
    let pairs: Vec<(&str, ItemStatus)> =
        items.iter().map(|i| (i.path.as_str(), i.status)).collect();
    assert_eq!(
        pairs,
        vec![
            ("a.txt", ItemStatus::Added),
            ("dir", ItemStatus::Added),
            ("dir/b.txt", ItemStatus::Added)
        ]
    );

    // 提交（Hub 的 Commit）：英文/中文环境都能解析版本号
    let (result, commit_log) = expect_ok(
        &mut fx.hub,
        SvnOp::Commit {
            wc: fx.wc.clone(),
            message: "初始提交".into(),
            paths: vec!["a.txt".into(), "dir".into()],
        },
    );
    match result {
        TaskResult::Committed { revision } => {
            assert_eq!(revision.as_deref(), Some("1"));
            assert!(commit_log.contains("提交完成，新版本 r1"), "{commit_log}");
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 工作副本干净
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    assert_eq!(result, TaskResult::Status(Vec::new()));

    // 更新
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Update { wc: fx.wc.clone() });
    assert_eq!(result, TaskResult::Updated);

    // 日志（工作副本目标）：最新在前、带改动路径、来源与仓库根
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Log {
            source: LogSource::WorkCopy(fx.wc.clone()),
            limit: 10,
        },
    );
    match result {
        TaskResult::Log {
            entries,
            wc_url,
            root,
        } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].revision, "1");
            assert!(!entries[0].author.trim().is_empty());
            assert_eq!(entries[0].message, "初始提交");
            let paths: Vec<&str> = entries[0].paths.iter().map(|p| p.path.as_str()).collect();
            assert!(paths.contains(&"/a.txt"), "{paths:?}");
            assert!(paths.contains(&"/dir/b.txt"), "{paths:?}");
            assert_eq!(svnwb_core::urlutil::normalize_svn_url(&wc_url), fx.url);
            assert_eq!(svnwb_core::urlutil::normalize_svn_url(&root), fx.url);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 日志（URL 目标）
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Log {
            source: LogSource::Url(fx.url.clone()),
            limit: 5,
        },
    );
    match result {
        TaskResult::Log { entries, root, .. } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(svnwb_core::urlutil::normalize_svn_url(&root), fx.url);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // list：目录在前、文件在后
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::List {
            url: fx.url.clone(),
        },
    );
    match result {
        TaskResult::List(items) => {
            let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
            assert_eq!(names, vec!["dir", "a.txt"]);
            let dir = &items[0];
            assert_eq!(dir.kind, "dir");
            assert_eq!(dir.revision, "1");
            assert_eq!(dir.size, "");
            let file = &items[1];
            assert_eq!(file.kind, "file");
            assert_eq!(file.size, "12");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn status_reports_modified_ignored_and_unversioned_in_order() {
    let Some(mut fx) = setup_fixture("status") else {
        return;
    };
    fs::write(fx.wc.join("a.txt"), "one\n").unwrap();
    run_svn(&fx.wc, &["add", "a.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "init"]);

    fs::write(fx.wc.join("a.txt"), "one\ntwo\n").unwrap();
    fs::write(fx.wc.join("notes.txt"), "n\n").unwrap();
    fs::write(fx.wc.join("libfoo.so"), [0u8, 1, 2, 3]).unwrap();

    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!("expected status");
    };
    let paths: Vec<&str> = items.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(paths, vec!["a.txt", "notes.txt"]);
    assert_eq!(items[0].status, ItemStatus::Modified);
    assert_eq!(items[0].revision, "1");
    assert_eq!(items[1].status, ItemStatus::Unversioned);
    assert_eq!(items[1].revision, "");
}

#[test]
fn diff_cat_and_export_with_encoding_and_force() {
    let Some(mut fx) = setup_fixture("diff") else {
        return;
    };
    fs::write(fx.wc.join("a.txt"), "line1\nline2\n").unwrap();
    // GBK 编码的“中文”
    let gbk_old = [0xD6, 0xD0, 0xCE, 0xC4, b'\n'];
    fs::write(fx.wc.join("gbk.txt"), gbk_old).unwrap();
    run_svn(&fx.wc, &["add", "a.txt", "gbk.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "init"]);

    // 修改 UTF-8 文件与 GBK 文件
    fs::write(fx.wc.join("a.txt"), "line1\nline2\nline3\n").unwrap();
    let gbk_new = [0xD0, 0xC2, 0xCE, 0xC4, b'\n']; // “新文”
    fs::write(fx.wc.join("gbk.txt"), gbk_new).unwrap();

    // 内置差异：原始字节交给 core 解码
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Diff {
            wc: fx.wc.clone(),
            path: Some("a.txt".into()),
        },
    );
    match result {
        TaskResult::Diff { lines, stats } => {
            assert!(lines.iter().any(|l| l == "+line3"), "{lines:?}");
            assert_eq!(stats.added, 1);
            assert_eq!(stats.hunks, 1);
        }
        other => panic!("unexpected: {other:?}"),
    }
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Diff {
            wc: fx.wc.clone(),
            path: Some("gbk.txt".into()),
        },
    );
    match result {
        TaskResult::Diff { lines, .. } => {
            assert!(lines.iter().any(|l| l == "-中文"), "{lines:?}");
            assert!(lines.iter().any(|l| l == "+新文"), "{lines:?}");
            assert!(!lines.iter().any(|l| l.contains('\u{FFFD}')), "{lines:?}");
        }
        other => panic!("unexpected: {other:?}"),
    }

    // cat BASE 到文件：原始字节与 BASE 版本一致
    let base_out = fx._tmp.path().join("base.bin");
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Cat {
            wc: fx.wc.clone(),
            path: "gbk.txt".into(),
            out: base_out.clone(),
        },
    );
    assert_eq!(
        result,
        TaskResult::Cat {
            path: base_out.clone()
        }
    );
    assert_eq!(fs::read(&base_out).unwrap(), gbk_old);

    // cat 不存在的路径：失败且不留下半截输出文件
    let bad_out = fx._tmp.path().join("bad.bin");
    let (result, _, _) = run_task(
        &mut fx.hub,
        SvnOp::Cat {
            wc: fx.wc.clone(),
            path: "no-such-file.txt".into(),
            out: bad_out.clone(),
        },
    );
    assert!(result.is_err());
    assert!(!bad_out.exists());

    // 导出（未提交的本地修改不影响 HEAD 导出）
    let export_dir = fx._tmp.path().join("export");
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Export {
            url: fx.url.clone(),
            dst: export_dir.clone(),
            force: false,
        },
    );
    assert_eq!(result, TaskResult::Exported(export_dir.clone()));
    assert_eq!(
        fs::read_to_string(export_dir.join("a.txt")).unwrap(),
        "line1\nline2\n"
    );
    assert!(!export_dir.join(".svn").exists());

    // 目标已存在：不带 --force 失败，带 --force 成功覆盖
    let (result, _, _) = run_task(
        &mut fx.hub,
        SvnOp::Export {
            url: fx.url.clone(),
            dst: export_dir.clone(),
            force: false,
        },
    );
    assert!(result.is_err());
    fs::write(export_dir.join("extra.txt"), "keep").unwrap();
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Export {
            url: fx.url.clone(),
            dst: export_dir.clone(),
            force: true,
        },
    );
    assert_eq!(result, TaskResult::Exported(export_dir.clone()));
    assert_eq!(
        fs::read_to_string(export_dir.join("extra.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn revert_handles_new_tree_and_deleted_tree_without_e155038() {
    let Some(mut fx) = setup_fixture("revert") else {
        return;
    };
    fs::create_dir(fx.wc.join("sub")).unwrap();
    fs::write(fx.wc.join("sub/d.txt"), "d\n").unwrap();
    fs::write(fx.wc.join("m.txt"), "m\n").unwrap();
    run_svn(&fx.wc, &["add", "sub", "m.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "init"]);

    // 1) 新增目录整棵子树：svn add 后按 added 状态走 deep revert
    fs::create_dir(fx.wc.join("newdir")).unwrap();
    fs::write(fx.wc.join("newdir/sub.txt"), "new\n").unwrap();
    run_svn(&fx.wc, &["add", "newdir"]);
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!("status");
    };
    let plan = plan_revert(items.iter().filter(|i| i.path.starts_with("newdir")));
    assert!(plan.shallow.is_empty());
    assert_eq!(plan.deep_roots, vec!["newdir"]);
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Revert {
            wc: fx.wc.clone(),
            shallow: plan.shallow,
            deep_roots: plan.deep_roots,
        },
    );
    assert_eq!(result, TaskResult::Completed);
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!("status");
    };
    assert!(
        !items
            .iter()
            .any(|i| i.path.starts_with("newdir") && i.status == ItemStatus::Added),
        "{items:?}"
    );
    // svn revert 会把新增目录变回未版本控制文件，清理掉以免干扰后续断言。
    fs::remove_dir_all(fx.wc.join("newdir")).unwrap();

    // 2) 删除版本控制目录：svn delete --force → 按 deleted 状态整棵还原
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Delete {
            wc: fx.wc.clone(),
            paths: vec!["sub".into()],
        },
    );
    assert_eq!(result, TaskResult::Completed);
    assert!(!fx.wc.join("sub").exists());
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!("status");
    };
    assert!(
        items
            .iter()
            .any(|i| i.path == "sub" && i.status == ItemStatus::Deleted)
    );
    let plan = plan_revert(
        items
            .iter()
            .filter(|i| i.path == "sub" || i.path.starts_with("sub/")),
    );
    assert_eq!(plan.deep_roots, vec!["sub"]);
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Revert {
            wc: fx.wc.clone(),
            shallow: plan.shallow,
            deep_roots: plan.deep_roots,
        },
    );
    assert_eq!(result, TaskResult::Completed);
    assert_eq!(fs::read_to_string(fx.wc.join("sub/d.txt")).unwrap(), "d\n");
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    assert_eq!(result, TaskResult::Status(Vec::new()));

    // 3) 普通修改目录用 --depth=empty 不碰子文件修改；子文件修改保留
    fs::write(fx.wc.join("sub/d.txt"), "changed\n").unwrap();
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Revert {
            wc: fx.wc.clone(),
            shallow: vec!["m.txt".into()],
            deep_roots: vec![],
        },
    );
    assert_eq!(result, TaskResult::Completed);
    assert_eq!(
        fs::read_to_string(fx.wc.join("sub/d.txt")).unwrap(),
        "changed\n"
    );
    assert_eq!(fs::read_to_string(fx.wc.join("m.txt")).unwrap(), "m\n");

    // 4) 删除未版本控制文件：--force 直接从磁盘删除
    fs::write(fx.wc.join("loose.txt"), "loose\n").unwrap();
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Delete {
            wc: fx.wc.clone(),
            paths: vec!["loose.txt".into()],
        },
    );
    assert_eq!(result, TaskResult::Completed);
    assert!(!fx.wc.join("loose.txt").exists());
}

#[test]
fn hub_validates_invalid_inputs_without_starting_task() {
    let Some(mut fx) = setup_fixture("validate") else {
        return;
    };
    let err = fx
        .hub
        .start(SvnOp::Commit {
            wc: fx.wc.clone(),
            message: "   ".into(),
            paths: vec![],
        })
        .unwrap_err();
    assert!(matches!(err, svnwb_svn::StartError::Invalid(_)));
    assert!(!fx.hub.is_busy());
    let err = fx
        .hub
        .start(SvnOp::Status {
            wc: PathBuf::from("/definitely/not/a/wc"),
        })
        .unwrap_err();
    assert!(err.to_string().contains("工作副本目录不存在"));

    // 日志仅通过事件推送给界面（不落盘）
    let (_result, log, events) = run_task(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Log { text, .. } if text.contains("--non-interactive")))
    );
    assert!(log.contains("svn --non-interactive status --xml"));
    assert!(!log.contains("--no-ignore"));
    assert!(!log.contains("# 目标:"));
}

#[test]
fn download_does_layered_set_depth_excludes_restores_and_rejects_conflicts() {
    let Some(mut fx) = setup_fixture("download") else {
        return;
    };
    // 在 fixture 的工作副本里准备多层目录与文件并提交到仓库。
    for (path, content) in [
        ("a.txt", "a\n"),
        ("keep.txt", "keep\n"),
        ("lib/Win/win.txt", "win\n"),
        ("lib/Mips/m.txt", "mips\n"),
        ("docs/guide.md", "guide\n"),
        ("docs/other.md", "other\n"),
    ] {
        let full = fx.wc.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }
    run_svn(&fx.wc, &["add", "a.txt", "keep.txt", "lib", "docs"]);
    run_svn(&fx.wc, &["commit", "-m", "tree"]);

    let dst = fx._tmp.path().join("dl");
    // 1) 首次下载：目录排除 lib/Win + 文件排除 docs/guide.md（逐层 set-depth）
    let (result, log_path) = expect_ok(
        &mut fx.hub,
        SvnOp::Download {
            url: fx.url.clone(),
            dst: dst.clone(),
            excludes: vec!["lib/Win".into(), "docs/guide.md".into()],
            restore: vec![],
        },
    );
    assert_eq!(
        result,
        TaskResult::Downloaded {
            updated: false,
            dst: dst.clone()
        }
    );
    assert!(dst.join(".svn").exists());
    assert!(dst.join("a.txt").exists() && dst.join("keep.txt").exists());
    assert!(dst.join("lib/Mips/m.txt").exists());
    assert!(!dst.join("lib/Win").exists(), "排除目录不应下载");
    assert!(dst.join("docs/other.md").exists());
    assert!(
        !dst.join("docs/guide.md").exists(),
        "排除的单个文件不应下载"
    );
    let log = log_path;
    assert!(log.contains("checkout --depth=immediates"));
    assert!(log.contains("update --set-depth=immediates lib"));
    assert!(log.contains("update --set-depth=exclude lib/Win"));
    assert!(log.contains("update --set-depth=exclude docs/guide.md"));

    // 2) 同源工作副本：先恢复 lib/Win 与 docs/guide.md，再排除 lib/Mips
    let (result, log_path) = expect_ok(
        &mut fx.hub,
        SvnOp::Download {
            url: fx.url.clone(),
            dst: dst.clone(),
            excludes: vec!["lib/Mips".into()],
            restore: vec!["lib/Win".into(), "docs/guide.md".into()],
        },
    );
    assert_eq!(
        result,
        TaskResult::Downloaded {
            updated: true,
            dst: dst.clone()
        }
    );
    assert!(dst.join("lib/Win/win.txt").exists());
    assert!(dst.join("docs/guide.md").exists());
    assert!(!dst.join("lib/Mips").exists());
    let log = log_path;
    assert!(log.contains("改为增量更新"));
    assert!(log.contains("update --set-depth=infinity lib/Win"));
    assert!(log.contains("update --set-depth=exclude lib/Mips"));

    // 3) 单个文件 a.txt：先排除、再恢复
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Download {
            url: fx.url.clone(),
            dst: dst.clone(),
            excludes: vec!["a.txt".into()],
            restore: vec![],
        },
    );
    assert!(matches!(
        result,
        TaskResult::Downloaded { updated: true, .. }
    ));
    assert!(!dst.join("a.txt").exists());
    assert!(dst.join("keep.txt").exists());
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Download {
            url: fx.url.clone(),
            dst: dst.clone(),
            excludes: vec![],
            restore: vec!["a.txt".into()],
        },
    );
    assert!(matches!(
        result,
        TaskResult::Downloaded { updated: true, .. }
    ));
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "a\n");

    // 4) 异源工作副本：拒绝并展示两个来源
    let repo2 = fx._tmp.path().join("repo2");
    assert!(
        Command::new("svnadmin")
            .args(["create", repo2.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let url2 = format!("file://{}", repo2.display());
    let (result, _, _) = run_task(
        &mut fx.hub,
        SvnOp::Download {
            url: url2.clone(),
            dst: dst.clone(),
            excludes: vec![],
            restore: vec![],
        },
    );
    let err = result.unwrap_err();
    assert!(
        err.message.contains("其他来源的工作副本"),
        "{}",
        err.message
    );
    assert!(err.message.contains(&fx.url), "{}", err.message);
    assert!(err.message.contains(&url2), "{}", err.message);

    // 5) 目标是普通文件：Hub 校验直接拒绝
    let blocked = fx._tmp.path().join("not-a-dir");
    fs::write(&blocked, "x").unwrap();
    let err = fx
        .hub
        .start(SvnOp::Download {
            url: fx.url.clone(),
            dst: blocked.clone(),
            excludes: vec![],
            restore: vec![],
        })
        .unwrap_err();
    assert!(
        err.to_string().contains("本地目录路径已被文件占用"),
        "{err}"
    );

    // 6) 非空且不是工作副本的目录：任务失败并提示
    let unknown = fx._tmp.path().join("junk");
    fs::create_dir_all(&unknown).unwrap();
    fs::write(unknown.join("random.txt"), "x").unwrap();
    let (result, _, _) = run_task(
        &mut fx.hub,
        SvnOp::Download {
            url: fx.url.clone(),
            dst: unknown,
            excludes: vec![],
            restore: vec![],
        },
    );
    assert!(result.unwrap_err().message.contains("不是 SVN 工作副本"));
}

#[test]
fn log_diff_and_meld_pair_diff_a_commit_against_its_parent() {
    let Some(mut fx) = setup_fixture("logdiff") else {
        return;
    };
    fs::write(fx.wc.join("a.txt"), "line1\n").unwrap();
    run_svn(&fx.wc, &["add", "a.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "r1"]);
    fs::write(fx.wc.join("a.txt"), "line1\nv2\n").unwrap();
    fs::write(fx.wc.join("new.txt"), "brand new\n").unwrap();
    run_svn(&fx.wc, &["add", "new.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "r2"]);

    use svnwb_svn::command::LogDiffTarget;
    // 整版本对比：r2 相比 r1
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::LogDiff {
            rev: "2".into(),
            target: LogDiffTarget::Whole {
                url: Some(fx.url.clone()),
                wc: None,
            },
        },
    );
    match result {
        TaskResult::Diff { lines, stats } => {
            assert!(lines.iter().any(|l| l == "+v2"), "{lines:?}");
            assert!(lines.iter().any(|l| l == "+brand new"), "{lines:?}");
            assert_eq!(stats.added, 2);
            assert_eq!(stats.hunks, 2);
        }
        other => panic!("unexpected: {other:?}"),
    }
    // 单文件对比：一律按仓库地址
    let file_url = format!("{}/a.txt", fx.url);
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::LogDiff {
            rev: "2".into(),
            target: LogDiffTarget::File(file_url.clone()),
        },
    );
    match result {
        TaskResult::Diff { lines, .. } => {
            assert!(lines.iter().any(|l| l == "+v2"), "{lines:?}");
            assert!(!lines.iter().any(|l| l.contains("new.txt")), "{lines:?}");
        }
        other => panic!("unexpected: {other:?}"),
    }
    // meld 两版原始内容：left = r1，right = r2
    let left = fx._tmp.path().join("left.txt");
    let right = fx._tmp.path().join("right.txt");
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::MeldPair {
            url: file_url.clone(),
            rev: "2".into(),
            left: left.clone(),
            right: right.clone(),
        },
    );
    assert_eq!(
        result,
        TaskResult::Pair {
            left: left.clone(),
            right: right.clone()
        }
    );
    assert_eq!(fs::read_to_string(&left).unwrap(), "line1\n");
    assert_eq!(fs::read_to_string(&right).unwrap(), "line1\nv2\n");

    // 本版本新增文件：上一版侧写空文件
    let new_url = format!("{}/new.txt", fx.url);
    let new_left = fx._tmp.path().join("new-left.txt");
    let new_right = fx._tmp.path().join("new-right.txt");
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::MeldPair {
            url: new_url,
            rev: "2".into(),
            left: new_left.clone(),
            right: new_right.clone(),
        },
    );
    assert!(matches!(result, TaskResult::Pair { .. }));
    assert_eq!(fs::read_to_string(&new_left).unwrap(), "");
    assert_eq!(fs::read_to_string(&new_right).unwrap(), "brand new\n");
}

#[test]
fn tortoise_workflows_update_rev_cleanup_switch_relocate_branch_and_reverse_merge() {
    use svnwb_svn::command::UpdateDepth;
    let Some(mut fx) = setup_fixture("tortoise") else {
        return;
    };
    fs::write(fx.wc.join("a.txt"), "v1\n").unwrap();
    run_svn(&fx.wc, &["add", "a.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "r1"]);

    // 创建分支/标签（URL→URL 服务器端复制）：r2
    let branch_url = format!("{}/branches/b1", fx.url);
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::BranchTag {
            from: fx.url.clone(),
            to: branch_url.clone(),
            message: "create branch b1".into(),
        },
    );
    match result {
        TaskResult::Committed { revision } => assert_eq!(revision.as_deref(), Some("2")),
        other => panic!("unexpected: {other:?}"),
    }
    let listing = run_svn(&fx.wc, &["list", &format!("{}/branches", fx.url)]);
    assert!(listing.contains("b1"), "{listing}");

    // r3 修改 a.txt
    fs::write(fx.wc.join("a.txt"), "v2\n").unwrap();
    run_svn(&fx.wc, &["commit", "-m", "r3"]);

    // 更新到旧版本 r1，再更新回 HEAD
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::UpdateToRevision {
            wc: fx.wc.clone(),
            rev: "1".into(),
            depth: UpdateDepth::Infinity,
        },
    );
    assert_eq!(result, TaskResult::Updated);
    assert_eq!(fs::read_to_string(fx.wc.join("a.txt")).unwrap(), "v1\n");
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Update { wc: fx.wc.clone() });
    assert_eq!(result, TaskResult::Updated);
    assert_eq!(fs::read_to_string(fx.wc.join("a.txt")).unwrap(), "v2\n");

    // 清理（含 vacuum-pristines）
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Cleanup {
            wc: fx.wc.clone(),
            vacuum_pristines: true,
        },
    );
    assert_eq!(result, TaskResult::Completed);

    // 反向合并 r3：工作副本 a.txt 回到 v1（仅本地修改）
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::ReverseMerge {
            wc: fx.wc.clone(),
            url: fx.url.clone(),
            rev: "3".into(),
        },
    );
    assert_eq!(result, TaskResult::Completed);
    assert_eq!(fs::read_to_string(fx.wc.join("a.txt")).unwrap(), "v1\n");
    run_svn(&fx.wc, &["revert", "-R", "."]);

    // 切换到分支
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Switch {
            wc: fx.wc.clone(),
            url: branch_url.clone(),
        },
    );
    assert_eq!(result, TaskResult::Completed);
    let url = run_svn(&fx.wc, &["info", "--show-item", "url"]);
    assert_eq!(url.trim(), branch_url);

    // 仓库目录整体搬迁后重定位
    let moved_repo = fx._tmp.path().join("repo-moved");
    fs::rename(fx._tmp.path().join("repo"), &moved_repo).unwrap();
    let moved_url = format!("file://{}", moved_repo.display());
    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Relocate {
            wc: fx.wc.clone(),
            from: fx.url.clone(),
            to: moved_url.clone(),
        },
    );
    assert_eq!(result, TaskResult::Completed);
    let url = run_svn(&fx.wc, &["info", "--show-item", "url"]);
    assert_eq!(url.trim(), format!("{moved_url}/branches/b1"));
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Update { wc: fx.wc.clone() });
    assert_eq!(result, TaskResult::Updated);
}

#[test]
fn resolve_conflict_with_theirs_full_marks_clean() {
    use svnwb_svn::command::ConflictChoice;
    let Some(mut fx) = setup_fixture("resolve") else {
        return;
    };
    fs::write(fx.wc.join("a.txt"), "base\n").unwrap();
    run_svn(&fx.wc, &["add", "a.txt"]);
    run_svn(&fx.wc, &["commit", "-m", "base"]);

    // 另一个工作副本提交冲突修改
    let wc2 = fx._tmp.path().join("wc2");
    let out = Command::new("svn")
        .args(["checkout", &fx.url, wc2.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    fs::write(wc2.join("a.txt"), "from repo\n").unwrap();
    run_svn(&wc2, &["commit", "-m", "theirs"]);

    // 本地修改后更新产生冲突
    fs::write(fx.wc.join("a.txt"), "local\n").unwrap();
    let out = Command::new("svn")
        .args(["update", "--accept", "postpone"])
        .current_dir(&fx.wc)
        .output()
        .unwrap();
    assert!(!out.status.success() || String::from_utf8_lossy(&out.stdout).contains('C'));
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!()
    };
    assert!(
        items
            .iter()
            .any(|item| item.status == ItemStatus::Conflicted),
        "{items:?}"
    );

    let (result, _) = expect_ok(
        &mut fx.hub,
        SvnOp::Resolve {
            wc: fx.wc.clone(),
            paths: vec!["a.txt".into()],
            accept: ConflictChoice::TheirsFull,
        },
    );
    assert_eq!(result, TaskResult::Completed);
    assert_eq!(
        fs::read_to_string(fx.wc.join("a.txt")).unwrap(),
        "from repo\n"
    );
    let (result, _) = expect_ok(&mut fx.hub, SvnOp::Status { wc: fx.wc.clone() });
    let TaskResult::Status(items) = result else {
        panic!()
    };
    assert!(
        !items
            .iter()
            .any(|item| item.status == ItemStatus::Conflicted),
        "{items:?}"
    );
}
