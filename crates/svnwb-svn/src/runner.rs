//! svn 子进程执行、统一参数装饰、认证/证书重试与输出解析（日志仅通过事件显示，不落盘）。

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use svnwb_core::auth::{
    cached_credentials, cached_credentials_for_realm, canonical_realm, extract_realm_from_output,
    extract_url_from_output, find_existing_realm_for_url, save_credential,
};
use svnwb_core::download::{
    Depth, LocalKind, TreeDecision, exclude_paths, restore_roots, tree_decision,
};
use svnwb_core::encoding::{decode_diff_output, diff_stats};
use svnwb_core::urlutil::decode_svn_url;
use svnwb_core::xml::{
    find_commit_revision, parse_info, parse_info_repo, parse_info_url, parse_list_xml,
    parse_log_xml, parse_status_xml,
};

use crate::binary::svn_command;
use crate::command::{LogDiffTarget, LogSource, SvnOp};
use crate::local;
use crate::types::{Event, LogKind, Reply, TaskError, TaskResult};

/// 认证失败的典型 svn 输出片段。
pub const AUTH_HINTS: [&str; 7] = [
    "E170001",
    "E215004",
    "Authentication error",
    "authorization failed",
    "Authentication failed",
    "No more credentials",
    "password for",
];

/// 证书校验失败的典型 svn 输出片段。
pub const CERT_HINTS: [&str; 3] = [
    "E230001",
    "certificate verification failed",
    "Server SSL certificate",
];

/// 一次任务的 svn 登录凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    pub remember: bool,
}

/// 判断文本是否包含任一提示（大小写不敏感）。
pub fn contains_any(text: &str, hints: &[&str]) -> bool {
    let lower = text.to_lowercase();
    hints
        .iter()
        .any(|hint| lower.contains(&hint.to_lowercase()))
}

fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_owned();
    }
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// 命令转显示文本：`--password` 的值打码为 `******`，其余参数按 shell 规则引用。
pub fn render_command(args: &[String]) -> String {
    let mut out: Vec<String> = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--password" && i + 1 < args.len() {
            out.push(shell_quote(arg));
            out.push("******".to_owned());
            i += 2;
            continue;
        }
        out.push(shell_quote(arg));
        i += 1;
    }
    out.join(" ")
}

/// 统一装饰：证书参数 + `--non-interactive` + 凭据参数。返回的 `[0]` 固定为占位 `"svn"`。
pub fn decorate(
    base: &[String],
    creds: Option<&Credentials>,
    trust_flags: &[String],
) -> Vec<String> {
    let mut real = vec!["svn".to_owned()];
    real.extend(trust_flags.iter().cloned());
    real.push("--non-interactive".to_owned());
    if let Some(creds) = creds {
        real.push("--username".to_owned());
        real.push(creds.username.clone());
        if !creds.password.is_empty() {
            real.push("--password".to_owned());
            real.push(creds.password.clone());
        }
        if creds.remember {
            real.push("--config-option".to_owned());
            real.push("servers:global:store-plaintext-passwords=yes".to_owned());
        } else {
            real.push("--no-auth-cache".to_owned());
        }
    }
    real.extend(base.iter().cloned());
    real
}

#[derive(Clone, Copy)]
enum Sink<'a> {
    Log,
    Buffer,
    Bytes,
    File(&'a Path),
}

enum StreamLine {
    Out(String),
    Err(String),
}

struct ExecOutput {
    code: i32,
    lines: Vec<String>,
    raw: Vec<u8>,
    err_lines: Vec<String>,
}

fn spawn_line_reader<R: Read + Send + 'static>(
    reader: R,
    is_err: bool,
    tx: Sender<StreamLine>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    while matches!(buf.last(), Some(b'\n' | b'\r')) {
                        buf.pop();
                    }
                    let line = String::from_utf8_lossy(&buf).into_owned();
                    let message = if is_err {
                        StreamLine::Err(line)
                    } else {
                        StreamLine::Out(line)
                    };
                    if tx.send(message).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

pub(crate) struct Runner {
    run_id: u64,
    svn_bin: String,
    auth_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    events: Sender<Event>,
    replies: Receiver<Reply>,
    creds: Option<Credentials>,
    creds_from_cache: bool,
    tried_cached_auth: bool,
    creds_saved: bool,
    op_url_hint: Option<String>,
    last_auth_realm: Option<String>,
    last_auth_url: Option<String>,
    trust_cert: bool,
    trust_flags_cache: Option<Vec<String>>,
    ask_count: u32,
}

impl Runner {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        run_id: u64,
        svn_bin: String,
        auth_dir: PathBuf,
        cancel: Arc<AtomicBool>,
        events: Sender<Event>,
        replies: Receiver<Reply>,
        trust_cert: bool,
    ) -> Self {
        Self {
            run_id,
            svn_bin,
            auth_dir,
            cancel,
            events,
            replies,
            creds: None,
            creds_from_cache: false,
            tried_cached_auth: false,
            creds_saved: false,
            op_url_hint: None,
            last_auth_realm: None,
            last_auth_url: None,
            trust_cert,
            trust_flags_cache: None,
            ask_count: 0,
        }
    }

    fn log(&mut self, kind: LogKind, text: impl Into<String>) {
        let text = text.into();
        let _ = self.events.send(Event::Log {
            run_id: self.run_id,
            text,
            kind,
        });
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// 执行一个操作；错误只记录日志，由调用方统一发送 Done。
    pub(crate) fn run(mut self, op: &SvnOp) -> Result<TaskResult, TaskError> {
        self.op_url_hint = Self::infer_op_url(op);
        let result = self.execute(op);
        if let Err(err) = &result
            && !err.is_cancelled()
        {
            self.log(LogKind::Err, format!("错误: {}", err.message));
        }
        result
    }

    fn local_wc_url(&self, dir: &Path) -> Option<String> {
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            return None;
        }
        let out = svn_command(&self.svn_bin)
            .args(["info", "--xml", "--non-interactive"])
            .arg(dir)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let url = parse_info_url(&String::from_utf8_lossy(&out.stdout));
        (!url.is_empty()).then_some(url)
    }

    fn infer_op_url(op: &SvnOp) -> Option<String> {
        match op {
            SvnOp::Info { target } => {
                if target.starts_with("http://")
                    || target.starts_with("https://")
                    || target.starts_with("svn://")
                {
                    Some(target.clone())
                } else {
                    None
                }
            }
            SvnOp::List { url }
            | SvnOp::Export { url, .. }
            | SvnOp::MeldPair { url, .. }
            | SvnOp::Download { url, .. }
            | SvnOp::Switch { url, .. }
            | SvnOp::ReverseMerge { url, .. } => Some(url.clone()),
            SvnOp::Relocate { to, .. } | SvnOp::BranchTag { to, .. } => Some(to.clone()),
            SvnOp::Log {
                source: LogSource::Url(url),
                ..
            } => Some(url.clone()),
            SvnOp::LogDiff {
                target: LogDiffTarget::File(url),
                ..
            }
            | SvnOp::LogDiff {
                target: LogDiffTarget::Whole { url: Some(url), .. },
                ..
            } => Some(url.clone()),
            _ => None,
        }
    }

    fn lookup_cached_auth(&self, cwd: Option<&Path>) -> Option<Credentials> {
        if let Some(realm) = self.last_auth_realm.as_deref()
            && let Some(hit) = cached_credentials_for_realm(realm, &self.auth_dir)
        {
            return Some(Credentials {
                username: hit.username,
                password: hit.password,
                remember: false,
            });
        }
        let url = self
            .last_auth_url
            .clone()
            .or_else(|| self.op_url_hint.clone())
            .or_else(|| cwd.and_then(|dir| self.local_wc_url(dir)));
        let url = url?;
        let hit = cached_credentials(&url, &self.auth_dir)?;
        Some(Credentials {
            username: hit.username,
            password: hit.password,
            remember: false,
        })
    }

    fn persist_remembered_credentials(&mut self, cwd: Option<&Path>, output: &ExecOutput) {
        let Some(creds) = self.creds.clone() else {
            return;
        };
        if !creds.remember || self.creds_from_cache || self.creds_saved {
            return;
        }
        let url = self
            .last_auth_url
            .clone()
            .or_else(|| self.op_url_hint.clone())
            .or_else(|| cwd.and_then(|dir| self.local_wc_url(dir)))
            .or_else(|| {
                let parsed = parse_info_url(&Self::join_lines(&output.lines));
                (!parsed.is_empty()).then_some(parsed)
            });
        let realm = self.last_auth_realm.clone().or_else(|| {
            let url = url.as_deref()?;
            find_existing_realm_for_url(url, &self.auth_dir).or_else(|| canonical_realm(url))
        });
        let Some(realm) = realm else {
            return;
        };
        match save_credential(&self.auth_dir, &realm, &creds.username, &creds.password) {
            Ok(_) => {
                self.creds_saved = true;
                self.log(LogKind::Info, "已保存 SVN 登录凭据到本地缓存");
            }
            Err(err) => {
                self.log(LogKind::Warn, format!("保存 SVN 登录凭据失败: {err}"));
            }
        }
    }

    fn wait_reply(&mut self) -> Result<Reply, TaskError> {
        loop {
            if self.is_cancelled() {
                return Err(TaskError::cancelled());
            }
            match self.replies.recv_timeout(Duration::from_millis(25)) {
                Ok(reply) => return Ok(reply),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(TaskError::cancelled()),
            }
        }
    }

    fn ask_auth(&mut self, message: &str) -> Result<(), TaskError> {
        self.ask_count += 1;
        if self.ask_count > 3 {
            return Err(TaskError::failed(None, "多次验证未通过，已中止本次操作"));
        }
        let _ = self.events.send(Event::AskAuth {
            run_id: self.run_id,
            message: message.to_owned(),
        });
        match self.wait_reply()? {
            Reply::Auth {
                username,
                password,
                remember,
            } => {
                self.creds = Some(Credentials {
                    username,
                    password,
                    remember,
                });
                Ok(())
            }
            Reply::Cancel => Err(TaskError::cancelled()),
            Reply::Cert { .. } => Err(TaskError::failed(None, "认证答复类型不匹配")),
        }
    }

    fn ask_cert(&mut self, message: &str) -> Result<(), TaskError> {
        self.ask_count += 1;
        if self.ask_count > 3 {
            return Err(TaskError::failed(None, "多次验证未通过，已中止本次操作"));
        }
        let _ = self.events.send(Event::AskCert {
            run_id: self.run_id,
            message: message.to_owned(),
        });
        match self.wait_reply()? {
            Reply::Cert { accept: true } => {
                self.trust_cert = true;
                self.trust_flags_cache = None;
                Ok(())
            }
            Reply::Cert { accept: false } | Reply::Cancel => Err(TaskError::cancelled()),
            Reply::Auth { .. } => Err(TaskError::failed(None, "证书答复类型不匹配")),
        }
    }

    fn trust_flags(&mut self) -> Vec<String> {
        if let Some(cached) = &self.trust_flags_cache {
            return cached.clone();
        }
        let flags = if self.trust_cert {
            let has_new_flag = svn_command(&self.svn_bin)
                .args(["help", "checkout"])
                .stdin(Stdio::null())
                .output()
                .ok()
                .map(|out| {
                    String::from_utf8_lossy(&out.stdout).contains("--trust-server-cert-failures")
                })
                .unwrap_or(false);
            if has_new_flag {
                vec![
                    "--trust-server-cert-failures=unknown-ca,cn-mismatch,expired,not-yet-valid,other"
                        .to_owned(),
                ]
            } else {
                vec!["--trust-server-cert".to_owned()]
            }
        } else {
            Vec::new()
        };
        self.trust_flags_cache = Some(flags.clone());
        flags
    }

    /// 运行一条基础命令，失败时按提示弹认证/证书并重试；返回最后一次成功输出。
    fn run_command(
        &mut self,
        base: &[String],
        cwd: Option<&Path>,
        sink: Sink<'_>,
    ) -> Result<ExecOutput, TaskError> {
        let mut last_code: Option<i32> = None;
        for attempt in 0..6 {
            if self.is_cancelled() {
                return Err(TaskError::cancelled());
            }
            let flags = self.trust_flags();
            let real = decorate(base, self.creds.as_ref(), &flags);
            let mut label = format!("$ {}", render_command(&real));
            if attempt > 0 {
                label.push_str(&format!("    # 第 {} 次重试", attempt + 1));
            }
            self.log(LogKind::Cmd, label);
            let output = self.exec(&real, cwd, sink)?;
            if output.code == 0 {
                self.persist_remembered_credentials(cwd, &output);
                return Ok(output);
            }
            last_code = Some(output.code);
            if self.is_cancelled() {
                return Err(TaskError::cancelled());
            }
            let mut all = output.lines.clone();
            all.extend(output.err_lines.iter().cloned());
            let text = all.join("\n");
            if contains_any(&text, &CERT_HINTS) && flags.is_empty() {
                self.ask_cert(&text)?;
                continue;
            }
            if contains_any(&text, &AUTH_HINTS) {
                if let Some(realm) = extract_realm_from_output(&text) {
                    self.last_auth_realm = Some(realm);
                }
                if let Some(url) = extract_url_from_output(&text) {
                    self.last_auth_url = Some(url);
                }
                if !self.tried_cached_auth && self.creds.is_none() {
                    self.tried_cached_auth = true;
                    if let Some(cached) = self.lookup_cached_auth(cwd) {
                        self.creds_from_cache = true;
                        self.creds = Some(cached);
                        self.log(LogKind::Info, "已使用本地缓存的 SVN 凭据重试");
                        continue;
                    }
                }
                self.creds_from_cache = false;
                self.creds_saved = false;
                self.ask_auth(&text)?;
                continue;
            }
            let mut tail = output.lines.clone();
            if tail.len() > 8 {
                tail = tail.split_off(tail.len() - 8);
            }
            let mut err_tail = output.err_lines.clone();
            if err_tail.len() > 4 {
                err_tail = err_tail.split_off(err_tail.len() - 4);
            }
            tail.extend(err_tail);
            let detail = tail.join("\n").trim().to_owned();
            let message = if detail.is_empty() {
                format!("svn 命令失败（退出码 {}）", output.code)
            } else {
                format!("svn 命令失败（退出码 {}）\n{detail}", output.code)
            };
            return Err(TaskError::failed(last_code, message));
        }
        Err(TaskError::failed(
            last_code,
            "多次验证未通过，已中止本次操作",
        ))
    }

    fn spawn_command(&self, real: &[String], cwd: Option<&Path>) -> Result<Child, TaskError> {
        let mut cmd = svn_command(&self.svn_bin);
        if real.len() > 1 {
            cmd.args(&real[1..]);
        }
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.spawn().map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                TaskError::spawn(format!(
                    "未找到 svn 命令（{}），请先安装 Subversion 客户端",
                    self.svn_bin
                ))
            } else {
                TaskError::spawn(format!("无法启动 svn 命令: {err}"))
            }
        })
    }

    fn exec(
        &mut self,
        real: &[String],
        cwd: Option<&Path>,
        sink: Sink<'_>,
    ) -> Result<ExecOutput, TaskError> {
        match sink {
            Sink::Log | Sink::Buffer => self.exec_lines(real, cwd, matches!(sink, Sink::Log)),
            Sink::Bytes => self.exec_raw(real, cwd, None),
            Sink::File(path) => {
                let path = path.to_path_buf();
                self.exec_raw(real, cwd, Some(&path))
            }
        }
    }

    fn exec_lines(
        &mut self,
        real: &[String],
        cwd: Option<&Path>,
        stream_log: bool,
    ) -> Result<ExecOutput, TaskError> {
        let mut child = self.spawn_command(real, cwd)?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TaskError::spawn("无法读取 svn 标准输出"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| TaskError::spawn("无法读取 svn 标准错误"))?;
        let (tx, rx) = mpsc::channel::<StreamLine>();
        let out_thread = spawn_line_reader(stdout, false, tx.clone());
        let err_thread = spawn_line_reader(stderr, true, tx.clone());
        drop(tx);

        let mut out_lines: Vec<String> = Vec::new();
        let mut err_lines: Vec<String> = Vec::new();
        let code: i32;

        let handle_line = |this: &mut Self,
                           item: StreamLine,
                           out_lines: &mut Vec<String>,
                           err_lines: &mut Vec<String>| match item {
            StreamLine::Out(line) => {
                if stream_log {
                    this.log(LogKind::Info, line.clone());
                }
                out_lines.push(line);
            }
            StreamLine::Err(line) => {
                this.log(LogKind::Warn, line.clone());
                err_lines.push(line);
            }
        };

        loop {
            if self.is_cancelled() {
                let _ = child.kill();
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(item) => handle_line(self, item, &mut out_lines, &mut err_lines),
                Err(RecvTimeoutError::Timeout) => {
                    if let Ok(Some(status)) = child.try_wait() {
                        // 子进程已结束，收取读取线程里剩余的输出。
                        loop {
                            match rx.recv_timeout(Duration::from_millis(200)) {
                                Ok(item) => handle_line(self, item, &mut out_lines, &mut err_lines),
                                Err(RecvTimeoutError::Disconnected) => break,
                                Err(RecvTimeoutError::Timeout) => {
                                    if out_thread.is_finished() && err_thread.is_finished() {
                                        break;
                                    }
                                }
                            }
                        }
                        code = status.code().unwrap_or(1);
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let status = child
                        .wait()
                        .map_err(|err| TaskError::spawn(format!("等待 svn 退出失败: {err}")))?;
                    code = status.code().unwrap_or(1);
                    break;
                }
            }
        }
        let _ = out_thread.join();
        let _ = err_thread.join();
        if self.is_cancelled() {
            return Err(TaskError::cancelled());
        }
        Ok(ExecOutput {
            code,
            lines: out_lines,
            raw: Vec::new(),
            err_lines,
        })
    }

    fn exec_raw(
        &mut self,
        real: &[String],
        cwd: Option<&Path>,
        file_out: Option<&Path>,
    ) -> Result<ExecOutput, TaskError> {
        let mut child = self.spawn_command(real, cwd)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| TaskError::spawn("无法读取 svn 标准输出"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| TaskError::spawn("无法读取 svn 标准错误"))?;

        let (raw_tx, raw_rx) = mpsc::channel::<io::Result<Vec<u8>>>();
        let out_thread = match file_out {
            Some(path) => {
                let path = path.to_path_buf();
                thread::spawn(move || {
                    let result = (|| -> io::Result<Vec<u8>> {
                        let mut file = File::create(&path)?;
                        io::copy(&mut stdout, &mut file)?;
                        file.flush()?;
                        Ok(Vec::new())
                    })();
                    let _ = raw_tx.send(result);
                })
            }
            None => thread::spawn(move || {
                let mut buf = Vec::new();
                let result = stdout.read_to_end(&mut buf).map(|_| buf);
                let _ = raw_tx.send(result);
            }),
        };

        let (etx, erx) = mpsc::channel::<StreamLine>();
        let err_thread = spawn_line_reader(stderr, true, etx);

        let mut err_lines: Vec<String> = Vec::new();
        let code: i32;
        loop {
            if self.is_cancelled() {
                let _ = child.kill();
            }
            while let Ok(StreamLine::Err(line)) = erx.try_recv() {
                self.log(LogKind::Warn, line.clone());
                err_lines.push(line);
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    code = status.code().unwrap_or(1);
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(15)),
                Err(err) => {
                    let _ = child.kill();
                    return Err(TaskError::spawn(format!("等待 svn 退出失败: {err}")));
                }
            }
        }
        // 先等输出线程落盘/收完，再收 stderr（通道会缓存剩余行）。
        let raw_result = raw_rx
            .recv()
            .map_err(|_| TaskError::spawn("读取 svn 输出线程异常结束"))?;
        let _ = out_thread.join();
        let _ = err_thread.join();
        while let Ok(StreamLine::Err(line)) = erx.try_recv() {
            self.log(LogKind::Warn, line.clone());
            err_lines.push(line);
        }
        if self.is_cancelled() {
            return Err(TaskError::cancelled());
        }
        let raw = raw_result
            .map_err(|err| TaskError::failed(Some(code), format!("写出 svn 输出失败: {err}")))?;
        Ok(ExecOutput {
            code,
            lines: Vec::new(),
            raw,
            err_lines,
        })
    }

    fn join_lines(lines: &[String]) -> String {
        lines.join("\n")
    }

    fn update_depth(&mut self, dst: &Path, rel: &str, depth: Depth) -> Result<(), TaskError> {
        let args = vec![
            "update".to_owned(),
            format!("--set-depth={}", depth.arg()),
            rel.to_owned(),
        ];
        self.run_command(&args, Some(dst), Sink::Log)?;
        Ok(())
    }

    fn restore_excludes(&mut self, dst: &Path, restore: &[String]) -> Result<(), TaskError> {
        // 被排除的条目本地不存在，恢复时无需判断存在性，直接拉回（目录或文件均可）。
        for rel in restore_roots(restore) {
            self.log(LogKind::Warn, format!("[恢复] {rel}"));
            self.update_depth(dst, &rel, Depth::Infinity)?;
        }
        Ok(())
    }

    fn enforce_excludes(&mut self, dst: &Path, excludes: &[String]) -> Result<(), TaskError> {
        for rel in exclude_paths(excludes) {
            if local::existing_rel_path(dst, &rel).is_some() {
                self.log(LogKind::Warn, format!("[EXCLUDE] {rel}"));
                self.update_depth(dst, &rel, Depth::Exclude)?;
            }
        }
        Ok(())
    }

    fn walk_download(
        &mut self,
        dst: &Path,
        rel: &str,
        excludes: &[String],
    ) -> Result<(), TaskError> {
        if self.is_cancelled() {
            return Err(TaskError::cancelled());
        }
        match tree_decision(rel, excludes) {
            TreeDecision::Exclude => {
                self.log(LogKind::Warn, format!("[EXCLUDE] {rel}"));
                self.update_depth(dst, rel, Depth::Exclude)?;
            }
            TreeDecision::Expand => {
                self.update_depth(dst, rel, Depth::Immediates)?;
                for name in local::local_dirs(dst, rel) {
                    self.walk_download(dst, &format!("{rel}/{name}"), excludes)?;
                }
            }
            TreeDecision::Recursive => {
                self.update_depth(dst, rel, Depth::Infinity)?;
            }
        }
        Ok(())
    }

    fn download(
        &mut self,
        url: &str,
        dst: &Path,
        excludes: &[String],
        restore: &[String],
    ) -> Result<TaskResult, TaskError> {
        let kind = local::read_local_kind(url, dst, &self.svn_bin);
        match kind {
            LocalKind::File => Err(TaskError::failed(
                None,
                format!("本地目录路径已被文件占用: {}", dst.display()),
            )),
            LocalKind::Other => {
                let existing = svn_command(&self.svn_bin)
                    .args(["info", "--xml", "--non-interactive"])
                    .arg(dst)
                    .stdin(Stdio::null())
                    .output()
                    .ok()
                    .map(|out| parse_info_url(&String::from_utf8_lossy(&out.stdout)))
                    .unwrap_or_default();
                Err(TaskError::failed(
                    None,
                    format!(
                        "目标目录已是其他来源的工作副本，不能重复下载\n  现有来源: {existing}\n  本次来源: {url}\n请更换本地目录，或确认后删除该目录再试。"
                    ),
                ))
            }
            LocalKind::Unknown => Err(TaskError::failed(
                None,
                format!(
                    "本地目录非空且不是 SVN 工作副本，无法直接检出: {}",
                    dst.display()
                ),
            )),
            LocalKind::Same => {
                self.log(
                    LogKind::Info,
                    "目标已是同一来源的工作副本，改为增量更新（svn update）",
                );
                self.run_command(&["update".to_owned()], Some(dst), Sink::Log)?;
                self.restore_excludes(dst, restore)?;
                self.enforce_excludes(dst, excludes)?;
                self.log(LogKind::Ok, "======== 增量更新完成 ========");
                Ok(TaskResult::Downloaded {
                    updated: true,
                    dst: dst.to_path_buf(),
                })
            }
            LocalKind::None | LocalKind::Fresh => {
                if let Some(parent) = dst.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = fs::create_dir_all(parent);
                }
                self.log(LogKind::Phase, "============ SVN 下载 ============");
                self.log(LogKind::Info, format!("目标: {}", dst.display()));
                let args = vec![
                    "checkout".to_owned(),
                    "--depth=immediates".to_owned(),
                    url.to_owned(),
                    dst.to_string_lossy().into_owned(),
                ];
                let parent = dst.parent().map(Path::to_path_buf);
                self.run_command(&args, parent.as_deref(), Sink::Log)?;
                for name in local::local_dirs(dst, "") {
                    self.walk_download(dst, &name, excludes)?;
                }
                // 逐层算法只处理目录；排除清单里的单个文件在这里补一刀。
                self.enforce_excludes(dst, excludes)?;
                self.log(LogKind::Ok, "======== 下载完成 ========");
                Ok(TaskResult::Downloaded {
                    updated: false,
                    dst: dst.to_path_buf(),
                })
            }
        }
    }

    fn cat_to_rev(&mut self, url: &str, rev: &str, out: &Path) -> Result<(), TaskError> {
        let tag = format!("{url}@{rev}");
        let args = vec!["cat".to_owned(), "-r".to_owned(), rev.to_owned(), tag];
        match self.run_command(&args, None, Sink::File(out)) {
            Ok(_) => Ok(()),
            Err(err) if err.is_cancelled() => Err(err),
            Err(err) if err.message.contains("160013") || err.message.contains("E200009") => {
                // 该版本不存在此路径（本版本新增/删除）：写空文件让左右对比继续。
                let _ = fs::write(out, b"");
                Ok(())
            }
            Err(err) => {
                let _ = fs::remove_file(out);
                Err(err)
            }
        }
    }

    fn execute(&mut self, op: &SvnOp) -> Result<TaskResult, TaskError> {
        match op {
            SvnOp::Info { target: _ } => {
                let args = op.base_args();
                let out = self.run_command(&args, None, Sink::Buffer)?;
                let info = parse_info(&Self::join_lines(&out.lines))
                    .filter(|info| !info.url.is_empty())
                    .ok_or_else(|| TaskError::parse("无法解析 svn info 输出"))?;
                Ok(TaskResult::Info(info))
            }
            SvnOp::Status { wc } => {
                let args = op.base_args();
                let out = self.run_command(&args, Some(wc), Sink::Buffer)?;
                let items = parse_status_xml(&Self::join_lines(&out.lines))
                    .map_err(|err| TaskError::parse(err.0))?;
                Ok(TaskResult::Status(items))
            }
            SvnOp::Update { wc } => {
                self.log(LogKind::Phase, format!("更新工作副本: {}", wc.display()));
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                Ok(TaskResult::Updated)
            }
            SvnOp::Add { wc, paths } => {
                self.log(LogKind::Phase, format!("加入版本控制: {} 项", paths.len()));
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                Ok(TaskResult::Completed)
            }
            SvnOp::Revert {
                wc,
                shallow,
                deep_roots,
            } => {
                self.log(
                    LogKind::Phase,
                    format!(
                        "恢复所选（丢弃本地修改）: {} 项",
                        shallow.len() + deep_roots.len()
                    ),
                );
                if !shallow.is_empty() {
                    let mut args = vec!["revert".to_owned(), "--depth=empty".to_owned()];
                    args.extend(shallow.iter().cloned());
                    self.run_command(&args, Some(wc), Sink::Log)?;
                }
                if !deep_roots.is_empty() {
                    let mut args = vec!["revert".to_owned(), "--depth=infinity".to_owned()];
                    args.extend(deep_roots.iter().cloned());
                    self.run_command(&args, Some(wc), Sink::Log)?;
                }
                Ok(TaskResult::Completed)
            }
            SvnOp::Delete { wc, paths } => {
                self.log(LogKind::Phase, format!("删除所选: {} 项", paths.len()));
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                Ok(TaskResult::Completed)
            }
            SvnOp::Commit { wc, message, paths } => {
                let targets = if paths.is_empty() {
                    "整个工作副本".to_owned()
                } else {
                    paths.join(", ")
                };
                self.log(LogKind::Phase, format!("提交: {targets}"));
                let args = op.base_args();
                let out = self.run_command(&args, Some(wc), Sink::Log)?;
                let revision = find_commit_revision(&out.lines);
                if let Some(rev) = &revision {
                    self.log(
                        LogKind::Ok,
                        format!("======== 提交完成，新版本 r{rev} ========"),
                    );
                } else {
                    self.log(LogKind::Ok, "没有需要提交的改动。");
                }
                let _ = message;
                Ok(TaskResult::Committed { revision })
            }
            SvnOp::Diff { wc, path: _ } => {
                let target = match &op {
                    SvnOp::Diff { path: Some(p), .. } if !p.trim().is_empty() => p.clone(),
                    _ => wc.display().to_string(),
                };
                self.log(LogKind::Phase, format!("生成差异: {target}（本地未提交）"));
                let args = op.base_args();
                let out = self.run_command(&args, Some(wc), Sink::Bytes)?;
                let lines = decode_diff_output(&out.raw);
                let stats = diff_stats(&lines);
                Ok(TaskResult::Diff { lines, stats })
            }
            SvnOp::Cat { wc, path, out } => {
                self.log(LogKind::Phase, format!("导出对比基线: {path}"));
                let args = op.base_args();
                let result = self.run_command(&args, Some(wc), Sink::File(out));
                if result.is_err() {
                    let _ = fs::remove_file(out);
                }
                result?;
                Ok(TaskResult::Cat { path: out.clone() })
            }
            SvnOp::Log { source, limit } => {
                let (target, cwd) = match source {
                    LogSource::WorkCopy(wc) => (wc.display().to_string(), Some(wc.as_path())),
                    LogSource::Url(url) => (url.clone(), None),
                };
                let effective_limit = if *limit == 0 {
                    50
                } else {
                    (*limit).clamp(1, 2000)
                };
                self.log(
                    LogKind::Phase,
                    format!("读取提交历史: {target}（最近 {effective_limit} 条）"),
                );
                let log_args = op.base_args();
                let out = self.run_command(&log_args, cwd, Sink::Buffer)?;
                let entries = parse_log_xml(&Self::join_lines(&out.lines));

                let info_target = match source {
                    LogSource::WorkCopy(wc) => fs::canonicalize(wc)
                        .unwrap_or_else(|_| wc.clone())
                        .to_string_lossy()
                        .into_owned(),
                    LogSource::Url(url) => url.clone(),
                };
                let info_args = vec!["info".to_owned(), "--xml".to_owned(), info_target];
                let (wc_url, root) = match self.run_command(&info_args, None, Sink::Buffer) {
                    Ok(info_out) => {
                        let (url, root) = parse_info_repo(&Self::join_lines(&info_out.lines));
                        (decode_svn_url(&url), decode_svn_url(&root))
                    }
                    Err(err) if err.is_cancelled() => return Err(err),
                    Err(err) => {
                        self.log(
                            LogKind::Warn,
                            format!("读取来源信息失败（提交历史换算降级）: {}", err.message),
                        );
                        (String::new(), String::new())
                    }
                };
                Ok(TaskResult::Log {
                    entries,
                    wc_url,
                    root,
                })
            }
            SvnOp::List { .. } => {
                let args = op.base_args();
                let out = self.run_command(&args, None, Sink::Buffer)?;
                let items = parse_list_xml(&Self::join_lines(&out.lines))
                    .map_err(|err| TaskError::parse(err.0))?;
                Ok(TaskResult::List(items))
            }
            SvnOp::LogDiff { rev, target } => {
                let (mut args, cwd) = match target {
                    LogDiffTarget::File(url) => (
                        vec![
                            "diff".to_owned(),
                            "--internal-diff".to_owned(),
                            "-c".to_owned(),
                            rev.clone(),
                            url.clone(),
                        ],
                        None,
                    ),
                    LogDiffTarget::Whole { url: Some(url), .. } => (
                        vec![
                            "diff".to_owned(),
                            "--internal-diff".to_owned(),
                            "-c".to_owned(),
                            rev.clone(),
                            url.clone(),
                        ],
                        None,
                    ),
                    LogDiffTarget::Whole { wc: Some(wc), .. } => (
                        vec![
                            "diff".to_owned(),
                            "--internal-diff".to_owned(),
                            "-c".to_owned(),
                            rev.clone(),
                        ],
                        Some(wc.as_path()),
                    ),
                    LogDiffTarget::Whole { .. } => {
                        return Err(TaskError::invalid("请先指定 SVN 地址或工作副本路径"));
                    }
                };
                let target_label = args
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "工作副本".to_owned());
                let _ = &mut args;
                self.log(
                    LogKind::Phase,
                    format!("生成版本差异: r{rev}（本次提交与上一版本）-> {target_label}"),
                );
                let out = self.run_command(&args, cwd, Sink::Bytes)?;
                let lines = decode_diff_output(&out.raw);
                let stats = diff_stats(&lines);
                Ok(TaskResult::Diff { lines, stats })
            }
            SvnOp::MeldPair {
                url,
                rev,
                left,
                right,
            } => {
                let prev = rev
                    .parse::<u64>()
                    .map(|n| n.saturating_sub(1).to_string())
                    .unwrap_or_else(|_| "0".to_owned());
                self.log(
                    LogKind::Phase,
                    format!("生成两版内容: r{prev} -> r{rev}  {url}"),
                );
                self.cat_to_rev(url, &prev, left)?;
                self.cat_to_rev(url, rev, right)?;
                Ok(TaskResult::Pair {
                    left: left.clone(),
                    right: right.clone(),
                })
            }
            SvnOp::Download {
                url,
                dst,
                excludes,
                restore,
            } => self.download(url, dst, excludes, restore),
            SvnOp::UpdateToRevision { wc, rev, depth } => {
                self.log(
                    LogKind::Phase,
                    format!(
                        "更新到版本: r{}（{}） {}",
                        rev.trim(),
                        depth.label(),
                        wc.display()
                    ),
                );
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                Ok(TaskResult::Updated)
            }
            SvnOp::Cleanup {
                wc,
                vacuum_pristines,
            } => {
                self.log(
                    LogKind::Phase,
                    format!(
                        "清理工作副本{}: {}",
                        if *vacuum_pristines {
                            "（压缩原始副本）"
                        } else {
                            ""
                        },
                        wc.display()
                    ),
                );
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                self.log(LogKind::Ok, "======== 清理完成 ========");
                Ok(TaskResult::Completed)
            }
            SvnOp::Resolve { wc, paths, accept } => {
                self.log(
                    LogKind::Phase,
                    format!("解决冲突（{}）: {} 项", accept.arg(), paths.len()),
                );
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                self.log(LogKind::Ok, "======== 冲突已标记为已解决 ========");
                Ok(TaskResult::Completed)
            }
            SvnOp::Switch { wc, url } => {
                self.log(
                    LogKind::Phase,
                    format!("切换工作副本到: {url}  {}", wc.display()),
                );
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                self.log(LogKind::Ok, "======== 切换完成 ========");
                Ok(TaskResult::Completed)
            }
            SvnOp::Relocate { wc, from, to } => {
                self.log(LogKind::Phase, format!("重定位工作副本: {from} -> {to}"));
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                self.log(LogKind::Ok, "======== 重定位完成 ========");
                Ok(TaskResult::Completed)
            }
            SvnOp::BranchTag { from, to, .. } => {
                self.log(LogKind::Phase, format!("创建分支/标签: {from} -> {to}"));
                let args = op.base_args();
                let out = self.run_command(&args, None, Sink::Log)?;
                let revision = find_commit_revision(&out.lines);
                if let Some(rev) = &revision {
                    self.log(
                        LogKind::Ok,
                        format!("======== 创建完成，新版本 r{rev} ========"),
                    );
                } else {
                    self.log(LogKind::Ok, "======== 创建完成 ========");
                }
                Ok(TaskResult::Committed { revision })
            }
            SvnOp::ReverseMerge { wc, url, rev } => {
                self.log(
                    LogKind::Phase,
                    format!("反向合并 r{rev} 的改动: {url} -> {}", wc.display()),
                );
                let args = op.base_args();
                self.run_command(&args, Some(wc), Sink::Log)?;
                self.log(
                    LogKind::Ok,
                    format!("======== 已撤销 r{rev} 的改动（本地修改，检查后提交）========"),
                );
                Ok(TaskResult::Completed)
            }
            SvnOp::Export { url, dst, .. } => {
                self.log(LogKind::Phase, "============ SVN 导出 ============");
                self.log(LogKind::Info, format!("地址: {url}"));
                self.log(LogKind::Info, format!("目标: {}", dst.display()));
                let args = op.base_args();
                self.run_command(&args, None, Sink::Log)?;
                self.log(LogKind::Ok, "======== 导出完成 ========");
                Ok(TaskResult::Exported(dst.clone()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn decorate_adds_interactive_cert_and_credential_flags() {
        let base = s(&["status", "--xml"]);
        let real = decorate(&base, None, &[]);
        assert_eq!(real, s(&["svn", "--non-interactive", "status", "--xml"]));

        let creds = Credentials {
            username: "alice".into(),
            password: "secret".into(),
            remember: false,
        };
        let real = decorate(&base, Some(&creds), &["--trust-server-cert".into()]);
        assert_eq!(
            real,
            s(&[
                "svn",
                "--trust-server-cert",
                "--non-interactive",
                "--username",
                "alice",
                "--password",
                "secret",
                "--no-auth-cache",
                "status",
                "--xml"
            ])
        );

        let creds_remember = Credentials {
            username: "alice".into(),
            password: "".into(),
            remember: true,
        };
        let real = decorate(&base, Some(&creds_remember), &[]);
        assert!(!real.contains(&"--password".to_owned()));
        assert!(!real.contains(&"--no-auth-cache".to_owned()));
        assert!(real.contains(&"--config-option".to_owned()));
        assert!(real.contains(&"servers:global:store-plaintext-passwords=yes".to_owned()));
    }

    #[test]
    fn render_command_masks_password_and_quotes_arguments() {
        let cmd = s(&[
            "svn",
            "--username",
            "alice",
            "--password",
            "s3cr3t pass",
            "commit",
            "-m",
            "修复 问题",
            "--config-option",
            "servers:global:store-plaintext-passwords=yes",
        ]);
        let text = render_command(&cmd);
        assert!(!text.contains("s3cr3t"));
        assert!(text.contains("--password ******"));
        assert!(text.contains("'修复 问题'"));
        assert!(text.contains("servers:global:store-plaintext-passwords=yes"));
        assert!(text.contains("alice"));
        assert_eq!(render_command(&s(&["a'b"])), "'a'\\''b'");
    }

    #[test]
    fn hint_matching_is_case_insensitive() {
        assert!(contains_any(
            "svn: E170001: Authentication error",
            &AUTH_HINTS
        ));
        assert!(contains_any(
            "SVN: E215004: No more credentials",
            &AUTH_HINTS
        ));
        assert!(contains_any(
            "svn: E230001: Server SSL certificate verification failed",
            &CERT_HINTS
        ));
        assert!(contains_any("certificate verification failed", &CERT_HINTS));
        assert!(!contains_any("svn: E155010 node not found", &AUTH_HINTS));
        assert!(!contains_any("", &CERT_HINTS));
    }
}
