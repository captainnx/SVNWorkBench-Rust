//! `~/.subversion/auth/svn.simple` 凭据缓存解析：列出、按同源匹配、删除。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::paths::{subversion_auth_dir, subversion_auth_dir_from};

/// 一条本地缓存的 SVN 登录凭据（文件名是散列值，不含明文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    pub path: PathBuf,
    pub file: String,
    pub realm: String,
    pub username: String,
    /// 界面显示名：realm 为空时退回用户名/文件名。
    pub name: String,
}

/// 与某个 URL 同源的明文凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedCredential {
    pub username: String,
    pub password: String,
    pub realm: String,
}

/// 解析 svn 凭据文件（`K <长度>` / 值 / `V <长度>` / 值 的字段块）。
pub fn parse_auth_fields(text: &str) -> BTreeMap<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("K ") && i + 1 < lines.len() {
            let key = lines[i + 1].to_owned();
            i += 2;
            if i + 1 < lines.len() && lines[i].starts_with("V ") {
                out.insert(key, lines[i + 1].to_owned());
                i += 2;
                continue;
            }
        } else {
            i += 1;
        }
    }
    out
}

fn sorted_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files
}

/// 列出缓存目录中的登录凭据；目录不存在返回空列表。
pub fn list_credentials(auth_dir: &Path) -> Vec<Credential> {
    let mut out = Vec::new();
    for path in sorted_files(auth_dir) {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let fields = parse_auth_fields(&text);
        let realm = fields
            .get("svn:realmstring")
            .map(|v| v.trim().to_owned())
            .unwrap_or_default();
        let username = fields
            .get("username")
            .map(|v| v.trim().to_owned())
            .unwrap_or_default();
        let file = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        let name = if !realm.is_empty() {
            realm.clone()
        } else if !username.is_empty() {
            username.clone()
        } else {
            file.clone()
        };
        out.push(Credential {
            path,
            file,
            realm,
            username,
            name,
        });
    }
    out
}

/// 从 svn 认证域里取出第一个 http(s)/svn URL（去掉尾部标点）。
pub fn realm_url(realm: &str) -> String {
    let mut best: Option<(usize, &'static str)> = None;
    for prefix in ["https://", "http://", "svn://"] {
        if let Some(index) = realm.find(prefix)
            && best.is_none_or(|(current, _)| index < current)
        {
            best = Some((index, prefix));
        }
    }
    let Some((index, prefix)) = best else {
        return String::new();
    };
    let rest = &realm[index..];
    let tail = &rest[prefix.len()..];
    let end = tail
        .char_indices()
        .find(|(_, c)| c.is_whitespace() || matches!(*c, '<' | '>' | '\'' | '"' | ')'))
        .map_or(tail.len(), |(idx, _)| idx);
    rest[..prefix.len() + end]
        .trim_end_matches(['.', ',', ';'])
        .to_owned()
}

/// 从 svn 认证失败输出里提取 `Authentication realm: ...` 行。
pub fn extract_realm_from_output(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(pos) = lower.find("authentication realm:") {
            let value = trimmed[pos + "authentication realm:".len()..].trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// 从 svn 错误输出中提取第一个 `http(s)://` 或 `svn://` 地址。
pub fn extract_url_from_output(text: &str) -> Option<String> {
    let url = realm_url(text);
    (!url.is_empty()).then_some(url)
}

fn parse_url_parts(url: &str) -> Option<(String, String, String, u16)> {
    let parsed = url::Url::parse(url).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed
        .port_or_known_default()
        .or_else(|| (scheme == "svn").then_some(3690))?;
    Some((scheme, host, parsed.path().to_owned(), port))
}

/// 由仓库 URL 生成标准 Subversion 认证域（当 svn 未输出真实 realm 时的回退值）。
pub fn canonical_realm(url: &str) -> Option<String> {
    let (scheme, host, _path, port) = parse_url_parts(url)?;
    Some(format!("<{scheme}://{host}:{port}> SVNWorkBench"))
}

/// 查找 `auth_dir` 中与 `url` 同源的已有 `svn:realmstring`（含 svn 写入的无密码条目）。
pub fn find_existing_realm_for_url(url: &str, auth_dir: &Path) -> Option<String> {
    let (target_scheme, target_host, _target_path, target_port) = parse_url_parts(url)?;
    let mut fallback: Option<String> = None;
    for path in sorted_files(auth_dir) {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let fields = parse_auth_fields(&text);
        let realm = fields
            .get("svn:realmstring")
            .map(|v| v.trim().to_owned())
            .unwrap_or_default();
        let rurl = realm_url(&realm);
        let Some((r_scheme, r_host, _r_path, r_port)) = parse_url_parts(&rurl) else {
            continue;
        };
        if r_host != target_host || r_scheme != target_scheme || r_port != target_port {
            continue;
        }
        if !realm.ends_with("> SVNWorkBench") {
            return Some(realm);
        }
        if fallback.is_none() {
            fallback = Some(realm);
        }
    }
    fallback
}

/// 优先按精确 `svn:realmstring` 查找缓存凭据，找不到时按同源 URL 匹配。
pub fn cached_credentials_for_realm(realm: &str, auth_dir: &Path) -> Option<CachedCredential> {
    let target = realm.trim();
    if !target.is_empty() {
        for path in sorted_files(auth_dir) {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let fields = parse_auth_fields(&text);
            let file_realm = fields
                .get("svn:realmstring")
                .map(|v| v.trim().to_owned())
                .unwrap_or_default();
            if file_realm != target {
                continue;
            }
            let username = fields
                .get("username")
                .map(|v| v.trim().to_owned())
                .unwrap_or_default();
            let password = fields.get("password").cloned().unwrap_or_default();
            if !username.is_empty() && !password.is_empty() {
                return Some(CachedCredential {
                    username,
                    password,
                    realm: file_realm,
                });
            }
        }
    }
    let url = realm_url(target);
    if url.is_empty() {
        None
    } else {
        cached_credentials(&url, auth_dir)
    }
}

/// 按 Subversion 序列化哈希格式（`K`/`V` + `END`）编码凭据字段。
pub fn serialize_auth_fields(fields: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (key, value) in fields {
        let _ = writeln!(out, "K {}\n{key}\nV {}\n{value}", key.len(), value.len());
    }
    out.push_str("END\n");
    out
}

/// 计算 Subversion 凭据文件名使用的标准 32 位小写 MD5（RFC 1321）。
pub fn realm_hash(realm: &str) -> String {
    md5_hex(realm.as_bytes())
}

fn md5_hex(input: &[u8]) -> String {
    #[rustfmt::skip]
    const S: [u32; 64] = [
        7, 12, 17, 22,  7, 12, 17, 22,  7, 12, 17, 22,  7, 12, 17, 22,
        5,  9, 14, 20,  5,  9, 14, 20,  5,  9, 14, 20,  5,  9, 14, 20,
        4, 11, 16, 23,  4, 11, 16, 23,  4, 11, 16, 23,  4, 11, 16, 23,
        6, 10, 15, 21,  6, 10, 15, 21,  6, 10, 15, 21,  6, 10, 15, 21,
    ];
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
        0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
        0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
        0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
        0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
        0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
        0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
        0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
        0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
        0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
        0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
        0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
        0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
        0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
        0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
        0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let b = &chunk[i * 4..i * 4 + 4];
            *word = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for (i, (&k, &s)) in K.iter().zip(S.iter()).enumerate() {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(k).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(s));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

/// 将已验证通过的用户名/密码保存到 `svn.simple` 凭据目录（兼容 Subversion 1.12+，Unix 0600 权限）。
pub fn save_credential(
    auth_dir: &Path,
    realm: &str,
    username: &str,
    password: &str,
) -> io::Result<PathBuf> {
    let realm = realm.trim();
    let username = username.trim();
    if realm.is_empty() || username.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "认证域与用户名不能为空",
        ));
    }
    fs::create_dir_all(auth_dir)?;
    let filename = realm_hash(realm);
    let target = auth_dir.join(&filename);

    let mut fields = fs::read_to_string(&target)
        .map(|raw| parse_auth_fields(&raw))
        .unwrap_or_default();
    fields.insert("passtype".to_owned(), "simple".to_owned());
    fields.insert("svn:realmstring".to_owned(), realm.to_owned());
    fields.insert("username".to_owned(), username.to_owned());
    if !password.is_empty() {
        fields.insert("password".to_owned(), password.to_owned());
    }
    let content = serialize_auth_fields(&fields);

    let tmp = auth_dir.join(format!(".{filename}.tmp.{}", std::process::id()));
    {
        let mut file = fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    // 若同源存在陈旧凭据（例如早前合成的 realm 或更新密码后），清理避免读取旧密码。
    let new_origin = parse_url_parts(&realm_url(realm));
    if let Some((n_scheme, n_host, _n_path, n_port)) = new_origin {
        for other in sorted_files(auth_dir) {
            if other == target {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&other) else {
                continue;
            };
            let other_fields = parse_auth_fields(&raw);
            let other_realm = other_fields
                .get("svn:realmstring")
                .map(|v| v.trim().to_owned())
                .unwrap_or_default();
            let other_url = realm_url(&other_realm);
            let Some((o_scheme, o_host, _o_path, o_port)) = parse_url_parts(&other_url) else {
                continue;
            };
            if o_scheme == n_scheme && o_host == n_host && o_port == n_port {
                let same_user = other_fields
                    .get("username")
                    .is_some_and(|u| u.trim() == username);
                if same_user || other_realm.ends_with("> SVNWorkBench") {
                    let _ = fs::remove_file(&other);
                }
            }
        }
    }

    Ok(target)
}

/// 在缓存目录中查找与 `url` 同源（scheme + host + port）且带明文密码的凭据。
///
/// 只认 `svn.simple` 中真正有密码的条目；没有密码（交给系统密钥环）或不同源的一律不匹配，
/// 避免把 A 服务器的密码发给 B 服务器。
pub fn cached_credentials(url: &str, auth_dir: &Path) -> Option<CachedCredential> {
    let (target_scheme, target_host, _target_path, target_port) = parse_url_parts(url)?;
    for path in sorted_files(auth_dir) {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let fields = parse_auth_fields(&text);
        let realm = fields
            .get("svn:realmstring")
            .map(|v| v.trim().to_owned())
            .unwrap_or_default();
        let username = fields
            .get("username")
            .map(|v| v.trim().to_owned())
            .unwrap_or_default();
        let password = fields.get("password").cloned().unwrap_or_default();
        if username.is_empty() || password.is_empty() {
            continue;
        }
        let rurl = realm_url(&realm);
        if rurl.is_empty() {
            continue;
        }
        let Some((r_scheme, r_host, _r_path, r_port)) = parse_url_parts(&rurl) else {
            continue;
        };
        if r_host != target_host || r_scheme != target_scheme || r_port != target_port {
            continue;
        }
        return Some(CachedCredential {
            username,
            password,
            realm,
        });
    }
    None
}

/// 删除一条缓存凭据文件；svn 下次连接会重新询问用户名/密码。
pub fn delete_credential(path: &Path) -> std::io::Result<()> {
    fs::remove_file(path)
}

/// 默认缓存目录。
pub fn default_auth_dir() -> PathBuf {
    subversion_auth_dir()
}

/// 由环境值计算缓存目录（供测试/嵌入使用）。
pub fn auth_dir_from(
    override_root: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    subversion_auth_dir_from(override_root, home)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTH_ALICE: &str = "K 8\npasstype\nV 8\nsimple\nK 8\nusername\nV 5\nalice\nK 8\npassword\nV 6\nsecret\nK 15\nsvn:realmstring\nV 44\n<https://svn.example.com:8443> Example repo\nK 8\nsvnbitmap\nV 1\n1\nEND\n";
    const AUTH_NO_PASSWORD: &str = "K 8\nusername\nV 3\nbob\nK 15\nsvn:realmstring\nV 34\n<https://svn.example.com> repo\nEND\n";

    fn temp_auth_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "svnwb-auth-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_kv_fields() {
        let fields = parse_auth_fields(AUTH_ALICE);
        assert_eq!(fields.get("username").map(String::as_str), Some("alice"));
        assert_eq!(fields.get("password").map(String::as_str), Some("secret"));
        assert_eq!(
            fields.get("svn:realmstring").map(String::as_str),
            Some("<https://svn.example.com:8443> Example repo")
        );
        assert!(parse_auth_fields("garbage\nK 1\n").is_empty());
        assert!(parse_auth_fields("").is_empty());
    }

    #[test]
    fn lists_credentials_sorted_with_display_names() {
        let dir = temp_auth_dir("list");
        fs::write(dir.join("b-file"), AUTH_ALICE).unwrap();
        fs::write(dir.join("a-file"), AUTH_NO_PASSWORD).unwrap();
        fs::write(dir.join("c-file"), "not a credential").unwrap();
        let items = list_credentials(&dir);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].file, "a-file");
        assert_eq!(items[0].username, "bob");
        assert_eq!(items[0].name, "<https://svn.example.com> repo");
        assert_eq!(items[1].file, "b-file");
        assert_eq!(items[1].username, "alice");
        assert_eq!(items[1].name, "<https://svn.example.com:8443> Example repo");
        assert_eq!(items[2].name, "c-file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn realm_url_extracts_first_http_url_and_trims_punctuation() {
        assert_eq!(
            realm_url("<https://svn.example.com:8443> Example repo"),
            "https://svn.example.com:8443"
        );
        assert_eq!(realm_url("http://host/svn, extra"), "http://host/svn");
        assert_eq!(realm_url("no url here"), "");
        assert_eq!(realm_url("x https://a/b. y http://c/d"), "https://a/b");
    }

    #[test]
    fn cached_credentials_match_same_origin_only() {
        let dir = temp_auth_dir("cached");
        fs::write(dir.join("a"), AUTH_NO_PASSWORD).unwrap();
        fs::write(dir.join("b"), AUTH_ALICE).unwrap();

        let hit = cached_credentials("https://svn.example.com:8443/svn/repo/trunk", &dir).unwrap();
        assert_eq!(hit.username, "alice");
        assert_eq!(hit.password, "secret");
        assert_eq!(hit.realm, "<https://svn.example.com:8443> Example repo");

        assert!(cached_credentials("https://svn.example.com/svn/repo", &dir).is_none());
        assert!(cached_credentials("http://svn.example.com:8443/svn/repo", &dir).is_none());
        assert!(cached_credentials("https://other.example.com:8443/svn/repo", &dir).is_none());
        assert!(cached_credentials("not a url", &dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_password_is_not_used_for_http_basic_auth() {
        let dir = temp_auth_dir("nopass");
        fs::write(dir.join("a"), AUTH_NO_PASSWORD).unwrap();
        assert!(cached_credentials("https://svn.example.com/svn/repo", &dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_credential_removes_file_and_missing_dir_is_empty() {
        let dir = temp_auth_dir("delete");
        let file = dir.join("a");
        fs::write(&file, AUTH_ALICE).unwrap();
        delete_credential(&file).unwrap();
        assert!(list_credentials(&dir).is_empty());
        assert!(list_credentials(Path::new("/nonexistent/svnwb/auth")).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auth_dir_helper_uses_override() {
        let dir = auth_dir_from(Some("/tmp/fake-subversion".into()), None);
        assert_eq!(dir, PathBuf::from("/tmp/fake-subversion/auth/svn.simple"));
    }

    #[test]
    fn realm_hash_matches_rfc1321_vectors() {
        assert_eq!(realm_hash(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(realm_hash("abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            realm_hash("message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn save_and_reload_credential_roundtrip_and_svn_scheme() {
        let dir = temp_auth_dir("save");
        let realm = "<https://svn.example.com:8443> Corp SVN";
        let path = save_credential(&dir, realm, "alice", "secret123").unwrap();
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some(realm_hash(realm).as_str())
        );

        let hit = cached_credentials_for_realm(realm, &dir).unwrap();
        assert_eq!(hit.username, "alice");
        assert_eq!(hit.password, "secret123");
        assert_eq!(hit.realm, realm);

        let by_url = cached_credentials("https://svn.example.com:8443/repo/trunk", &dir).unwrap();
        assert_eq!(by_url.password, "secret123");

        // 更新密码时替换旧凭据，不再返回旧密码
        let synthetic = canonical_realm("https://svn.example.com:8443/repo").unwrap();
        let _ = save_credential(&dir, &synthetic, "alice", "newpass").unwrap();
        let updated = cached_credentials("https://svn.example.com:8443/repo", &dir).unwrap();
        assert_eq!(updated.password, "newpass");

        // 支持 svn:// 协议默认 3690 端口
        let svn_realm = canonical_realm("svn://svn.local/team/trunk").unwrap();
        assert_eq!(svn_realm, "<svn://svn.local:3690> SVNWorkBench");
        let _ = save_credential(&dir, &svn_realm, "bob", "p@ss").unwrap();
        let svn_hit = cached_credentials("svn://svn.local/team/branches", &dir).unwrap();
        assert_eq!(svn_hit.username, "bob");
        assert_eq!(svn_hit.password, "p@ss");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_realm_and_url_from_svn_error_output() {
        let err = concat!(
            "Authentication realm: <https://svn.example.com:443> Repo\n",
            "svn: E170001: Unable to connect to a repository at URL ",
            "'https://svn.example.com/svn/app'",
        );
        assert_eq!(
            extract_realm_from_output(err).as_deref(),
            Some("<https://svn.example.com:443> Repo")
        );
        assert_eq!(
            extract_url_from_output(err).as_deref(),
            Some("https://svn.example.com:443")
        );
    }
}
