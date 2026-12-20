//! 仓库浏览后台服务：独立于主任务 Hub 的 `svn list` / `svn cat` / 集合根 HTTP 索引读取。

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use svnwb_core::auth::cached_credentials;
use svnwb_core::paths::subversion_auth_dir;
use svnwb_core::urlutil::{join_url, looks_like_collection_error};
use svnwb_core::xml::{ListEntry, file_suffix, parse_list_xml};
use svnwb_svn::collection::fetch_collection_index;
use svnwb_svn::{resolve_svn_bin, svn_command};

/// 仓库浏览右侧列表可排序的列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSortColumn {
    Name,
    Suffix,
    Revision,
    Author,
    Size,
    Date,
}

/// 当前列排序状态：列与升/降序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserSortState {
    pub column: BrowserSortColumn,
    pub ascending: bool,
}

fn compare_text(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

fn revision_number(item: &BrowserItem) -> u64 {
    item.revision.trim().parse::<u64>().unwrap_or(0)
}

fn size_bytes(item: &BrowserItem) -> u64 {
    item.size.trim().parse::<u64>().unwrap_or(0)
}

/// 按指定列对仓库浏览条目排序；同值按名称升序稳定排序。
pub fn sort_browser_items(items: &mut [BrowserItem], sort: BrowserSortState) {
    items.sort_by(|a, b| {
        let primary = match sort.column {
            BrowserSortColumn::Name => compare_text(&a.name, &b.name),
            BrowserSortColumn::Suffix => {
                let sa = file_suffix(&a.name).to_lowercase();
                let sb = file_suffix(&b.name).to_lowercase();
                sa.cmp(&sb)
            }
            BrowserSortColumn::Revision => revision_number(a).cmp(&revision_number(b)),
            BrowserSortColumn::Author => compare_text(&a.author, &b.author),
            BrowserSortColumn::Size => size_bytes(a).cmp(&size_bytes(b)),
            BrowserSortColumn::Date => a.date.cmp(&b.date),
        };
        let primary = if sort.ascending {
            primary
        } else {
            primary.reverse()
        };
        primary.then_with(|| compare_text(&a.name, &b.name))
    });
}

/// 仓库浏览条目（目录/文件，含完整地址）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserItem {
    pub kind: String,
    pub name: String,
    pub revision: String,
    pub author: String,
    pub date: String,
    pub size: String,
    pub url: String,
}

impl BrowserItem {
    pub fn is_dir(&self) -> bool {
        self.kind == "dir"
    }

    fn from_list(url: &str, entry: ListEntry) -> Self {
        let item_url = join_url(url, &entry.name);
        Self {
            kind: entry.kind,
            name: entry.name,
            revision: entry.revision,
            author: entry.author,
            date: entry.date,
            size: entry.size,
            url: item_url,
        }
    }
}

/// 一次列表读取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub items: Vec<BrowserItem>,
    pub collection: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserReply {
    Listed {
        url: String,
        result: Result<Listing, String>,
    },
    Cat {
        url: String,
        result: Result<Vec<u8>, String>,
    },
}

enum BrowserRequest {
    List { url: String, trust_cert: bool },
    Cat { url: String, trust_cert: bool },
}

/// 后台浏览服务；与主 Hub 相互独立，不会触发 BusyError。
pub struct BrowserService {
    tx: Sender<BrowserRequest>,
    rx: Receiver<BrowserReply>,
    inflight: usize,
}

impl Default for BrowserService {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserService {
    pub fn new() -> Self {
        Self::with_options(resolve_svn_bin(), subversion_auth_dir())
    }

    pub fn with_svn_bin(svn_bin: impl Into<String>) -> Self {
        Self::with_options(svn_bin, subversion_auth_dir())
    }

    pub fn with_options(svn_bin: impl Into<String>, auth_dir: PathBuf) -> Self {
        let svn_bin = svn_bin.into();
        let (req_tx, req_rx) = mpsc::channel::<BrowserRequest>();
        let (rep_tx, rep_rx) = mpsc::channel::<BrowserReply>();
        thread::spawn(move || {
            while let Ok(request) = req_rx.recv() {
                let reply = match request {
                    BrowserRequest::List { url, trust_cert } => {
                        let result = list_url(&svn_bin, &auth_dir, &url, trust_cert);
                        BrowserReply::Listed { url, result }
                    }
                    BrowserRequest::Cat { url, trust_cert } => {
                        let result = cat_url(&svn_bin, &auth_dir, &url, trust_cert);
                        BrowserReply::Cat { url, result }
                    }
                };
                if rep_tx.send(reply).is_err() {
                    break;
                }
            }
        });
        Self {
            tx: req_tx,
            rx: rep_rx,
            inflight: 0,
        }
    }

    pub fn list(&mut self, url: &str, trust_cert: bool) {
        if self
            .tx
            .send(BrowserRequest::List {
                url: url.to_owned(),
                trust_cert,
            })
            .is_ok()
        {
            self.inflight += 1;
        }
    }

    pub fn cat(&mut self, url: &str, trust_cert: bool) {
        if self
            .tx
            .send(BrowserRequest::Cat {
                url: url.to_owned(),
                trust_cert,
            })
            .is_ok()
        {
            self.inflight += 1;
        }
    }

    pub fn try_recv(&mut self) -> Option<BrowserReply> {
        match self.rx.try_recv() {
            Ok(reply) => {
                self.inflight = self.inflight.saturating_sub(1);
                Some(reply)
            }
            Err(_) => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.inflight > 0
    }
}

fn trust_flags(svn_bin: &str, trust_cert: bool) -> Vec<String> {
    if !trust_cert {
        return Vec::new();
    }
    let new_flag = svn_command(svn_bin)
        .args(["help", "checkout"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).contains("--trust-server-cert-failures"))
        .unwrap_or(false);
    if new_flag {
        vec![
            "--trust-server-cert-failures=unknown-ca,cn-mismatch,expired,not-yet-valid,other"
                .into(),
        ]
    } else {
        vec!["--trust-server-cert".into()]
    }
}

fn svn_base(svn_bin: &str, auth_dir: &Path, url: &str, trust_cert: bool) -> Command {
    let mut cmd = svn_command(svn_bin);
    cmd.arg("--non-interactive");
    for flag in trust_flags(svn_bin, trust_cert) {
        cmd.arg(flag);
    }
    if let Some(cred) = cached_credentials(url, auth_dir) {
        cmd.args(["--username", &cred.username]);
        if !cred.password.is_empty() {
            cmd.args(["--password", &cred.password]);
        }
        cmd.arg("--no-auth-cache");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn stderr_tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() <= 3 {
        lines.join("\n")
    } else {
        lines[lines.len() - 3..].join("\n")
    }
}

fn list_url(
    svn_bin: &str,
    auth_dir: &Path,
    url: &str,
    trust_cert: bool,
) -> Result<Listing, String> {
    let output = svn_base(svn_bin, auth_dir, url, trust_cert)
        .args(["list", "--xml", url])
        .output()
        .map_err(|err| format!("无法运行 svn list: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        let entries = parse_list_xml(&stdout).map_err(|err| err.0)?;
        return Ok(Listing {
            items: entries
                .into_iter()
                .map(|entry| BrowserItem::from_list(url, entry))
                .collect(),
            collection: false,
        });
    }
    let combined = format!("{stderr}\n{stdout}");
    if looks_like_collection_error(&combined) {
        // 仓库集合根：回退到 mod_dav_svn 网页索引。
        let entries = fetch_collection_index(url, trust_cert, auth_dir)
            .map_err(|err| format!("{err}"))?;
        return Ok(Listing {
            items: entries
                .into_iter()
                .map(|entry| BrowserItem {
                    kind: entry.kind,
                    name: entry.name,
                    revision: entry.revision,
                    author: entry.author,
                    date: entry.date,
                    size: entry.size,
                    url: entry.url,
                })
                .collect(),
            collection: true,
        });
    }
    Err(format!(
        "读取目录失败：\n{}",
        stderr_tail(stderr.as_bytes())
    ))
}

fn cat_url(svn_bin: &str, auth_dir: &Path, url: &str, trust_cert: bool) -> Result<Vec<u8>, String> {
    let output = svn_base(svn_bin, auth_dir, url, trust_cert)
        .args(["cat", "--non-interactive", url])
        .output()
        .map_err(|err| format!("无法运行 svn cat: {err}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "读取文件内容失败：\n{}",
            stderr_tail(&output.stderr)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(
        name: &str,
        kind: &str,
        revision: &str,
        author: &str,
        size: &str,
        date: &str,
    ) -> BrowserItem {
        BrowserItem {
            kind: kind.to_owned(),
            name: name.to_owned(),
            revision: revision.to_owned(),
            author: author.to_owned(),
            date: date.to_owned(),
            size: size.to_owned(),
            url: format!("https://example.com/svn/repo/{name}"),
        }
    }

    fn names(items: &[BrowserItem]) -> Vec<&str> {
        items.iter().map(|item| item.name.as_str()).collect()
    }

    #[test]
    fn sorts_browser_items_by_every_column_and_direction() {
        let base = vec![
            item(
                "b.rs",
                "file",
                "10",
                "bob",
                "200",
                "2026-12-17T03:00:00.000000Z",
            ),
            item("a", "dir", "2", "alice", "", "2026-12-17T01:00:00.000000Z"),
            item(
                "c.txt",
                "file",
                "5",
                "carol",
                "50",
                "2026-12-17T02:00:00.000000Z",
            ),
        ];
        let sort = |column, ascending| BrowserSortState { column, ascending };
        let mut items = base.clone();
        sort_browser_items(&mut items, sort(BrowserSortColumn::Name, true));
        assert_eq!(names(&items), vec!["a", "b.rs", "c.txt"]);
        sort_browser_items(&mut items, sort(BrowserSortColumn::Name, false));
        assert_eq!(names(&items), vec!["c.txt", "b.rs", "a"]);

        sort_browser_items(&mut items, sort(BrowserSortColumn::Suffix, true));
        assert_eq!(names(&items), vec!["a", "b.rs", "c.txt"]);
        sort_browser_items(&mut items, sort(BrowserSortColumn::Suffix, false));
        assert_eq!(names(&items), vec!["c.txt", "b.rs", "a"]);

        sort_browser_items(&mut items, sort(BrowserSortColumn::Revision, true));
        assert_eq!(names(&items), vec!["a", "c.txt", "b.rs"]);
        sort_browser_items(&mut items, sort(BrowserSortColumn::Revision, false));
        assert_eq!(names(&items), vec!["b.rs", "c.txt", "a"]);

        sort_browser_items(&mut items, sort(BrowserSortColumn::Author, true));
        assert_eq!(names(&items), vec!["a", "b.rs", "c.txt"]);
        sort_browser_items(&mut items, sort(BrowserSortColumn::Author, false));
        assert_eq!(names(&items), vec!["c.txt", "b.rs", "a"]);

        sort_browser_items(&mut items, sort(BrowserSortColumn::Size, true));
        assert_eq!(names(&items), vec!["a", "c.txt", "b.rs"]);
        sort_browser_items(&mut items, sort(BrowserSortColumn::Size, false));
        assert_eq!(names(&items), vec!["b.rs", "c.txt", "a"]);

        sort_browser_items(&mut items, sort(BrowserSortColumn::Date, true));
        assert_eq!(names(&items), vec!["a", "c.txt", "b.rs"]);
        sort_browser_items(&mut items, sort(BrowserSortColumn::Date, false));
        assert_eq!(names(&items), vec!["b.rs", "c.txt", "a"]);
    }
}
