//! 阶段 2 集成测试：用可注入的假 `svn` 脚本验证凭据/证书重试、取消、Busy 与缺失命令。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use svnwb_svn::{Event, Hub, HubOptions, Reply, StartError, SvnOp, TaskErrorKind, TaskResult};

const INFO_XML: &str = r#"<?xml version="1.0"?>
<info><entry kind="dir" path="." revision="1"><url>https://example.com/svn/repo</url><repository><root>https://example.com/svn/repo</root></repository></entry></info>"#;

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

fn hub_for(tmp: &Path, script: &Path) -> Hub {
    Hub::new(HubOptions {
        trust_server_cert: false,
        svn_bin: script.display().to_string(),
    })
    .with_auth_dir(tmp.join("auth-cache"))
}

fn recv_until_done(
    hub: &mut Hub,
    deadline: Duration,
    mut on_event: impl FnMut(&mut Hub, &Event),
) -> (Result<TaskResult, svnwb_svn::TaskError>, String) {
    let end = Instant::now() + deadline;
    let mut log_lines: Vec<String> = Vec::new();
    loop {
        assert!(Instant::now() < end, "timed out waiting for Done");
        match hub.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Done { result, .. }) => return (result, log_lines.join("\n")),
            Ok(event) => {
                if let Event::Log { text, .. } = &event {
                    log_lines.push(text.clone());
                }
                on_event(hub, &event);
            }
            Err(_) => continue,
        }
    }
}

fn auth_script(dir: &Path, tag: &str) -> (PathBuf, PathBuf) {
    let args_log = dir.join(format!("args-{tag}.log"));
    let script = write_script(
        dir,
        &format!("svn-auth-{tag}"),
        &format!(
            r#"LOG='{log}'
printf '%s\n' "$@" >> "$LOG"
if [ "$1" = "help" ]; then exit 0; fi
case " $* " in
  *" --username alice "*"--password secret "*) ;;
  *) printf 'svn: E170001: Authentication error\n' >&2; exit 1 ;;
esac
cat <<'XML'
{xml}
XML"#,
            log = args_log.display(),
            xml = INFO_XML
        ),
    );
    (script, args_log)
}

#[test]
fn auth_retry_prompts_and_masks_password_in_log() {
    let tmp = tempfile::tempdir().unwrap();
    let (script, args_log) = auth_script(tmp.path(), "nocache");
    let mut hub = hub_for(tmp.path(), &script);

    let run_id = hub
        .start(SvnOp::Info {
            target: "https://example.com/svn/repo".into(),
        })
        .unwrap();
    let mut asked = 0;
    let (result, log_path) = recv_until_done(&mut hub, Duration::from_secs(5), |hub, event| {
        if let Event::AskAuth {
            run_id: id,
            message,
        } = event
        {
            assert_eq!(*id, run_id);
            assert!(message.contains("E170001"), "{message}");
            asked += 1;
            assert!(hub.respond(Reply::Auth {
                username: "alice".into(),
                password: "secret".into(),
                remember: false,
            }));
        }
    });
    assert_eq!(asked, 1);
    match result {
        Ok(TaskResult::Info(info)) => assert_eq!(info.url, "https://example.com/svn/repo"),
        other => panic!("unexpected: {other:?}"),
    }

    let log = log_path;
    assert!(log.contains("--password ******"), "{log}");
    assert!(!log.contains("secret"), "password leaked into log:\n{log}");
    assert!(log.contains("--no-auth-cache"), "{log}");
    assert!(log.contains("# 第 2 次重试"), "{log}");
    assert!(log.contains("--non-interactive"), "{log}");

    let args = fs::read_to_string(&args_log).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert!(args.contains(&"--username") && args.contains(&"alice"));
    assert!(args.contains(&"--password") && args.contains(&"secret"));
    assert!(args.contains(&"--no-auth-cache"));
    assert!(!args.contains(&"servers:global:store-plaintext-passwords=yes"));
}

#[test]
fn auth_remember_uses_plaintext_config_option_and_can_be_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let (script, args_log) = auth_script(tmp.path(), "remember");
    let mut hub = hub_for(tmp.path(), &script);

    hub.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let (result, log_path) = recv_until_done(&mut hub, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskAuth { .. }) {
            assert!(hub.respond(Reply::Auth {
                username: "alice".into(),
                password: "secret".into(),
                remember: true,
            }));
        }
    });
    assert!(matches!(result, Ok(TaskResult::Info(_))));
    let log = log_path;
    assert!(
        log.contains("--config-option servers:global:store-plaintext-passwords=yes"),
        "{log}"
    );
    assert!(!log.contains("--no-auth-cache"), "{log}");
    assert!(!log.contains("secret"), "{log}");
    let args = fs::read_to_string(&args_log).unwrap();
    assert!(args.contains("servers:global:store-plaintext-passwords=yes"));
    assert!(!args.contains("--no-auth-cache"));

    // 拒绝认证弹窗（对未缓存凭据的仓库取消）→ 任务取消，不会无限重试。
    let run_id = hub
        .start(SvnOp::Info {
            target: "https://other.example.com/svn/repo".into(),
        })
        .unwrap();
    let mut cancelled_asks = 0;
    let (result, _) = recv_until_done(&mut hub, Duration::from_secs(5), |hub, event| {
        if let Event::AskAuth { run_id: id, .. } = event {
            assert_eq!(*id, run_id);
            cancelled_asks += 1;
            assert!(hub.respond(Reply::Cancel));
        }
    });
    assert_eq!(cancelled_asks, 1);
    let err = result.unwrap_err();
    assert_eq!(err.kind, TaskErrorKind::Cancelled);
}

fn cert_script(dir: &Path) -> (PathBuf, PathBuf) {
    let args_log = dir.join("args-cert.log");
    let script = write_script(
        dir,
        "svn-cert",
        &format!(
            r#"LOG='{log}'
printf '%s\n' "$@" >> "$LOG"
if [ "$1" = "help" ]; then
  printf '  --trust-server-cert-failures=unknown-ca,cn-mismatch,expired,not-yet-valid,other\n'
  exit 0
fi
case " $* " in
  *" --trust-server-cert-failures="*) ;;
  *) printf 'svn: E230001: Server SSL certificate verification failed\n' >&2; exit 1 ;;
esac
cat <<'XML'
{xml}
XML"#,
            log = args_log.display(),
            xml = INFO_XML
        ),
    );
    (script, args_log)
}

#[test]
fn cert_retry_detects_new_flag_and_trusts_or_cancels() {
    let tmp = tempfile::tempdir().unwrap();
    let (script, _args_log) = cert_script(tmp.path());
    let mut hub = hub_for(tmp.path(), &script);

    hub.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let mut asked = 0;
    let (result, log_path) = recv_until_done(&mut hub, Duration::from_secs(5), |hub, event| {
        if let Event::AskCert { message, .. } = event {
            assert!(message.contains("E230001"), "{message}");
            asked += 1;
            assert!(hub.respond(Reply::Cert { accept: true }));
        }
    });
    assert_eq!(asked, 1);
    assert!(matches!(result, Ok(TaskResult::Info(_))));
    let log = log_path;
    assert!(
        log.contains(
            "--trust-server-cert-failures=unknown-ca,cn-mismatch,expired,not-yet-valid,other"
        ),
        "{log}"
    );

    // 证书弹窗拒绝 → 取消，不再重试。
    hub.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let mut asked = 0;
    let (result, _) = recv_until_done(&mut hub, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskCert { .. }) {
            asked += 1;
            assert!(hub.respond(Reply::Cert { accept: false }));
        }
    });
    assert_eq!(asked, 1);
    assert_eq!(result.unwrap_err().kind, TaskErrorKind::Cancelled);
}

#[test]
fn cert_retry_falls_back_to_old_trust_server_cert_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let script = write_script(
        tmp.path(),
        "svn-cert-old",
        &format!(
            r#"if [ "$1" = "help" ]; then echo "  --trust-server-cert"; exit 0; fi
case " $* " in
  *" --trust-server-cert "*) ;;
  *) printf 'svn: E230001: certificate verification failed\n' >&2; exit 1 ;;
esac
cat <<'XML'
{xml}
XML"#,
            xml = INFO_XML
        ),
    );
    let mut hub = hub_for(tmp.path(), &script);
    hub.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let (result, log_path) = recv_until_done(&mut hub, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskCert { .. }) {
            assert!(hub.respond(Reply::Cert { accept: true }));
        }
    });
    assert!(matches!(result, Ok(TaskResult::Info(_))));
    let log = log_path;
    assert!(
        log.contains("--trust-server-cert --non-interactive"),
        "{log}"
    );
    assert!(!log.contains("--trust-server-cert-failures="), "{log}");
}

#[test]
fn cancel_kills_task_and_busy_rejects_concurrent_start() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("started");
    let script = write_script(
        tmp.path(),
        "svn-sleep",
        &format!(
            r#"if [ "$1" = "help" ]; then exit 0; fi
echo started > '{marker}'
exec sleep 30"#,
            marker = marker.display()
        ),
    );
    let mut hub = hub_for(tmp.path(), &script);
    let run_id = hub
        .start(SvnOp::Info {
            target: "https://example.com/svn/repo".into(),
        })
        .unwrap();
    assert_eq!(run_id, 1);

    // 等假脚本真正跑起来
    let deadline = Instant::now() + Duration::from_secs(3);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "fake svn did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(hub.is_busy());
    let err = hub
        .start(SvnOp::List {
            url: "https://example.com/svn/repo".into(),
        })
        .unwrap_err();
    assert!(matches!(err, StartError::Busy(_)));
    assert_eq!(err.to_string(), "已有任务在运行，请先等待完成或取消");

    hub.cancel();
    let started = Instant::now();
    let (result, log_path) = recv_until_done(&mut hub, Duration::from_secs(5), |_, _| {});
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "cancel took too long"
    );
    let err = result.unwrap_err();
    assert_eq!(err.kind, TaskErrorKind::Cancelled);
    assert_eq!(err.message, "任务已取消");
    assert!(!hub.is_busy());
    // 被取消的任务只记录已发出的命令事件，不写日志文件，也不产生错误摘要
    let log = log_path;
    assert!(log.contains("svn --non-interactive"), "{log}");
    assert!(!log.contains("错误:"), "{log}");
}

#[test]
fn missing_svn_binary_reports_spawn_error() {
    let _tmp = tempfile::tempdir().unwrap();
    let mut hub = Hub::new(HubOptions {
        trust_server_cert: false,
        svn_bin: "/nonexistent/svnwb-fake-svn".into(),
    });
    hub.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let (result, _) = recv_until_done(&mut hub, Duration::from_secs(3), |_, _| {});
    let err = result.unwrap_err();
    assert_eq!(err.kind, TaskErrorKind::Spawn);
    assert!(err.message.contains("未找到 svn 命令"), "{}", err.message);
}

#[test]
fn tasks_emit_log_events_without_creating_log_files() {
    let tmp = tempfile::tempdir().unwrap();
    let script = write_script(
        tmp.path(),
        "svn-ok",
        &format!("cat <<'XML'\n{INFO_XML}\nXML"),
    );
    let mut hub = hub_for(tmp.path(), &script);
    hub.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let (result, log) = recv_until_done(&mut hub, Duration::from_secs(3), |_, _| {});
    assert!(matches!(result, Ok(TaskResult::Info(_))));
    assert!(log.contains("svn --non-interactive"), "{log}");
    let mut entries: Vec<String> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["svn-ok".to_owned()]);
}

#[test]
fn remember_password_persists_and_auto_reuses_without_prompting_again() {
    let tmp = tempfile::tempdir().unwrap();
    let auth_dir = tmp.path().join("auth/svn.simple");
    let script = write_script(
        tmp.path(),
        "svn-remember",
        &format!(
            r#"if [ "$1" = "help" ]; then exit 0; fi
case " $* " in
  *" --username alice "*" --password secret "*)
    cat <<'XML'
{INFO_XML}
XML
    exit 0
    ;;
  *)
    printf 'Authentication realm: <https://example.com:443> Repo\nsvn: E170001: Authentication error\n' >&2
    exit 1
    ;;
esac"#
        ),
    );

    // 第一次运行：勾选记住密码（即使 svn 自身不写明文缓存，Runner 也必须写入 auth_dir）
    let mut hub1 = hub_for(tmp.path(), &script).with_auth_dir(auth_dir.clone());
    hub1.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let mut asked_first = 0usize;
    let (res1, _) = recv_until_done(&mut hub1, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskAuth { .. }) {
            asked_first += 1;
            hub.respond(Reply::Auth {
                username: "alice".into(),
                password: "secret".into(),
                remember: true,
            });
        }
    });
    assert!(res1.is_ok(), "first run failed: {res1:?}");
    assert_eq!(asked_first, 1);

    // 第二次运行（新 Hub，模拟重启应用）：自动复用缓存凭据，不再弹 AskAuth
    let mut hub2 = hub_for(tmp.path(), &script).with_auth_dir(auth_dir.clone());
    hub2.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let mut asked_second = 0usize;
    let (res2, log2) = recv_until_done(&mut hub2, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskAuth { .. }) {
            asked_second += 1;
            hub.respond(Reply::Cancel);
        }
    });
    assert!(res2.is_ok(), "second run failed: {res2:?}\n{log2}");
    assert_eq!(asked_second, 0, "cached credential should avoid AskAuth");
    assert!(!log2.contains("secret"), "password leaked in log:\n{log2}");

    // 密码失效后：自动回退弹出 AskAuth，新密码验证通过后覆盖旧缓存
    let script_new = write_script(
        tmp.path(),
        "svn-remember-new",
        &format!(
            r#"if [ "$1" = "help" ]; then exit 0; fi
case " $* " in
  *" --username alice "*" --password newpass "*)
    cat <<'XML'
{INFO_XML}
XML
    exit 0
    ;;
  *)
    printf 'Authentication realm: <https://example.com:443> Repo\nsvn: E170001: Authentication error\n' >&2
    exit 1
    ;;
esac"#
        ),
    );
    let mut hub3 = hub_for(tmp.path(), &script_new).with_auth_dir(auth_dir.clone());
    hub3.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let mut asked_third = 0usize;
    let (res3, _) = recv_until_done(&mut hub3, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskAuth { .. }) {
            asked_third += 1;
            hub.respond(Reply::Auth {
                username: "alice".into(),
                password: "newpass".into(),
                remember: true,
            });
        }
    });
    assert!(res3.is_ok(), "third run failed: {res3:?}");
    assert_eq!(asked_third, 1);

    let mut hub4 = hub_for(tmp.path(), &script_new).with_auth_dir(auth_dir);
    hub4.start(SvnOp::Info {
        target: "https://example.com/svn/repo".into(),
    })
    .unwrap();
    let mut asked_fourth = 0usize;
    let (res4, _) = recv_until_done(&mut hub4, Duration::from_secs(5), |hub, event| {
        if matches!(event, Event::AskAuth { .. }) {
            asked_fourth += 1;
            hub.respond(Reply::Cancel);
        }
    });
    assert!(res4.is_ok(), "fourth run failed: {res4:?}");
    assert_eq!(asked_fourth, 0, "updated credential should be reused");
}
