#!/usr/bin/env bash
# 构建并打包 macOS 应用：dist/SVNWorkBench.app 与 dist/SVNWorkBench-macos-<arch>.zip
# 内置：
#   - 多分辨率 macOS 应用图标（Contents/Resources/SVNWorkBench.icns）
#   - 独立可迁移的 Subversion 客户端（Contents/Resources/svn/{bin/svn,lib/*.dylib,etc/cert.pem}）
set -euo pipefail

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

MAC_ARCH="${MAC_ARCH:-$(uname -m)}"
BIN="${SVNWB_BIN:-target/release/svnworkbench}"

if [ "${SVNWB_SKIP_BUILD:-0}" != "1" ]; then
  cargo build --release --locked --package svnwb --bin svnworkbench
fi

if [ ! -x "$BIN" ]; then
  echo "error: svnworkbench binary not found or not executable: $BIN" >&2
  exit 1
fi

if [ ! -f "assets/svnworkbench.icns" ]; then
  echo "error: macOS icon assets/svnworkbench.icns not found" >&2
  exit 1
fi

# 查找要打入应用包的 svn 客户端
SVN_SRC="${SVNWB_BUNDLE_SVN_BIN:-}"
if [ -z "$SVN_SRC" ]; then
  for candidate in \
    "$(command -v svn 2>/dev/null || true)" \
    "/opt/homebrew/bin/svn" \
    "/usr/local/bin/svn" \
    "/opt/local/bin/svn"
  do
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
      SVN_SRC="$candidate"
      break
    fi
  done
fi

if [ -z "$SVN_SRC" ] || [ ! -x "$SVN_SRC" ]; then
  echo "error: svn client not found; install Subversion first (e.g. brew install subversion)" >&2
  exit 1
fi

app="dist/SVNWorkBench.app"
binary="$app/Contents/MacOS/svnworkbench"
resources="$app/Contents/Resources"
svn_root="$resources/svn"
svn_bin_dir="$svn_root/bin"
svn_lib_dir="$svn_root/lib"
svn_etc_dir="$svn_root/etc"
bundled_svn="$svn_bin_dir/svn"

product_version="$("$BIN" --version)"
version="${product_version#svnworkbench }"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$svn_bin_dir" "$svn_lib_dir" "$svn_etc_dir"

install -m 755 "$BIN" "$binary"
install -m 644 "assets/svnworkbench.icns" "$resources/SVNWorkBench.icns"

# 递归复制 svn 及其所有非系统 dylib，并将加载路径改写为 @loader_path
python3 - "$SVN_SRC" "$svn_bin_dir" "$svn_lib_dir" <<'PY'
import collections
import os
import shutil
import stat
import subprocess
import sys

svn_src = sys.argv[1]
bin_dir = sys.argv[2]
lib_dir = sys.argv[3]

svn_real = os.path.realpath(svn_src)
svn_dst = os.path.join(bin_dir, "svn")
shutil.copy2(svn_real, svn_dst)
os.chmod(svn_dst, 0o755)


def run_capture(cmd):
    return subprocess.check_output(cmd, text=True)


def run_checked(cmd):
    subprocess.run(cmd, check=True)


def parse_otool_deps(path):
    out = run_capture(["otool", "-L", path])
    lines = out.splitlines()
    deps = []
    for line in lines[1:]:
        stripped = line.strip()
        if not stripped:
            continue
        dep = stripped.split(" (compatibility version", 1)[0]
        deps.append(dep)
    return deps


def parse_dylib_id(path):
    out = run_capture(["otool", "-D", path])
    lines = [l.strip() for l in out.splitlines() if l.strip()]
    return lines[1] if len(lines) >= 2 else None


def parse_rpaths(path):
    out = run_capture(["otool", "-l", path])
    rpaths = []
    lines = out.splitlines()
    for i, line in enumerate(lines):
        if "cmd LC_RPATH" in line:
            for j in range(i + 1, min(i + 6, len(lines))):
                s = lines[j].strip()
                if s.startswith("path "):
                    rpath = s[len("path "):].split(" (offset ", 1)[0]
                    rpaths.append(rpath)
                    break
    return rpaths


def is_system_lib(dep):
    return dep.startswith("/usr/lib/") or dep.startswith("/System/")


def resolve_dep(dep, src_real, src_rpaths):
    if dep.startswith("/"):
        if os.path.exists(dep):
            return os.path.realpath(dep)
        raise RuntimeError(f"missing dependency {dep} referenced by {src_real}")

    if dep.startswith("@loader_path/"):
        rel = dep[len("@loader_path/"):]
        cand = os.path.join(os.path.dirname(src_real), rel)
        if os.path.exists(cand):
            return os.path.realpath(cand)

    if dep.startswith("@executable_path/"):
        rel = dep[len("@executable_path/"):]
        cand = os.path.join(os.path.dirname(svn_real), rel)
        if os.path.exists(cand):
            return os.path.realpath(cand)

    if dep.startswith("@rpath/"):
        rel = dep[len("@rpath/"):]
        search_dirs = []
        for rp in src_rpaths:
            if rp.startswith("@loader_path"):
                rp = os.path.join(os.path.dirname(src_real), rp[len("@loader_path"):].lstrip("/"))
            elif rp.startswith("@executable_path"):
                rp = os.path.join(os.path.dirname(svn_real), rp[len("@executable_path"):].lstrip("/"))
            search_dirs.append(rp)
        search_dirs.extend([
            os.path.dirname(src_real),
            "/opt/homebrew/lib",
            "/usr/local/lib",
            "/opt/local/lib",
        ])
        for d in search_dirs:
            cand = os.path.join(d, rel)
            if os.path.exists(cand):
                return os.path.realpath(cand)

    raise RuntimeError(f"unable to resolve dependency {dep} referenced by {src_real}")


copied_by_real = {}
real_by_name = {}
queue = collections.deque([(svn_dst, svn_real, True)])

while queue:
    target_path, orig_real, is_main = queue.popleft()
    own_id = None if is_main else parse_dylib_id(orig_real)
    rpaths = parse_rpaths(orig_real)
    deps = parse_otool_deps(orig_real)

    changes = []
    for dep in deps:
        if not is_main and own_id and dep == own_id:
            continue
        if is_system_lib(dep):
            continue
        dep_real = resolve_dep(dep, orig_real, rpaths)
        if dep_real == orig_real:
            continue
        if dep_real not in copied_by_real:
            name = os.path.basename(dep_real)
            if name in real_by_name and real_by_name[name] != dep_real:
                raise RuntimeError(
                    f"dylib basename collision: {name} ({real_by_name[name]} vs {dep_real})"
                )
            real_by_name[name] = dep_real
            dst_lib = os.path.join(lib_dir, name)
            shutil.copy2(dep_real, dst_lib)
            os.chmod(dst_lib, stat.S_IRWXU | stat.S_IRGRP | stat.S_IXGRP | stat.S_IROTH | stat.S_IXOTH)
            copied_by_real[dep_real] = (name, dst_lib)
            queue.append((dst_lib, dep_real, False))

        dep_name, _ = copied_by_real[dep_real]
        new_ref = f"@loader_path/../lib/{dep_name}" if is_main else f"@loader_path/{dep_name}"
        if dep != new_ref:
            changes.append((dep, new_ref))

    cmd = ["install_name_tool"]
    if not is_main:
        cmd.extend(["-id", f"@loader_path/{os.path.basename(target_path)}"])
    for old, new in changes:
        cmd.extend(["-change", old, new])
    for rp in rpaths:
        if not (rp.startswith("@loader_path") or rp.startswith("@executable_path")):
            cmd.extend(["-delete_rpath", rp])
    if len(cmd) > 1:
        cmd.append(target_path)
        run_checked(cmd)

# 严格校验：所有内置 Mach-O 文件不得残留宿主机路径依赖
all_macho = [svn_dst] + [
    os.path.join(lib_dir, f) for f in sorted(os.listdir(lib_dir)) if f.endswith(".dylib")
]
for macho in all_macho:
    own_id = None if macho == svn_dst else parse_dylib_id(macho)
    for dep in parse_otool_deps(macho):
        if own_id and dep == own_id:
            continue
        if is_system_lib(dep) or dep.startswith("@loader_path/"):
            continue
        raise RuntimeError(f"unrelocated dependency in {macho}: {dep}")

print(f"bundled svn ({svn_real}) with {len(copied_by_real)} dylibs")
PY

# 打包 HTTPS CA 证书，避免内置 OpenSSL 访问宿主机 Homebrew 路径
CA_SRC="${SVNWB_CA_CERT:-}"
if [ -z "$CA_SRC" ]; then
  for cert in \
    "/opt/homebrew/etc/ca-certificates/cert.pem" \
    "/usr/local/etc/ca-certificates/cert.pem" \
    "/etc/ssl/cert.pem"
  do
    if [ -f "$cert" ]; then
      CA_SRC="$cert"
      break
    fi
  done
fi

if [ -z "$CA_SRC" ] || [ ! -s "$CA_SRC" ]; then
  echo "error: CA certificate bundle (cert.pem) not found" >&2
  exit 1
fi
install -m 644 "$CA_SRC" "$svn_etc_dir/cert.pem"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>io.github.justforh.svnworkbench</string>
  <key>CFBundleName</key>
  <string>SVNWorkBench</string>
  <key>CFBundleDisplayName</key>
  <string>SVNWorkBench</string>
  <key>CFBundleExecutable</key>
  <string>svnworkbench</string>
  <key>CFBundleIconFile</key>
  <string>SVNWorkBench.icns</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleVersion</key>
  <string>$version</string>
  <key>CFBundleShortVersionString</key>
  <string>$version</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>LSEnvironment</key>
  <dict>
    <key>PATH</key>
    <string>/opt/homebrew/bin:/usr/local/bin:/opt/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
</dict>
</plist>
EOF

plutil -lint "$app/Contents/Info.plist"
test -s "$resources/SVNWorkBench.icns"
test -s "$svn_etc_dir/cert.pem"

# 校验架构一致性
shopt -s nullglob
lipo "$binary" -verify_arch "$MAC_ARCH"
lipo "$bundled_svn" -verify_arch "$MAC_ARCH"
for dylib in "$svn_lib_dir"/*.dylib; do
  lipo "$dylib" -verify_arch "$MAC_ARCH"
done

# 逐个重签内置 dylib 与可执行文件（Apple Silicon 必须有效签名），最后签整个 .app
for dylib in "$svn_lib_dir"/*.dylib; do
  codesign --force --sign - --timestamp=none "$dylib"
done
codesign --force --sign - --timestamp=none "$bundled_svn"
codesign --force --sign - --timestamp=none "$binary"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict "$app"

# 冒烟验证：应用入口与脱离宿主机 PATH 的内置 svn 客户端
"$binary" --version
svn_ver="$(env -i PATH=/usr/bin:/bin SSL_CERT_FILE="$svn_etc_dir/cert.pem" "$bundled_svn" --version)"
printf '%s\n' "$svn_ver" | head -n 5
printf '%s\n' "$svn_ver" | grep -q "ra_serf"
printf '%s\n' "$svn_ver" | grep -q "ra_svn"
printf '%s\n' "$svn_ver" | grep -q "ra_local"

archive="dist/SVNWorkBench-macos-$MAC_ARCH.zip"
rm -f "$archive"
ditto -c -k --keepParent "$app" "$archive"
unzip -tq "$archive"
ls -lh "$archive"
