use crate::discovery::{self, Installation, Target};
use crate::installs::Proxy;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[cfg_attr(windows, allow(dead_code))]
const PROXY_WRAPPER_MARKER: &str = "# AGY-TOOLKIT-PROXY-WRAPPER";
const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;
#[cfg_attr(not(windows), allow(dead_code))]
const SHIM_V2_MARKER: &[u8] = b"AGY_PROXY_SHIM_V2";
const RTL_START: &str = "/* AGY-TOOLKIT-RTL-START */";
const RTL_END: &str = "/* AGY-TOOLKIT-RTL-END */";
const RTL_JS_START: &str = "// AGY-TOOLKIT-RTL-START";
const RTL_JS_END: &str = "// AGY-TOOLKIT-RTL-END";

const IDE_REGION_START: &str = "/*AGY-REGION:";
const IDE_REGION_END: &str = "*/true";
const EXT_GUARD_START: &str = "/*AGY-EXT-GUARD:";
const EXT_GUARD_END: &str = "/*AGY-EXT-GUARD-END*/";
const EXT_REGION_FLAG: &str = "/*AGY-EXT-REGION-ON*/";
const LEGACY_EXT_INJECT: &str =
    "{const __primary=options.targetPathOverride||getInstalledTargetPath();const __candidates=[__primary,(0,path_1.join)((0,path_1.dirname)(__primary),'antigravity'+((0,path_1.extname)(__primary)||''))];for(const __p of __candidates){if(__p&&await pathExists(__p)){outputChannel.appendLine('[INSTALL] Existing binary found at '+__p+'. Skipping version check and re-download.');return __p;}}}";

const RAW_RTL_CSS: &str = r#"pre, code, pre *, code *,
.interactive-result-code-block, .interactive-result-code-block *,
[class*="code-block"], [class*="code-block"] *,
[class*="terminal"], [class*="terminal"] *,
[class*="console"], [class*="console"] *,
[class*="command-output"], [class*="command-output"] * {
  direction: ltr !important;
  text-align: left !important;
  unicode-bidi: isolate !important;
}
p > code, li > code, blockquote > code, td > code, th > code {
  direction: ltr !important;
  unicode-bidi: embed !important;
}
.monaco-editor .view-line,
textarea, input[type="text"], input:not([type]), [contenteditable="true"],
p, li, blockquote, summary, details, td, th, [class*="bubbleChild"], [data-message-author-role] {
  unicode-bidi: plaintext !important;
  text-align: start !important;
}
form, [class*="prompt"], [class*="composer"], [class*="toolbar"], [class*="action"], [class*="footer"], button {
  direction: ltr !important;
}
*[dir="rtl"] { direction: rtl !important; text-align: right !important; }
*[dir="ltr"] { direction: ltr !important; text-align: left !important; }
ul[dir="rtl"], ol[dir="rtl"] {
  direction: rtl !important;
  text-align: right !important;
  padding-inline-start: 1.4em !important;
  padding-inline-end: 0 !important;
  list-style-position: outside !important;
}
ul[dir="rtl"] > li, ol[dir="rtl"] > li {
  direction: rtl !important;
  text-align: right !important;
}"#;

const SMART_RTL_CSS: &str = concat!(
    "/* AGY-TOOLKIT-RTL-START */\n",
    r#"pre, code, pre *, code *,
.interactive-result-code-block, .interactive-result-code-block *,
[class*="code-block"], [class*="code-block"] *,
[class*="terminal"], [class*="terminal"] *,
[class*="console"], [class*="console"] *,
[class*="command-output"], [class*="command-output"] * {
  direction: ltr !important;
  text-align: left !important;
  unicode-bidi: isolate !important;
}
p > code, li > code, blockquote > code, td > code, th > code {
  direction: ltr !important;
  unicode-bidi: embed !important;
}
.monaco-editor .view-line,
textarea, input[type="text"], input:not([type]), [contenteditable="true"],
p, li, blockquote, summary, details, td, th, [class*="bubbleChild"], [data-message-author-role] {
  unicode-bidi: plaintext !important;
  text-align: start !important;
}
form, [class*="prompt"], [class*="composer"], [class*="toolbar"], [class*="action"], [class*="footer"], button {
  direction: ltr !important;
}
*[dir="rtl"] { direction: rtl !important; text-align: right !important; }
*[dir="ltr"] { direction: ltr !important; text-align: left !important; }
ul[dir="rtl"], ol[dir="rtl"] {
  direction: rtl !important;
  text-align: right !important;
  padding-inline-start: 1.4em !important;
  padding-inline-end: 0 !important;
  list-style-position: outside !important;
}
ul[dir="rtl"] > li, ol[dir="rtl"] > li {
  direction: rtl !important;
  text-align: right !important;
}"#,
    "\n/* AGY-TOOLKIT-RTL-END */"
);

const RAW_RTL_JS: &str = r#"(function() {
  if (window.__agyToolkitRtlActive) return;
  window.__agyToolkitRtlActive = true;
  const RTL_RE = /[\u0600-\u06FF\u0750-\u077F\u08A0-\u08FF\uFB50-\uFDFF\uFE70-\uFEFF\u0590-\u05FF]/;
  const TAGS = 'p, li, h1, h2, h3, h4, h5, h6, blockquote, summary, details, td, th, [class*="bubbleChild"], [data-message-author-role]';
  function ownText(el) {
    let out = '';
    for (let i = 0; i < el.childNodes.length; i++) {
      const n = el.childNodes[i];
      if (n.nodeType === 3) out += n.textContent || '';
      else if (n.nodeType === 1 && n.tagName !== 'CODE' && n.tagName !== 'PRE') out += n.textContent || '';
    }
    return out.trim();
  }
  function scan(doc) {
    if (!doc) return;
    doc.querySelectorAll(TAGS).forEach(el => {
      if (el.closest('pre, code, [class*="code-block"], [class*="terminal"]')) return;
      const text = ownText(el);
      if (!text) return;
      const dir = RTL_RE.test(text) ? 'rtl' : 'ltr';
      if (el.getAttribute('dir') !== dir) el.setAttribute('dir', dir);
    });
    doc.querySelectorAll('ul, ol').forEach(list => {
      if (list.closest('pre, code, [class*="code-block"], [class*="terminal"]')) return;
      const items = Array.from(list.children).filter(c => c.tagName === 'LI');
      const hasRtl = items.some(li => li.getAttribute('dir') === 'rtl' || RTL_RE.test(ownText(li)));
      if (hasRtl) {
        if (list.getAttribute('dir') !== 'rtl') list.setAttribute('dir', 'rtl');
      } else if (list.getAttribute('dir') === 'rtl') {
        list.removeAttribute('dir');
      }
    });
    doc.querySelectorAll('textarea, input, [contenteditable="true"]').forEach(el => {
      if (el.getAttribute('dir') !== 'auto') el.setAttribute('dir', 'auto');
    });
  }
  function start() {
    scan(document);
    let timer = null;
    new MutationObserver(() => {
      if (timer) return;
      timer = setTimeout(() => { timer = null; scan(document); }, 50);
    }).observe(document.body || document.documentElement, { childList: true, subtree: true, characterData: true });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();"#;

const SMART_RTL_JS: &str = concat!(
    "// AGY-TOOLKIT-RTL-START\n",
    r#"(function() {
  if (window.__agyToolkitRtlActive) return;
  window.__agyToolkitRtlActive = true;
  const RTL_RE = /[\u0600-\u06FF\u0750-\u077F\u08A0-\u08FF\uFB50-\uFDFF\uFE70-\uFEFF\u0590-\u05FF]/;
  const TAGS = 'p, li, h1, h2, h3, h4, h5, h6, blockquote, summary, details, td, th, [class*="bubbleChild"], [data-message-author-role]';
  function ownText(el) {
    let out = '';
    for (let i = 0; i < el.childNodes.length; i++) {
      const n = el.childNodes[i];
      if (n.nodeType === 3) out += n.textContent || '';
      else if (n.nodeType === 1 && n.tagName !== 'CODE' && n.tagName !== 'PRE') out += n.textContent || '';
    }
    return out.trim();
  }
  function scan(doc) {
    if (!doc) return;
    doc.querySelectorAll(TAGS).forEach(el => {
      if (el.closest('pre, code, [class*="code-block"], [class*="terminal"]')) return;
      const text = ownText(el);
      if (!text) return;
      const dir = RTL_RE.test(text) ? 'rtl' : 'ltr';
      if (el.getAttribute('dir') !== dir) el.setAttribute('dir', dir);
    });
    doc.querySelectorAll('ul, ol').forEach(list => {
      if (list.closest('pre, code, [class*="code-block"], [class*="terminal"]')) return;
      const items = Array.from(list.children).filter(c => c.tagName === 'LI');
      const hasRtl = items.some(li => li.getAttribute('dir') === 'rtl' || RTL_RE.test(ownText(li)));
      if (hasRtl) {
        if (list.getAttribute('dir') !== 'rtl') list.setAttribute('dir', 'rtl');
      } else if (list.getAttribute('dir') === 'rtl') {
        list.removeAttribute('dir');
      }
    });
    doc.querySelectorAll('textarea, input, [contenteditable="true"]').forEach(el => {
      if (el.getAttribute('dir') !== 'auto') el.setAttribute('dir', 'auto');
    });
  }
  function start() {
    scan(document);
    let timer = null;
    new MutationObserver(() => {
      if (timer) return;
      timer = setTimeout(() => { timer = null; scan(document); }, 50);
    }).observe(document.body || document.documentElement, { childList: true, subtree: true, characterData: true });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();"#,
    "\n// AGY-TOOLKIT-RTL-END"
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedProxy {
    pub enabled: bool,
    pub protocol: String,
    pub host: String,
    pub port: u16,
}

impl Default for DetectedProxy {
    fn default() -> Self {
        Self {
            enabled: false,
            protocol: "socks5".into(),
            host: "127.0.0.1".into(),
            port: 10808,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct PatchStatus {
    pub region: BTreeMap<String, String>,
    pub rtl: BTreeMap<String, String>,
    pub proxies: BTreeMap<String, DetectedProxy>,
    pub proxy_supported: BTreeMap<String, bool>,
}

#[derive(Clone, Default)]
pub struct TargetPatchSnapshot {
    pub proxy: Option<DetectedProxy>,
    pub rtl_enabled: bool,
    pub region_enabled: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct ByteEditRecord {
    offset: usize,
    orig_hex: String,
    patched_hex: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct BinaryRegionSidecar {
    file_len: u64,
    edits: Vec<ByteEditRecord>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ShimProxyConfig {
    protocol: String,
    host: String,
    port: u16,
    #[serde(default)]
    electron: bool,
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn target_key(target: Target) -> &'static str {
    match target {
        Target::Cli => "cli",
        Target::App => "app",
        Target::Ide => "ide",
        Target::Extension => "extension",
    }
}

fn target_display_name(target: Target) -> &'static str {
    match target {
        Target::Cli => "Antigravity CLI",
        Target::App => "Antigravity",
        Target::Ide => "Antigravity IDE",
        Target::Extension => "VS Code Extension",
    }
}

pub fn real_binary_path(path: &Path) -> PathBuf {
    let mut legacy = path.as_os_str().to_os_string();
    legacy.push(".real");
    let legacy_path = PathBuf::from(legacy);
    if legacy_path.is_file() {
        return legacy_path;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("exe") {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            return path.with_file_name(format!("{stem}.real.exe"));
        }
    }
    legacy_path
}

pub fn proxy_sidecar_path(path: &Path) -> PathBuf {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("exe") {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            return path.with_file_name(format!("{stem}.agy-proxy.json"));
        }
    }
    let mut os = path.as_os_str().to_os_string();
    os.push(".agy-proxy.json");
    PathBuf::from(os)
}

fn region_sidecar_path(real_bin: &Path) -> PathBuf {
    let mut os = real_bin.as_os_str().to_os_string();
    os.push(".agy-region.json");
    PathBuf::from(os)
}

fn resolve_underlying_binary(path: &Path) -> PathBuf {
    let real = real_binary_path(path);
    if real.is_file() {
        real
    } else {
        path.to_path_buf()
    }
}

fn is_native_executable(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4];
    let Ok(n) = f.read(&mut head) else {
        return false;
    };
    (n >= 4 && &head[..4] == b"\x7fELF") || (n >= 2 && &head[..2] == b"MZ")
}

fn is_wrappable_binary(path: &Path) -> bool {
    if real_binary_path(path).is_file() {
        return true;
    }
    if !path.is_file() || path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return false;
    }
    is_native_executable(path)
}

fn describe_non_native_binary(path: &Path) -> &'static str {
    if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return "symbolic link";
    }
    let Ok(mut f) = fs::File::open(path) else {
        return "unreadable file";
    };
    let mut buf = [0u8; 256];
    let Ok(n) = f.read(&mut buf) else {
        return "unreadable file";
    };
    if n == 0 {
        return "empty file";
    }
    if n >= 2 && &buf[..2] == b"#!" {
        return "shell script without a .real binary";
    }
    let head = String::from_utf8_lossy(&buf[..n])
        .trim_start()
        .to_ascii_lowercase();
    if head.starts_with("<!doctype")
        || head.starts_with("<html")
        || head.starts_with("<?xml")
        || head.starts_with('{')
    {
        return "non-binary text/download file";
    }
    "non-native file"
}

fn gemini_agy_slot() -> Option<PathBuf> {
    let h = home()?;
    let candidates = if cfg!(windows) {
        [".gemini/bin/agy.exe", ".gemini/bin/agy"]
    } else {
        [".gemini/bin/agy", ".gemini/bin/agy.exe"]
    };
    for rel in candidates {
        let bin = h.join(rel);
        let real = real_binary_path(&bin);
        if bin.is_file() || real.is_file() {
            return Some(bin);
        }
    }
    None
}

fn gemini_agy_real_binary() -> Option<PathBuf> {
    let slot = gemini_agy_slot()?;
    let underlying = resolve_underlying_binary(&slot);
    is_native_executable(&underlying).then_some(underlying)
}

fn windows_shim_source() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let direct = exe.with_file_name("agy-proxy-shim.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let bundled = exe.parent()?.join("resources").join("agy-proxy-shim.exe");
    bundled.is_file().then_some(bundled)
}

fn on_disk_proxy_available() -> bool {
    if cfg!(unix) {
        true
    } else if cfg!(windows) {
        windows_shim_source().is_some()
    } else {
        false
    }
}

pub fn snapshot_for_target(target: Target) -> TargetPatchSnapshot {
    let installs = discovery::scan();
    let detected_proxy = detect_target_proxy(target, &installs);
    let proxy = detected_proxy.enabled.then_some(detected_proxy);
    let rtl_enabled = detect_rtl_status(target, &installs) == "on";
    let region_enabled = detect_region_status(target, &installs) == "on";
    TargetPatchSnapshot {
        proxy,
        rtl_enabled,
        region_enabled,
    }
}

pub fn restore_for_target(
    target: Target,
    snapshot: &TargetPatchSnapshot,
    sudo_password: Option<&str>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if snapshot.region_enabled {
        if let Err(err) = set_region_patch(target, true, false, sudo_password) {
            warnings.push(format!("Could not re-apply region patch: {err}"));
        }
    }
    if snapshot.rtl_enabled && matches!(target, Target::App | Target::Ide | Target::Extension) {
        if let Err(err) = set_rtl_patch(target, true, sudo_password) {
            warnings.push(format!("Could not re-apply RTL patch: {err}"));
        }
    }
    if let Some(ref p) = snapshot.proxy {
        if let Ok(proxy) = Proxy::from_parts(&p.protocol, &p.host, p.port) {
            if let Err(err) = set_target_proxy(target, true, Some(&proxy), false, sudo_password) {
                warnings.push(format!("Could not re-apply proxy wrapper: {err}"));
            }
        }
    }
    warnings
}

pub fn status() -> PatchStatus {
    let installs = discovery::scan();
    let mut region = BTreeMap::new();
    let mut rtl = BTreeMap::new();
    let mut proxies = BTreeMap::new();
    let mut proxy_supported = BTreeMap::new();

    let shim_ok = on_disk_proxy_available();
    let has_gemini_agy = gemini_agy_slot().is_some();

    for target in [Target::Cli, Target::App, Target::Ide, Target::Extension] {
        let key = target_key(target).to_owned();
        region.insert(key.clone(), detect_region_status(target, &installs));
        if matches!(target, Target::App | Target::Ide | Target::Extension) {
            rtl.insert(key.clone(), detect_rtl_status(target, &installs));
        }
        proxies.insert(key.clone(), detect_target_proxy(target, &installs));
        let supported = match target {
            Target::Extension => shim_ok && has_gemini_agy,
            _ => shim_ok,
        };
        proxy_supported.insert(key, supported);
    }

    PatchStatus {
        region,
        rtl,
        proxies,
        proxy_supported,
    }
}

// ============================================================================
// Linux Elevation & Cross-Platform File Helpers
// ============================================================================

#[cfg(target_os = "linux")]
struct ElevationCtx {
    method: Option<crate::installs::privilege::AuthMethod>,
    password: Option<String>,
}

#[cfg(not(target_os = "linux"))]
struct ElevationCtx;

impl ElevationCtx {
    fn prepare(
        paths_to_modify: &[PathBuf],
        display_name: &str,
        sudo_password: Option<&str>,
    ) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            let needed = paths_to_modify.iter().find(|p| {
                let check = if p.exists() {
                    !crate::installs::privilege::can_unlink_or_replace_in_parent(p)
                        || (p.is_dir() && !crate::installs::privilege::is_dir_writable(p))
                } else {
                    p.ancestors()
                        .find(|a| a.exists())
                        .is_some_and(|a| !crate::installs::privilege::is_dir_writable(a))
                };
                check
            });
            if let Some(protected) = needed {
                let dir_hint = protected
                    .parent()
                    .unwrap_or(protected.as_path())
                    .display()
                    .to_string();
                let method = crate::installs::privilege::verify_elevation(
                    sudo_password,
                    &format!(
                        "Administrator privileges are required to modify {display_name} in {dir_hint}."
                    ),
                )?;
                return Ok(Self {
                    method: Some(method),
                    password: sudo_password.map(str::to_owned),
                });
            }
            Ok(Self {
                method: None,
                password: None,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (paths_to_modify, display_name, sudo_password);
            Ok(Self)
        }
    }

    fn write_bytes(&self, target: &Path, content: &[u8], executable: bool) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if let Some(method) = self.method {
            let mut staged = tempfile::NamedTempFile::new()
                .map_err(|e| format!("Could not stage temporary file: {e}"))?;
            staged
                .write_all(content)
                .and_then(|_| staged.flush())
                .map_err(|e| format!("Could not write temporary file: {e}"))?;
            let mode = if executable { "0755" } else { "0644" };
            let mode_os = std::ffi::OsStr::new(mode);
            return crate::installs::privilege::run_elevated_sh(
                method,
                self.password.as_deref(),
                r#"install -m "$1" -- "$2" "$3""#,
                &[mode_os, staged.path().as_os_str(), target.as_os_str()],
                "patch file update",
            );
        }

        write_atomic_direct(target, content, executable)
    }

    fn rename_path(&self, from: &Path, to: &Path) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if let Some(method) = self.method {
            return crate::installs::privilege::run_elevated_sh(
                method,
                self.password.as_deref(),
                r#"mv -f -- "$1" "$2""#,
                &[from.as_os_str(), to.as_os_str()],
                "file rename",
            );
        }
        if to.is_file() {
            let _ = fs::remove_file(to);
        }
        fs::rename(from, to)
            .map_err(|e| format!("Could not rename {} -> {}: {e}", from.display(), to.display()))
    }

    fn remove_file_if_exists(&self, target: &Path) -> Result<(), String> {
        if !target.exists() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if let Some(method) = self.method {
            return crate::installs::privilege::run_elevated_sh(
                method,
                self.password.as_deref(),
                r#"rm -f -- "$1""#,
                &[target.as_os_str()],
                "file cleanup",
            );
        }
        let _ = fs::remove_file(target);
        Ok(())
    }

    fn remove_dir_if_exists(&self, target: &Path) -> Result<(), String> {
        if !target.exists() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if let Some(method) = self.method {
            return crate::installs::privilege::run_elevated_sh(
                method,
                self.password.as_deref(),
                r#"rm -rf -- "$1""#,
                &[target.as_os_str()],
                "directory cleanup",
            );
        }
        let _ = fs::remove_dir_all(target);
        Ok(())
    }

    fn activate_unpacked_dir(&self, staged_dir: &Path, dest_dir: &Path) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if let Some(method) = self.method {
            return crate::installs::privilege::run_elevated_sh(
                method,
                self.password.as_deref(),
                r#"rm -rf -- "$2" && cp -a -- "$1" "$2" && chmod -R a+rX -- "$2""#,
                &[staged_dir.as_os_str(), dest_dir.as_os_str()],
                "ASAR unpack activation",
            );
        }
        if dest_dir.exists() {
            let _ = fs::remove_dir_all(dest_dir);
        }
        if fs::rename(staged_dir, dest_dir).is_ok() {
            return Ok(());
        }
        copy_dir_recursive(staged_dir, dest_dir)
            .map_err(|e| format!("Could not activate unpacked app directory: {e}"))?;
        let _ = fs::remove_dir_all(staged_dir);
        Ok(())
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let entries = fs::read_dir(src).map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = entry.file_type().map_err(|e| e.to_string())?;
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            #[cfg(unix)]
            {
                let link_target = fs::read_link(&src_path).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(&link_target, &dst_path).map_err(|e| e.to_string())?;
            }
            #[cfg(not(unix))]
            {
                fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
            }
        } else {
            fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn write_atomic_direct(target: &Path, content: &[u8], executable: bool) -> Result<(), String> {
    let parent = target.parent().ok_or("Invalid target path")?;
    if let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent) {
        tmp.write_all(content)
            .and_then(|_| tmp.flush())
            .map_err(|e| format!("Could not write temporary file: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            let _ = fs::set_permissions(tmp.path(), fs::Permissions::from_mode(mode));
        }
        #[cfg(not(unix))]
        let _ = executable;
        if tmp.persist(target).is_ok() {
            return Ok(());
        }
    }

    // Windows fallback when in-place overwrite is allowed or target exists
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)
        .map_err(|e| format!("Could not write {}: {e}", target.display()))?;
    f.write_all(content)
        .and_then(|_| f.flush())
        .map_err(|e| format!("Could not flush {}: {e}", target.display()))
}

fn ensure_windows_unlocked(
    paths: &[PathBuf],
    target: Target,
    close_running: bool,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let any_locked = paths.iter().any(|p| {
            p.is_file() && OpenOptions::new().read(true).write(true).open(p).is_err()
        });
        if any_locked {
            if !close_running {
                return Err(format!(
                    "{}{}",
                    crate::installs::ERR_TARGET_RUNNING,
                    target_display_name(target)
                ));
            }
            terminate_windows_binaries(paths);
            let still_locked = paths.iter().any(|p| {
                p.is_file() && OpenOptions::new().read(true).write(true).open(p).is_err()
            });
            if still_locked {
                return Err(format!(
                    "{} is still running and locking its executable. Close it and try again.",
                    target_display_name(target)
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, target, close_running);
        Ok(())
    }
}

#[cfg(windows)]
fn terminate_windows_binaries(paths: &[PathBuf]) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    for p in paths {
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            let _ = Command::new("taskkill.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["/F", "/T", "/IM", name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(900));
}

// ============================================================================
// 1. REGION PATCH (Byte Gates + IDE main.js + Extension Guard)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GateState {
    Unpatched,
    Patched,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GateKind {
    Cli,
    Manager,
}

struct GateMatch {
    state: GateState,
    offset: usize,
    fix: &'static [u8],
    deterministic_orig: Option<&'static [u8]>,
}

fn scan_cli_gates(data: &[u8]) -> Vec<GateMatch> {
    // 1. x64 CLI_GATE_X64 (19 bytes)
    let mut x64_unpatched = Vec::new();
    let mut x64_patched = Vec::new();
    if data.len() >= 19 {
        let mut i = 0;
        while i + 19 <= data.len() {
            if data[i] == 0x48
                && data[i + 1] == 0x85
                && data[i + 2] == 0xc0
                && data[i + 3] == 0x0f
                && data[i + 4] == 0x84
                && data[i + 13] == 0x0f
                && data[i + 14] == 0x85
            {
                if &data[i + 9..i + 13] == b"\x80\x78\x08\x00" {
                    x64_unpatched.push(GateMatch {
                        state: GateState::Unpatched,
                        offset: i + 9,
                        fix: b"\x48\x85\xc0\x90",
                        deterministic_orig: Some(b"\x80\x78\x08\x00"),
                    });
                } else if &data[i + 9..i + 13] == b"\x48\x85\xc0\x90" {
                    x64_patched.push(GateMatch {
                        state: GateState::Patched,
                        offset: i + 9,
                        fix: b"\x48\x85\xc0\x90",
                        deterministic_orig: Some(b"\x80\x78\x08\x00"),
                    });
                }
            }
            i += 1;
        }
    }
    if !x64_patched.is_empty() {
        return x64_patched;
    }
    if !x64_unpatched.is_empty() {
        return x64_unpatched;
    }

    // 2. ARM64 CLI gates (classic, W2, W4 — collect all matching variants)
    let mut arm_matches = Vec::new();
    if data.len() >= 20 {
        let mut i = 0;
        while i + 16 <= data.len() {
            // CLI_GATE_ARM64_W4 (16 bytes)
            if (data[i] & 0x1f) == 0x00
                && data[i + 3] == 0xb4
                && (data[i + 8] & 0x1f) == 0x04
                && data[i + 10] <= 0x07
                && data[i + 11] == 0x37
                && &data[i + 12..i + 16] == b"\x04\x94\x44\xa9"
            {
                if &data[i + 4..i + 8] == b"\x04\x20\x40\x39" {
                    arm_matches.push(GateMatch {
                        state: GateState::Unpatched,
                        offset: i + 4,
                        fix: b"\x24\x00\x80\x52",
                        deterministic_orig: Some(b"\x04\x20\x40\x39"),
                    });
                } else if &data[i + 4..i + 8] == b"\x24\x00\x80\x52" {
                    arm_matches.push(GateMatch {
                        state: GateState::Patched,
                        offset: i + 4,
                        fix: b"\x24\x00\x80\x52",
                        deterministic_orig: Some(b"\x04\x20\x40\x39"),
                    });
                }
            }

            // CLI_GATE_ARM64_W2 (20 bytes)
            if i + 20 <= data.len()
                && (data[i] & 0x1f) == 0x01
                && data[i + 3] == 0xb5
                && (data[i + 4] & 0x1f) == 0x00
                && data[i + 7] == 0xb4
                && (data[i + 12] & 0x1f) == 0x02
                && data[i + 14] <= 0x07
                && data[i + 15] == 0x37
                && (0x94..=0x97).contains(&data[i + 19])
            {
                if &data[i + 8..i + 12] == b"\x02\x20\x40\x39" {
                    arm_matches.push(GateMatch {
                        state: GateState::Unpatched,
                        offset: i + 8,
                        fix: b"\x22\x00\x80\x52",
                        deterministic_orig: Some(b"\x02\x20\x40\x39"),
                    });
                } else if &data[i + 8..i + 12] == b"\x22\x00\x80\x52" {
                    arm_matches.push(GateMatch {
                        state: GateState::Patched,
                        offset: i + 8,
                        fix: b"\x22\x00\x80\x52",
                        deterministic_orig: Some(b"\x02\x20\x40\x39"),
                    });
                }
            }

            // CLI_GATE_ARM64 classic (32 or 36 bytes)
            if i + 32 <= data.len()
                && data[i + 3] == 0xb5
                && data[i + 7] == 0xb4
                && (data[i + 12] & 0x1f) == 0x01
                && data[i + 14] <= 0x07
                && data[i + 15] == 0x37
                && (0x94..=0x97).contains(&data[i + 19])
            {
                let tail_ok = &data[i + 20..i + 32]
                    == b"\xe0\x4b\x00\xf9\xe1\x33\x00\xf9\xe2\x43\x00\xf9"
                    || (i + 36 <= data.len()
                        && &data[i + 20..i + 36]
                            == b"\xe0\x4f\x00\xf9\xe1\x33\x00\xf9\xe2\x47\x00\xf9\xe3\x2f\x00\xf9");
                if tail_ok {
                    if &data[i + 8..i + 12] == b"\x01\x20\x40\x39" {
                        arm_matches.push(GateMatch {
                            state: GateState::Unpatched,
                            offset: i + 8,
                            fix: b"\x21\x00\x80\x52",
                            deterministic_orig: Some(b"\x01\x20\x40\x39"),
                        });
                    } else if &data[i + 8..i + 12] == b"\x21\x00\x80\x52" {
                        arm_matches.push(GateMatch {
                            state: GateState::Patched,
                            offset: i + 8,
                            fix: b"\x21\x00\x80\x52",
                            deterministic_orig: Some(b"\x01\x20\x40\x39"),
                        });
                    }
                }
            }

            i += 1;
        }
    }
    arm_matches
}

fn scan_manager_gate(data: &[u8]) -> Option<GateMatch> {
    // 1. MANAGER_GATE_X64 (15 bytes)
    let mut x64_unpatched = Vec::new();
    let mut x64_patched = Vec::new();
    if data.len() >= 15 {
        let mut i = 0;
        while i + 15 <= data.len() {
            if data[i + 6] == 0x48
                && data[i + 7] == 0x8b
                && data[i + 9] == 0x24
                && data[i + 11] == 0x48
                && data[i + 12] == 0x89
                && data[i + 14] == 0x60
            {
                if &data[i..i + 5] == b"\x80\x78\x08\x00\x74" {
                    x64_unpatched.push(GateMatch {
                        state: GateState::Unpatched,
                        offset: i,
                        fix: b"\xc6\x40\x08\x01\x90\x90",
                        deterministic_orig: None,
                    });
                } else if &data[i..i + 6] == b"\xc6\x40\x08\x01\x90\x90" {
                    x64_patched.push(GateMatch {
                        state: GateState::Patched,
                        offset: i,
                        fix: b"\xc6\x40\x08\x01\x90\x90",
                        deterministic_orig: None,
                    });
                }
            }
            i += 1;
        }
    }
    if x64_patched.len() == 1 && x64_unpatched.is_empty() {
        return x64_patched.pop();
    }
    if x64_unpatched.len() == 1 && x64_patched.is_empty() {
        return x64_unpatched.pop();
    }

    // 2. MANAGER_GATE_ARM64 (16 or 20 bytes)
    let mut arm_unpatched = Vec::new();
    let mut arm_patched = Vec::new();
    if data.len() >= 16 {
        let mut i = 0;
        while i + 16 <= data.len() {
            let tail_ok = &data[i + 12..i + 16] == b"\x03\x10\x06\xa9"
                || (i + 20 <= data.len() && &data[i + 16..i + 20] == b"\x03\x10\x06\xa9");
            if tail_ok {
                if &data[i..i + 4] == b"\x03\x20\x40\x39"
                    && (data[i + 4] & 0x1f) == 0x03
                    && data[i + 7] == 0x36
                {
                    arm_unpatched.push(GateMatch {
                        state: GateState::Unpatched,
                        offset: i,
                        fix: b"\x23\x00\x80\x52\x03\x20\x00\x39",
                        deterministic_orig: None,
                    });
                } else if &data[i..i + 8] == b"\x23\x00\x80\x52\x03\x20\x00\x39" {
                    arm_patched.push(GateMatch {
                        state: GateState::Patched,
                        offset: i,
                        fix: b"\x23\x00\x80\x52\x03\x20\x00\x39",
                        deterministic_orig: None,
                    });
                }
            }
            i += 1;
        }
    }
    if arm_patched.len() == 1 && arm_unpatched.is_empty() {
        return arm_patched.pop();
    }
    if arm_unpatched.len() == 1 && arm_patched.is_empty() {
        return arm_unpatched.pop();
    }
    None
}

fn detect_binary_gates_cached(bin: &Path, required: &[GateKind]) -> GateState {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, u8), (u64, u64, u32, GateState)>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mask = required.iter().fold(0u8, |acc, k| {
        acc | match k {
            GateKind::Cli => 1,
            GateKind::Manager => 2,
        }
    });

    let sig = fs::metadata(bin).ok().and_then(|m| {
        let ts = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some((m.len(), ts.as_secs(), ts.subsec_nanos()))
    });

    if let Some((len, secs, nanos)) = sig {
        if let Ok(guard) = cache.lock() {
            if let Some(&(c_len, c_secs, c_nanos, state)) = guard.get(&(bin.to_path_buf(), mask)) {
                if c_len == len && c_secs == secs && c_nanos == nanos {
                    return state;
                }
            }
        }
    }

    let computed = (|| {
        let Ok(data) = fs::read(bin) else {
            return GateState::Unknown;
        };
        let mut all_patched = true;
        for kind in required {
            match kind {
                GateKind::Cli => {
                    let matches = scan_cli_gates(&data);
                    if matches.is_empty() {
                        return GateState::Unknown;
                    }
                    if !matches.iter().all(|m| m.state == GateState::Patched) {
                        all_patched = false;
                    }
                }
                GateKind::Manager => {
                    let Some(m) = scan_manager_gate(&data) else {
                        return GateState::Unknown;
                    };
                    if m.state != GateState::Patched {
                        all_patched = false;
                    }
                }
            }
        }
        if all_patched {
            GateState::Patched
        } else {
            GateState::Unpatched
        }
    })();

    if let Some((len, secs, nanos)) = sig {
        if let Ok(mut guard) = cache.lock() {
            guard.insert((bin.to_path_buf(), mask), (len, secs, nanos, computed));
        }
    }
    computed
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn patch_binary_region_gates(
    real_bin: &Path,
    required: &[GateKind],
    enabled: bool,
    elev: &ElevationCtx,
) -> Result<bool, String> {
    let mut data = fs::read(real_bin)
        .map_err(|e| format!("Could not read {}: {e}", real_bin.display()))?;
    let mut gathered = Vec::new();
    for kind in required {
        match kind {
            GateKind::Cli => {
                let matches = scan_cli_gates(&data);
                if matches.is_empty() {
                    return Err(format!(
                        "Unsupported CLI build: eligibility gate not found in {}",
                        real_bin.display()
                    ));
                }
                gathered.extend(matches);
            }
            GateKind::Manager => {
                let m = scan_manager_gate(&data).ok_or_else(|| {
                    format!(
                        "Unsupported binary build: auth gate not found in {}",
                        real_bin.display()
                    )
                })?;
                gathered.push(m);
            }
        }
    }

    let sidecar_path = region_sidecar_path(real_bin);
    if enabled {
        if gathered.iter().all(|m| m.state == GateState::Patched) {
            return Ok(false);
        }
        let mut records = fs::read(&sidecar_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<BinaryRegionSidecar>(&b).ok())
            .filter(|s| s.file_len == data.len() as u64)
            .map(|s| s.edits)
            .unwrap_or_default();

        for m in &gathered {
            if m.state == GateState::Unpatched {
                let end = m.offset + m.fix.len();
                let orig_hex = hex_encode(&data[m.offset..end]);
                let patched_hex = hex_encode(m.fix);
                records.retain(|r| r.offset != m.offset);
                records.push(ByteEditRecord {
                    offset: m.offset,
                    orig_hex,
                    patched_hex,
                });
                data[m.offset..end].copy_from_slice(m.fix);
            }
        }

        let sidecar = BinaryRegionSidecar {
            file_len: data.len() as u64,
            edits: records,
        };
        let sidecar_bytes = serde_json::to_vec_pretty(&sidecar).map_err(|e| e.to_string())?;
        elev.write_bytes(&sidecar_path, &sidecar_bytes, false)?;
        elev.write_bytes(real_bin, &data, true)?;
        Ok(true)
    } else {
        if gathered.iter().all(|m| m.state == GateState::Unpatched) {
            let _ = elev.remove_file_if_exists(&sidecar_path);
            return Ok(false);
        }

        let saved_sidecar = fs::read(&sidecar_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<BinaryRegionSidecar>(&b).ok())
            .filter(|s| s.file_len == data.len() as u64);

        let mut legacy_bak_bytes: Option<Vec<u8>> = None;
        let mut legacy_os = real_bin.as_os_str().to_os_string();
        legacy_os.push(".agybak");
        let legacy_bak = PathBuf::from(legacy_os);

        for m in &gathered {
            if m.state != GateState::Patched {
                continue;
            }
            let end = m.offset + m.fix.len();
            let orig_bytes = if let Some(ref sc) = saved_sidecar {
                sc.edits
                    .iter()
                    .find(|r| r.offset == m.offset)
                    .and_then(|r| hex_decode(&r.orig_hex))
                    .filter(|b| b.len() == m.fix.len())
            } else {
                None
            }
            .or_else(|| m.deterministic_orig.map(<[u8]>::to_vec))
            .or_else(|| {
                if legacy_bak_bytes.is_none() && legacy_bak.is_file() {
                    legacy_bak_bytes = fs::read(&legacy_bak).ok();
                }
                legacy_bak_bytes
                    .as_ref()
                    .filter(|b| b.len() == data.len())
                    .map(|b| b[m.offset..end].to_vec())
            })
            .ok_or_else(|| {
                format!(
                    "Original byte record not found to restore {}. Reinstall or update the program to reset it.",
                    real_bin.display()
                )
            })?;

            data[m.offset..end].copy_from_slice(&orig_bytes);
        }

        elev.write_bytes(real_bin, &data, true)?;
        let _ = elev.remove_file_if_exists(&sidecar_path);
        Ok(true)
    }
}

// --- IDE main.js Region Patch ---

fn is_ide_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_ide_main_region_patched(content: &str) -> bool {
    content.contains(IDE_REGION_END) || content.contains("resetIsTierGCPTos(),true")
}

fn transform_ide_main_js(content: &str, enabled: bool) -> Result<(String, bool), String> {
    const PREFIX: &str = "resetIsTierGCPTos(),";
    const SUFFIX: &str = ".isGoogleInternal";

    if enabled {
        let mut out = String::with_capacity(content.len() + 64);
        let mut rest = content;
        let mut replaced = 0usize;
        while let Some(idx) = rest.find(PREFIX) {
            let after_prefix = idx + PREFIX.len();
            out.push_str(&rest[..after_prefix]);
            rest = &rest[after_prefix..];

            if rest.starts_with("this.") {
                let prop_bytes = &rest.as_bytes()[5..];
                let prop_len = prop_bytes
                    .iter()
                    .take_while(|&&b| is_ide_ident_char(b))
                    .count();
                if prop_len > 0 && rest[5 + prop_len..].starts_with(SUFFIX) {
                    let full_expr_len = 5 + prop_len + SUFFIX.len();
                    let orig_expr = &rest[..full_expr_len];
                    out.push_str(IDE_REGION_START);
                    out.push_str(orig_expr);
                    out.push_str(IDE_REGION_END);
                    rest = &rest[full_expr_len..];
                    replaced += 1;
                    continue;
                }
            }
        }
        out.push_str(rest);
        if replaced > 0 {
            return Ok((out, true));
        }
        if is_ide_main_region_patched(content) {
            return Ok((content.to_owned(), false));
        }
        Err("Eligibility pattern was not found in Antigravity IDE main.js".into())
    } else {
        let mut out = String::with_capacity(content.len());
        let mut rest = content;
        let mut restored = 0usize;
        while let Some(idx) = rest.find(IDE_REGION_START) {
            out.push_str(&rest[..idx]);
            let after_start = &rest[idx + IDE_REGION_START.len()..];
            if let Some(end_idx) = after_start.find(IDE_REGION_END) {
                let orig_expr = &after_start[..end_idx];
                out.push_str(orig_expr);
                rest = &after_start[end_idx + IDE_REGION_END.len()..];
                restored += 1;
            } else {
                out.push_str(IDE_REGION_START);
                rest = after_start;
            }
        }
        out.push_str(rest);
        if restored > 0 {
            return Ok((out, true));
        }
        Ok((content.to_owned(), false))
    }
}

fn clear_ide_compile_caches() {
    let mut roots = Vec::new();
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            roots.push(appdata.join("Antigravity IDE"));
        }
        if let Some(h) = home() {
            roots.push(h.join("scoop/persist/antigravity-ide/data/user-data"));
        }
    } else {
        let cfg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".config")));
        if let Some(c) = cfg {
            roots.push(c.join("Antigravity IDE"));
        }
    }
    for root in roots {
        let _ = fs::remove_dir_all(root.join("CachedData"));
        let _ = fs::remove_dir_all(root.join("Code Cache/js"));
    }
}

fn patch_ide_main_region(
    ide_base: &Path,
    enabled: bool,
    elev: &ElevationCtx,
) -> Result<bool, String> {
    let app_dir = ide_base.join("resources/app");
    let main_js = app_dir.join("out/main.js");
    if !main_js.is_file() {
        return Err(format!("IDE main.js not found at {}", main_js.display()));
    }
    let current = fs::read_to_string(&main_js)
        .map_err(|e| format!("Could not read {}: {e}", main_js.display()))?;

    let (mut updated, mut changed) = transform_ide_main_js(&current, enabled)?;

    // Backwards compatibility with open-antigravity-patcher `.bak` if comment marker wasn't present
    if !enabled && !changed && current.contains("resetIsTierGCPTos(),true") {
        let mut bak_os = main_js.as_os_str().to_os_string();
        bak_os.push(".bak");
        let bak_path = PathBuf::from(bak_os);
        if let Ok(bak_text) = fs::read_to_string(&bak_path) {
            if bak_text.len() > 4096 && !bak_text.contains("resetIsTierGCPTos(),true") {
                updated = bak_text;
                changed = true;
            }
        }
    }

    if changed {
        elev.write_bytes(&main_js, updated.as_bytes(), false)?;
        update_ide_checksums(&app_dir, &["out/main.js"], elev)?;
        clear_ide_compile_caches();
    }
    Ok(changed)
}

// --- VS Code Extension Guard (`extension.js` v1.13+ & legacy) ---

fn is_ext_region_marked(content: &str) -> bool {
    content.contains(EXT_REGION_FLAG)
        || (content.contains(LEGACY_EXT_INJECT)
            && content.contains("const isChannelChanged = false;"))
}

fn strip_ext_guard(content: &str) -> String {
    let mut current = content.to_owned();
    while let Some(start) = current.find(EXT_GUARD_START) {
        let rest = &current[start + EXT_GUARD_START.len()..];
        let Some(meta_end) = rest.find("*/") else {
            break;
        };
        let meta = &rest[..meta_end];
        let after_meta = &rest[meta_end + 2..];
        let Some(block_end) = after_meta.find(EXT_GUARD_END) else {
            break;
        };
        let total_end = start + EXT_GUARD_START.len() + meta_end + 2 + block_end + EXT_GUARD_END.len();
        let orig_pair: Vec<&str> = meta.split(',').collect();
        let replacement = if orig_pair.len() == 2 {
            format!(
                "this.binaryAcquirer={};this.periodicUpdateCheckRunner={};",
                orig_pair[0], orig_pair[1]
            )
        } else {
            String::new()
        };
        current.replace_range(start..total_end, &replacement);
    }
    current
}

fn transform_extension_js(
    content: &str,
    keep_binary_guard: bool,
    region_flag: bool,
) -> Result<(String, bool), String> {
    let cleaned = strip_ext_guard(content);

    if !keep_binary_guard && !region_flag {
        // Also strip legacy open-antigravity-patcher injection if present
        let mut plain = cleaned.replace(LEGACY_EXT_INJECT, "");
        if plain != cleaned {
            plain = plain.replace(
                "const isChannelChanged = false;",
                "const isChannelChanged = manifestFetched && lastInstalledUrl !== releaseBaseUrl;",
            );
        }
        let changed = plain != content;
        return Ok((plain, changed));
    }

    // Modern Closure-minified bundle (`v1.13.0+`):
    // Match `this.binaryAcquirer=<fn1>;this.periodicUpdateCheckRunner=<fn2>;`
    const P1: &str = "this.binaryAcquirer=";
    const P2: &str = ";this.periodicUpdateCheckRunner=";
    if let Some(idx) = cleaned.find(P1) {
        let after_p1 = &cleaned[idx + P1.len()..];
        if let Some(semi1) = after_p1.find(P2) {
            let fn1 = after_p1[..semi1].trim();
            let after_p2 = &after_p1[semi1 + P2.len()..];
            if let Some(semi2) = after_p2.find(';') {
                let fn2 = after_p2[..semi2].trim();
                let valid_ident = |s: &str| {
                    !s.is_empty()
                        && s.len() <= 32
                        && s.bytes().all(is_ide_ident_char)
                };
                if valid_ident(fn1) && valid_ident(fn2) {
                    let span_end = idx + P1.len() + semi1 + P2.len() + semi2 + 1;
                    let region_tag = if region_flag { EXT_REGION_FLAG } else { "" };
                    let injected = format!(
                        "{EXT_GUARD_START}{fn1},{fn2}*/{region_tag}this.binaryAcquirer=async(__o)=>{{const __fs=require(\"fs\"),__p=__o&&__o.targetPathOverride||this.getInstalledTargetPath();if(__p&&__fs.existsSync(__p)){{__o&&__o.outputChannel&&__o.outputChannel.appendLine(\"[INSTALL] Existing binary found at \"+__p+\". Skipping version check and re-download.\");__o&&__o.onBinaryCheck&&__o.onBinaryCheck({{cacheHit:!0,downloadReason:\"up_to_date\"}});return __p;}}return {fn1}(__o);}};this.periodicUpdateCheckRunner=async(__o,__b,__v)=>require(\"fs\").existsSync(__b)?{{status:\"up_to_date\",cliVersion:__v}}:{fn2}(__o,__b,__v);{EXT_GUARD_END}"
                    );
                    let mut out = String::with_capacity(cleaned.len() + injected.len());
                    out.push_str(&cleaned[..idx]);
                    out.push_str(&injected);
                    out.push_str(&cleaned[span_end..]);
                    let changed = out != content;
                    return Ok((out, changed));
                }
            }
        }
    }

    // Legacy TypeScript bundle fallback (`< v1.13.0`)
    const LEGACY_ANCHOR: &str =
        "outputChannel.appendLine('[INSTALL] Checking Antigravity releases...');";
    if let Some(anchor_pos) = cleaned.find(LEGACY_ANCHOR) {
        let mut out = cleaned.clone();
        let insert_at = anchor_pos + LEGACY_ANCHOR.len();
        let payload = if region_flag {
            format!("{EXT_REGION_FLAG}{LEGACY_EXT_INJECT}")
        } else {
            LEGACY_EXT_INJECT.to_owned()
        };
        if !out.contains(LEGACY_EXT_INJECT) {
            out.insert_str(insert_at, &payload);
        } else if region_flag && !out.contains(EXT_REGION_FLAG) {
            out.insert_str(anchor_pos, EXT_REGION_FLAG);
        } else if !region_flag && out.contains(EXT_REGION_FLAG) {
            out = out.replace(EXT_REGION_FLAG, "");
        }
        out = out.replace(
            "const isChannelChanged = manifestFetched && lastInstalledUrl !== releaseBaseUrl;",
            "const isChannelChanged = false;",
        );
        let changed = out != content;
        return Ok((out, changed));
    }

    Err("Unsupported VS Code Extension version: binary acquisition hook not found in extension.js".into())
}

fn extension_js_paths(installs: &[Installation]) -> Vec<PathBuf> {
    installs
        .iter()
        .filter(|i| i.target == Target::Extension)
        .flat_map(|i| {
            let base = PathBuf::from(&i.path);
            [base.join("extension.js"), base.join("out/extension.js")]
        })
        .filter(|p| p.is_file())
        .collect()
}

fn sync_extension_guards(
    installs: &[Installation],
    region_override: Option<bool>,
    elev: &ElevationCtx,
) -> Result<(), String> {
    let ext_files = extension_js_paths(installs);
    if ext_files.is_empty() {
        return Ok(());
    }

    let region_on = region_override.unwrap_or_else(|| {
        ext_files.iter().any(|p| {
            fs::read_to_string(p)
                .map(|s| is_ext_region_marked(&s))
                .unwrap_or(false)
        })
    });
    let shared_proxy_on = gemini_agy_slot()
        .and_then(|slot| parse_wrapper_proxy(&slot))
        .is_some_and(|p| p.enabled);
    let shared_rtl_on = gemini_agy_real_binary()
        .and_then(|bin| detect_embedded_zip_rtl(&bin))
        .unwrap_or(false);

    let keep_guard = region_on || shared_proxy_on || shared_rtl_on;

    for ext_js in ext_files {
        let current = fs::read_to_string(&ext_js)
            .map_err(|e| format!("Could not read {}: {e}", ext_js.display()))?;
        let (updated, changed) = transform_extension_js(&current, keep_guard, region_on)?;
        if changed {
            elev.write_bytes(&ext_js, updated.as_bytes(), false)?;
        }
    }
    Ok(())
}

fn detect_region_status(target: Target, installs: &[Installation]) -> String {
    let installed = installs.iter().any(|i| i.target == target);
    if !installed {
        return "unavailable".into();
    }

    match target {
        Target::Cli => {
            let Some(item) = installs.iter().find(|i| i.target == Target::Cli) else {
                return "unavailable".into();
            };
            let real = resolve_underlying_binary(Path::new(&item.path));
            if detect_binary_gates_cached(&real, &[GateKind::Cli]) == GateState::Patched {
                "on".into()
            } else {
                "off".into()
            }
        }
        Target::App => {
            let Some(item) = installs.iter().find(|i| i.target == Target::App) else {
                return "unavailable".into();
            };
            let base = PathBuf::from(&item.path);
            let ls = [
                base.join("resources/bin/language_server"),
                base.join("resources/bin/language_server.exe"),
                base.join("resources/bin/language_server_windows_x64.exe"),
            ]
            .into_iter()
            .map(|p| resolve_underlying_binary(&p))
            .find(|p| p.is_file());

            match ls {
                Some(bin)
                    if detect_binary_gates_cached(&bin, &[GateKind::Manager])
                        == GateState::Patched =>
                {
                    "on".into()
                }
                _ => "off".into(),
            }
        }
        Target::Ide | Target::Extension => {
            // Linked pair: check present components of (IDE main.js, Extension extension.js, shared .gemini/bin/agy)
            let mut checks = Vec::new();
            for ide in installs.iter().filter(|i| i.target == Target::Ide) {
                let main_js = PathBuf::from(&ide.path).join("resources/app/out/main.js");
                if let Ok(txt) = fs::read_to_string(&main_js) {
                    checks.push(is_ide_main_region_patched(&txt));
                }
            }
            for ext_js in extension_js_paths(installs) {
                if let Ok(txt) = fs::read_to_string(&ext_js) {
                    checks.push(is_ext_region_marked(&txt));
                }
            }
            if let Some(shared) = gemini_agy_real_binary() {
                checks.push(
                    detect_binary_gates_cached(&shared, &[GateKind::Cli, GateKind::Manager])
                        == GateState::Patched,
                );
            }
            if !checks.is_empty() && checks.into_iter().all(|c| c) {
                "on".into()
            } else {
                "off".into()
            }
        }
    }
}

pub fn set_region_patch(
    target: Target,
    enabled: bool,
    close_running: bool,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    let installs = discovery::scan();
    if !installs.iter().any(|i| i.target == target) {
        return Err(format!("{} is not installed.", target_display_name(target)));
    }

    match target {
        Target::Cli => {
            let cli_bins: Vec<PathBuf> = installs
                .iter()
                .filter(|i| i.target == Target::Cli)
                .map(|i| resolve_underlying_binary(Path::new(&i.path)))
                .filter(|p| p.is_file())
                .collect();
            if cli_bins.is_empty() {
                return Err("Antigravity CLI executable was not found.".into());
            }
            ensure_windows_unlocked(&cli_bins, Target::Cli, close_running)?;
            let elev = ElevationCtx::prepare(&cli_bins, "Antigravity CLI", sudo_password)?;
            for bin in &cli_bins {
                patch_binary_region_gates(bin, &[GateKind::Cli], enabled, &elev)?;
            }
            Ok(format!(
                "Region patch {} for Antigravity CLI.",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
        Target::App => {
            let mut ls_bins = Vec::new();
            for app in installs.iter().filter(|i| i.target == Target::App) {
                let base = PathBuf::from(&app.path);
                for rel in [
                    "resources/bin/language_server",
                    "resources/bin/language_server.exe",
                    "resources/bin/language_server_windows_x64.exe",
                ] {
                    let resolved = resolve_underlying_binary(&base.join(rel));
                    if resolved.is_file() {
                        ls_bins.push(resolved);
                        break;
                    }
                }
            }
            if ls_bins.is_empty() {
                return Err("Antigravity language_server binary was not found.".into());
            }
            ensure_windows_unlocked(&ls_bins, Target::App, close_running)?;
            let elev = ElevationCtx::prepare(&ls_bins, "Antigravity", sudo_password)?;
            for bin in &ls_bins {
                patch_binary_region_gates(bin, &[GateKind::Manager], enabled, &elev)?;
            }
            Ok(format!(
                "Region patch {} for Antigravity.",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
        Target::Ide | Target::Extension => {
            let mut touch_paths = Vec::new();
            let ide_bases: Vec<PathBuf> = installs
                .iter()
                .filter(|i| i.target == Target::Ide)
                .map(|i| PathBuf::from(&i.path))
                .collect();
            for base in &ide_bases {
                let main_js = base.join("resources/app/out/main.js");
                if main_js.is_file() {
                    touch_paths.push(main_js);
                }
                let prod = base.join("resources/app/product.json");
                if prod.is_file() {
                    touch_paths.push(prod);
                }
            }
            let ext_files = extension_js_paths(&installs);
            touch_paths.extend(ext_files.iter().cloned());

            let shared_bin = gemini_agy_real_binary();
            let mut win_lock_bins = Vec::new();
            if let Some(ref sb) = shared_bin {
                touch_paths.push(sb.clone());
                win_lock_bins.push(sb.clone());
            }
            if touch_paths.is_empty() {
                return Err("No patchable Antigravity IDE or Extension files were found.".into());
            }

            ensure_windows_unlocked(&win_lock_bins, target, close_running)?;
            let elev =
                ElevationCtx::prepare(&touch_paths, target_display_name(target), sudo_password)?;

            if let Some(ref sb) = shared_bin {
                patch_binary_region_gates(
                    sb,
                    &[GateKind::Cli, GateKind::Manager],
                    enabled,
                    &elev,
                )?;
            }
            for base in &ide_bases {
                if base.join("resources/app/out/main.js").is_file() {
                    patch_ide_main_region(base, enabled, &elev)?;
                }
            }
            sync_extension_guards(&installs, Some(enabled), &elev)?;

            let both_installed = !ide_bases.is_empty() && !ext_files.is_empty();
            let scope_label = if both_installed {
                "Antigravity IDE and VS Code Extension"
            } else {
                target_display_name(target)
            };
            Ok(format!(
                "Region patch {} for {scope_label}.",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
    }
}

// ============================================================================
// 2. PROXY WRAPPER (Independent CLI & App; Synced IDE + Extension Engine Only)
// ============================================================================

fn collect_wrapper_targets_with_agy(
    target: Target,
    installs: &[Installation],
    agy_slot: Option<PathBuf>,
) -> (Vec<(PathBuf, bool)>, Vec<String>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let targets_to_collect: &[Target] = match target {
        Target::Ide | Target::Extension => &[Target::Ide, Target::Extension],
        Target::Cli | Target::App => std::slice::from_ref(&target),
    };

    for &t in targets_to_collect {
        for item in installs.iter().filter(|i| i.target == t) {
            let base = PathBuf::from(&item.path);
            match t {
                Target::App => {
                    for bin in ["antigravity", "Antigravity", "Antigravity.exe"] {
                        let p = base.join(bin);
                        if p.is_file() || real_binary_path(&p).is_file() {
                            out.push((p, true));
                            break;
                        }
                    }
                    for ls_rel in [
                        "resources/bin/language_server",
                        "resources/bin/language_server.exe",
                        "resources/bin/language_server_windows_x64.exe",
                    ] {
                        let ls = base.join(ls_rel);
                        if ls.is_file() || real_binary_path(&ls).is_file() {
                            out.push((ls, false));
                            break;
                        }
                    }
                }
                Target::Ide => {
                    for bin in [
                        "antigravity-ide",
                        "Antigravity IDE.exe",
                        "antigravity-ide.exe",
                    ] {
                        let p = base.join(bin);
                        if p.is_file() || real_binary_path(&p).is_file() {
                            out.push((p, true));
                            break;
                        }
                    }
                }
                Target::Cli => {
                    if (base.is_file() || real_binary_path(&base).is_file())
                        && !base.symlink_metadata().is_ok_and(|m| m.is_symlink())
                    {
                        out.push((base, false));
                    }
                }
                Target::Extension => {}
            }
        }
    }

    if matches!(target, Target::Ide | Target::Extension) {
        if let Some(agy) = agy_slot {
            if !out.iter().any(|(p, _)| p == &agy) {
                if is_wrappable_binary(&agy) {
                    out.push((agy, false));
                } else {
                    skipped.push(format!(
                        "{} ({})",
                        agy.display(),
                        describe_non_native_binary(&agy)
                    ));
                }
            }
        }
    }
    (out, skipped)
}

fn wrapper_targets_for(target: Target, installs: &[Installation]) -> Vec<(PathBuf, bool)> {
    collect_wrapper_targets_with_agy(target, installs, gemini_agy_slot()).0
}

fn parse_wrapper_proxy(path: &Path) -> Option<DetectedProxy> {
    let real = real_binary_path(path);
    if !real.is_file() {
        return None;
    }

    let sidecar = proxy_sidecar_path(path);
    if let Ok(bytes) = fs::read(&sidecar) {
        if let Ok(cfg) = serde_json::from_slice::<ShimProxyConfig>(&bytes) {
            let proto = cfg.protocol.to_ascii_lowercase();
            if !cfg.host.is_empty() && cfg.port > 0 {
                return Some(DetectedProxy {
                    enabled: true,
                    protocol: if proto == "http" {
                        "http".into()
                    } else {
                        "socks5".into()
                    },
                    host: cfg.host,
                    port: cfg.port,
                });
            }
        }
    }

    let text = fs::read_to_string(path).ok()?;
    if !text.starts_with("#!") {
        return None;
    }
    let mut host = None;
    let mut port = None;
    let mut protocol = String::from("socks5");
    for line in text.lines().map(str::trim) {
        if let Some(val) = line.strip_prefix("PROXY_HOST=") {
            host = Some(val.trim_matches('"').trim_matches('\'').to_owned());
        } else if let Some(val) = line.strip_prefix("PROXY_PORT=") {
            port = val.trim_matches('"').trim_matches('\'').parse::<u16>().ok();
        } else if let Some(val) = line.strip_prefix("PROXY_PROTO=") {
            let p = val.trim_matches('"').trim_matches('\'').to_ascii_lowercase();
            if p == "http" || p == "socks5" {
                protocol = p;
            }
        }
    }
    let host = host.filter(|h| !h.is_empty())?;
    let port = port.filter(|&p| p > 0)?;
    Some(DetectedProxy {
        enabled: true,
        protocol,
        host,
        port,
    })
}

fn detect_target_proxy(target: Target, installs: &[Installation]) -> DetectedProxy {
    let pairs = wrapper_targets_for(target, installs);
    if pairs.is_empty() {
        return DetectedProxy::default();
    }
    let mut first_cfg: Option<DetectedProxy> = None;
    let mut all_wrapped = true;
    for (bin, _) in &pairs {
        match parse_wrapper_proxy(bin) {
            Some(cfg) => {
                #[cfg(windows)]
                upgrade_legacy_windows_shim_if_needed(bin);
                if first_cfg.is_none() {
                    first_cfg = Some(cfg);
                }
            }
            None => {
                all_wrapped = false;
            }
        }
    }
    match first_cfg {
        Some(mut cfg) => {
            cfg.enabled = all_wrapped;
            cfg
        }
        None => DetectedProxy::default(),
    }
}

fn proxy_tuple(proxy: Option<&Proxy>) -> (String, String, u16) {
    proxy
        .map(|p| (p.protocol_name().to_owned(), p.host_clean(), p.port_value()))
        .unwrap_or_else(|| ("socks5".into(), "127.0.0.1".into(), 10808))
}

pub fn set_target_proxy(
    target: Target,
    enabled: bool,
    proxy: Option<&Proxy>,
    close_running: bool,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    if !on_disk_proxy_available() {
        return Err("Proxy shim executable was not found alongside AGY Toolkit.".into());
    }
    let installs = discovery::scan();
    let (targets, skipped) = collect_wrapper_targets_with_agy(target, &installs, gemini_agy_slot());
    if targets.is_empty() {
        if let Some(first_skipped) = skipped.first() {
            return Err(format!(
                "Cannot configure proxy for {}: {first_skipped}. Remove that file and reopen {} so it downloads a fresh binary.",
                target_display_name(target),
                target_display_name(target)
            ));
        }
        return Err(format!(
            "No executable found to configure proxy for {}.",
            target_display_name(target)
        ));
    }

    if enabled {
        for (bin, _) in &targets {
            if !is_wrappable_binary(bin) {
                return Err(format!(
                    "{} is a {} and cannot be wrapped directly.",
                    bin.display(),
                    describe_non_native_binary(bin)
                ));
            }
        }
    }

    let mut touch_paths: Vec<PathBuf> = targets.iter().map(|(p, _)| p.clone()).collect();
    if matches!(target, Target::Ide | Target::Extension) {
        touch_paths.extend(extension_js_paths(&installs));
    }

    let mut lock_bins: Vec<PathBuf> = Vec::with_capacity(targets.len() * 2);
    for (p, _) in &targets {
        lock_bins.push(p.clone());
        let real = real_binary_path(p);
        if real.is_file() {
            lock_bins.push(real);
        }
    }
    ensure_windows_unlocked(&lock_bins, target, close_running)?;
    let elev = ElevationCtx::prepare(&touch_paths, target_display_name(target), sudo_password)?;

    let (protocol, host, port) = proxy_tuple(proxy);
    let mut changed = 0usize;
    for (bin, electron) in &targets {
        let did_change = if enabled {
            wrap_binary(bin, &protocol, &host, port, *electron, &elev)?
        } else {
            unwrap_binary(bin, &elev)?
        };
        if did_change {
            changed += 1;
        }
    }

    if matches!(target, Target::Ide | Target::Extension) {
        sync_extension_guards(&installs, None, &elev)?;
    }

    let both_installed = matches!(target, Target::Ide | Target::Extension)
        && installs.iter().any(|i| i.target == Target::Ide)
        && installs.iter().any(|i| i.target == Target::Extension);
    let label = if both_installed {
        "Antigravity IDE and VS Code Extension engine"
    } else if target == Target::Extension {
        "VS Code Extension engine (~/.gemini/bin/agy)"
    } else {
        target_display_name(target)
    };
    let _ = changed;
    let skipped_note = if skipped.is_empty() {
        String::new()
    } else {
        format!(
            " Skipped {}.",
            skipped.join(", ")
        )
    };
    Ok(if enabled {
        format!(
            "Proxy enabled for {label} ({}://{host}:{port}).{skipped_note}",
            protocol.to_ascii_uppercase()
        )
    } else {
        format!("Proxy disabled for {label}.{skipped_note}")
    })
}

fn pe_optional_header_offset(pe: &[u8]) -> Option<usize> {
    if pe.len() < 0x40 || &pe[0..2] != b"MZ" {
        return None;
    }
    let e_lfanew = u32::from_le_bytes(pe[0x3c..0x40].try_into().ok()?) as usize;
    let opt = e_lfanew.checked_add(24)?;
    if opt.checked_add(70)? > pe.len() || &pe[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return None;
    }
    let magic = u16::from_le_bytes(pe[opt..opt + 2].try_into().ok()?);
    if magic != 0x010b && magic != 0x020b {
        return None;
    }
    Some(opt)
}

pub fn read_pe_subsystem(pe: &[u8]) -> Option<u16> {
    let opt = pe_optional_header_offset(pe)?;
    Some(u16::from_le_bytes(pe[opt + 68..opt + 70].try_into().ok()?))
}

pub fn patch_pe_subsystem(pe: &mut [u8], gui_subsystem: bool) -> Result<(), String> {
    let opt = pe_optional_header_offset(pe)
        .ok_or("Proxy shim is not a valid Windows PE32/PE32+ executable.")?;
    let desired = if gui_subsystem {
        IMAGE_SUBSYSTEM_WINDOWS_GUI
    } else {
        IMAGE_SUBSYSTEM_WINDOWS_CUI
    };
    pe[opt + 68..opt + 70].copy_from_slice(&desired.to_le_bytes());
    pe[opt + 64..opt + 68].copy_from_slice(&0u32.to_le_bytes());
    Ok(())
}

#[cfg(windows)]
mod win_res {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, EnumResourceLanguagesW, EnumResourceNamesW,
        FindResourceExW, LoadLibraryExW, LoadResource, LockResource, SizeofResource,
        UpdateResourceW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
    };
    use windows_sys::Win32::UI::Shell::{
        SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_FLUSHNOWAIT, SHCNF_IDLIST,
        SHCNF_PATHW,
    };

    const COPIED_TYPES: [u16; 3] = [3, 14, 16]; // RT_ICON, RT_GROUP_ICON, RT_VERSION

    #[derive(Clone)]
    enum ResId {
        Int(u16),
        Name(Vec<u16>),
    }

    impl ResId {
        unsafe fn from_pcwstr(ptr: *const u16) -> Self {
            let raw = ptr as usize;
            if (raw >> 16) == 0 {
                Self::Int(raw as u16)
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let mut v = std::slice::from_raw_parts(ptr, len).to_vec();
                v.push(0);
                Self::Name(v)
            }
        }

        fn as_pcwstr(&self) -> *const u16 {
            match self {
                Self::Int(id) => (*id as usize) as *const u16,
                Self::Name(buf) => buf.as_ptr(),
            }
        }
    }

    struct RawResource {
        type_id: u16,
        name: ResId,
        lang: u16,
        data: Vec<u8>,
    }

    fn wide_null(path: &Path) -> Vec<u16> {
        let mut w: Vec<u16> = path.as_os_str().encode_wide().collect();
        w.push(0);
        w
    }

    unsafe extern "system" fn enum_names_cb(
        _hmodule: HMODULE,
        _lptype: *const u16,
        lpname: *const u16,
        lparam: isize,
    ) -> i32 {
        let names = &mut *(lparam as *mut Vec<ResId>);
        names.push(ResId::from_pcwstr(lpname));
        1
    }

    unsafe extern "system" fn enum_langs_cb(
        _hmodule: HMODULE,
        _lptype: *const u16,
        _lpname: *const u16,
        wlanguage: u16,
        lparam: isize,
    ) -> i32 {
        let langs = &mut *(lparam as *mut Vec<u16>);
        langs.push(wlanguage);
        1
    }

    fn collect_resources(exe: &Path, include_bytes: bool) -> Vec<RawResource> {
        let wide = wide_null(exe);
        let hmod = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                core::ptr::null_mut(),
                LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
        };
        if hmod.is_null() {
            return Vec::new();
        }

        let mut out = Vec::new();
        for type_id in COPIED_TYPES {
            let type_ptr = (type_id as usize) as *const u16;
            let mut names: Vec<ResId> = Vec::new();
            unsafe {
                let _ = EnumResourceNamesW(
                    hmod,
                    type_ptr,
                    Some(enum_names_cb),
                    (&mut names as *mut Vec<ResId>) as isize,
                );
            }
            for name in names {
                let mut langs: Vec<u16> = Vec::new();
                unsafe {
                    let _ = EnumResourceLanguagesW(
                        hmod,
                        type_ptr,
                        name.as_pcwstr(),
                        Some(enum_langs_cb),
                        (&mut langs as *mut Vec<u16>) as isize,
                    );
                }
                for lang in langs {
                    if !include_bytes {
                        out.push(RawResource {
                            type_id,
                            name: name.clone(),
                            lang,
                            data: Vec::new(),
                        });
                        continue;
                    }
                    unsafe {
                        let hrsrc = FindResourceExW(hmod, type_ptr, name.as_pcwstr(), lang);
                        if hrsrc.is_null() {
                            continue;
                        }
                        let size = SizeofResource(hmod, hrsrc);
                        if size == 0 {
                            continue;
                        }
                        let hglob = LoadResource(hmod, hrsrc);
                        if hglob.is_null() {
                            continue;
                        }
                        let ptr = LockResource(hglob) as *const u8;
                        if ptr.is_null() {
                            continue;
                        }
                        let data = std::slice::from_raw_parts(ptr, size as usize).to_vec();
                        out.push(RawResource {
                            type_id,
                            name: name.clone(),
                            lang,
                            data,
                        });
                    }
                }
            }
        }

        unsafe {
            let _ = FreeLibrary(hmod);
        }
        out
    }

    pub fn clone_exe_resources(source_exe: &Path, target_exe: &Path) -> Result<(), String> {
        let existing_on_target = collect_resources(target_exe, false);
        let from_source = collect_resources(source_exe, true);
        if existing_on_target.is_empty() && from_source.is_empty() {
            return Ok(());
        }

        let wide_dst = wide_null(target_exe);
        let hupd = unsafe { BeginUpdateResourceW(wide_dst.as_ptr(), 0) };
        if hupd.is_null() {
            return Err(format!(
                "BeginUpdateResourceW failed on {}",
                target_exe.display()
            ));
        }

        for old in &existing_on_target {
            unsafe {
                let _ = UpdateResourceW(
                    hupd,
                    (old.type_id as usize) as *const u16,
                    old.name.as_pcwstr(),
                    old.lang,
                    core::ptr::null(),
                    0,
                );
            }
        }

        for res in &from_source {
            let ok = unsafe {
                UpdateResourceW(
                    hupd,
                    (res.type_id as usize) as *const u16,
                    res.name.as_pcwstr(),
                    res.lang,
                    res.data.as_ptr().cast(),
                    res.data.len() as u32,
                )
            };
            if ok == 0 {
                unsafe {
                    let _ = EndUpdateResourceW(hupd, 1);
                }
                return Err(format!(
                    "UpdateResourceW failed while copying resource type {} into {}",
                    res.type_id,
                    target_exe.display()
                ));
            }
        }

        let committed = unsafe { EndUpdateResourceW(hupd, 0) };
        if committed == 0 {
            return Err(format!(
                "EndUpdateResourceW failed on {}",
                target_exe.display()
            ));
        }
        Ok(())
    }

    pub fn count_group_icons(exe: &Path) -> usize {
        collect_resources(exe, false)
            .into_iter()
            .filter(|r| r.type_id == 14)
            .count()
    }

    pub fn notify_shell_icon_changed(exe: &Path) {
        let wide = wide_null(exe);
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEITEM as i32,
                SHCNF_PATHW | SHCNF_FLUSHNOWAIT,
                wide.as_ptr().cast(),
                core::ptr::null(),
            );
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                SHCNF_IDLIST | SHCNF_FLUSHNOWAIT,
                core::ptr::null(),
                core::ptr::null(),
            );
        }
    }
}

#[cfg(windows)]
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(windows)]
fn upgrade_legacy_windows_shim_if_needed(bin: &Path) {
    let real = real_binary_path(bin);
    if !real.is_file() || !bin.is_file() {
        return;
    }
    let Ok(meta) = bin.metadata() else {
        return;
    };
    if meta.len() == 0 || meta.len() > 8 * 1024 * 1024 {
        return;
    }
    let Ok(bytes) = fs::read(bin) else {
        return;
    };
    if contains_subslice(&bytes, SHIM_V2_MARKER) {
        return;
    }
    let Ok(cfg_bytes) = fs::read(proxy_sidecar_path(bin)) else {
        return;
    };
    let Ok(cfg) = serde_json::from_slice::<ShimProxyConfig>(&cfg_bytes) else {
        return;
    };
    if OpenOptions::new().read(true).write(true).open(bin).is_err() {
        return;
    }
    let elev = ElevationCtx;
    let _ = wrap_binary(bin, &cfg.protocol, &cfg.host, cfg.port, cfg.electron, &elev);
}

fn wrap_binary(
    bin: &Path,
    protocol: &str,
    host: &str,
    port: u16,
    electron: bool,
    elev: &ElevationCtx,
) -> Result<bool, String> {
    let real = real_binary_path(bin);
    if !real.is_file() {
        if !bin.is_file() {
            return Ok(false);
        }
        if !is_native_executable(bin) {
            return Err(format!(
                "{} is not a native executable binary.",
                bin.display()
            ));
        }
        elev.rename_path(bin, &real)?;
    }

    #[cfg(windows)]
    {
        let shim_src =
            windows_shim_source().ok_or("agy-proxy-shim.exe was not found next to AGY Toolkit.")?;
        let mut shim_bytes =
            fs::read(&shim_src).map_err(|e| format!("Could not read proxy shim: {e}"))?;
        patch_pe_subsystem(&mut shim_bytes, electron)?;

        let parent = bin.parent().ok_or("Invalid target binary directory")?;
        let mut staged = tempfile::Builder::new()
            .prefix(".agy-shim-")
            .suffix(".exe")
            .tempfile_in(parent)
            .map_err(|e| format!("Could not stage Windows proxy shim: {e}"))?;
        staged
            .write_all(&shim_bytes)
            .and_then(|_| staged.flush())
            .map_err(|e| format!("Could not write staged Windows proxy shim: {e}"))?;
        let staged_path = staged.into_temp_path();

        if let Err(err) = win_res::clone_exe_resources(&real, &staged_path) {
            let _ = fs::remove_file(&staged_path);
            return Err(err);
        }

        let cfg = ShimProxyConfig {
            protocol: protocol.to_owned(),
            host: host.to_owned(),
            port,
            electron,
        };
        let cfg_bytes = serde_json::to_vec_pretty(&cfg).map_err(|e| e.to_string())?;
        elev.write_bytes(&proxy_sidecar_path(bin), &cfg_bytes, false)?;

        if let Err(persist_err) = staged_path.persist(bin) {
            let fallback_path = persist_err.path;
            let cloned_bytes = fs::read(&fallback_path)
                .map_err(|e| format!("Could not read staged proxy shim: {e}"))?;
            let _ = fs::remove_file(&fallback_path);
            elev.write_bytes(bin, &cloned_bytes, true)?;
        }
        win_res::notify_shell_icon_changed(bin);
        return Ok(true);
    }

    #[cfg(not(windows))]
    {
        let real_name = real
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Invalid binary filename")?;
        let all_scheme = if protocol == "http" { "http" } else { "socks5h" };
        let electron_scheme = if protocol == "http" { "http" } else { "socks5" };
        let electron_block = if electron {
            format!(
                "    if [[ -z \"$ELECTRON_RUN_AS_NODE\" ]]; then\n        PROXY_ARGS=(\"--proxy-server={electron_scheme}://${{PROXY_HOST}}:${{PROXY_PORT}}\")\n    fi"
            )
        } else {
            String::new()
        };

        let script = format!(
            r#"#!/usr/bin/env bash
{PROXY_WRAPPER_MARKER}
PROXY_PROTO="{protocol}"
PROXY_HOST="{host}"
PROXY_PORT="{port}"
REAL_BIN="$(cd "$(dirname "${{BASH_SOURCE[0]}}")" && pwd)/{real_name}"
PROXY_ARGS=()

if timeout 0.2 bash -c "</dev/tcp/${{PROXY_HOST}}/${{PROXY_PORT}}" 2>/dev/null; then
    export http_proxy="http://${{PROXY_HOST}}:${{PROXY_PORT}}"
    export https_proxy="http://${{PROXY_HOST}}:${{PROXY_PORT}}"
    export all_proxy="{all_scheme}://${{PROXY_HOST}}:${{PROXY_PORT}}"
    export HTTP_PROXY="http://${{PROXY_HOST}}:${{PROXY_PORT}}"
    export HTTPS_PROXY="http://${{PROXY_HOST}}:${{PROXY_PORT}}"
    export ALL_PROXY="{all_scheme}://${{PROXY_HOST}}:${{PROXY_PORT}}"
    export no_proxy="localhost,127.0.0.1,::1"
    export NO_PROXY="localhost,127.0.0.1,::1"
{electron_block}
fi

exec "$REAL_BIN" "${{PROXY_ARGS[@]}}" "$@"
"#
        );

        elev.write_bytes(bin, script.as_bytes(), true)?;
        Ok(true)
    }
}

fn unwrap_binary(bin: &Path, elev: &ElevationCtx) -> Result<bool, String> {
    let real = real_binary_path(bin);
    if !real.is_file() {
        return Ok(false);
    }
    let _ = elev.remove_file_if_exists(&proxy_sidecar_path(bin));
    elev.rename_path(&real, bin)?;
    #[cfg(unix)]
    if elev.method.is_none() {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(bin, fs::Permissions::from_mode(0o755));
    }
    #[cfg(windows)]
    win_res::notify_shell_icon_changed(bin);
    Ok(true)
}

pub fn smoke_test_windows_proxy_shim(work_dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let shim_src =
            windows_shim_source().ok_or("agy-proxy-shim.exe not found next to AGY Toolkit")?;
        let raw_shim_icons = win_res::count_group_icons(&shim_src);
        if raw_shim_icons != 0 {
            return Err(format!(
                "agy-proxy-shim.exe must have 0 embedded icons, found {raw_shim_icons}"
            ));
        }

        let self_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let orig_icons = win_res::count_group_icons(&self_exe);
        if orig_icons == 0 {
            return Err("Source GUI executable has 0 group icons to clone".into());
        }

        fs::create_dir_all(work_dir).map_err(|e| e.to_string())?;
        let mock_app = work_dir.join("MockAntigravity.exe");
        fs::copy(&self_exe, &mock_app).map_err(|e| e.to_string())?;
        let orig_len = mock_app.metadata().map_err(|e| e.to_string())?.len();

        let elev = ElevationCtx;
        wrap_binary(&mock_app, "socks5", "127.0.0.1", 10808, true, &elev)?;

        let real_app = real_binary_path(&mock_app);
        if !real_app.is_file() {
            return Err("Expected MockAntigravity.real.exe after wrap_binary".into());
        }
        let wrapped_bytes = fs::read(&mock_app).map_err(|e| e.to_string())?;
        if !contains_subslice(&wrapped_bytes, SHIM_V2_MARKER) {
            return Err("Wrapped shim is missing AGY_PROXY_SHIM_V2 marker".into());
        }
        let subsys = read_pe_subsystem(&wrapped_bytes);
        if subsys != Some(IMAGE_SUBSYSTEM_WINDOWS_GUI) {
            return Err(format!(
                "Expected WINDOWS_GUI subsystem (2) on wrapped Electron shim, got {subsys:?}"
            ));
        }
        let cloned_icons = win_res::count_group_icons(&mock_app);
        if cloned_icons != orig_icons {
            return Err(format!(
                "Expected {orig_icons} cloned group icon(s) on wrapped shim, got {cloned_icons}"
            ));
        }

        // Also verify legacy v0.1.0 shim self-healing!
        let mut fake_legacy = fs::read(&shim_src).map_err(|e| e.to_string())?;
        if let Some(pos) = fake_legacy
            .windows(SHIM_V2_MARKER.len())
            .position(|w| w == SHIM_V2_MARKER)
        {
            fake_legacy[pos..pos + SHIM_V2_MARKER.len()].fill(b'X');
        }
        patch_pe_subsystem(&mut fake_legacy, false)?;
        fs::write(&mock_app, &fake_legacy).map_err(|e| e.to_string())?;
        if read_pe_subsystem(&fs::read(&mock_app).unwrap()) != Some(IMAGE_SUBSYSTEM_WINDOWS_CUI) {
            return Err("Failed preparing fake legacy CUI shim".into());
        }
        upgrade_legacy_windows_shim_if_needed(&mock_app);
        let healed_bytes = fs::read(&mock_app).map_err(|e| e.to_string())?;
        if read_pe_subsystem(&healed_bytes) != Some(IMAGE_SUBSYSTEM_WINDOWS_GUI)
            || win_res::count_group_icons(&mock_app) != orig_icons
        {
            return Err("Legacy v0.1.0 shim auto-heal did not restore GUI subsystem and icons".into());
        }

        unwrap_binary(&mock_app, &elev)?;
        let restored_len = mock_app.metadata().map_err(|e| e.to_string())?.len();
        if restored_len != orig_len || real_app.exists() {
            return Err("unwrap_binary did not cleanly restore original executable".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = work_dir;
        Err("Windows proxy shim smoke test is only supported on Windows.".into())
    }
}

// ============================================================================
// 3. RIGHT-TO-LEFT TEXT PATCH (App Independent; Synced IDE + Extension)
// ============================================================================

fn locate_embedded_web_zip(data: &[u8]) -> Option<(usize, usize)> {
    let mut search_end = data.len();
    while search_end >= 22 {
        let pos = rfind_bytes(&data[..search_end], b"PK\x05\x06")?;
        search_end = pos;
        if pos + 22 > data.len() {
            continue;
        }
        let Ok(cd_size_bytes) = data[pos + 12..pos + 16].try_into() else {
            continue;
        };
        let Ok(cd_off_bytes) = data[pos + 16..pos + 20].try_into() else {
            continue;
        };
        let Ok(comment_len_bytes) = data[pos + 20..pos + 22].try_into() else {
            continue;
        };
        let cd_size = u32::from_le_bytes(cd_size_bytes) as usize;
        let cd_off = u32::from_le_bytes(cd_off_bytes) as usize;
        let comment_len = u16::from_le_bytes(comment_len_bytes) as usize;
        let Some(zip_end) = pos.checked_add(22).and_then(|v| v.checked_add(comment_len)) else {
            continue;
        };
        let Some(zip_start) = pos.checked_sub(cd_size).and_then(|v| v.checked_sub(cd_off)) else {
            continue;
        };
        if zip_end > data.len()
            || zip_start + 4 > zip_end
            || &data[zip_start..zip_start + 4] != b"PK\x03\x04"
        {
            continue;
        }
        if let Ok(mut archive) = ZipArchive::new(Cursor::new(&data[zip_start..zip_end])) {
            let has_index = archive.by_name("index.html").is_ok();
            let has_css = archive.by_name("compiled_tailwind.css").is_ok();
            if has_index && has_css {
                return Some((zip_start, zip_end));
            }
        }
    }
    None
}

fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let len = needle.len();
    if haystack.len() < len {
        return None;
    }
    let first = needle[0];
    let mut i = haystack.len() - len;
    loop {
        if haystack[i] == first && &haystack[i..i + len] == needle {
            return Some(i);
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

fn detect_embedded_zip_rtl(bin: &Path) -> Option<bool> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, u64, u32, Option<bool>)>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    let sig = fs::metadata(bin).ok().and_then(|m| {
        let ts = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some((m.len(), ts.as_secs(), ts.subsec_nanos()))
    });

    if let Some((len, secs, nanos)) = sig {
        if let Ok(guard) = cache.lock() {
            if let Some(&(c_len, c_secs, c_nanos, cached_res)) = guard.get(bin) {
                if c_len == len && c_secs == secs && c_nanos == nanos {
                    return cached_res;
                }
            }
        }
    }

    let result = (|| {
        let data = fs::read(bin).ok()?;
        let (start, end) = locate_embedded_web_zip(&data)?;
        let mut archive = ZipArchive::new(Cursor::new(&data[start..end])).ok()?;
        if let Ok(mut file) = archive.by_name("compiled_tailwind.css") {
            let mut content = String::new();
            if file.read_to_string(&mut content).is_ok()
                && (content.contains(RTL_START) || content.contains("RTL Smart Support"))
            {
                return Some(true);
            }
        }
        if let Ok(mut file) = archive.by_name("index.html") {
            let mut content = String::new();
            if file.read_to_string(&mut content).is_ok()
                && (content.contains(RTL_JS_START) || content.contains("__antigravityRtlActive"))
            {
                return Some(true);
            }
        }
        Some(false)
    })();

    if let Some((len, secs, nanos)) = sig {
        if let Ok(mut guard) = cache.lock() {
            guard.insert(bin.to_path_buf(), (len, secs, nanos, result));
        }
    }
    result
}

fn patch_embedded_zip_bytes(zip_bytes: &[u8], enabled: bool) -> Result<Vec<u8>, String> {
    let target_size = zip_bytes.len();
    let script_block = format!("<script>\n{}\n</script>", SMART_RTL_JS.trim());

    let build = |comment: &[u8],
                 strip_jetbox: bool,
                 recompress_mode: u8,
                 level: i64|
     -> Result<Vec<u8>, String> {
        let mut reader = ZipArchive::new(Cursor::new(zip_bytes))
            .map_err(|e| format!("Invalid embedded ZIP: {e}"))?;
        let mut out = Cursor::new(Vec::with_capacity(target_size));
        {
            let mut writer = ZipWriter::new(&mut out);
            if !comment.is_empty() {
                writer.set_raw_comment(comment.to_vec().into_boxed_slice());
            }
            let opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(level));
            for i in 0..reader.len() {
                let mut file = reader.by_index(i).map_err(|e| e.to_string())?;
                let name = file.name().to_owned();
                let recompress_untouched = !file.is_dir()
                    && match recompress_mode {
                        1 => name == "main.js",
                        2 => {
                            name == "main.js"
                                || (name.ends_with(".js")
                                    && !name.contains('/')
                                    && file.size() <= 3_500_000)
                        }
                        3 => (name.ends_with(".js") || name.ends_with(".css")) && file.size() <= 4_500_000,
                        _ => false,
                    };
                let should_edit = name == "compiled_tailwind.css"
                    || name == "index.html"
                    || (strip_jetbox && name == "jetbox.css")
                    || recompress_untouched;
                if !should_edit {
                    writer.raw_copy_file(file).map_err(|e| e.to_string())?;
                    continue;
                }
                let mut buf = Vec::with_capacity(file.size() as usize);
                file.read_to_end(&mut buf).map_err(|e| e.to_string())?;

                if name == "compiled_tailwind.css" {
                    let text = String::from_utf8_lossy(&buf);
                    let clean = strip_fenced(&text, RTL_START, RTL_END);
                    let final_text = if enabled {
                        format!("{}\n{}\n", clean.trim_end(), SMART_RTL_CSS.trim())
                    } else {
                        clean
                    };
                    buf = final_text.into_bytes();
                } else if name == "index.html" {
                    let text = String::from_utf8_lossy(&buf);
                    let clean = strip_fenced(
                        &text,
                        "<script>\n// AGY-TOOLKIT-RTL-START",
                        "// AGY-TOOLKIT-RTL-END\n</script>",
                    );
                    let final_text = if enabled {
                        if let Some(pos) = clean.rfind("</body>") {
                            format!("{}{}\n{}", &clean[..pos], script_block, &clean[pos..])
                        } else {
                            format!("{clean}\n{script_block}")
                        }
                    } else {
                        clean
                    };
                    buf = final_text.into_bytes();
                } else if strip_jetbox && name == "jetbox.css" {
                    let text = String::from_utf8_lossy(&buf);
                    buf = strip_css_comments(&text).into_bytes();
                }

                writer.start_file(&name, opts).map_err(|e| e.to_string())?;
                writer.write_all(&buf).map_err(|e| e.to_string())?;
            }
            writer.finish().map_err(|e| e.to_string())?;
        }
        Ok(out.into_inner())
    };

    for (strip_jetbox, recompress_mode, level) in [
        (false, 0, 9),
        (true, 0, 9),
        (false, 1, 9),
        (true, 1, 9),
        (false, 1, 7),
        (false, 1, 5),
        (false, 1, 3),
        (true, 2, 9),
        (true, 2, 7),
        (true, 3, 9),
        (false, 0, 6),
        (false, 0, 1),
    ] {
        let compact = build(&[], strip_jetbox, recompress_mode, level)?;
        if compact.len() <= target_size && (target_size - compact.len()) <= u16::MAX as usize {
            let diff = target_size - compact.len();
            let padded = build(&vec![b' '; diff], strip_jetbox, recompress_mode, level)?;
            if padded.len() == target_size {
                return Ok(padded);
            }
        }
    }

    Err("Could not fit patched embedded ZIP within exact original binary slice.".into())
}

fn strip_css_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find("*/") {
            rest = &rest[start + 2 + end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn patch_shared_agy_rtl(enabled: bool, elev: &ElevationCtx) -> Result<(), String> {
    let bin = gemini_agy_real_binary().ok_or("Shared ~/.gemini/bin/agy binary was not found.")?;
    let mut full = fs::read(&bin).map_err(|e| format!("Could not read {}: {e}", bin.display()))?;
    let (start, end) = locate_embedded_web_zip(&full)
        .ok_or("Could not locate embedded webview ZIP inside ~/.gemini/bin/agy.")?;
    let patched_zip = patch_embedded_zip_bytes(&full[start..end], enabled)?;
    full[start..end].copy_from_slice(&patched_zip);
    elev.write_bytes(&bin, &full, true)
}

fn detect_rtl_status(target: Target, installs: &[Installation]) -> String {
    let Some(item) = installs.iter().find(|i| i.target == target) else {
        return "unavailable".into();
    };
    let base = PathBuf::from(&item.path);
    match target {
        Target::App => {
            let asar = base.join("resources/app.asar");
            if asar.is_file() {
                return "off".into();
            }
            let preload = base.join("resources/app/dist/preload.js");
            if preload.is_file() {
                let patched = fs::read_to_string(&preload)
                    .map(|s| s.contains(RTL_JS_START) || s.contains("Antigravity RTL Hook"))
                    .unwrap_or(false);
                return if patched { "on".into() } else { "off".into() };
            }
            if base.join("resources/app.asar.disabled").is_file() {
                "off".into()
            } else {
                "unavailable".into()
            }
        }
        Target::Ide | Target::Extension => {
            let mut checks = Vec::new();
            for ide in installs.iter().filter(|i| i.target == Target::Ide) {
                let css = PathBuf::from(&ide.path).join("resources/app/out/jetskiMain.tailwind.css");
                if css.is_file() {
                    let ide_patched = fs::read_to_string(&css)
                        .map(|s| s.contains(RTL_START) || s.contains("Antigravity Smart RTL"))
                        .unwrap_or(false);
                    checks.push(ide_patched);
                }
            }
            if let Some(shared) = gemini_agy_real_binary() {
                if let Some(shared_patched) = detect_embedded_zip_rtl(&shared) {
                    checks.push(shared_patched);
                }
            }
            if checks.is_empty() {
                "unavailable".into()
            } else if checks.into_iter().all(|c| c) {
                "on".into()
            } else {
                "off".into()
            }
        }
        Target::Cli => "unavailable".into(),
    }
}

pub fn set_rtl_patch(
    target: Target,
    enabled: bool,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    let installs = discovery::scan();
    let item = installs
        .iter()
        .find(|i| i.target == target)
        .ok_or_else(|| format!("{} is not installed.", target_display_name(target)))?;

    match target {
        Target::App => {
            let base = PathBuf::from(&item.path);
            let res = base.join("resources");
            let elev = ElevationCtx::prepare(
                &[res.clone(), res.join("app.asar"), res.join("app")],
                "Antigravity",
                sudo_password,
            )?;
            patch_app_rtl(&base, enabled, &elev)
        }
        Target::Ide | Target::Extension => {
            let mut touch_paths = Vec::new();
            let ide_bases: Vec<PathBuf> = installs
                .iter()
                .filter(|i| i.target == Target::Ide)
                .map(|i| PathBuf::from(&i.path))
                .collect();
            for base in &ide_bases {
                let app = base.join("resources/app");
                for rel in [
                    "out/jetskiMain.tailwind.css",
                    "out/vs/workbench/workbench.desktop.main.css",
                    "out/vs/code/electron-browser/workbench/jetskiAgent.js",
                    "product.json",
                ] {
                    let p = app.join(rel);
                    if p.is_file() {
                        touch_paths.push(p);
                    }
                }
            }
            let shared_bin = gemini_agy_real_binary();
            let mut win_lock = Vec::new();
            if let Some(ref sb) = shared_bin {
                touch_paths.push(sb.clone());
                win_lock.push(sb.clone());
            }
            touch_paths.extend(extension_js_paths(&installs));
            if touch_paths.is_empty() {
                return Err("No patchable RTL assets were found.".into());
            }

            ensure_windows_unlocked(&win_lock, target, false)?;
            let elev =
                ElevationCtx::prepare(&touch_paths, target_display_name(target), sudo_password)?;

            for base in &ide_bases {
                patch_ide_rtl(base, enabled, &elev)?;
            }
            if shared_bin.is_some() {
                patch_shared_agy_rtl(enabled, &elev)?;
            }
            sync_extension_guards(&installs, None, &elev)?;

            let both = !ide_bases.is_empty()
                && installs.iter().any(|i| i.target == Target::Extension);
            let label = if both {
                "Antigravity IDE and VS Code Extension"
            } else {
                target_display_name(target)
            };
            Ok(format!(
                "Right-to-left text {} for {label}.",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
        Target::Cli => Err("Antigravity CLI does not support right-to-left text.".into()),
    }
}

fn patch_ide_rtl(base: &Path, enabled: bool, elev: &ElevationCtx) -> Result<(), String> {
    let app = base.join("resources/app");
    let css_files = [
        "out/jetskiMain.tailwind.css",
        "out/vs/workbench/workbench.desktop.main.css",
    ];
    let js_file = "out/vs/code/electron-browser/workbench/jetskiAgent.js";

    let mut touched = Vec::new();
    for rel in css_files {
        let path = app.join(rel);
        if path.is_file() {
            patch_fenced_file(&path, RTL_START, RTL_END, SMART_RTL_CSS, enabled, elev)?;
            touched.push(rel);
        }
    }
    let js_path = app.join(js_file);
    if js_path.is_file() {
        patch_fenced_file(&js_path, RTL_JS_START, RTL_JS_END, SMART_RTL_JS, enabled, elev)?;
        touched.push(js_file);
    }
    if touched.is_empty() {
        return Err("No patchable Antigravity IDE UI assets were found.".into());
    }
    update_ide_checksums(&app, &touched, elev)
}

fn patch_app_rtl(base: &Path, enabled: bool, elev: &ElevationCtx) -> Result<String, String> {
    let res = base.join("resources");
    let asar = res.join("app.asar");
    let asar_disabled = res.join("app.asar.disabled");
    let app_dir = res.join("app");

    if !enabled {
        if asar_disabled.is_file() && !asar.is_file() {
            elev.rename_path(&asar_disabled, &asar)?;
        }
        if asar.is_file() && app_dir.exists() {
            let _ = elev.remove_dir_if_exists(&app_dir);
        } else {
            let preload = app_dir.join("dist/preload.js");
            if preload.is_file() {
                patch_fenced_file(&preload, RTL_JS_START, RTL_JS_END, SMART_RTL_JS, false, elev)?;
            }
            let main_js = app_dir.join("dist/main.js");
            if main_js.is_file() {
                patch_fenced_file(&main_js, RTL_JS_START, RTL_JS_END, SMART_RTL_JS, false, elev)?;
            }
        }
        return Ok("Right-to-left text disabled for Antigravity.".into());
    }

    // Whenever app.asar is active (or preload is missing), always unpack fresh from ASAR
    // so stale or previously modified files in resources/app are never reused.
    let should_unpack = asar.is_file() || !app_dir.join("dist/preload.js").is_file();
    if should_unpack {
        let src = if asar.is_file() {
            asar.clone()
        } else if asar_disabled.is_file() {
            asar_disabled.clone()
        } else {
            return Err("app.asar not found in Antigravity resources.".into());
        };
        let tmp_holder = tempfile::tempdir_in(&res)
            .or_else(|_| tempfile::tempdir())
            .map_err(|e| format!("Could not create unpack staging folder: {e}"))?;
        let unpacked_tmp = tmp_holder.path().join("app");
        unpack_asar(&src, &res.join("app.asar.unpacked"), &unpacked_tmp)?;
        elev.activate_unpacked_dir(&unpacked_tmp, &app_dir)?;
    }

    if asar.is_file() {
        elev.rename_path(&asar, &asar_disabled)?;
    }

    let css_json = serde_json::to_string(RAW_RTL_CSS).unwrap_or_else(|_| "\"\"".into());
    let js_json = serde_json::to_string(RAW_RTL_JS).unwrap_or_else(|_| "\"\"".into());

    let preload_payload = format!(
        "{RTL_JS_START}\n(function(){{const s=document.createElement('style');s.id='agy-toolkit-rtl-style';s.textContent={css_json};const add=()=>{{if(!document.getElementById(s.id))(document.head||document.documentElement).appendChild(s);}};if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',add);else add();}})();\n{RAW_RTL_JS}\n{RTL_JS_END}"
    );
    let preload_path = app_dir.join("dist/preload.js");
    if !preload_path.is_file() {
        return Err("dist/preload.js not found after unpacking app.asar.".into());
    }
    patch_fenced_file(&preload_path, RTL_JS_START, RTL_JS_END, &preload_payload, true, elev)?;

    let main_path = app_dir.join("dist/main.js");
    if main_path.is_file() {
        let main_hook = format!(
            "{RTL_JS_START}\n(function(){{const __css={css_json};const __js={js_json};try{{require('electron').app.on('web-contents-created',(_,wc)=>{{wc.on('dom-ready',()=>{{wc.insertCSS(__css).catch(()=>{{}});wc.executeJavaScript(__js).catch(()=>{{}});}});}});}}catch{{}}}})();\n{RTL_JS_END}"
        );
        patch_fenced_file(&main_path, RTL_JS_START, RTL_JS_END, &main_hook, true, elev)?;
    }

    Ok("Right-to-left text enabled for Antigravity.".into())
}

fn unpack_asar(asar_path: &Path, unpacked_dir: &Path, out_dir: &Path) -> Result<(), String> {
    let bytes = fs::read(asar_path).map_err(|e| format!("Could not read app.asar: {e}"))?;
    if bytes.len() < 16 {
        return Err("app.asar is truncated.".into());
    }
    let total_header_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let json_size = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let header_end = 16usize
        .checked_add(json_size)
        .filter(|&e| e <= bytes.len())
        .ok_or("Invalid app.asar header size.")?;
    let base_offset = 8usize
        .checked_add(total_header_size)
        .filter(|&o| o <= bytes.len())
        .ok_or("Invalid app.asar base offset.")?;
    let header: Value = serde_json::from_slice(&bytes[16..header_end])
        .map_err(|e| format!("Invalid app.asar header JSON: {e}"))?;

    fn extract_node(
        node: &Value,
        rel: &Path,
        out_root: &Path,
        unpacked_root: &Path,
        bytes: &[u8],
        base_offset: usize,
    ) -> Result<(), String> {
        let dest = out_root.join(rel);
        if let Some(files) = node.get("files").and_then(Value::as_object) {
            fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            for (name, child) in files {
                extract_node(
                    child,
                    &rel.join(name),
                    out_root,
                    unpacked_root,
                    bytes,
                    base_offset,
                )?;
            }
            return Ok(());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if node.get("unpacked").and_then(Value::as_bool) == Some(true) {
            let src = unpacked_root.join(rel);
            if src.is_file() {
                fs::copy(&src, &dest).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        if let (Some(off_str), Some(size)) = (
            node.get("offset").and_then(Value::as_str),
            node.get("size").and_then(Value::as_u64),
        ) {
            let offset: usize = off_str.parse().map_err(|_| "Invalid ASAR offset")?;
            let start = base_offset
                .checked_add(offset)
                .ok_or("ASAR offset overflow")?;
            let end = start
                .checked_add(size as usize)
                .filter(|&e| e <= bytes.len())
                .ok_or("ASAR slice out of bounds")?;
            fs::write(&dest, &bytes[start..end]).map_err(|e| e.to_string())?;
        } else {
            fs::write(&dest, []).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    extract_node(&header, Path::new(""), out_dir, unpacked_dir, &bytes, base_offset)
}

fn patch_fenced_file(
    path: &Path,
    start_marker: &str,
    end_marker: &str,
    payload: &str,
    enabled: bool,
    elev: &ElevationCtx,
) -> Result<(), String> {
    let current =
        fs::read_to_string(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let stripped = strip_fenced(&current, start_marker, end_marker);
    let new_content = if enabled {
        format!("{}\n{}\n", stripped.trim_end(), payload.trim())
    } else {
        stripped
    };
    if new_content != current {
        elev.write_bytes(path, new_content.as_bytes(), false)?;
    }
    Ok(())
}

fn strip_fenced(content: &str, start_marker: &str, end_marker: &str) -> String {
    if let Some(start) = content.find(start_marker) {
        if let Some(rel_end) = content[start..].rfind(end_marker) {
            let end = start + rel_end + end_marker.len();
            let before = content[..start].trim_end();
            let after = content[end..].trim_start();
            return if after.is_empty() {
                format!("{before}\n")
            } else {
                format!("{before}\n{after}")
            };
        }
    }
    content.to_owned()
}

fn update_ide_checksums(
    app_dir: &Path,
    touched: &[&str],
    elev: &ElevationCtx,
) -> Result<(), String> {
    let product_path = app_dir.join("product.json");
    if !product_path.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(&product_path)
        .map_err(|e| format!("Could not read product.json: {e}"))?;
    let mut doc: Value =
        serde_json::from_str(&raw).map_err(|e| format!("Invalid product.json: {e}"))?;
    let Some(checksums) = doc.get_mut("checksums").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut modified = false;
    for rel in touched {
        let key = rel.strip_prefix("out/").unwrap_or(rel);
        if checksums.contains_key(key) {
            let bytes =
                fs::read(app_dir.join(rel)).map_err(|e| format!("Could not hash {rel}: {e}"))?;
            let digest = Sha256::digest(&bytes);
            let encoded = STANDARD_NO_PAD.encode(digest);
            checksums.insert(key.to_owned(), json!(encoded));
            modified = true;
        }
    }
    if modified {
        let updated = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        elev.write_bytes(&product_path, updated.as_bytes(), false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_patch_is_idempotent_and_reversible() {
        let dir = tempfile::tempdir().unwrap();
        let css = dir.path().join("style.css");
        fs::write(&css, "body { color: #fff; }\n").unwrap();
        let elev = ElevationCtx::prepare(&[], "test", None).unwrap();

        patch_fenced_file(&css, RTL_START, RTL_END, SMART_RTL_CSS, true, &elev).unwrap();
        let once = fs::read_to_string(&css).unwrap();
        assert!(once.contains(RTL_START));

        patch_fenced_file(&css, RTL_START, RTL_END, SMART_RTL_CSS, true, &elev).unwrap();
        let twice = fs::read_to_string(&css).unwrap();
        assert_eq!(once, twice);

        patch_fenced_file(&css, RTL_START, RTL_END, SMART_RTL_CSS, false, &elev).unwrap();
        let restored = fs::read_to_string(&css).unwrap();
        assert_eq!(restored, "body { color: #fff; }\n");
    }

    #[test]
    fn region_gates_and_embedded_zip_rtl_coexist_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agy");
        let elev = ElevationCtx::prepare(&[], "test", None).unwrap();

        let mut raw_zip = Cursor::new(Vec::new());
        {
            let mut w = ZipWriter::new(&mut raw_zip);
            let stored =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            w.start_file("index.html", stored).unwrap();
            w.write_all(b"<html><body><div>hello</div></body></html>")
                .unwrap();
            w.start_file("compiled_tailwind.css", stored).unwrap();
            w.write_all(&vec![b'a'; 8192]).unwrap();
            w.finish().unwrap();
        }

        let mut blob = b"\x7fELF____".to_vec();
        // CLI_GATE_X64 unpatched
        blob.extend_from_slice(b"\x48\x85\xc0\x0f\x84\x11\x22\x33\x44\x80\x78\x08\x00\x0f\x85\x55\x66\x77\x88");
        blob.extend_from_slice(b"____");
        // MANAGER_GATE_X64 unpatched (with arbitrary jump displacement 0x2a)
        blob.extend_from_slice(b"\x80\x78\x08\x00\x74\x2a\x48\x8b\x04\x24\x08\x48\x89\x40\x60");
        blob.extend_from_slice(b"____");
        blob.extend_from_slice(&raw_zip.into_inner());
        blob.extend_from_slice(b"TAIL");

        let original_blob = blob.clone();
        fs::write(&bin, &blob).unwrap();

        // 1. Enable Region Patch (CLI + Manager gates)
        assert!(
            patch_binary_region_gates(&bin, &[GateKind::Cli, GateKind::Manager], true, &elev)
                .unwrap()
        );
        assert_eq!(
            detect_binary_gates_cached(&bin, &[GateKind::Cli, GateKind::Manager]),
            GateState::Patched
        );

        // 2. Enable RTL Patch on the same binary
        let mut with_region = fs::read(&bin).unwrap();
        let (zs, ze) = locate_embedded_web_zip(&with_region).unwrap();
        let rtl_zip = patch_embedded_zip_bytes(&with_region[zs..ze], true).unwrap();
        with_region[zs..ze].copy_from_slice(&rtl_zip);
        fs::write(&bin, &with_region).unwrap();
        assert_eq!(detect_embedded_zip_rtl(&bin), Some(true));

        // 3. Disable Region Patch — RTL must remain ON!
        assert!(
            patch_binary_region_gates(&bin, &[GateKind::Cli, GateKind::Manager], false, &elev)
                .unwrap()
        );
        assert_eq!(
            detect_binary_gates_cached(&bin, &[GateKind::Cli, GateKind::Manager]),
            GateState::Unpatched
        );
        assert_eq!(detect_embedded_zip_rtl(&bin), Some(true));

        // 4. Disable RTL Patch — binary code prefix matches original byte-for-byte!
        let mut after_region_off = fs::read(&bin).unwrap();
        let (zs2, ze2) = locate_embedded_web_zip(&after_region_off).unwrap();
        let unpatched_zip = patch_embedded_zip_bytes(&after_region_off[zs2..ze2], false).unwrap();
        after_region_off[zs2..ze2].copy_from_slice(&unpatched_zip);
        assert_eq!(&after_region_off[..zs2], &original_blob[..zs2]);
    }

    #[test]
    fn ide_and_extension_js_region_transforms_roundtrip_cleanly() {
        let ide_src = "function check(){return resetIsTierGCPTos(),this.authSvc.isGoogleInternal&&ok();}";
        let (ide_patched, ch1) = transform_ide_main_js(ide_src, true).unwrap();
        assert!(ch1);
        assert!(is_ide_main_region_patched(&ide_patched));
        let (ide_restored, ch2) = transform_ide_main_js(&ide_patched, false).unwrap();
        assert!(ch2);
        assert_eq!(ide_restored, ide_src);

        let ext_src = "class Mgr{constructor(){this.binaryAcquirer=td;this.periodicUpdateCheckRunner=rd;this.ok=1;}}";
        let (ext_guard_only, _) = transform_extension_js(ext_src, true, false).unwrap();
        assert!(!is_ext_region_marked(&ext_guard_only));
        let (ext_region_on, _) = transform_extension_js(&ext_guard_only, true, true).unwrap();
        assert!(is_ext_region_marked(&ext_region_on));
        let (ext_restored, _) = transform_extension_js(&ext_region_on, false, false).unwrap();
        assert_eq!(ext_restored, ext_src);
    }

    #[test]
    fn detects_linux_and_windows_proxy_wrappers_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let lin_bin = dir.path().join("agy");
        let lin_real = dir.path().join("agy.real");
        fs::write(&lin_real, b"\x7fELF").unwrap();
        fs::write(
            &lin_bin,
            "#!/usr/bin/env bash\nPROXY_PROTO=\"http\"\nPROXY_HOST=\"127.0.0.1\"\nPROXY_PORT=\"10809\"\n",
        )
        .unwrap();
        let d1 = parse_wrapper_proxy(&lin_bin).unwrap();
        assert_eq!((d1.protocol.as_str(), d1.host.as_str(), d1.port), ("http", "127.0.0.1", 10809));

        let win_bin = dir.path().join("agy.exe");
        let win_real = real_binary_path(&win_bin);
        assert_eq!(win_real.file_name().unwrap().to_str(), Some("agy.real.exe"));
        fs::write(&win_real, b"MZ\x90\x00").unwrap();
        fs::write(&win_bin, b"MZ_SHIM").unwrap();
        fs::write(
            proxy_sidecar_path(&win_bin),
            r#"{"protocol":"socks5","host":"127.0.0.1","port":10808,"electron":false}"#,
        )
        .unwrap();
        let d2 = parse_wrapper_proxy(&win_bin).unwrap();
        assert_eq!((d2.protocol.as_str(), d2.host.as_str(), d2.port), ("socks5", "127.0.0.1", 10808));
    }

    #[test]
    fn app_rtl_patch_produces_valid_js_across_repeated_toggles() {
        let dir = tempfile::tempdir().unwrap();
        let res = dir.path().join("resources");
        fs::create_dir_all(&res).unwrap();

        let main_body = b"\"use strict\";\nconst x = 1;\nconsole.log(x);\n";
        let preload_body = b"\"use strict\";\nexports.ready = true;\n";
        let mut payload = Vec::new();
        payload.extend_from_slice(main_body);
        payload.extend_from_slice(preload_body);

        let header_json = serde_json::to_vec(&json!({
            "files": {
                "dist": {
                    "files": {
                        "main.js": { "offset": "0", "size": main_body.len() },
                        "preload.js": { "offset": main_body.len().to_string(), "size": preload_body.len() }
                    }
                }
            }
        }))
        .unwrap();

        let json_len = header_json.len() as u32;
        let padded_json_len = (json_len + 3) & !3;
        let mut asar = Vec::new();
        asar.extend_from_slice(&4u32.to_le_bytes());
        asar.extend_from_slice(&(8 + padded_json_len).to_le_bytes());
        asar.extend_from_slice(&(4 + padded_json_len).to_le_bytes());
        asar.extend_from_slice(&json_len.to_le_bytes());
        asar.extend_from_slice(&header_json);
        asar.resize(16 + padded_json_len as usize, 0);
        asar.extend_from_slice(&payload);
        fs::write(res.join("app.asar"), &asar).unwrap();

        let elev = ElevationCtx::prepare(&[], "test", None).unwrap();

        // Enable twice, disable (cleans up resources/app), then enable again!
        patch_app_rtl(dir.path(), true, &elev).unwrap();
        patch_app_rtl(dir.path(), true, &elev).unwrap();

        let main_patched = fs::read_to_string(res.join("app/dist/main.js")).unwrap();
        let preload_patched = fs::read_to_string(res.join("app/dist/preload.js")).unwrap();
        assert_eq!(main_patched.matches(RTL_JS_START).count(), 1);
        assert_eq!(main_patched.matches(RTL_JS_END).count(), 1);
        assert_eq!(preload_patched.matches(RTL_JS_START).count(), 1);
        assert_eq!(preload_patched.matches(RTL_JS_END).count(), 1);

        if let Ok(status) = std::process::Command::new("node")
            .arg("--check")
            .arg(res.join("app/dist/main.js"))
            .status()
        {
            assert!(status.success(), "dist/main.js failed node --check");
        }
        if let Ok(status) = std::process::Command::new("node")
            .arg("--check")
            .arg(res.join("app/dist/preload.js"))
            .status()
        {
            assert!(status.success(), "dist/preload.js failed node --check");
        }

        patch_app_rtl(dir.path(), false, &elev).unwrap();
        assert!(res.join("app.asar").is_file());
        assert!(!res.join("app").exists());

        patch_app_rtl(dir.path(), true, &elev).unwrap();
        assert!(res.join("app.asar.disabled").is_file());
        assert!(res.join("app/dist/main.js").is_file());
    }

    #[test]
    fn embedded_zip_rtl_fits_tightly_deflated_css_by_lossless_js_recompression() {
        let mut raw_zip = Cursor::new(Vec::new());
        let main_js_original: Vec<u8> = (0..18000)
            .map(|i| format!("function component_{i}(props) {{ return props.value + {i}; }}\n"))
            .collect::<String>()
            .into_bytes();
        {
            let mut w = ZipWriter::new(&mut raw_zip);
            let tight = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(9));
            let fast_deflate = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(1));

            w.start_file("index.html", tight).unwrap();
            w.write_all(b"<!doctype html><html><body><div id=\"root\"></div></body></html>")
                .unwrap();
            w.start_file("compiled_tailwind.css", tight).unwrap();
            w.write_all(b".flex{display:flex}.grid{display:grid}\n")
                .unwrap();
            w.start_file("main.js", fast_deflate).unwrap();
            w.write_all(&main_js_original).unwrap();
            w.finish().unwrap();
        }

        let orig_bytes = raw_zip.into_inner();
        let patched_bytes = patch_embedded_zip_bytes(&orig_bytes, true).unwrap();
        assert_eq!(patched_bytes.len(), orig_bytes.len());

        let mut check_arch = ZipArchive::new(Cursor::new(&patched_bytes)).unwrap();
        let mut read_main = Vec::new();
        check_arch
            .by_name("main.js")
            .unwrap()
            .read_to_end(&mut read_main)
            .unwrap();
        assert_eq!(read_main, main_js_original);

        let mut read_css = String::new();
        check_arch
            .by_name("compiled_tailwind.css")
            .unwrap()
            .read_to_string(&mut read_css)
            .unwrap();
        assert!(read_css.contains(RTL_START));

        let unpatched_bytes = patch_embedded_zip_bytes(&patched_bytes, false).unwrap();
        assert_eq!(unpatched_bytes.len(), orig_bytes.len());
    }

    #[test]
    fn locate_embedded_web_zip_skips_false_positive_eocd_signatures() {
        let mut raw_zip = Cursor::new(Vec::<u8>::new());
        {
            let mut w = ZipWriter::new(&mut raw_zip);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            w.start_file("index.html", opts).unwrap();
            w.write_all(b"<html><body>hi</body></html>").unwrap();
            w.start_file("compiled_tailwind.css", opts).unwrap();
            w.write_all(b"body{color:#fff;}").unwrap();
            w.finish().unwrap();
        }
        let zip_bytes = raw_zip.into_inner();
        let mut blob = b"\x7fELF_prefix_padding_bytes_1234567890".to_vec();
        let expected_start = blob.len();
        blob.extend_from_slice(&zip_bytes);
        let expected_end = blob.len();

        // Append a false-positive EOCD signature with huge cd_size/cd_off (like agy v1.5.21).
        blob.extend_from_slice(b"trailing_code_before_false_eocd");
        blob.extend_from_slice(b"PK\x05\x06");
        blob.extend_from_slice(&[0u8; 8]);
        blob.extend_from_slice(&3_095_837_239u32.to_le_bytes());
        blob.extend_from_slice(&4_054_423_299u32.to_le_bytes());
        blob.extend_from_slice(&0u16.to_le_bytes());
        blob.extend_from_slice(b"more_trailing_bytes");

        assert_eq!(
            locate_embedded_web_zip(&blob),
            Some((expected_start, expected_end))
        );
    }

    #[test]
    fn collect_wrapper_targets_skips_non_native_agy_when_ide_binary_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let ide_dir = dir.path().join("ide");
        fs::create_dir_all(&ide_dir).unwrap();
        let ide_bin = ide_dir.join("antigravity-ide");
        fs::write(&ide_bin, b"\x7fELF_mock_ide_binary").unwrap();

        let bad_agy = dir.path().join("agy");
        fs::write(&bad_agy, b"#!/usr/bin/env bash\necho broken wrapper\n").unwrap();

        let installs = vec![Installation {
            target: Target::Ide,
            path: ide_dir.to_string_lossy().into_owned(),
            version: Some("2.9.0".into()),
        }];

        let (targets, skipped) =
            collect_wrapper_targets_with_agy(Target::Ide, &installs, Some(bad_agy.clone()));
        assert_eq!(targets, vec![(ide_bin, true)]);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains("shell script without a .real binary"));

        let (ext_targets, ext_skipped) =
            collect_wrapper_targets_with_agy(Target::Extension, &[], Some(bad_agy));
        assert!(ext_targets.is_empty());
        assert_eq!(ext_skipped.len(), 1);
    }

    #[test]
    fn real_local_agy_embedded_zip_roundtrips_in_memory_if_present() {
        let Some(real_bin) = gemini_agy_real_binary() else {
            return;
        };
        let Ok(data) = fs::read(&real_bin) else {
            return;
        };
        let (start, end) = locate_embedded_web_zip(&data)
            .expect("real ~/.gemini/bin/agy must locate embedded webview ZIP");
        let orig_slice = &data[start..end];
        let patched = patch_embedded_zip_bytes(orig_slice, true)
            .expect("real ~/.gemini/bin/agy embedded ZIP must fit RTL patch in-place");
        assert_eq!(patched.len(), orig_slice.len());

        let restored = patch_embedded_zip_bytes(&patched, false)
            .expect("real ~/.gemini/bin/agy embedded ZIP must restore cleanly in-place");
        assert_eq!(restored.len(), orig_slice.len());
    }

    #[test]
    fn patches_pe32_and_pe32_plus_subsystem_flags_cleanly() {
        for magic in [0x010bu16, 0x020bu16] {
            let mut pe = vec![0u8; 256];
            pe[0..2].copy_from_slice(b"MZ");
            let e_lfanew = 0x80u32;
            pe[0x3c..0x40].copy_from_slice(&e_lfanew.to_le_bytes());
            let opt = (e_lfanew as usize) + 24;
            pe[e_lfanew as usize..e_lfanew as usize + 4].copy_from_slice(b"PE\0\0");
            pe[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
            pe[opt + 64..opt + 68].copy_from_slice(&0xdead_beefu32.to_le_bytes());
            pe[opt + 68..opt + 70].copy_from_slice(&IMAGE_SUBSYSTEM_WINDOWS_CUI.to_le_bytes());

            assert_eq!(read_pe_subsystem(&pe), Some(IMAGE_SUBSYSTEM_WINDOWS_CUI));
            patch_pe_subsystem(&mut pe, true).unwrap();
            assert_eq!(read_pe_subsystem(&pe), Some(IMAGE_SUBSYSTEM_WINDOWS_GUI));
            assert_eq!(&pe[opt + 64..opt + 68], &0u32.to_le_bytes());

            patch_pe_subsystem(&mut pe, false).unwrap();
            assert_eq!(read_pe_subsystem(&pe), Some(IMAGE_SUBSYSTEM_WINDOWS_CUI));
        }

        let mut not_pe = b"\x7fELF_not_a_windows_binary".to_vec();
        assert!(patch_pe_subsystem(&mut not_pe, true).is_err());
    }
}
