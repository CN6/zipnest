//! Per-user Explorer integration (HKCU only).
//!
//! Everything here is **HKCU** on purpose: machine-wide `HKLM` registration
//! needs elevation, which the product never requests (spec §10). The registry
//! layout is produced by pure functions so it can be asserted in tests; the
//! actual writes go through [`ShellApplier`], which the app wires to `reg.exe`
//! and tests wire to a recorder.

use serde::{Deserialize, Serialize};

/// Archive extensions ZipNest can open, in the order the UI lists them.
///
/// Derived from the engine's format table, never typed here: the registry
/// side and the open side answering "what can this app open" differently is
/// exactly how `.zst`/`.cab` were unopenable while the engine supported them
/// (A4). **The default claim excludes `.msi`/`.chm`/`.cab`**: double-clicking
/// those means install / open help, so they only ever appear in ZipNest's
/// 打开方式 list.
pub fn supported_extensions() -> Vec<&'static str> {
    archive_core::all_extensions()
}

/// Extensions that may be claimed as the default handler.
pub fn default_claim_extensions() -> Vec<&'static str> {
    archive_core::format::default_claim_extensions()
}

/// Extensions `assoc_ops_for`/`assoc_removals` manage: everything openable,
/// including the open-with-only ones (their ProgIDs are written so Explorer's
/// "open with" list names ZipNest). This is also the set a removal must clean.
pub const SUPPORTED_EXTENSIONS_LEGACY: [&str; 9] =
    ["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "iso"];

/// Which parts of the integration to (un)register.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ShellOptions {
    pub associate: bool,
    pub context_menu: bool,
    /// Which extensions to claim as default. Empty means "all supported", which
    /// is what the installer and the first-run bootstrap ask for; the Settings
    /// dialog sends the ticked subset.
    #[serde(default)]
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegKind {
    Sz,
    ExpandSz,
    Dword,
}

/// A single registry mutation. Add and remove share one shape so an applier
/// cannot drift from the generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegOp {
    SetValue {
        key: String,
        /// `None` targets the key's default value.
        name: Option<String>,
        value: String,
        kind: RegKind,
    },
    DeleteKey {
        key: String,
    },
    DeleteValue {
        key: String,
        name: String,
    },
    /// Remove a value only while it still holds `expect`. Unregistering must
    /// never clobber a handler the user picked after we wrote ours.
    DeleteValueIfEquals {
        key: String,
        /// `None` targets the key's default value.
        name: Option<String>,
        expect: String,
    },
}

impl RegOp {
    fn set(key: impl Into<String>, name: Option<&str>, value: impl Into<String>) -> Self {
        RegOp::SetValue {
            key: key.into(),
            name: name.map(str::to_string),
            value: value.into(),
            kind: RegKind::Sz,
        }
    }
}

const CLASSES: &str = r"HKCU\Software\Classes";

/// `HKCU\Software\ZipNest\Capabilities` — the block Windows reads to list
/// ZipNest under 设置 → 应用 → 默认应用 with its own "设为默认值" button.
const CAPABILITIES: &str = r"HKCU\Software\ZipNest\Capabilities";
const REGISTERED_APPS: &str = r"HKCU\Software\RegisteredApplications";
const REGISTERED_APP_NAME: &str = "ZipNest";

/// File name behind `...\Classes\Applications\<name>`. A constant, not derived
/// from the running exe, so [`assoc_ops`] and [`assoc_removals`] can never
/// disagree about which key they own.
const APP_EXE_NAME: &str = "zipnest.exe";

fn prog_id(ext: &str) -> String {
    format!("ZipNest.{ext}")
}

/// Canonicalise a user-chosen extension list: lower case, only extensions that
/// may be claimed as the default handler, no duplicates, in
/// [`default_claim_extensions`] order.
///
/// Used on the way in (settings) and on the way out (registry ops), so a
/// hand-edited `settings.json` can never register something we do not ship a
/// handler for — and in particular can never make `.msi` / `.chm` / `.cab` the
/// default handler. Those are open-with-only: double-clicking them means
/// "install" / "open help", so the `Claim::Default` table is the whitelist,
/// not `supported_extensions()` (which includes them for the 打开方式 list).
pub fn normalise_extensions(list: &[String]) -> Vec<String> {
    default_claim_extensions()
        .iter()
        .filter(|ext| {
            list.iter()
                .any(|want| want.trim().trim_start_matches('.').eq_ignore_ascii_case(ext))
        })
        .map(|ext| (*ext).to_string())
        .collect()
}

/// `HKCU\Software\Classes\Applications\zipnest.exe` — what puts ZipNest in the
/// "打开方式" list as "ZipNest" instead of as a bare path.
fn app_key() -> String {
    format!(r"{CLASSES}\Applications\{APP_EXE_NAME}")
}

/// `HKCU\...\Explorer\FileExts\.<ext>\UserChoice` — Windows' per-extension
/// locked-in choice.
pub fn user_choice_key(ext: &str) -> String {
    format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.{ext}\UserChoice")
}

/// Does the extension's `UserChoice` keep us from being the default?
///
/// Once the user picks an app in the "打开方式" dialog, Windows writes
/// `UserChoice` with a hash and a **Deny SetValue** ACE for the user. That
/// blocks *writing* the values, which is all — the key can still be deleted and
/// recreated, and the hash is computable, so [`crate::user_choice`] takes the
/// extension over without any help from the user. This classifier stays for the
/// honest status line: it says whether the recorded handler is ours.
pub fn user_choice_blocks(ext: &str, user_choice: Option<&str>) -> bool {
    match user_choice {
        Some(pid) => !pid.eq_ignore_ascii_case(&prog_id(ext)),
        None => false,
    }
}

/// The handler a status row should report.
///
/// The shell query answers for every extension, including the ones Windows
/// itself handles with a built-in (`.msi` → `Msi.Package`, `.cab` →
/// `CABFolder`) and the ones ZipNest deliberately never claims. Those are not
/// "blocked by another app": there is no user-chosen record to take over, and
/// the Settings button could never clear such a line. Only an extension with an
/// actual `UserChoice` / `UserChoiceLatest` record is classified by what the
/// shell resolves for it.
fn shell_choice(recorded: Option<String>, effective: Option<String>) -> Option<String> {
    recorded.as_ref()?;
    match effective {
        Some(resolved) if !resolved.eq_ignore_ascii_case("unknown") => Some(resolved),
        _ => recorded,
    }
}

/// `"<exe>"` — quoted so a path with spaces still resolves.
fn quoted(exe: &std::path::Path) -> String {
    format!("\"{}\"", exe.display())
}

/// `open` command line: `"<exe>" "%1"`.
fn open_command(exe: &std::path::Path) -> String {
    format!("{} \"%1\"", quoted(exe))
}

/// File-association ops: a ProgID per extension that becomes the **default**
/// handler (writing the extension's default value), plus an `OpenWithProgids`
/// entry so the user can still switch back without losing us.
///
/// Three more blocks are written so Windows treats ZipNest as a real handler
/// rather than an anonymous path:
/// - `...\Classes\Applications\zipnest.exe` — the "打开方式" entry and the
///   name Explorer shows next to it;
/// - `HKCU\Software\ZipNest\Capabilities` + `RegisteredApplications` — the
///   registration that makes ZipNest appear in 设置 → 应用 → 默认应用, which
///   is the only place a user can hand it an extension whose `UserChoice`
///   already belongs to another program.
pub fn assoc_ops(exe: &std::path::Path) -> Vec<RegOp> {
    // The default claim only, never the open-with-only formats.
    assoc_ops_for(exe, &default_claim_extensions())
}

/// Same, for a chosen subset of extensions.
///
/// The per-extension selection exists because "all archives" is not what
/// everybody wants: someone may keep `.tar` with their dev tools and still want
/// `.zip` to open here. The unregister direction always clears all nine, so a
/// subset can never leave a stray handler behind.
pub fn assoc_ops_for(exe: &std::path::Path, exts: &[&str]) -> Vec<RegOp> {
    let icon = format!("{},0", quoted(exe));
    let cmd = open_command(exe);
    let app = app_key();
    let mut ops = Vec::new();
    for ext in exts {
        let ext = *ext;
        let pid = prog_id(ext);
        ops.push(RegOp::set(
            format!(r"{CLASSES}\{pid}"),
            None,
            format!("ZipNest {ext} archive"),
        ));
        ops.push(RegOp::set(format!(r"{CLASSES}\{pid}\DefaultIcon"), None, icon.clone()));
        ops.push(RegOp::set(
            format!(r"{CLASSES}\{pid}\shell\open\command"),
            None,
            cmd.clone(),
        ));
        // Make ZipNest the default opener for this extension.
        ops.push(RegOp::set(
            format!(r"{CLASSES}\.{ext}"),
            None,
            pid.clone(),
        ));
        // Keep an OpenWithProgids entry as a graceful fallback.
        ops.push(RegOp::set(
            format!(r"{CLASSES}\.{ext}\OpenWithProgids"),
            Some(&pid),
            "",
        ));
        // ... and list the extension under the application entry.
        ops.push(RegOp::set(
            format!(r"{app}\SupportedTypes\.{ext}"),
            None,
            "",
        ));
    }
    // Extensions the caller did NOT tick: release the ones we still hold, so
    // unticking a box really gives that extension back (only while the recorded
    // default is ours -- never someone else's value). ZipNest stays listed in
    // "打开方式" and in 默认应用 for them, which is how the user can come back.
    for ext in supported_extensions() {
        if exts.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
            continue;
        }
        ops.push(RegOp::DeleteValueIfEquals {
            key: format!(r"{CLASSES}\.{ext}"),
            name: None,
            expect: prog_id(ext),
        });
    }
    // The application entry itself: one key, shared by every extension.
    ops.push(RegOp::set(format!(r"{app}\FriendlyAppName"), None, "ZipNest"));
    ops.push(RegOp::set(format!(r"{app}\shell\open\command"), None, cmd));
    // Capabilities + the RegisteredApplications pointer that exposes them.
    // Always all nine: this is the list Windows shows in "默认应用" and in the
    // "open with" dialog, i.e. the way *back* to ZipNest even for an extension
    // the user did not tick here.
    ops.push(RegOp::set(CAPABILITIES, None, REGISTERED_APP_NAME));
    ops.push(RegOp::set(
        format!(r"{CAPABILITIES}\ApplicationName"),
        None,
        REGISTERED_APP_NAME,
    ));
    ops.push(RegOp::set(
        format!(r"{CAPABILITIES}\ApplicationDescription"),
        None,
        "ZipNest archive manager",
    ));
    for ext in supported_extensions() {
        ops.push(RegOp::set(
            format!(r"{CAPABILITIES}\FileAssociations\.{ext}"),
            None,
            prog_id(ext),
        ));
    }
    ops.push(RegOp::set(
        REGISTERED_APPS,
        Some(REGISTERED_APP_NAME),
        r"Software\ZipNest\Capabilities",
    ));
    ops
}

/// Undo [`assoc_ops`]: drop each ProgID tree, its `OpenWithProgids` entry, the
/// "we are the default handler" value we wrote, the application entry and the
/// capability registration.
///
/// The extension's default value is only cleared while it still points at our
/// ProgID: leaving it behind would point the extension at a handler that no
/// longer exists (double-click breaks, icon goes blank), and clearing someone
/// else's value would be worse. Clearing ours hands the extension back to the
/// next registration in the chain (an `HKLM` handler, `OpenWithProgids`, or the
/// user's `UserChoice`).
pub fn assoc_removals() -> Vec<RegOp> {
    let mut ops = Vec::new();
    for ext in supported_extensions() {
        let pid = prog_id(ext);
        ops.push(RegOp::DeleteValueIfEquals {
            key: format!(r"{CLASSES}\.{ext}"),
            name: None,
            expect: pid.clone(),
        });
        ops.push(RegOp::DeleteKey { key: format!(r"{CLASSES}\{pid}") });
        ops.push(RegOp::DeleteValue {
            key: format!(r"{CLASSES}\.{ext}\OpenWithProgids"),
            name: pid,
        });
    }
    ops.push(RegOp::DeleteKey { key: app_key() });
    ops.push(RegOp::DeleteKey { key: r"HKCU\Software\ZipNest".to_string() });
    ops.push(RegOp::DeleteValue {
        key: REGISTERED_APPS.to_string(),
        name: REGISTERED_APP_NAME.to_string(),
    });
    ops
}

/// Give every supported extension back, including the record Windows itself
/// keeps in `FileExts\<ext>\UserChoice`.
///
/// [`assoc_removals`] only clears what we wrote under `HKCU\Software\Classes`.
/// That is not enough: once Windows has recorded a handler for an extension it
/// keeps using that record no matter what `Classes` says, so an uninstall left
/// the OS pointing at our ProgID — a handler whose files the uninstaller then
/// deleted, leaving double-click on a .zip doing nothing at all.
///
/// The release is deliberately conditional (see [`crate::user_choice::release_default`]):
/// a format the user handed to another program after installing ZipNest keeps
/// that program.
///
/// Returns `(ext, reason)` for the releases that failed, mirroring
/// [`crate::user_choice::claim_all`] so callers report both the same way.
pub fn release_defaults() -> Vec<(String, String)> {
    release_defaults_for(supported_extensions())
}

/// [`release_defaults`] over an explicit extension list, for the Settings dialog
/// where only the ticked set is claimed and the rest has to be handed back.
pub fn release_defaults_for<'a>(exts: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    let mut failures = Vec::new();
    let mut released = false;
    for ext in exts {
        let pid = prog_id(ext);
        // `release_default` reports whether it actually removed a record, so
        // the shell refresh below only fires when something changed.
        match crate::user_choice::release_default(ext, &pid) {
            Ok(true) => released = true,
            Ok(false) => {}
            Err(e) => failures.push((ext.to_string(), e)),
        }
    }
    if released {
        crate::user_choice::notify_shell();
    }
    failures
}

/// One Explorer context target. Kept separate because a hardened machine can
/// deny `*\shell` (all files) or `Directory\Background\shell` while still
/// allowing the others, so the UI reports them independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    File,
    Directory,
    Background,
}

fn menu_key(target: MenuTarget) -> String {
    let base = match target {
        MenuTarget::File => r"*\shell\ZipNest",
        MenuTarget::Directory => r"Directory\shell\ZipNest",
        MenuTarget::Background => r"Directory\Background\shell\ZipNest",
    };
    format!(r"{CLASSES}\{base}")
}

/// Context-menu ops for one target.
///
/// A file gets a top-level "ZipNest" verb that opens it plus a submenu
/// "添加到压缩包…" that passes `--add "%1"`.
///
/// A folder (and the desktop/folder background) gets **only** the packing verb,
/// as its default action: a directory is not an archive, so there is nothing to
/// open. It used to get the same "open" command as a file, which handed the
/// launcher a directory — and `main()` accepts a path only when `is_file()`
/// returns true, so the click started a process and then did nothing at all.
/// A silently dead menu entry is worse than a missing one.
///
/// Files and folders get `%1`; the desktop/folder background gets `%V`.
pub fn menu_ops(target: MenuTarget, exe: &std::path::Path) -> Vec<RegOp> {
    let (base, arg) = match target {
        MenuTarget::File => (r"*\shell\ZipNest", "\"%1\""),
        MenuTarget::Directory => (r"Directory\shell\ZipNest", "\"%1\""),
        MenuTarget::Background => (r"Directory\Background\shell\ZipNest", "\"%V\""),
    };
    let key = format!(r"{CLASSES}\{base}");
    let exe_q = quoted(exe);
    let mut ops = vec![RegOp::set(
        key.clone(),
        Some("MUIVerb"),
        match target {
            MenuTarget::File => "ZipNest",
            MenuTarget::Directory | MenuTarget::Background => "添加到压缩包…",
        },
    )];
    ops.push(RegOp::set(key.clone(), Some("Icon"), format!("{},0", exe_q)));
    match target {
        MenuTarget::Directory | MenuTarget::Background => {
            // Up to v0.4.27 a folder carried the same "open" default plus a
            // `shell\add` submenu. That subkey is still on disk on an upgraded
            // machine, and leaving it would show a second, duplicate 添加到压缩包…
            // entry next to the new default one. Drop the whole subtree first:
            // the ops below rebuilds this key from scratch.
            ops.push(RegOp::DeleteKey { key: format!(r"{key}\shell") });
            ops.push(RegOp::set(key.clone(), Some("MultiSelectModel"), "Player"));
            ops.push(RegOp::set(format!(r"{key}\command"), None, format!("{exe_q} --add {arg}")));
            // "添加到 <文件夹名>.zip": one click, no wizard. The app refuses to
            // overwrite an existing archive — it lands as `name (2).zip` and
            // says so in the result window instead.
            if target == MenuTarget::Directory {
                ops.push(RegOp::set(
                    format!(r"{key}\shell\add_here"),
                    Some("MUIVerb"),
                    "添加到 \u{300a}文件夹名\u{300b}.zip",
                ));
                ops.push(RegOp::set(
                    format!(r"{key}\shell\add_here\command"),
                    None,
                    format!("{exe_q} --add-here {arg}"),
                ));
            }
        }
        MenuTarget::File => {
            ops.push(RegOp::set(format!(r"{key}\command"), None, format!("{exe_q} {arg}")));
            // The verbs below accept several files at once: Explorer runs the
            // command line once with every selected path appended, and
            // `MultiSelectModel=Player` is what tells it this verb wants that
            // instead of being launched once per file.
            ops.push(RegOp::set(key.clone(), Some("MultiSelectModel"), "Player"));
            ops.push(RegOp::set(format!(r"{key}\shell\add"), Some("MUIVerb"), "添加到压缩包…"));
            ops.push(RegOp::set(
                format!(r"{key}\shell\add\command"),
                None,
                format!("{exe_q} --add {arg}"),
            ));
            // "解压到…" — open the archive with the extract dialog already up,
            // so the folder can be chosen without first finding the archive
            // again by hand.
            ops.push(RegOp::set(format!(r"{key}\shell\extract"), Some("MUIVerb"), "解压到…"));
            ops.push(RegOp::set(
                format!(r"{key}\shell\extract\command"),
                None,
                format!("{exe_q} --extract {arg}"),
            ));
            // The two one-click unpacks, into the archive's own folder and into
            // a subfolder named after it. No dialog: the point of these verbs is
            // that they are the two most common actions on a downloaded archive.
            // They still ask about existing files — the app checks the
            // destination first and only opens the question when something is
            // really in the way (v0.4.39's rule).
            ops.push(RegOp::set(
                format!(r"{key}\shell\extract_here"),
                Some("MUIVerb"),
                "解压到当前文件夹",
            ));
            ops.push(RegOp::set(
                format!(r"{key}\shell\extract_here\command"),
                None,
                format!("{exe_q} --extract-here {arg}"),
            ));
            ops.push(RegOp::set(
                format!(r"{key}\shell\extract_to_subdir"),
                Some("MUIVerb"),
                "解压到 \u{300a}包名\u{300b} 文件夹",
            ));
            ops.push(RegOp::set(
                format!(r"{key}\shell\extract_to_subdir\command"),
                None,
                format!("{exe_q} --extract-to-subdir {arg}"),
            ));
        }
    }
    ops
}

pub fn file_menu_ops(exe: &std::path::Path) -> Vec<RegOp> {
    menu_ops(MenuTarget::File, exe)
}

pub fn directory_menu_ops(exe: &std::path::Path) -> Vec<RegOp> {
    menu_ops(MenuTarget::Directory, exe)
}

pub fn background_menu_ops(exe: &std::path::Path) -> Vec<RegOp> {
    menu_ops(MenuTarget::Background, exe)
}

/// Undo every context-menu entry (top-level verb tree is deleted recursively).
pub fn context_menu_removals() -> Vec<RegOp> {
    [MenuTarget::File, MenuTarget::Directory, MenuTarget::Background]
        .iter()
        .map(|t| RegOp::DeleteKey { key: menu_key(*t) })
        .collect()
}

/// Outcome of a (possibly partial) integration update. `warnings` holds one
/// i18n key per component the OS denied, so a hardened machine blocks only
/// that piece instead of the whole save. `blocked` lists the extensions whose
/// `UserChoice` belongs to another program — the registry writes succeeded,
/// but Windows still opens those with the other handler until the user changes
/// it in the system Default apps page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShellRegisterResult {
    pub associate: bool,
    pub context_menu: bool,
    pub warnings: Vec<String>,
    pub blocked: Vec<String>,
}

/// Applies generated ops. Implemented for real by [`WindowsRegistry`] and by
/// a recorder in tests.
pub trait ShellApplier {
    fn run(&self, ops: &[RegOp]) -> std::io::Result<()>;
}

/// Reads the state of Windows' own choice for an extension. Separate from
/// [`ShellApplier`] because it is a query, and because tests want to answer it
/// without touching the registry.
pub trait AssocProbe {
    /// The `UserChoice` ProgID locked in for `ext`. `None` means "no choice
    /// recorded" (our registration wins) or "unreadable".
    fn user_choice_progid(&self, ext: &str) -> Option<String>;

    /// The ProgID recorded as the extension's default under
    /// `HKCU\Software\Classes\.<ext>`, i.e. what we last wrote there.
    fn classes_default(&self, ext: &str) -> Option<String>;
}

/// One row of the per-extension table the Settings dialog shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssocState {
    pub ext: String,
    /// Our ProgID is still the recorded default in `HKCU\Software\Classes`.
    pub registered: bool,
    /// Windows has locked this extension to someone else (`UserChoice`). Only
    /// the user can change that, from the OS dialog or Settings — which is what
    /// the per-row button opens.
    pub blocked_by: Option<String>,
}

impl AssocState {
    /// Is ZipNest what Windows will actually use for this extension?
    pub fn ours(&self) -> bool {
        self.registered && self.blocked_by.is_none()
    }

    /// Does this row need the user to decide something in the OS?
    pub fn needs_user_choice(&self) -> bool {
        self.blocked_by.is_some()
    }
}

/// The full per-extension picture, in [`supported_extensions`] order.
///
/// This is what makes the Settings dialog honest: a tick in a checkbox means
/// "asked for", while this says what Windows actually resolved.
pub fn assoc_states(probe: &dyn AssocProbe) -> Vec<AssocState> {
    supported_extensions().iter()
        .map(|ext| {
            let registered = probe
                .classes_default(ext)
                .map(|v| v.eq_ignore_ascii_case(&prog_id(ext)))
                .unwrap_or(false);
            let choice = probe.user_choice_progid(ext);
            let blocked_by = if user_choice_blocks(ext, choice.as_deref()) {
                choice
            } else {
                None
            };
            AssocState {
                ext: (*ext).to_string(),
                registered,
                blocked_by,
            }
        })
        .collect()
}

/// Extensions where Windows' recorded choice names somebody else's handler, so
/// [`assoc_ops`] alone cannot take effect — [`crate::user_choice::claim_all`] is
/// what actually takes them over.
pub fn blocked_extensions(probe: &dyn AssocProbe) -> Vec<String> {
    supported_extensions().iter()
        .filter(|ext| user_choice_blocks(ext, probe.user_choice_progid(ext).as_deref()))
        .map(|ext| (*ext).to_string())
        .collect()
}

/// Writes directly through the Win32 registry API — no `reg.exe` child
/// process, no console flash, no UI blocking on a shell wait. This is the
/// only implementation users run; tests use their own recorder applier.
pub struct WindowsRegistry;

#[cfg(windows)]
mod win32 {
    use super::{RegKind, RegOp};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const HKEY_CURRENT_USER: isize = 0x8000_0001;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_MORE_DATA: i32 = 234;
    const KEY_SET_VALUE: u32 = 0x0002;
    const KEY_CREATE_SUB_KEY: u32 = 0x0004;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const KEY_WOW64_64KEY: u32 = 0x0100;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const REG_DWORD: u32 = 4;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            hkey: isize,
            subkey: *const u16,
            reserved: u32,
            class: *const u16,
            options: u32,
            sam: u32,
            security: *const c_void,
            result: *mut isize,
            disposition: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: isize,
            name: *const u16,
            reserved: u32,
            kind: u32,
            data: *const u8,
            len: u32,
        ) -> i32;
        fn RegDeleteTreeW(hkey: isize, subkey: *const u16) -> i32;
        fn RegDeleteValueW(hkey: isize, name: *const u16) -> i32;
        fn RegOpenKeyExW(
            hkey: isize,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().collect()
    }

    /// `HKCU\Software\Classes\...` → (root, subkey, value name)
    fn split(key: &str) -> (isize, String) {
        let rest = key
            .strip_prefix("HKCU\\")
            .or_else(|| key.strip_prefix("hkcu\\"))
            .unwrap_or(key)
            .replace('/', "\\");
        (HKEY_CURRENT_USER, rest)
    }

    fn set_value(key: &str, name: Option<&str>, value: &str, kind: RegKind) -> i32 {
        let (root, sub) = split(key);
        let mut sub_w = wide(&sub); sub_w.push(0);
        let mut hkey = 0isize;
        let rc = unsafe {
            RegCreateKeyExW(
                root,
                sub_w.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            return rc;
        }
        let name_w: Vec<u16> = match name { Some(n) => { let mut v = wide(n); v.push(0); v } None => vec![0] };
        let (reg_kind, data_bytes) = match kind {
            RegKind::Dword => {
                let n = value.parse::<u32>().unwrap_or(0);
                (REG_DWORD, n.to_ne_bytes().to_vec())
            }
            RegKind::ExpandSz => {
                let mut v = wide(value);
                v.push(0);
                let mut bytes = Vec::new();
                for u in &v {
                    bytes.extend_from_slice(&u.to_le_bytes());
                }
                (REG_EXPAND_SZ, bytes)
            }
            RegKind::Sz => {
                let mut v = wide(value);
                v.push(0);
                let mut bytes = Vec::new();
                for u in &v {
                    bytes.extend_from_slice(&u.to_le_bytes());
                }
                (REG_SZ, bytes)
            }
        };
        let rc = unsafe {
            RegSetValueExW(
                hkey,
                name_w.as_ptr(),
                0,
                reg_kind,
                data_bytes.as_ptr(),
                data_bytes.len() as u32,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        rc
    }

    /// Read a `REG_SZ` value; `None` when the key/value is missing or holds a
    /// different type. Used by [`RegOp::DeleteValueIfEquals`].
    fn read_value(key: &str, name: Option<&str>) -> Option<String> {
        let (root, sub) = split(key);
        let mut sub_w = wide(&sub);
        sub_w.push(0);
        let mut hkey = 0isize;
        let rc = unsafe {
            RegOpenKeyExW(
                root,
                sub_w.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let name_w: Vec<u16> = match name {
            Some(n) => {
                let mut v = wide(n);
                v.push(0);
                v
            }
            None => vec![0],
        };
        let mut kind = 0u32;
        let mut len = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS || kind != REG_SZ || len == 0 {
            unsafe {
                RegCloseKey(hkey);
            }
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if rc != ERROR_SUCCESS {
            return None;
        }
        let units: Vec<u16> = buf
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    }

    fn delete_key(key: &str) -> i32 {
        let (root, sub) = split(key);
        let mut sub_w = wide(&sub); sub_w.push(0);
        unsafe { RegDeleteTreeW(root, sub_w.as_ptr()) }
    }

    fn delete_value(key: &str, name: &str) -> i32 {
        let (root, sub) = split(key);
        let mut sub_w = wide(&sub); sub_w.push(0);
        let mut hkey = 0isize;
        // Open, never create: `RegCreateKeyExW` here left an empty
        // `OpenWithProgids` key (and empty `.ext` keys) behind on uninstall.
        // A missing key means there is no value to delete — the caller treats
        // ERROR_FILE_NOT_FOUND as a no-op.
        let rc = unsafe {
            RegOpenKeyExW(
                root,
                sub_w.as_ptr(),
                0,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if rc != ERROR_SUCCESS {
            return rc;
        }
        let mut name_w = wide(name); name_w.push(0);
        let rc = unsafe { RegDeleteValueW(hkey, name_w.as_ptr()) };
        unsafe {
            RegCloseKey(hkey);
        }
        rc
    }

    fn rc_to_io(rc: i32) -> std::io::Error {
        std::io::Error::from_raw_os_error(rc)
    }

    /// Read a `REG_SZ` value for callers outside this module (the [`AssocProbe`]
    /// implementation, which reads Windows' `UserChoice`).
    pub fn read_sz(key: &str, name: Option<&str>) -> Option<String> {
        read_value(key, name)
    }

    pub fn apply(ops: &[RegOp]) -> std::io::Result<()> {
        for op in ops {
            let rc = match op {
                RegOp::SetValue { key, name, value, kind } => set_value(key, name.as_deref(), value, *kind),
                RegOp::DeleteKey { key } => delete_key(key),
                RegOp::DeleteValue { key, name } => delete_value(key, name),
                RegOp::DeleteValueIfEquals { key, name, expect } => {
                    match read_value(key, name.as_deref()) {
                        Some(current) if current.eq_ignore_ascii_case(expect) => {
                            delete_value(key, name.as_deref().unwrap_or(""))
                        }
                        // Missing already, a different type, or someone else's
                        // handler: nothing of ours to remove.
                        _ => ERROR_SUCCESS,
                    }
                }
            };
            // Deleting something that was never registered is a no-op.
            if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND && rc != ERROR_MORE_DATA {
                return Err(rc_to_io(rc));
            }
        }
        Ok(())
    }
}

impl ShellApplier for WindowsRegistry {
    fn run(&self, ops: &[RegOp]) -> std::io::Result<()> {
        #[cfg(not(windows))]
        {
            let _ = ops;
            Ok(())
        }
        #[cfg(windows)]
        {
            win32::apply(ops)
        }
    }
}

impl AssocProbe for WindowsRegistry {
    fn user_choice_progid(&self, ext: &str) -> Option<String> {
        #[cfg(not(windows))]
        {
            let _ = ext;
            None
        }
        #[cfg(windows)]
        {
            // Ask the shell what it resolves — the only answer that stays true
            // when `UserChoiceLatest` overrides the classic key — but only for
            // extensions that have a user-chosen record at all; otherwise a
            // Windows built-in handler would read as someone else's lock.
            shell_choice(
                crate::user_choice::recorded_handler(ext),
                crate::user_choice::effective_prog_id(ext),
            )
        }
    }

    fn classes_default(&self, ext: &str) -> Option<String> {
        #[cfg(not(windows))]
        {
            let _ = ext;
            None
        }
        #[cfg(windows)]
        {
            win32::read_sz(&format!(r"{CLASSES}\.{ext}"), None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn exe() -> &'static Path {
        // A path with spaces must stay quoted in every command line.
        Path::new(r"C:\Program Files\ZipNest\ZipNest.exe")
    }

    fn find_set<'a>(ops: &'a [RegOp], key: &str, name: Option<&str>) -> Option<&'a str> {
        ops.iter().find_map(|op| match op {
            RegOp::SetValue { key: k, name: n, value, .. }
                if k == key && n.as_deref() == name =>
            {
                Some(value.as_str())
            }
            _ => None,
        })
    }

    #[test]
    fn assoc_sets_open_command_with_quoted_exe() {
        let ops = assoc_ops(exe());
        let cmd = find_set(&ops, r"HKCU\Software\Classes\ZipNest.zip\shell\open\command", None);
        assert_eq!(cmd, Some(r#""C:\Program Files\ZipNest\ZipNest.exe" "%1""#));
    }

    #[test]
    fn assoc_makes_zipnest_the_default_handler() {
        let ops = assoc_ops(exe());
        for ext in default_claim_extensions() {
            let pid = prog_id(ext);
            // The extension's default value points at our ProgID, and the
            // ProgID's open command is quoted.
            assert_eq!(
                find_set(&ops, &format!(r"HKCU\Software\Classes\.{ext}"), None),
                Some(pid.as_str()),
                "default handler missing for .{ext}"
            );
            let cmd_key = format!(r"HKCU\Software\Classes\{pid}\shell\open\command");
            assert!(find_set(&ops, &cmd_key, None).is_some(), "open cmd missing for {ext}");
        }
    }

    #[test]
    fn assoc_covers_every_default_claimed_extension() {
        let ops = assoc_ops(exe());
        for ext in default_claim_extensions() {
            let key = format!(r"HKCU\Software\Classes\ZipNest.{ext}\shell\open\command");
            assert!(find_set(&ops, &key, None).is_some(), "missing {ext}");
        }
    }

    #[test]
    fn assoc_removals_drop_the_same_progids() {
        let adds = assoc_ops(exe());
        let removals = assoc_removals();
        for ext in supported_extensions() {
            if !default_claim_extensions().contains(&ext) {
                // Open-with-only formats have no default claim to remove, but
                // their ProgID tree must still be cleaned: it is written by the
                // per-extension path, not by `assoc_ops`.
                continue;
            }
            let pid = prog_id(ext);
            assert!(adds.iter().any(|o| matches!(o, RegOp::SetValue { key, .. } if key == &format!(r"HKCU\Software\Classes\{pid}"))));
            assert!(removals.iter().any(|o| matches!(o, RegOp::DeleteKey { key } if key == &format!(r"HKCU\Software\Classes\{pid}"))));
        }
    }

    #[test]
    fn assoc_removals_clear_only_our_extension_default() {
        // The default value we wrote must be dropped, and dropped
        // *conditionally*: whatever the user picks after enabling ZipNest has
        // to survive an unregister.
        let removals = assoc_removals();
        for ext in supported_extensions() {
            let pid = prog_id(ext);
            let key = format!(r"HKCU\Software\Classes\.{ext}");
            let default_at = removals
                .iter()
                .position(|o| {
                    matches!(
                        o,
                        RegOp::DeleteValueIfEquals { key: k, name: None, expect }
                            if k == &key && expect == &pid
                    )
                })
                .unwrap_or_else(|| panic!("extension default not cleared for .{ext}"));
            let tree_at = removals
                .iter()
                .position(|o| matches!(o, RegOp::DeleteKey { key: k } if k == &format!(r"HKCU\Software\Classes\{pid}")))
                .expect("progid tree removal");
            assert!(
                default_at < tree_at,
                "the default value must be cleared before the ProgID tree goes away"
            );
        }
    }

    #[test]
    fn a_file_menu_entry_opens_the_file_and_offers_packing() {
        let file_ops = file_menu_ops(exe());
        assert_eq!(
            find_set(&file_ops, r"HKCU\Software\Classes\*\shell\ZipNest\command", None),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" "%1""#)
        );
        assert_eq!(
            find_set(&file_ops, r"HKCU\Software\Classes\*\shell\ZipNest", Some("MUIVerb")),
            Some("ZipNest")
        );
        assert_eq!(
            find_set(
                &file_ops,
                r"HKCU\Software\Classes\*\shell\ZipNest\shell\add\command",
                None
            ),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --add "%1""#)
        );
    }

    #[test]
    fn a_file_menu_entry_offers_unpacking_too() {
        // The "解压到…" verb has to reach the same launcher with a different
        // flag; without it the only way to unpack to a chosen folder is to
        // open the app, find the archive again and use the dialog.
        let ops = file_menu_ops(exe());
        assert_eq!(
            find_set(
                &ops,
                r"HKCU\Software\Classes\*\shell\ZipNest\shell\extract\command",
                None
            ),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --extract "%1""#)
        );
        assert_eq!(
            find_set(
                &ops,
                r"HKCU\Software\Classes\*\shell\ZipNest\shell\extract",
                Some("MUIVerb")
            ),
            Some("解压到…")
        );
    }

    #[test]
    fn a_folder_menu_entry_only_packs() {
        // A directory is not an archive. Handing it to the launcher's "open"
        // path produced a process that started and then did nothing, because
        // `main()` accepts a positional path only when it is a file.
        let ops = directory_menu_ops(exe());
        assert_eq!(
            find_set(&ops, r"HKCU\Software\Classes\Directory\shell\ZipNest\command", None),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --add "%1""#)
        );
        assert_eq!(
            find_set(&ops, r"HKCU\Software\Classes\Directory\shell\ZipNest", Some("MUIVerb")),
            Some("添加到压缩包…")
        );
    }

    #[test]
    fn the_background_menu_entry_only_packs() {
        let ops = background_menu_ops(exe());
        assert_eq!(
            find_set(
                &ops,
                r"HKCU\Software\Classes\Directory\Background\shell\ZipNest\command",
                None
            ),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --add "%V""#)
        );
    }

    #[test]
    fn a_folder_menu_entry_drops_the_old_submenu() {
        // Up to v0.4.27 a folder carried a `shell\add` subkey. Upgrading has to
        // remove it, or the user sees two identical 添加到压缩包… entries.
        for ops in [directory_menu_ops(exe()), background_menu_ops(exe())] {
            let prefix = if ops.iter().any(|o| matches!(
                o,
                RegOp::SetValue { key, .. } if key.contains(r"Directory\Background")
            )) {
                r"HKCU\Software\Classes\Directory\Background\shell\ZipNest\shell"
            } else {
                r"HKCU\Software\Classes\Directory\shell\ZipNest\shell"
            };
            assert!(
                ops.iter().any(|o| matches!(o, RegOp::DeleteKey { key } if key == prefix)),
                "the stale submenu under {prefix} must be removed"
            );
        }
    }

    #[test]
    fn context_menu_removals_cover_all_three_contexts() {
        let removals = context_menu_removals();
        assert_eq!(removals.len(), 3);
        assert!(removals.iter().all(|o| matches!(o, RegOp::DeleteKey { .. })));
    }

    #[test]
    fn assoc_registers_the_application_entry() {
        // Without `...\Classes\Applications\zipnest.exe` the "打开方式" list
        // shows a bare path instead of "ZipNest".
        let ops = assoc_ops(exe());
        assert_eq!(
            find_set(&ops, r"HKCU\Software\Classes\Applications\zipnest.exe\shell\open\command", None),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" "%1""#)
        );
        assert_eq!(
            find_set(&ops, r"HKCU\Software\Classes\Applications\zipnest.exe\FriendlyAppName", None),
            Some("ZipNest")
        );
        for ext in default_claim_extensions() {
            let key = format!(r"HKCU\Software\Classes\Applications\zipnest.exe\SupportedTypes\.{ext}");
            assert_eq!(find_set(&ops, &key, None), Some(""), "missing SupportedTypes for .{ext}");
        }
    }

    #[test]
    fn assoc_registers_capabilities_so_windows_lists_us() {
        // `RegisteredApplications` + a Capabilities block is what puts ZipNest
        // in 设置 → 应用 → 默认应用, the only place a locked-out extension can
        // be handed back to us.
        let ops = assoc_ops(exe());
        assert_eq!(
            find_set(&ops, r"HKCU\Software\RegisteredApplications", Some("ZipNest")),
            Some(r"Software\ZipNest\Capabilities")
        );
        assert_eq!(
            find_set(&ops, r"HKCU\Software\ZipNest\Capabilities", None),
            Some("ZipNest")
        );
        assert_eq!(
            find_set(&ops, r"HKCU\Software\ZipNest\Capabilities\ApplicationName", None),
            Some("ZipNest")
        );
        for ext in supported_extensions() {
            let key = format!(r"HKCU\Software\ZipNest\Capabilities\FileAssociations\.{ext}");
            assert_eq!(
                find_set(&ops, &key, None),
                Some(prog_id(ext).as_str()),
                "capability missing for .{ext}"
            );
        }
    }

    #[test]
    fn assoc_removals_drop_the_application_and_capability_keys() {
        let removals = assoc_removals();
        for key in [
            r"HKCU\Software\Classes\Applications\zipnest.exe",
            r"HKCU\Software\ZipNest",
        ] {
            assert!(
                removals.iter().any(|o| matches!(o, RegOp::DeleteKey { key: k } if k == key)),
                "removal missing for {key}"
            );
        }
        assert!(removals.iter().any(|o| matches!(
            o,
            RegOp::DeleteValue { key, name }
                if key == r"HKCU\Software\RegisteredApplications" && name == "ZipNest"
        )));
    }

    #[test]
    fn removals_never_touch_another_program() {
        // Every op must be scoped to a key this app owns: uninstalling must
        // never clear a ProgrID the user picked, or another archiver's entry.
        let removals = assoc_removals();
        for op in &removals {
            let key = match op {
                RegOp::SetValue { key, .. }
                | RegOp::DeleteKey { key }
                | RegOp::DeleteValue { key, .. }
                | RegOp::DeleteValueIfEquals { key, .. } => key,
            };
            let owned = key.contains(r"\ZipNest")
                || key.contains(r"\ZipNest.")
                || key.contains(r"\Applications")
                || key.starts_with(r"HKCU\Software\Classes\.")
                || key == r"HKCU\Software\RegisteredApplications";
            assert!(owned, "removal reaches outside our keys: {key}");
        }
    }

    fn probe_with(choice: &'static str, exts: &'static [&'static str]) -> impl AssocProbe {
        struct Probe(&'static str, &'static [&'static str]);
        impl AssocProbe for Probe {
            fn user_choice_progid(&self, ext: &str) -> Option<String> {
                self.1.contains(&ext).then(|| self.0.to_string())
            }
            fn classes_default(&self, ext: &str) -> Option<String> {
                Some(format!("ZipNest.{ext}"))
            }
        }
        Probe(choice, exts)
    }

    #[test]
    fn the_per_extension_table_tells_ours_from_someone_elses() {
        // Registered everywhere; Windows has locked .zip and .rar to Bandizip.
        let probe = probe_with("Bandizip.zip", &["zip", "rar"]);
        let states = assoc_states(&probe);
        assert_eq!(states.len(), supported_extensions().len(), "one row per extension");
        let zip = states.iter().find(|s| s.ext == "zip").unwrap();
        assert!(zip.registered, "our Classes value is still in place");
        assert!(!zip.ours(), "but Windows will not use it");
        assert_eq!(zip.blocked_by.as_deref(), Some("Bandizip.zip"));
        // A row nobody else claimed is simply ours.
        let seven = states.iter().find(|s| s.ext == "7z").unwrap();
        assert!(seven.ours() && !seven.needs_user_choice());
    }

    #[test]
    fn a_row_with_no_registration_is_not_ours_even_when_unclaimed() {
        // "Not blocked" is not the same as "ours": with the integration switched
        // off there is no Classes value, and the table has to say so.
        struct Nothing;
        impl AssocProbe for Nothing {
            fn user_choice_progid(&self, _ext: &str) -> Option<String> {
                None
            }
            fn classes_default(&self, _ext: &str) -> Option<String> {
                None
            }
        }
        let states = assoc_states(&Nothing);
        assert!(states.iter().all(|s| !s.registered && !s.ours()));
        assert!(states.iter().all(|s| !s.needs_user_choice()));
    }

    #[test]
    fn a_subset_registration_only_touches_the_ticked_extensions() {
        // The whole point of per-extension ticks: .zip yes, .rar untouched.
        let ops = assoc_ops_for(exe(), &["zip"]);
        assert!(ops.iter().any(|o| matches!(
            o,
            RegOp::SetValue { key, name: None, value, .. }
                if key == r"HKCU\Software\Classes\.zip" && value == "ZipNest.zip"
        )));
        assert!(
            !ops.iter().any(|o| matches!(o, RegOp::SetValue { key, .. } if key == r"HKCU\Software\Classes\.rar")),
            "an unticked extension must not be claimed"
        );
        // ... while the capabilities list still mentions all nine, so the user
        // can find ZipNest in "默认应用" for any of them.
        for ext in supported_extensions() {
            let key = format!(r"HKCU\Software\ZipNest\Capabilities\FileAssociations\.{ext}");
            assert!(ops.iter().any(|o| matches!(o, RegOp::SetValue { key: k, .. } if k == &key)));
        }
    }

    #[test]
    fn user_choice_blocks_only_someone_elses_handler() {
        // No choice at all: our Classes default wins, nothing is blocked.
        assert!(!user_choice_blocks("zip", None));
        // Our own ProgID: no conflict, whatever the casing.
        assert!(!user_choice_blocks("zip", Some("ZipNest.zip")));
        assert!(!user_choice_blocks("zip", Some("zipnest.ZIP")));
        // Windows' built-in zip folder, or any other archiver: we lose.
        assert!(user_choice_blocks("zip", Some("CompressedFolder")));
        assert!(user_choice_blocks("7z", Some("7-Zip.7z")));
        // A choice recorded for a *different* extension is irrelevant.
        assert!(!user_choice_blocks("rar", None));
    }

    /// The shell query answers for built-in handlers too, but a built-in is
    /// not a competing user choice: there is nothing for the takeover button
    /// to fix, so it must not become a permanently blocked row.
    #[test]
    fn only_a_recorded_choice_is_classified_by_the_shell_verdict() {
        assert_eq!(shell_choice(None, Some("Msi.Package".to_string())), None);
        assert_eq!(shell_choice(None, Some("CABFolder".to_string())), None);
        assert_eq!(shell_choice(None, None), None);
        // A recorded choice is reported as what the shell actually resolves.
        assert_eq!(
            shell_choice(Some("Old.app".to_string()), Some("Other.app".to_string())).as_deref(),
            Some("Other.app")
        );
        // If the query cannot answer, the record itself is the best evidence.
        assert_eq!(
            shell_choice(Some("ZipNest.zip".to_string()), None).as_deref(),
            Some("ZipNest.zip")
        );
        // "Unknown" is the shell's name for "no handler", not an app.
        assert_eq!(
            shell_choice(Some("ZipNest.zip".to_string()), Some("Unknown".to_string())).as_deref(),
            Some("ZipNest.zip")
        );
    }

    #[test]
    fn blocked_extensions_reports_the_locked_out_ones() {
        let probe = probe_with("Bandizip.zip", &["zip", "rar"]);
        assert_eq!(blocked_extensions(&probe), vec!["zip".to_string(), "rar".to_string()]);

        let none = probe_with("ZipNest.zip", &[]);
        assert!(blocked_extensions(&none).is_empty());

        // Our own ProgIDs everywhere: a fully claimed machine reports nothing.
        let ours = probe_with("ZipNest.7z", &["7z"]);
        assert!(!blocked_extensions(&ours).contains(&"7z".to_string()));
    }

    #[test]
    fn the_user_choice_key_is_the_documented_one() {
        assert_eq!(
            user_choice_key("zip"),
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.zip\UserChoice"
        );
    }

    #[test]
    fn real_registry_probe_classifies_the_environment_consistently() {
        // Smoke test against the machine's real state. On a machine with no
        // `UserChoice` for these extensions it reports nothing; the point is
        // that the live probe and the pure classifier never disagree.
        let probe = WindowsRegistry;
        let blocked = blocked_extensions(&probe);
        for ext in supported_extensions() {
            let got = probe.user_choice_progid(ext);
            assert_eq!(
                blocked.contains(&ext.to_string()),
                user_choice_blocks(ext, got.as_deref()),
                "probe and classifier disagree for .{ext}"
            );
        }
    }

    /// The real takeover, against the live registry, on a scratch extension so
    /// nothing the user cares about is involved.
    ///
    /// #[ignore]d because it writes HKCU; run it by hand when touching the
    /// takeover path:
    ///
    /// ```text
    /// cargo test -p zipnest-ipc -- --ignored --nocapture claim_takes_over
    /// ```
    ///
    /// It exercises the exact sequence the product uses: delete whatever
    /// `UserChoice` exists, recreate it with our ProgId, derive the hash from the
    /// key's own last-write time, and then confirm Windows holds what we wrote.
    #[test]
    #[ignore = "writes HKCU; run by hand"]
    fn claim_takes_over_a_scratch_extension() {
        let ext = "znprobe";
        let prog = super::prog_id(ext);
        let foreign = "Foreign.znprobe";
        // The product registers the ProgID before claiming it (Settings and
        // the installer both do); the shell cannot resolve a claim for a
        // ProgID that has no Classes registration and would answer "Unknown".
        let command = r#""C:\Program Files\ZipNest\ZipNest.exe" "%1""#.to_string();
        let mut register = Vec::new();
        for pid in [prog.as_str(), foreign] {
            register.push(RegOp::set(
                format!(r"HKCU\Software\Classes\{pid}"),
                None,
                format!("ZipNest {ext} archive"),
            ));
            register.push(RegOp::set(
                format!(r"HKCU\Software\Classes\{pid}\shell\open\command"),
                None,
                command.clone(),
            ));
        }
        register.push(RegOp::set(
            format!(r"HKCU\Software\Classes\.{ext}"),
            None,
            foreign.to_string(),
        ));
        super::WindowsRegistry.run(&register).expect("register");
        assert_eq!(
            crate::user_choice::effective_prog_id(ext).as_deref(),
            Some(foreign)
        );

        // Claim for a foreign ProgID first, then for ours: the shell verdict
        // must change inside this same process, or the post-write check is
        // reading a stale cache and would lie in the product.
        let foreign_hash = crate::user_choice::claim_default(ext, foreign).expect("foreign claim");
        println!("  foreign hash: {foreign_hash}");
        assert_eq!(
            crate::user_choice::effective_prog_id(ext).as_deref(),
            Some(foreign)
        );

        let hash = crate::user_choice::claim_default(ext, &prog).expect("claim");
        println!("  hash: {hash}");
        // The claim is confirmed by what the shell resolves, not by our
        // read-back of the store we wrote.
        assert_eq!(
            crate::user_choice::effective_prog_id(ext).as_deref(),
            Some(prog.as_str())
        );
        assert_eq!(
            crate::user_choice::recorded_handler(ext).as_deref(),
            Some(prog.as_str())
        );

        crate::user_choice::release_default(ext, &prog).expect("release");
        assert!(crate::user_choice::recorded_handler(ext).is_none());

        let cleanup = vec![
            RegOp::DeleteValueIfEquals {
                key: format!(r"HKCU\Software\Classes\.{ext}"),
                name: None,
                expect: prog.clone(),
            },
            RegOp::DeleteKey {
                key: format!(r"HKCU\Software\Classes\{prog}"),
            },
            RegOp::DeleteKey {
                key: format!(r"HKCU\Software\Classes\{foreign}"),
            },
        ];
        super::WindowsRegistry.run(&cleanup).expect("unregister");
    }
}
#[cfg(test)]
mod one_click_verb_tests {
    use super::*;

    fn exe() -> &'static std::path::Path {
        std::path::Path::new(r"C:\Program Files\ZipNest\ZipNest.exe")
    }

    fn find_set<'a>(ops: &'a [RegOp], key: &str, name: Option<&str>) -> Option<&'a str> {
        ops.iter().find_map(|op| match op {
            RegOp::SetValue { key: k, name: n, value, .. } if k == key && n.as_deref() == name => {
                Some(value.as_str())
            }
            _ => None,
        })
    }

    /// 两个免对话框解压动词各自带着自己的命令行开关；漏掉开关会退化成"打开
    /// 对话框"，用户点一下却什么也没发生。
    #[test]
    fn the_file_menu_carries_the_one_click_unpack_verbs() {
        let ops = file_menu_ops(exe());
        let base = r"HKCU\Software\Classes\*\shell\ZipNest";
        assert_eq!(
            find_set(&ops, &format!(r"{base}\shell\extract_here\command"), None),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --extract-here "%1""#)
        );
        assert_eq!(
            find_set(&ops, &format!(r"{base}\shell\extract_here"), Some("MUIVerb")),
            Some("解压到当前文件夹")
        );
        assert_eq!(
            find_set(&ops, &format!(r"{base}\shell\extract_to_subdir\command"), None),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --extract-to-subdir "%1""#)
        );
        // Every path-taking verb opts into multi-select, or Explorer launches
        // one process per file and a ten-file selection opens ten windows.
        assert_eq!(
            find_set(&ops, base, Some("MultiSelectModel")),
            Some("Player")
        );
    }

    /// 文件夹的「添加到 <文件夹名>.zip」只出现在文件夹上，不出现桌面背景
    /// （背景没有名字可用来命名输出文件）。
    #[test]
    fn the_folder_menu_offers_a_one_click_zip() {
        let dir = directory_menu_ops(exe());
        assert_eq!(
            find_set(
                &dir,
                r"HKCU\Software\Classes\Directory\shell\ZipNest\shell\add_here\command",
                None
            ),
            Some(r#""C:\Program Files\ZipNest\ZipNest.exe" --add-here "%1""#)
        );
        let bg = background_menu_ops(exe());
        assert!(
            !bg.iter().any(|o| matches!(o, RegOp::SetValue { key, .. } if key.contains("add_here"))),
            "the desktop background has no folder name to pack into"
        );
    }
}
