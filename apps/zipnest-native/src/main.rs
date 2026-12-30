//! ZipNest native UI (egui). Same-process calls into `zipnest-ipc`; no webview.
//! Windows GUI subsystem: no console window pops up during normal use.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod i18n;
mod single_instance;
mod theme;
mod window_icon;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use eframe::egui;
use std::sync::{Arc, Mutex};
use zipnest_ipc::{CreateRequest, EntryDto, IpcService, SettingsPatch, ShellOptions};

const DESIGN_WIDTH: f32 = 1000.0;

/// Smallest window that still shows the toolbar without its controls colliding.
///
/// Below this the two right-hand clusters (打开/新建/开始解压 and 设置/EN) ran
/// out of room and the archive name was painted straight through them. The
/// list itself would survive a narrower window; the chrome around it does not.
const MIN_WIDTH: f32 = 720.0;
const MIN_HEIGHT: f32 = 420.0;

/// 任务成功后状态栏那行提示停留多久。三秒够读完一句"完成"，又不会一直
/// 占着状态栏。失败仍然走错误对话框，用户自己关。
const NOTICE_TTL: std::time::Duration = std::time::Duration::from_secs(3);

/// 结果窗口里逐条列出的行数上限（没进包的链接）。再多就一行「还有 N 项」，
/// 因为一个装满 junction 的目录能有上万条，全画出来只会让窗口卡住。
const SKIPPED_LIST_MAX: usize = 200;

/// The same floor in the units the viewport asks for.
///
/// `MIN_WIDTH` is in *logical* points — the size the UI actually lays out in —
/// while `ViewportBuilder::with_min_inner_size` is in native points. At 200%
/// zoom those differ by 2×, so a fixed floor let the window shrink until the
/// zoomed toolbar no longer fitted and 设置 / 加密 were cut off again. Scaling
/// the floor by the zoom is what keeps the promise at every zoom level.
///
/// Capped to the desktop: at 200% zoom the scaled floor is 1440×840, which no
/// longer fits a 1366-wide laptop screen, and a floor larger than the screen
/// would make the window impossible to resize or even to see whole. On such a
/// screen the toolbar itself is the thing that has to give — see `toolbar`.
fn min_inner_size(zoom: f32) -> egui::Vec2 {
    let zoom = zoom.clamp(1.0, 2.0);
    let want = egui::vec2(MIN_WIDTH, MIN_HEIGHT) * zoom;
    let (_, _, vw, vh) = virtual_screen_bounds();
    let dpi = system_dpi_scale().max(0.5);
    egui::vec2(
        want.x.min(vw as f32 / dpi - 40.0).max(320.0),
        want.y.min(vh as f32 / dpi - 80.0).max(240.0),
    )
}

// Windows: CREATE_NO_WINDOW — spawn helpers (e.g. the updater installer)
// without any console flash.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Bounds of the whole virtual desktop `(x, y, width, height)`. Every monitor
/// counts, so a window parked on a second screen is still accepted, while one
/// that ends up past the right or bottom edge is not.
#[cfg(windows)]
fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    #[link(name = "user32")]
    extern "system" {
        fn GetSystemMetrics(index: i32) -> i32;
    }
    // SM_XVIRTUALSCREEN / SM_YVIRTUALSCREEN / SM_CXVIRTUALSCREEN /
    // SM_CYVIRTUALSCREEN.
    unsafe {
        (
            GetSystemMetrics(76),
            GetSystemMetrics(77),
            GetSystemMetrics(78),
            GetSystemMetrics(79),
        )
    }
}

#[cfg(not(windows))]
fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    (0, 0, 1920, 1080)
}

/// Format an archive timestamp (Unix ms, UTC) the way Explorer shows it:
/// local time, minute precision. Windows does the DST-aware conversion, so no
/// date library is needed.
fn format_mtime_local(ms_since_epoch: u64) -> Option<String> {
    #[cfg(windows)]
    {
        // FILETIME counts 100ns ticks from 1601-01-01.
        const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn FileTimeToLocalFileTime(ft: *const FileTime, out: *mut FileTime) -> i32;
            fn FileTimeToSystemTime(ft: *const FileTime, out: *mut SystemTime) -> i32;
        }

        let ticks = ms_since_epoch
            .checked_mul(10_000)?
            .checked_add(EPOCH_DIFF_100NS)?;
        let utc = FileTime {
            low: ticks as u32,
            high: (ticks >> 32) as u32,
        };
        let mut local = FileTime { low: 0, high: 0 };
        if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
            return None;
        }
        let mut st = SystemTime::default();
        if unsafe { FileTimeToSystemTime(&local, &mut st) } == 0 {
            return None;
        }
        Some(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            st.year, st.month, st.day, st.hour, st.minute
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = ms_since_epoch;
        None
    }
}

// --- auto-update ---
// Single source of truth: the workspace version in the root Cargo.toml, which
// packaging/check-versions.ps1 compares against the installer, the MSIX manifest,
// the README and the CHANGELOG. It used to be a hand-typed literal here, and it
// sat at 0.4.0 for ten releases.
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The release page, kept as the last-resort escape hatch. A user whose browser
/// already has a working proxy is better served in five seconds there than by
/// waiting on a mirror chain that keeps failing.
const RELEASES_PAGE: &str = "https://github.com/CN6/zipnest/releases/latest";
/// `User-Agent` for every update request. Derived from [`CURRENT_VERSION`] on
/// purpose: a hand-typed string here sat at `0.4.0` for ten releases, and
/// `packaging\check-versions.ps1` fails the build if a literal comes back.
static UPDATE_UA: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("ZipNest-Updater/{CURRENT_VERSION}"));

/// How long an automatic check stays fresh.
///
/// A check costs one request against whatever the mirror's quota is, and it runs
/// on every launch by default — 6 h turns "one per launch" into at most four a
/// day on a machine that is always open. Manual checks ignore this.
const AUTO_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

#[derive(Clone, Default)]
enum UpdateState {
    #[default]
    Idle,
    Checking,
    /// A newer release exists. `in_app` is false when the installed version is
    /// older than the manifest's `min_version`, in which case only the browser
    /// path is offered.
    Found {
        version: String,
        notes: String,
        size: u64,
        in_app: bool,
    },
    Downloading {
        done: u64,
        total: u64,
        /// 1-based index of the source being tried, for "第 2 个源" in the text.
        source: usize,
    },
    /// Downloaded and hashed; waiting for the user to press 立即更新.
    Ready {
        path: String,
        version: String,
        /// SHA-256 taken from the signed manifest. The watcher re-checks it
        /// immediately before elevating: the download verified the file, but
        /// the watcher then waits for the app to exit and for the UAC answer,
        /// and the path could be replaced in that window.
        sha256: String,
    },
    /// The installer is being started (the process may already be gone).
    Installing,
    /// A one-shot message shown after a restart that followed an install
    /// attempt, so the user learns whether it actually worked.
    Notice(String),
    Failed(String),
}

/// Shared between the UI thread and the worker threads.
#[derive(Default)]
struct UpdateShared {
    state: UpdateState,
    /// Set while a download is running; the worker polls it.
    cancel: Arc<zipnest_update::download::CancelFlag>,
    /// Last check attempt, for [`AUTO_CHECK_INTERVAL`]. Recorded even when the
    /// check failed, so an offline machine does not retry on every launch.
    last_check: Option<std::time::Instant>,
    /// Identifies the check currently allowed to publish a result.
    check_generation: u64,
    /// Set when a download finishes: the next frame installs without waiting
    /// for a click. One-shot — every failure path clears it, so a refused UAC
    /// prompt or a busy file never turns into an install loop.
    auto_install: bool,
}

type UpdateHandle = Arc<Mutex<UpdateShared>>;


/// Whether this frame should start the install without waiting for a click.
///
/// Consumes the flag on the way out, so the automated install happens exactly
/// once per download: if the UAC prompt is declined or the files turn out to be
/// busy, the user sees the failure and decides whether to try again. A retry
/// loop nobody asked for is worse than one extra click.
fn take_auto_install(shared: &mut UpdateShared, present: bool, busy: bool) -> bool {
    if !shared.auto_install || !present || busy {
        return false;
    }
    shared.auto_install = false;
    true
}

/// Re-offer an installer that was downloaded and verified in an earlier session.
///
/// Returns `true` when `Ready` was restored, which suppresses the startup check:
/// the newer release is already here.
///
/// Three things have to still hold, and each one is cheap to check: the record
/// parses, the file it names exists, and that file still hashes to what the
/// signed manifest said. A record that fails any of them is deleted — otherwise
/// every launch would re-check a file that is not coming back, and the "ready"
/// flag would keep a stale directory alive in [`clean_stale`].
///
/// The record itself is plain JSON in `%LOCALAPPDATA%`, writable by anything
/// running as this user, so it proves nothing on its own: a crafted record
/// pointing at any exe would otherwise be shown as "downloaded and verified"
/// and elevated on one click. The digest is therefore re-checked against the
/// signed manifest on disk (fetched from the same mirrors the app trusts for
/// updates — an attacker who can replace that manifest could equally replace
/// the app). No manifest, no manifest entry for this version, or a digest that
/// does not match means the record is dropped and the normal check runs.
fn restore_ready_install(update: &UpdateHandle) -> bool {
    let Some(record) = zipnest_update::install::read_ready() else {
        return false;
    };
    // A pending-install notice owns the screen on this launch: it is the answer
    // to "did the update actually work?" and must not be replaced by "ready to
    // install" before the user has read it. The record survives, so the next
    // launch offers the retry.
    if !matches!(update.lock().unwrap().state, UpdateState::Idle) {
        return false;
    }
    let path = record.path();
    let intact = path.is_file()
        && zipnest_update::verify::sha256_file(&path)
            .map(|got| got.eq_ignore_ascii_case(&record.sha256))
            .unwrap_or(false);
    if !intact {
        zipnest_update::install::clear_ready();
        return false;
    }
    // An installer for a version that is no longer newer (the user updated by
    // hand in the meantime) is spent; do not offer it again.
    if !zipnest_update::version::is_newer(CURRENT_VERSION, &record.version) {
        zipnest_update::install::clear_ready();
        return false;
    }
    // The record has to agree with the signed manifest the download verified
    // against: same version, same installer digest. That manifest copy is
    // stored beside the record (raw bytes + detached signature) and re-verified
    // here against the Ed25519 key compiled into this exe, offline — a record
    // an attacker wrote cannot name their own exe, and startup never waits on
    // the network. Missing or tampered manifest copy means the record proves
    // nothing: drop it; the normal check runs and a re-download reuses the
    // already-verified file without fetching it again.
    let signed = zipnest_update::install::read_signed_manifest().and_then(|(bytes, sig)| {
        zipnest_update::verify::verify_manifest(&bytes, &sig).ok()?;
        let manifest = zipnest_update::manifest::Manifest::parse(&bytes).ok()?;
        if manifest.version != record.version {
            return None;
        }
        manifest
            .installer()
            .filter(|a| a.sha256.eq_ignore_ascii_case(&record.sha256))
            .map(|_| ())
    });
    if signed.is_none() {
        zipnest_update::install::clear_ready();
        return false;
    }
    update.lock().unwrap().state = UpdateState::Ready {
        path: path.to_string_lossy().to_string(),
        version: record.version,
        sha256: record.sha256,
    };
    // Deliberately *not* auto-installing here. A restored record can be the
    // leftovers of an install that already failed (UAC declined, files busy);
    // installing again on every launch would be a retry loop the user never
    // asked for. The dialog offers 立即安装, one click.
    true
}

/// Hand a URL (web page, or `mailto:`) to whatever Windows has registered for
/// it. `start` needs the empty "" title argument before a quoted URL.
fn open_shell_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// Show a folder in Explorer.
fn open_path_in_explorer(path: &str) {
    #[cfg(windows)]
    {
        // Explorer reads `D:/a/b` as an invalid location and opens its default
        // folder (文档) instead. Everything the app builds is native already;
        // a path typed into the extract dialog by hand may still use `/`.
        let path = path.replace('/', "\\");
        let _ = std::process::Command::new("explorer")
            .arg(path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

/// The folder holding `path`, with native `\` separators.
///
/// The folder is later shown in Explorer, and Explorer ignores a location
/// written with `/` — so filesystem destinations must keep the native form.
fn parent_dir_native(path: &str) -> String {
    let p = path.replace('\\', "/");
    match p.rfind('/') {
        // `C:/a.zip` → `C:` is drive-relative ("current directory on C:"), not
        // an absolute path; keep the root separator so `C:\a.zip` yields `C:\`.
        Some(0) => p[..1].to_string(),
        Some(i) => {
            let dir = p[..i].replace('/', "\\");
            if dir.len() == 2 && dir.as_bytes()[1] == b':' {
                format!("{dir}\\")
            } else {
                dir
            }
        }
        None => String::new(),
    }
}

/// `dir\name` with the folder normalised to `\` separators. A trailing
/// separator on `dir` is dropped first so the join never doubles it.
fn join_native(dir: &str, name: &str) -> String {
    let dir = dir.replace('/', "\\");
    let dir = dir.trim_end_matches('\\');
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}\\{name}")
    }
}

/// The default destination for extracting `archive_path`: a folder beside the
/// archive named after it, or under `custom_dir` when the user configured a
/// default extract root. Always a native `\` path, since it is what the result
/// window hands to Explorer.
fn default_extract_dest_for(archive_path: &str, custom_dir: &str) -> String {
    let custom = custom_dir.trim();
    let dir = if custom.is_empty() {
        parent_dir_native(archive_path)
    } else {
        custom.trim_end_matches(['/', '\\']).replace('/', "\\")
    };
    let stem = std::path::Path::new(archive_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if stem.is_empty() {
        dir
    } else {
        join_native(&dir, stem)
    }
}

/// Hand a file to whatever Windows has registered for its type — the same
/// thing a double-click in Explorer does.
///
/// `explorer <path>` is not that: given a file it opens the *containing
/// folder* instead of the file, which is why a double-clicked entry looked
/// like it did nothing. `ShellExecuteW` is the shell's own "open" verb, so it
/// honours the user's file associations, and it takes a wide string, so a
/// path with `&` or spaces needs no quoting.
fn open_with_default_app(path: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                op: *const u16,
                file: *const u16,
                params: *const u16,
                dir: *const u16,
                show: i32,
            ) -> isize;
        }
        /// `SW_SHOWNORMAL`.
        const SW_SHOWNORMAL: i32 = 1;
        let wide = |s: &str| -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        let op = wide("open");
        let file = wide(path);
        // Safe: two NUL-terminated buffers that outlive the call, and a null
        // parent window, which is what "no owner" means for the shell.
        unsafe {
            ShellExecuteW(
                0,
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

/// Where feedback goes. Kept as two halves so the Settings dialog can show it
/// with the `@` broken up (`… @ …`): the joined address only ever exists at
/// runtime and inside the `mailto:` link, so a static scan of the exe does not
/// find a ready-made `user@domain` string to scrape.
///
/// Changing the channel is this one line: put the new mailbox in
/// [`FEEDBACK_EMAIL_USER`] / [`FEEDBACK_EMAIL_DOMAIN`]. It must be a mailbox the
/// maintainer actually reads — see the address checks in `feedback_tests`.
const FEEDBACK_EMAIL_USER: &str = "zipnest";
const FEEDBACK_EMAIL_DOMAIN: &str = "foxmail.com";

fn feedback_email() -> String {
    format!("{FEEDBACK_EMAIL_USER}@{FEEDBACK_EMAIL_DOMAIN}")
}

/// `Windows 10.0.26100 (x64)`. The build number is what identifies a Windows
/// version — the marketing name lies (Windows 11 reports 10.0) — and
/// `RtlGetVersion` is used because `GetVersionExW` has been deprecated and
/// reports a fixed 6.2 since Windows 8.1.
#[cfg(windows)]
fn windows_version_string() -> String {
    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform_id: u32,
        csd: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }

    let arch = arch_label();
    let mut info = OsVersionInfoW {
        size: std::mem::size_of::<OsVersionInfoW>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform_id: 0,
        csd: [0; 128],
    };
    if unsafe { RtlGetVersion(&mut info) } == 0 {
        format!(
            "Windows {}.{}.{} ({arch})",
            info.major, info.minor, info.build
        )
    } else {
        format!("Windows (build unknown) ({arch})")
    }
}

#[cfg(not(windows))]
fn windows_version_string() -> String {
    format!("{} ({})", std::env::consts::OS, arch_label())
}

fn arch_label() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        other => other,
    }
}

/// Hard cap for the command-line modes (`--register-integration`,
/// `--unregister-shell`).
///
/// The uninstaller runs `--unregister-shell` through `nsExec::ExecToLog`, which
/// blocks until this process exits (and the installer did the same until the
/// stuck-install report). Anything that wedged the process would therefore hang
/// the installer with nothing on screen to explain it. The real work is a
/// handful of registry writes, so a deadline costs nothing. Detached, so a
/// normal exit never waits for it.
fn cap_cli_runtime() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(20));
        eprintln!("ZipNest: command-line mode did not finish within 20s, exiting");
        // Non-zero: the uninstaller waits on `--unregister-shell` and treats
        // exit code 0 as "cleanup succeeded". A wedged run must not read as
        // success, or the files get deleted while the registry still points
        // at the removed ProgIDs.
        std::process::exit(1);
    });
}

/// Which integration to apply when somebody asks for it.
///
/// Split out from the registry work because it is the part that is easy to get
/// wrong, and it carries the whole "is a fresh install the default?" answer:
///
/// - never claimed before (`integration_applied == false`): claim everything,
///   whatever the two flags happen to hold. On a fresh profile they default to
///   true, and an old settings file's `false` was the *old* default rather than
///   a decision — honouring it is exactly how v0.4.7 machines stayed unclaimed.
/// - decision already recorded: apply that decision. `force` (the installer's
///   `--register-integration`) re-applies it, so a lost registration comes back
///   on reinstall; without `force` (a normal launch) nothing is touched, so a
///   deliberate opt-out is never undone.
fn integration_plan(settings: &zipnest_ipc::Settings, force: bool) -> Option<ShellOptions> {
    if !force && settings.integration_applied {
        return None;
    }
    Some(if settings.integration_applied {
        ShellOptions {
            associate: settings.associate,
            context_menu: settings.context_menu,
            // The user's per-extension ticks; the default is all nine.
            extensions: settings.assoc_extensions.clone(),
        }
    } else {
        // Never claimed before: everything we ship a handler for.
        ShellOptions {
            associate: true,
            context_menu: true,
            extensions: zipnest_ipc::shell::default_claim_extensions()
                .iter()
                .map(|e| (*e).to_string())
                .collect(),
        }
    })
}

/// Claim the Explorer integration, then take the archive formats over as the
/// default handler. Called by `--register-integration` (the installer runs it
/// right after copying the files, `force = true`) and by the first UI launch
/// (`force = false`, which also covers the portable zip).
///
/// The takeover is what finally makes a fresh install the default extractor:
/// writing our `ProgId` into `HKCU\Software\Classes` is not enough once Windows
/// has recorded somebody else's handler for `.zip`, so
/// [`zipnest_ipc::user_choice::claim_all`] replaces that record with a valid one.
fn apply_integration(
    svc: &IpcService,
    force: bool,
) -> Option<zipnest_ipc::shell::ShellRegisterResult> {
    let settings = svc.settings_get().ok()?;
    let opts = integration_plan(&settings, force)?;
    let exe = std::env::current_exe().unwrap_or_default();
    let result = svc
        .shell_register(
            &exe,
            opts.clone(),
            &zipnest_ipc::shell::WindowsRegistry,
            &zipnest_ipc::shell::WindowsRegistry,
        )
        .ok()?;
    if opts.associate && result.associate {
        // Only when the Classes registration actually succeeded: claiming a
        // UserChoice that points at a ProgID the registry does not hold would
        // leave double-click with nothing to run.
        claim_default_formats(&opts.extensions);
    }
    Some(result)
}

/// The extensions a [`ShellOptions`] actually claims: the user's ticked set,
/// normalised against the formats that may be claimed as default.
///
/// An **empty** list is empty — "nothing ticked" is a real state the Settings
/// grid can produce, and it must mean "claim nothing". Treating `[]` as "all"
/// here is what made unticking every format still take all 33 of them over.
/// The "everything" default is passed explicitly by [`integration_plan`]'s
/// fresh-profile branch, never inferred from emptiness.
fn claimed_extensions(list: &[String]) -> Vec<String> {
    zipnest_ipc::shell::normalise_extensions(list)
}

/// Make ZipNest the default handler for every claimed archive format.
///
/// Returns the extensions that could not be taken over. Kept separate from
/// [`apply_integration`] so the Settings button can run exactly the same work
/// and report it.
fn claim_default_formats(list: &[String]) -> Vec<String> {
    let exts = claimed_extensions(list);
    zipnest_ipc::user_choice::claim_all(exts.iter().map(String::as_str))
        .into_iter()
        .map(|(ext, reason)| {
            eprintln!("ZipNest: could not take over .{ext}: {reason}");
            ext
        })
        .collect()
}

/// Look for a newer release.
///
/// `manual` marks the Settings/toolbar button. Only that path may show a state:
/// the automatic check on startup runs **silently** and touches nothing the
/// user can see unless a genuinely newer release exists. `Checking` used to be
/// set unconditionally, so every launch flashed an "正在检查更新" window even
/// when there was nothing to report, and a failed check (no network) popped an
/// error dialog nobody asked for. The background thread therefore leaves the
/// state alone while it works, and only writes `Found`; "no update" and "the
/// request failed" are both non-events on that path. A manual check that finds
/// no newer version instead writes a one-shot `Notice`, so the user gets the
/// explicit "you're up to date" feedback they asked for.
///
/// What changed in v0.5.0: the release is discovered from a **signed static
/// manifest** rather than `api.github.com`, whose unauthenticated budget is 60
/// requests per hour per IP — shared with every other GitHub user behind a
/// Chinese carrier NAT, so a startup check can fail with 403 for reasons that
/// have nothing to do with the firewall. See
/// `crates/zipnest-update/src/manifest.rs`. The silent path is unchanged, and now
/// also respects [`AUTO_CHECK_INTERVAL`].
fn no_update_state(manual: bool, lang: &str) -> Option<UpdateState> {
    manual.then(|| UpdateState::Notice(i18n::tr(lang, "update.latest")))
}

/// Reserve an update-check generation before starting its worker.
fn claim_update_check(
    shared: &mut UpdateShared,
    manual: bool,
    interval: Option<std::time::Duration>,
) -> Option<u64> {
    if !manual
        && shared
            .last_check
            .is_some_and(|t| t.elapsed() < interval.unwrap_or(AUTO_CHECK_INTERVAL))
    {
        return None;
    }
    if !matches!(shared.state, UpdateState::Idle) {
        return None;
    }
    shared.check_generation = shared.check_generation.wrapping_add(1);
    if manual {
        shared.state = UpdateState::Checking;
    }
    Some(shared.check_generation)
}

/// Whether a worker still owns the state it is allowed to publish into.
fn can_publish_check(shared: &UpdateShared, generation: u64, manual: bool) -> bool {
    shared.check_generation == generation
        && if manual {
            matches!(shared.state, UpdateState::Checking)
        } else {
            matches!(shared.state, UpdateState::Idle)
        }
}

/// Spawn the background work for a manual or automatic update check.
fn spawn_update_check(
    update: UpdateHandle,
    manual: bool,
    interval: Option<std::time::Duration>,
    lang: String,
    repaint: egui::Context,
) {
    let generation = {
        let mut g = update.lock().unwrap();
        // Claim the idle state before spawning so two quick clicks cannot start
        // overlapping manual checks. Automatic checks remain visually silent,
        // but they still own a generation so a manual result cannot be hidden
        // by an older automatic worker.
        let Some(generation) = claim_update_check(&mut g, manual, interval) else {
            return;
        };
        generation
    };
    if manual {
        // The guard must be released before waking the UI: the repaint handler
        // runs on the UI thread and would block on this same mutex otherwise.
        repaint.request_repaint();
    }
    std::thread::spawn(move || {
        let agent = zipnest_update::manifest_agent();
        let result = zipnest_update::check(&agent, UPDATE_UA.as_str(), CURRENT_VERSION, &lang);
        let mut g = update.lock().unwrap();
        g.last_check = Some(std::time::Instant::now());
        // A worker may finish after its dialog was dismissed or after a newer
        // check claimed the handle. Only the still-current worker may publish,
        // and a manual result must still have its Checking dialog on screen.
        let can_publish = can_publish_check(&g, generation, manual);
        let mut changed = false;
        match result {
            // An automatic check may write `Found` only if nothing has happened
            // since it started: its fetch can take most of a minute, and the
            // user may have run a manual check and started a download in the
            // meantime. Overwriting that with a stale `Found` hid the progress
            // dialog for up to STALL_TIMEOUT.
            Ok(Some(offer)) if can_publish => {
                let notes = offer.notes(&lang).to_string();
                // A portable copy cannot be updated in place: installing would
                // put a second copy in Program Files while the user keeps
                // launching the old exe. `start_install` refuses too, but by
                // then the whole installer has been downloaded — on exactly the
                // slow connection this feature exists for. Ask here instead.
                let portable = std::env::current_exe()
                    .map(|exe| {
                        matches!(
                            zipnest_update::install::detect(&exe),
                            zipnest_update::install::InstallMode::Portable
                        )
                    })
                    .unwrap_or(true);
                g.state = UpdateState::Found {
                    version: offer.version,
                    notes,
                    size: offer.installer_size,
                    in_app: offer.in_app_install && !portable,
                };
                changed = true;
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                if can_publish {
                    if let Some(state) = no_update_state(manual, &lang) {
                        g.state = state;
                        changed = true;
                    }
                }
            }
            Err(e) => {
                if can_publish && manual {
                    g.state = UpdateState::Failed(e.message_key().to_string());
                    changed = true;
                }
            }
        }
        drop(g);
        // egui sleeps while the window is idle and only paints in response to
        // input. Writing `Found` from a worker thread without this call is why
        // the "new version" dialog used to sit invisible until the mouse moved.
        if changed {
            repaint.request_repaint();
        }
    });
}

#[cfg(test)]
mod update_check_tests {
    use super::{
        can_publish_check, claim_update_check, no_update_state, take_auto_install, UpdateShared,
        UpdateState,
    };

    /// A finished download installs itself, once. This is the whole point of
    /// the in-app path: download, verify, install — the only user action left
    /// is Windows' own elevation prompt.
    #[test]
    fn a_verified_download_installs_itself_exactly_once() {
        let mut shared = UpdateShared {
            auto_install: true,
            ..Default::default()
        };
        assert!(take_auto_install(&mut shared, true, false));
        assert!(!shared.auto_install, "the intent is consumed");
        // A second frame must not start a second install.
        assert!(!take_auto_install(&mut shared, true, false));
    }

    /// Everything that can go wrong before the installer starts keeps the user
    /// in control: a missing file, or a job that is still running, leaves the
    /// dialog up with a button instead of installing behind their back.
    #[test]
    fn a_job_or_a_missing_file_stops_the_automation() {
        let mut missing = UpdateShared {
            auto_install: true,
            ..Default::default()
        };
        assert!(!take_auto_install(&mut missing, false, false));
        assert!(missing.auto_install, "the intent survives until it can fire");

        let mut busy = UpdateShared {
            auto_install: true,
            ..Default::default()
        };
        assert!(!take_auto_install(&mut busy, true, true));
        assert!(busy.auto_install);
    }

    /// Closing the update dialog must not leave a pending install behind that
    /// fires later, unannounced.
    #[test]
    fn closing_a_download_cancels_the_automatic_install() {
        let mut shared = UpdateShared {
            auto_install: true,
            ..Default::default()
        };
        // What the Downloading arm does on close.
        shared.state = UpdateState::Idle;
        shared.auto_install = false;
        assert!(!take_auto_install(&mut shared, true, false));
    }

    #[test]
    fn automatic_no_update_is_silent() {
        assert!(no_update_state(false, "zh-CN").is_none());
        assert!(no_update_state(false, "en-US").is_none());
    }

    #[test]
    fn manual_no_update_shows_a_localized_notice() {
        let Some(UpdateState::Notice(text)) = no_update_state(true, "zh-CN") else {
            panic!("manual check should show a notice");
        };
        assert_eq!(text, "当前已是最新版本");

        let Some(UpdateState::Notice(text)) = no_update_state(true, "en-US") else {
            panic!("manual check should show a notice");
        };
        assert_eq!(text, "You're up to date");
    }

    #[test]
    fn a_manual_check_claims_idle_once() {
        let mut shared = UpdateShared::default();
        let first = claim_update_check(&mut shared, true, None);
        assert_eq!(first, Some(1));
        assert!(matches!(shared.state, UpdateState::Checking));
        assert_eq!(claim_update_check(&mut shared, true, None), None);
    }

    #[test]
    fn stale_or_dismissed_checks_cannot_publish() {
        let mut shared = UpdateShared::default();
        let automatic = claim_update_check(&mut shared, false, None).unwrap();
        let manual = claim_update_check(&mut shared, true, None).unwrap();
        assert!(!can_publish_check(&shared, automatic, false));
        assert!(can_publish_check(&shared, manual, true));

        shared.state = UpdateState::Idle;
        assert!(!can_publish_check(&shared, manual, true));
    }
}

/// Download the installer for `version`, verify it, and report through `update`.
///
/// Runs on its own thread. Every failure lands in `UpdateState::Failed` with an
/// i18n key, never with a raw English error string: `ureq`'s own text ("http
/// 403", "io: …") means nothing to a user.
fn spawn_update_download(update: UpdateHandle, version: String, repaint: egui::Context) {
    // Claim the download synchronously, on the UI thread, before the worker
    // touches the network:
    //
    // * The state moves to `Downloading` here, so the button that started this
    //   is gone by the time the frame ends. Otherwise a double-click spawned two
    //   workers that opened the same `.part` with `append(true)` and wrote
    //   interleaved bytes.
    // * The cancel flag is installed here too, and the worker only *reads* it.
    //   Previously the worker replaced it after its manifest re-fetch (up to
    //   ~80 s on a blocked line), so a cancel pressed in that window was wiped
    //   out and the download ran to completion against the user's wishes.
    let cancel = {
        let mut g = update.lock().unwrap();
        g.cancel = Arc::new(zipnest_update::download::CancelFlag::default());
        g.state = UpdateState::Downloading {
            done: 0,
            total: 0,
            source: 1,
        };
        Arc::clone(&g.cancel)
    };
    repaint.request_repaint();
    std::thread::spawn(move || {
        let cancelled = || cancel.is_cancelled();
        // Re-fetch the manifest to get the exact asset (size + hash) for this
        // version: a manifest that changed between the check and the download
        // must not be able to hand us a file the check never saw.
        let agent = zipnest_update::manifest_agent();
        let fetched = zipnest_update::fetch_manifest(&agent, UPDATE_UA.as_str());
        let (manifest, manifest_bytes, manifest_sig, _src) = match fetched {
            Ok(v) => v,
            Err(e) => {
                // Only report if the dialog that started this download is still
                // the one on screen (not closed, not replaced by another job).
                let mut g = update.lock().unwrap();
                if matches!(g.state, UpdateState::Downloading { .. }) && Arc::ptr_eq(&g.cancel, &cancel) {
                    g.state = UpdateState::Failed(e.message_key().to_string());
                }
                drop(g);
                repaint.request_repaint();
                return;
            }
        };
        let mismatch = zipnest_update::version::is_newer(&version, &manifest.version)
            || manifest.version != version;
        let asset = if mismatch {
            None
        } else {
            manifest.installer().cloned()
        };
        let Some(asset) = asset else {
            let mut g = update.lock().unwrap();
            if matches!(g.state, UpdateState::Downloading { .. }) && Arc::ptr_eq(&g.cancel, &cancel) {
                g.state = UpdateState::Failed("update.error.manifest".to_string());
            }
            drop(g);
            repaint.request_repaint();
            return;
        };
        let urls = zipnest_update::source::installer_sources(&version, &asset.name, None);
        let dir = zipnest_update::install::updates_dir(&version);
        {
            // Now that the real size is known, fill it in. Still `Downloading`,
            // so an early cancel cannot be overwritten here either.
            let mut g = update.lock().unwrap();
            if let UpdateState::Downloading { total, .. } = &mut g.state {
                *total = asset.size;
            }
        }
        let result = zipnest_update::download::download(
            &asset,
            &urls,
            &dir,
            |p| {
                let mut g = update.lock().unwrap();
                if let UpdateState::Downloading { done, total, source } = &mut g.state {
                    *done = p.done;
                    *total = p.total;
                    *source = p.source_index + 1;
                }
                drop(g);
                repaint.request_repaint();
            },
            cancelled,
        );
        // A cancel (or a state the user has since moved away from) wins: only
        // write the outcome if this download is still the thing on screen.
        let mut g = update.lock().unwrap();
        // Only the still-current download may write its outcome: a worker
        // whose dialog was closed and replaced by a new check or download must
        // not overwrite the newer state with its own late result.
        let still_current = matches!(g.state, UpdateState::Downloading { .. })
            && Arc::ptr_eq(&g.cancel, &cancel);
        if still_current {
            g.state = match result {
                Ok(path) => {
                    // Record it before showing 立即安装, not when the button is
                    // pressed: this is what lets a later launch — or a cleanup
                    // that runs before the user gets to the button — find the
                    // same file instead of reporting "找不到已下载的安装包".
                    let record = zipnest_update::install::ReadyInstall {
                        version: version.clone(),
                        file_name: path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default(),
                        sha256: asset.sha256.clone(),
                    };
                    if let Err(e) = zipnest_update::install::write_ready_with_manifest(
                        &record,
                        &manifest_bytes,
                        &manifest_sig,
                    ) {
                        eprintln!("ZipNest: update: could not record the verified installer: {e}");
                    }
                    UpdateState::Ready {
                        path: path.to_string_lossy().to_string(),
                        version,
                        sha256: asset.sha256.clone(),
                    }
                }
                Err(e) => UpdateState::Failed(e.message_key().to_string()),
            };
            // A file that verified is installed without another click; the
            // handoff handler in the Ready arm picks this up on the next frame.
            // A failure clears the intent, so nothing retries behind the user's
            // back.
            g.auto_install = matches!(g.state, UpdateState::Ready { .. });
        }
        drop(g);
        repaint.request_repaint();
    });
}

/// Hand the downloaded installer to the elevated installer via a detached
/// watcher, then quit.
///
/// The order matters and is not the obvious one:
///
/// 1. Copy this exe to `%LOCALAPPDATA%\ZipNest\updater\` and start it with
///    `--apply-update`. The copy is load-bearing — a watcher running from the
///    install directory would make the installer skip its own locked exe.
/// 2. Write the pending record, so the next launch can say what happened.
/// 3. **Quit.** In `/S` mode the installer's forced-close question is
///    pre-answered "no"; if ZipNest is still running after ten polite
///    `taskkill` attempts it aborts with exit code 2 and writes nothing.
fn start_install(
    update: UpdateHandle,
    setup: &str,
    version: &str,
    sha256: &str,
) -> Result<(), String> {
    let setup = std::path::PathBuf::from(setup);
    if !setup.is_file() {
        return Err("update.error.install".into());
    }
    // Only an install the NSIS installer made can be updated in place; a
    // portable copy would get a *second* install in Program Files while the
    // user keeps launching the portable exe at the old version.
    // Every failure below returns an i18n *key*: the dialog renders whatever
    // string lands in `UpdateState::Failed` through the translation table, so a
    // raw OS message ("... (os error 32)") would be shown verbatim in a Chinese
    // window. The OS text goes to stderr for a bug report instead.
    let exe = std::env::current_exe().map_err(|e| {
        eprintln!("ZipNest: update: current_exe failed: {e}");
        "update.error.install".to_string()
    })?;
    let install_dir = match zipnest_update::install::detect(&exe) {
        zipnest_update::install::InstallMode::Installed { install_dir } => install_dir,
        zipnest_update::install::InstallMode::Portable => {
            return Err("update.error.portable".into())
        }
    };
    let watcher = zipnest_update::install::stage_watcher().map_err(|e| {
        eprintln!("ZipNest: update: could not stage the watcher: {e}");
        "update.error.install".to_string()
    })?;
    zipnest_update::install::write_pending(&zipnest_update::install::PendingInstall {
        version: version.to_string(),
        exit_code: None,
        launch_error: None,
        sha256: Some(sha256.to_string()),
    })
    .map_err(|e| {
        eprintln!("ZipNest: update: could not write the pending record: {e}");
        "update.error.install".to_string()
    })?;
    let pid = std::process::id();
    let mut cmd = std::process::Command::new(&watcher);
    cmd.args([
        "--apply-update",
        "--parent-pid",
        &pid.to_string(),
        "--setup",
        &setup.to_string_lossy(),
        "--install-dir",
        &install_dir.to_string_lossy(),
        "--version",
        version,
        "--sha256",
        sha256,
    ]);
    #[cfg(windows)]
    {
        // DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB: the
        // watcher has to outlive this process, and must not die with a job
        // object this one may have been started under.
        cmd.creation_flags(0x0000_0008 | CREATE_NO_WINDOW | 0x0100_0000);
    }
    cmd.spawn().map_err(|e| {
        eprintln!("ZipNest: update: could not start the watcher: {e}");
        // Undo the record: an install that never started must not be reported
        // as "the installer did not finish" on the next launch.
        zipnest_update::install::clear_pending();
        // The file is still on disk and still verified, so the "ready" record
        // stays: the retry is one click, not a re-download.
        "update.error.install".to_string()
    })?;
    // The watcher decides the file's fate now: it re-checks the hash, elevates
    // it, and clears the "ready" record itself once the install actually
    // applied. Clearing it here would lose the retry after a failure such as
    // "files busy" — the next launch would have to download 5 MB again.
    update.lock().unwrap().state = UpdateState::Installing;
    Ok(())
}

/// The `--apply-update` mode: wait for the app to exit, run the installer
/// elevated, record the result, and start the app again.
///
/// This is the whole of the watcher. It runs from a copy of the exe in
/// `%LOCALAPPDATA%`, never from the install directory.
fn run_apply_update(args: &[String]) -> i32 {
    let get = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(pid), Some(setup), Some(dir), Some(version)) = (
        get("--parent-pid").and_then(|p| p.parse::<u32>().ok()),
        get("--setup"),
        get("--install-dir"),
        get("--version"),
    ) else {
        return 1;
    };
    // Taken from the signed manifest. Required: the watcher refuses to elevate
    // an installer it cannot re-hash against a digest it was given.
    let sha256 = get("--sha256");
    let setup = std::path::PathBuf::from(setup);
    let dir = std::path::PathBuf::from(dir);

    // The watcher is an ordinary exe any local process can start, so its
    // arguments are not trusted. Only a setup exe in the app's own download
    // cache, for the version requested, targeting the recorded install
    // directory, with a well-formed hash, may be elevated.
    let recorded = zipnest_update::install::recorded_install_dir();
    if let Err(e) =
        zipnest_update::install::validate_apply_request(&setup, &dir, &version, sha256.as_deref(), recorded.as_deref())
    {
        eprintln!("ZipNest: update: refusing --apply-update request: {e}");
        return 1;
    }
    let sha256 = sha256.expect("validated above");

    // The app is quitting right now; give it up to a minute. Waiting on the PID
    // (not on the exe path) matters: the installer is about to replace that path.
    zipnest_update::install::wait_for_process_exit(pid, std::time::Duration::from_secs(60));

    let mut record = zipnest_update::install::PendingInstall {
        version: version.clone(),
        exit_code: None,
        launch_error: None,
        sha256: Some(sha256.clone()),
    };
    match zipnest_update::install::launch_installer(&setup, &dir, &sha256) {
        Ok(zipnest_update::install::LaunchOutcome::Started) => {
            match zipnest_update::install::await_installer(std::time::Duration::from_secs(600)) {
                Ok(code) => record.exit_code = Some(code),
                Err(e) => record.launch_error = Some(e),
            }
        }
        // Declining the UAC prompt is a normal answer, not a failure to report
        // as broken: keep the download, say 已取消, and let one click retry.
        Ok(zipnest_update::install::LaunchOutcome::Cancelled) => {
            record.launch_error = Some("cancelled".into());
        }
        Ok(zipnest_update::install::LaunchOutcome::Failed(code)) => {
            record.launch_error = Some(format!("shell {code}"));
        }
        Err(e) => record.launch_error = Some(e),
    }
    let _ = zipnest_update::install::write_pending(&record);

    // The installer, if it ran to a successful end, has replaced the old build:
    // the downloaded setup and its "ready" record have done their job and must
    // not be offered again by the new version. Every other outcome keeps both,
    // so a retry — files busy, UAC declined, installer aborted — is one click
    // instead of a re-download.
    //
    // Exit code 4 (the app files were replaced, only the Win11 shell package
    // failed) is the exception to the exception: the notice tells the user to
    // run the installer once more to finish the context menu, so the setup
    // must still be there to run.
    let result = record
        .exit_code
        .map(zipnest_update::install::InstallResult::from_exit_code);
    let applied = result.is_some_and(|r| r.applied());
    let shell_only = result == Some(zipnest_update::install::InstallResult::ShellPackageOnly);
    if applied && !shell_only {
        // These two paths are the app's own download cache. A setup exe the
        // user saved from the releases page by hand is elsewhere and is never
        // touched.
        let _ = std::fs::remove_file(&setup);
        zipnest_update::install::clear_ready();
        // Every other downloaded installer is spent too: the running exe is
        // now the new version, so no code path will ever offer them again.
        // Without this, a machine that updates a dozen times keeps ~5 MB per
        // release under `%LOCALAPPDATA%\ZipNest\updates\`.
        zipnest_update::install::purge_updates();
    }

    // Start the app again either way. If the install failed, the old exe is
    // still what runs, and its own version check will offer the update again.
    let exe = dir.join("zipnest.exe");
    if exe.is_file() {
        zipnest_update::install::relaunch(&exe);
    }
    0
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum JobKind {
    /// The default: an extract started from the archive view.
    #[default]
    Extract,
    Create,
    /// CRC verification: same progress window, different wording, and success
    /// means "checked, all intact" rather than "files are on disk".
    Test,
    /// An in-place edit of the open archive (add files / remove entries).
    Update,
}

/// Whether the auto-close setting covers this kind of job.
///
/// The setting says 压缩或解压 / "create or extract", and the result window is
/// why: it is where the outcome and the destination are read. A test is
/// deliberately outside it — its verdict is exactly what the user looks at
/// before deciding whether to extract at all — and so is an in-place edit,
/// which leaves the user sitting in the archive view it just rewrote.
fn closes_window(kind: JobKind) -> bool {
    matches!(kind, JobKind::Extract | JobKind::Create)
}

/// The whole "close the window when the job ends" rule in one place, so every
/// clause has a test. [`closes_window`] holds the kind rule; the call site
/// comments why an incomplete create never closes.
fn should_close_when_done(
    auto_close: bool,
    kind: JobKind,
    ok: bool,
    cancelled: bool,
    incomplete: bool,
) -> bool {
    auto_close && (ok || cancelled) && !incomplete && closes_window(kind)
}

/// The label of the finished-job window's sole button.
///
/// A successful test says 完成 ("Done") because the click only acknowledges the
/// verdict and dismisses the window. Everything else says 关闭 ("Close"), the
/// long-standing wording; for create/extract with auto-close on that click also
/// ends the process. A *failed* test keeps 关闭 too — 完成 over a failed run
/// reads as "passed".
fn finished_button_label(kind: JobKind, ok: bool) -> &'static str {
    if kind == JobKind::Test && ok {
        "job.done"
    } else {
        "job.close"
    }
}

#[derive(Default, Clone)]
struct JobState {
    job_id: u64,
    /// What this job is; decides the success wording and whether a destination
    /// is worth showing.
    kind: JobKind,
    done_items: u64,
    total_items: u64,
    done_bytes: u64,
    total_bytes: u64,
    speed_bps: u64,
    eta_secs: u64,
    ok: bool,
    finished: bool,
    error_key: Option<String>,
    /// Entries the last job left alone because the user's own conflict policy
    /// said so (an existing file under "skip").
    skipped: u64,
    /// Entries written under a rewritten name. All of them are on disk.
    renamed: u64,
    /// Entries moved aside as `name (2).ext` because the destination already
    /// held the name. Also on disk; the *name* is the news.
    conflict_renamed: u64,
    /// 创建时被跳过、没有进包的链接数（符号链接 / 目录联接）。非 0 表示这个
    /// 压缩包不完整 —— 内容仍然可用，但用户必须看见少了什么。
    create_skipped: u64,
    /// This extract asked the IPC layer to remove its source on success.
    delete_archive: bool,
    /// Number of entries the last test run verified intact (`test_finished`).
    /// Only meaningful when `kind == JobKind::Test`.
    test_verified: u64,
    /// The wording this job's result window shows, chosen when the job
    /// finished. It is kept on the job rather than read from `App::notice`
    /// because that is a three-second status-bar toast: the window can outlive
    /// it, and once the toast expired every finished job fell back to a bare
    /// 完成 — a test in particular lost its whole point ("checked, N files
    /// intact"). `None` until the job ends.
    result_key: Option<String>,
    /// The entry the engine is on right now, shown under the progress bar.
    /// Empty until the first named report.
    current_path: String,
    title: String,
    /// Where this job writes. Shown next to the result so the user does not
    /// have to guess the folder the app picked for them.
    dest: String,
    /// The exact file this job wrote, when the caller knows it (one-click
    /// `添加到 <名>.zip` picks `name (2).zip` on a conflict). Shown in the
    /// result window instead of the bare folder; empty for extract/update.
    output_file: String,
}

impl JobState {
    /// `还剩 1 分 20 秒`, or empty while there is no honest estimate yet.
    ///
    /// The engine reports a rate; for the first moments of a job, and once it
    /// is all but done, the arithmetic divides by noise — so the estimate is
    /// suppressed at both ends rather than shown wrong.
    fn eta_text(&self, lang: &str) -> Option<String> {
        // Under 2% the rate is measured over a handful of milliseconds, so a
        // 300 MB archive can read "还剩 43 分钟" on work that takes ten
        // seconds. Suppress it until there is a real sample to divide by —
        // a wrong number is worse than none.
        if self.finished || self.eta_secs == 0 || self.total_bytes == 0 {
            return None;
        }
        if !(0.02..=0.995).contains(&self.pct()) {
            return None;
        }
        let secs = self.eta_secs;
        let text = if secs >= 3600 {
            format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
        } else if secs >= 60 {
            format!("{}m {}s", secs / 60, secs % 60)
        } else {
            format!("{secs}s")
        };
        Some(if lang == "en-US" {
            format!("{text} left")
        } else {
            format!("还剩 {text}")
        })
    }

    fn pct(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.done_bytes as f32 / self.total_bytes as f32).clamp(0.0, 1.0)
        } else if self.total_items > 0 {
            (self.done_items as f32 / self.total_items as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(include_bytes!("assets/icon.png")).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width: w,
        height: h,
    })
}

fn main() -> Result<(), eframe::Error> {
    // Launch intent from Explorer/CLI:
    //   zipnest.exe <archive>        → open that archive
    //   zipnest.exe --add <path>...  → open the create wizard pre-filled
    //
    // `args_os` + lossy conversion, not `args()`: a path that is not valid
    // Unicode (an unpaired surrogate in a file name) made `args()` panic, so
    // double-clicking such an archive crashed the process before a window
    // existed.
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // The detached updater copy waits for this process, elevates the NSIS
    // installer, records its exit code, and relaunches the installed exe. It
    // must be handled before single-instance claiming or a watcher would hand
    // its own command line to the already-running UI instead of doing work.
    if args.iter().skip(1).any(|a| a == "--apply-update") {
        let code = run_apply_update(&args);
        std::process::exit(code);
    }
    // `--unregister-shell` is what the uninstaller runs before deleting files:
    // it drops every HKCU integration this app ever wrote (context menus,
    // ProgIDs and the extension defaults we pointed at them) without starting
    // the UI. A failure is reported through the exit code.
    if args.iter().skip(1).any(|a| a == "--unregister-shell") {
        cap_cli_runtime();
        // Release the recorded defaults *first*, while the ProgIDs they point
        // at still exist: `release_default` reads the current handler to decide
        // whether it is ours to give back. Doing it after `assoc_removals` on
        // the same pass would still work (the ops are only applied below) but
        // ordering it first keeps the intent obvious.
        let unreleased = zipnest_ipc::shell::release_defaults();
        // Every op is applied on its own and failures are collected, not
        // short-circuited: `win32::apply` stops at the first hard error, and a
        // hardened machine that denies `*\shell\ZipNest` (a documented case)
        // would otherwise skip every later op — leaving the ProgID trees and
        // the extension defaults behind after the uninstaller deletes the exe,
        // which is exactly the dangling-ProgID bug this mode exists to prevent.
        // Associations go first; context menus last.
        let mut ops = zipnest_ipc::shell::assoc_removals();
        ops.extend(zipnest_ipc::shell::context_menu_removals());
        let mut cleaned = true;
        for op in &ops {
            if let Err(e) =
                zipnest_ipc::shell::ShellApplier::run(&zipnest_ipc::shell::WindowsRegistry, std::slice::from_ref(op))
            {
                eprintln!("ZipNest: shell cleanup step failed: {e}");
                cleaned = false;
            }
        }
        // A leftover `FileExts` record the user does not own is exactly the
        // dangling-ProgID bug this fixes, so surface it as a failure too.
        return if cleaned && unreleased.is_empty() {
            Ok(())
        } else {
            std::process::exit(1);
        };
    }
    let mut launch_open: Option<String> = None;
    let mut launch_add: Vec<String> = Vec::new();
    // Set by the "解压到…" context-menu verb: open the archive and bring the
    // extract dialog up with it, so the destination can be picked immediately.
    let mut launch_extract = false;
    // The three one-click verbs (A2). Each takes every path Explorer appends,
    // so the fields collect instead of keeping only the first.
    let mut launch_extract_here: Vec<String> = Vec::new();
    let mut launch_extract_subdir: Vec<String> = Vec::new();
    let mut launch_add_here: Vec<String> = Vec::new();
    // `--register-integration` is what the installer runs after copying the
    // files: it claims the archive extensions and the context menus, so a
    // machine where the app is never opened still has them. No UI starts.
    if args.iter().skip(1).any(|a| a == "--register-integration") {
        cap_cli_runtime();
        let svc = IpcService::new(
            Arc::new(|_: &str, _: serde_json::Value| {}),
            std::time::Duration::ZERO,
        );
        let already_applied = svc
            .settings_get()
            .map(|s| s.integration_applied)
            .unwrap_or(false);
        let applied = apply_integration(&svc, true);
        return if already_applied || applied.is_some() {
            Ok(())
        } else {
            eprintln!("ZipNest: shell integration registration failed");
            std::process::exit(1);
        };
    }
    {
        // Which flag the following paths belong to. `Open` is the default: a
        // bare path (double-click, "打开方式") shows the archive.
        #[derive(PartialEq, Clone, Copy)]
        enum Mode {
            Open,
            Add,
            ExtractHere,
            ExtractSubdir,
            AddHere,
        }
        let mut mode = Mode::Open;
        for a in args.iter().skip(1) {
            match a.as_str() {
                "--add" => {
                    mode = Mode::Add;
                    continue;
                }
                "--extract" => {
                    launch_extract = true;
                    continue;
                }
                "--extract-here" => {
                    mode = Mode::ExtractHere;
                    continue;
                }
                "--extract-to-subdir" => {
                    mode = Mode::ExtractSubdir;
                    continue;
                }
                "--add-here" => {
                    mode = Mode::AddHere;
                    continue;
                }
                _ => {}
            }
            // A file whose name starts with `-` is still a file: only the
            // known switches above are flags, everything else is checked
            // against the filesystem like any other argument. (Skipping every
            // `-`-prefixed argument silently dropped `-notes.zip`.)
            if !std::path::Path::new(a).exists() {
                continue;
            }
            // Resolve relative paths against *this* process's working
            // directory now. A request handed to the running window is acted on
            // there, and its working directory is somebody else's (the install
            // dir, System32) — a relative path would resolve against that.
            let resolved = std::fs::canonicalize(a)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| a.clone());
            let a = &resolved;
            match mode {
                Mode::Add => launch_add.push(a.clone()),
                Mode::ExtractHere => launch_extract_here.push(a.clone()),
                Mode::ExtractSubdir => launch_extract_subdir.push(a.clone()),
                Mode::AddHere => launch_add_here.push(a.clone()),
                Mode::Open => {
                    if launch_open.is_none() && std::path::Path::new(a).is_file() {
                        launch_open = Some(a.clone());
                    }
                }
            }
        }
    }
    // Single instance. Explorer starts a new process for every double-click and
    // every context-menu command, so without this a second right-click while a
    // window is open stacks a second window instead of reusing the first one.
    //
    // The running window is the reuse target — unless it is busy: while it is
    // extracting, a new request opens its own window instead of queueing behind
    // the job, so both can make progress. `--new-instance` opts out entirely.
    let force_new_instance = args.iter().any(|a| a == "--new-instance");
    let request = if !launch_extract_here.is_empty() {
        Some(single_instance::LaunchRequest::ExtractHere(
            launch_extract_here.clone(),
        ))
    } else if !launch_extract_subdir.is_empty() {
        Some(single_instance::LaunchRequest::ExtractToSubdir(
            launch_extract_subdir.clone(),
        ))
    } else if !launch_add_here.is_empty() {
        Some(single_instance::LaunchRequest::AddHere(launch_add_here.clone()))
    } else if let Some(path) = launch_open.clone() {
        Some(if launch_extract {
            single_instance::LaunchRequest::Extract(path)
        } else {
            single_instance::LaunchRequest::Open(path)
        })
    } else if launch_add.is_empty() {
        None
    } else {
        Some(single_instance::LaunchRequest::Add(launch_add.clone()))
    };
    let mut is_primary = false;
    if !force_new_instance {
        if single_instance::claim().is_none() {
            // Nothing to ask for (or the window is idle): hand it over and go.
            // A bare second launch only raises the window, busy or not.
            if request.is_none() || !single_instance::is_busy() {
                let _ = single_instance::enqueue(request.as_ref());
                single_instance::focus_existing();
                return Ok(());
            }
        } else {
            is_primary = true;
        }
    }
    // The window this process is about to open runs its own request itself.
    // This is the busy-primary case (the request was deliberately not
    // enqueued: the running window is busy) and `--new-instance`, and it is
    // the only place the one-click verbs (`--extract-here`, …) can be honoured
    // for a non-primary window — a new window never reads the single-instance
    // queue, so without this the request vanished and an empty window opened.
    let launch_request = request;
    // Read the settings once before the window exists: the saved geometry has
    // to be applied while the viewport is created, otherwise the window would
    // visibly jump on the first frame. `peek` is read-only on purpose: a
    // corrupt file must survive until the `SettingsStore` inside `App::init`
    // loads it, quarantines it and reports that it did — reading it through
    // `SettingsStore::new` here moved the file aside first, so the real store
    // saw "no file" and the corrupt-settings notice never showed.
    let saved = zipnest_ipc::settings::peek(&zipnest_ipc::settings::default_path());
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([DESIGN_WIDTH, 700.0])
        // Below this the toolbar's own controls start fighting for the same
        // pixels and the archive name was drawn straight through them. The
        // list itself would survive a narrower window, the chrome does not:
        // 打开/新建/开始解压 plus 设置/EN/支持我们 is already ~600 points wide.
        // Scaled by the saved zoom — see `min_inner_size`.
        .with_min_inner_size(min_inner_size(saved.ui_zoom as f32 / 100.0))
        .with_title(single_instance::WINDOW_TITLE)
        // Created hidden and shown on the first frame. A window that is shown
        // before its size is applied sits as a 16x16 square in the corner for a
        // moment, which reads as a flash before the real window appears.
        .with_visible(false);
    // Stored geometry is in physical pixels. `ViewportBuilder` wants logical
    // points, so divide by the monitor DPI scale — the same factor the saving
    // side multiplies by. Note that egui's viewport rects are native points:
    // the UI zoom does not enter them, so using `pixels_per_point()` on either
    // side scaled the stored value by the zoom factor as well, and the window
    // grew by that factor on every start until it walked off the screen.
    let dpi = system_dpi_scale();
    // The floor this launch will enforce. A geometry saved under a smaller one
    // (an older build, a lower zoom) must be raised to it here: Windows does not
    // re-check `min_inner_size` against a window that is created at its restored
    // size, so the saved 400×400 came back 400×400 and the zoomed toolbar was
    // still cut off.
    let floor = min_inner_size(saved.ui_zoom as f32 / 100.0);
    if let (Some(w), Some(h)) = (saved.window_width, saved.window_height) {
        viewport = viewport.with_inner_size([
            physical_to_logical(w as f32, dpi).max(floor.x),
            physical_to_logical(h as f32, dpi).max(floor.y),
        ]);
    }
    if let (Some(x), Some(y)) = (saved.window_x, saved.window_y) {
        // Only trust a position that lands the whole window inside the virtual
        // desktop (every monitor): a window restored off-screen looks exactly
        // like "the app does not start". Both sides are physical pixels, so they
        // compare directly with the screen metrics.
        let (vx, vy, vw, vh) = virtual_screen_bounds();
        let w = saved.window_width.unwrap_or(0) as i32;
        let h = saved.window_height.unwrap_or(0) as i32;
        if x >= vx - 8 && y >= vy - 8 && x + w <= vx + vw && y + h <= vy + vh {
            viewport = viewport.with_position([
                physical_to_logical(x as f32, dpi),
                physical_to_logical(y as f32, dpi),
            ]);
        }
    }
    // Restore a window that was left maximized; without this the window came
    // back at its old normal size every launch.

    // Same icon embedded in the exe via build.rs: window and taskbar then match
    // the Explorer icon and shortcuts.
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "ZipNest",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App::new(
                cc,
                launch_request,
                is_primary,
            )))
        }),
    )
}

/// What to do once a password has been typed in.
///
/// Opening an archive and extracting from one take the same password, but they
/// are different operations: the first has to run `open_archive` again, the
/// second has to start the extract job that was refused. Keeping the intent in
/// the prompt means the user types the password once and the retry happens
/// automatically, instead of having to walk back through the dialog they came
/// from.
enum PasswordThen {
    /// Re-open the archive the prompt is for.
    Open,
    /// The archive was opened by a one-click verb ("解压到当前文件夹"): once
    /// the password unlocks it, run that extract instead of merely showing it.
    QuickExtract { path: String, how: QuickExtract },
    /// Re-run an extract that was refused for lack of a password.
    Extract(ExtractRequest),
    /// Re-run an in-place edit that was refused for lack of a password.
    Update(UpdateRequest),
    /// Re-run a CRC test that was refused for lack of a password.
    Test(TestRequest),
}

/// One "test this archive" request, kept whole so a password refusal can replay
/// it without keeping the user's hands on the keyboard.
#[derive(Clone)]
struct TestRequest {
    archive_id: u64,
    /// Empty for "the whole archive", the entry paths otherwise.
    sources: Vec<String>,
}

/// One extract request, kept whole so it can be replayed.
///
/// A password refusal arrives either before the job starts or part-way into
/// it, and both need the same retry. Carrying the request itself — rather than
/// scattered fields — means the retry runs exactly what the user asked for.
#[derive(Clone)]
struct ExtractRequest {
    archive_id: u64,
    /// Empty for "the whole archive", the entry paths otherwise.
    sources: Vec<String>,
    dest: String,
    on_conflict: String,
    /// Delete the source only after the whole extraction succeeds.
    delete_archive: bool,
    /// Unpacking a double-clicked entry into a scratch folder, not a real
    /// extract: no dialog asked for a destination, so the result must not be
    /// reported as "extracted to <somewhere the user never chose>".
    silent: bool,
}

/// One in-place edit (add files / remove entries), kept whole so a password
/// refusal can replay it with the password the user typed.
#[derive(Clone)]
struct UpdateRequest {
    id: u64,
    add: Vec<String>,
    remove: Vec<String>,
}

/// A password prompt that is on screen right now.
struct PasswordPrompt {
    /// The archive the password belongs to, shown so the user knows which of
    /// several open archives is asking.
    path: String,
    /// What has been typed so far.
    text: String,
    /// A password was already refused, so the field starts empty and says so.
    retry: bool,
    /// Put the caret in the field on the first frame; cleared once done so
    /// typing is not stolen back on every repaint.
    focus: bool,
    then: PasswordThen,
}

/// The "what about files that already exist" question, waiting to be answered.
///
/// Every extraction goes through it: the answer decides what the engine does
/// with a name that is already taken, and it belongs to *this* run rather than
/// to a saved preference — the same user may want to replace a file here and
/// keep one there.
///
/// The request is kept whole — source selection, destination, "delete the
/// archive", and the password — so answering does not send the user back to
/// the extract dialog to fill it in again.
struct ConflictPrompt {
    req: ExtractRequest,
    password: Option<String>,
}

/// The "this run is bigger than your extract limit" question, asked before a
/// run whose selected entries already exceed [`Settings::extract_limit`].
///
/// Being asked *before* the first byte is the point: without it the run would
/// copy the limit's worth of data and then stop with an error (v0.6.1 on a
/// 74.8 GB archive hit the default 64 GiB after ~15 minutes of work). The
/// answer "remove limit and continue" persists `EXTRACT_LIMIT_UNLIMITED` so the
/// same run — and the next "解压到…" of the same archive — goes through.
struct QuotaPrompt {
    req: ExtractRequest,
    password: Option<String>,
    /// Uncompressed size of the selected entries (what will be written).
    need_bytes: u64,
    /// The limit in effect when the question was asked.
    limit_bytes: u64,
}

/// Human-readable size for dialogs and notices: bytes in the unit a user
/// thinks in (GB above 1 GiB, MB above 1 MiB, else KB).
fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        if bytes.is_multiple_of(1024 * 1024 * 1024) {
            format!("{} GB", bytes / (1024 * 1024 * 1024))
        } else {
            format!("{:.1} GB", b / GIB)
        }
    } else if b >= MIB {
        if bytes.is_multiple_of(1024 * 1024) {
            format!("{} MB", bytes / (1024 * 1024))
        } else {
            format!("{:.1} MB", b / MIB)
        }
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// The three answers the "files already exist" question offers, in the order
/// they are laid out next to Cancel (the row is right-to-left, so the first
/// entry sits closest to Cancel).
///
/// These are the engine's own policies, spelled exactly as `OnConflict` accepts
/// them. `"ask"` is deliberately absent: it is not a policy, and
/// `OnConflict::from_policy` reads anything unrecognised as **overwrite** — a
/// stray "ask" reaching the engine would replace files nobody agreed to
/// replace. That was the whole defect: a saved four-option setting whose "ask"
/// was answered by an unticked checkbox.
const CONFLICT_CHOICES: [(&str, &str); 3] = [
    ("rename", "conflict.rename"),
    ("skip", "conflict.skip"),
    ("overwrite", "conflict.overwrite"),
];

/// Which column the browser sorts by. There is no "unsorted": the engine's
/// order was the entry index, which looked arbitrary to a user.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Size,
    Mtime,
}

/// Compare two names the way a file manager does: case-insensitively, and with
/// digit runs compared as numbers, so `file2` sorts before `file10` and
/// `Chapter 9` before `Chapter 10`.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut a_chars = a.chars().peekable();
    let mut b_chars = b.chars().peekable();
    loop {
        match (a_chars.peek().copied(), b_chars.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a_ch), Some(b_ch)) => {
                if a_ch.is_ascii_digit() && b_ch.is_ascii_digit() {
                    let mut a_run = String::new();
                    while let Some(c) = a_chars.peek().copied() {
                        if !c.is_ascii_digit() {
                            break;
                        }
                        a_run.push(c);
                        a_chars.next();
                    }
                    let mut b_run = String::new();
                    while let Some(c) = b_chars.peek().copied() {
                        if !c.is_ascii_digit() {
                            break;
                        }
                        b_run.push(c);
                        b_chars.next();
                    }
                    // Leading zeros are padding, not magnitude: compare the
                    // stripped values numerically (longer = larger, then the
                    // digits themselves), and fall back to the raw length so
                    // "07" and "7" still order deterministically.
                    let a_val = a_run.trim_start_matches('0');
                    let b_val = b_run.trim_start_matches('0');
                    let ord = a_val
                        .len()
                        .cmp(&b_val.len())
                        .then_with(|| a_val.cmp(b_val))
                        .then_with(|| a_run.len().cmp(&b_run.len()));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    a_chars.next();
                    b_chars.next();
                    let ord = a_ch.to_ascii_lowercase().cmp(&b_ch.to_ascii_lowercase());
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
            }
        }
    }
}

/// Sort a directory listing in place. Directories always lead, as in Explorer
/// and 7-Zip; the chosen column only orders within each group.
fn sort_rows(rows: &mut [EntryDto], key: SortKey, ascending: bool) {
    rows.sort_by(|a, b| {
        let dirs_first = b.is_dir.cmp(&a.is_dir);
        if dirs_first != std::cmp::Ordering::Equal {
            return dirs_first;
        }
        let ord = match key {
            SortKey::Name => natural_cmp(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)),
            SortKey::Size => a.size.cmp(&b.size),
            // An entry the engine gave no timestamp for counts as the oldest,
            // so a directory full of them does not jump to the top.
            SortKey::Mtime => a.mtime_ms.unwrap_or(0).cmp(&b.mtime_ms.unwrap_or(0)),
        };
        if ascending {
            ord
        } else {
            ord.reverse()
        }
    });
}

/// 任务运行期间被挡下的视图切换，任务结束后补做。
enum PendingView {
    /// 翻到某个目录。
    Dir(String),
    /// 按搜索框里的当前内容重新过滤（词本身还在 `App::search` 里）。
    Search,
}

struct App {
    ctx: egui::Context,
    svc: Arc<IpcService>,
    settings: zipnest_ipc::Settings,
    /// Our own command line carried a request (open, extract, add, or one of
    /// the one-click verbs). Applied once on the first frames; consumed there.
    launch_request: Option<single_instance::LaunchRequest>,
    /// Archive a later launch asked for while a job was running; opened once
    /// the job lets go of the archive. The flag is the `--extract` intent, so a
    /// "解压到…" click that had to wait for a job still ends in the dialog.
    pending_open: Option<(String, bool)>,
    /// This window is the one later launches hand their requests to.
    is_primary: bool,
    /// Last published busy-marker state; `None` forces one write on becoming
    /// primary so a marker left by a crash cannot make us look busy.
    published_busy: Option<bool>,
    /// The window is created hidden; the first frame is what shows it.
    show_on_first_frame: bool,
    /// The window exists for a shell request rather than a user session; it is
    /// closed once its job is done when `settings.auto_close_after_job` is on.
    /// When to close after a finished job (short delay so the result is read).
    close_at: Option<std::time::Instant>,
    /// What kind of job ran last. A cancel clears `self.job` immediately, so
    /// the later `job_finished` event finds no job to ask — it needs this to
    /// decide whether the auto-close rule covers that run. Without it a
    /// cancelled *test* looked like the default `Extract` and the window quit.
    last_job_kind: JobKind,
    /// Next attempt to take the primary role once the current holder is gone.
    primary_retry_at: std::time::Instant,
    /// Last window geometry written to settings (size + position) and when, so
    /// dragging the window does not rewrite the settings file every frame.
    saved_geometry: Option<((u32, u32), (i32, i32))>,
    geometry_saved_at: Option<std::time::Instant>,

    archive: Option<zipnest_ipc::OpenArchiveResult>,
    archive_path: String,
    /// The password the open archive was unlocked with, when the user had to
    /// supply one. The service also keeps it for preview; this copy is what
    /// the extract dialog hands over so an encrypted archive extracts without
    /// asking twice.
    archive_password: Option<String>,
    /// The password prompt on screen, if any.
    password_prompt: Option<PasswordPrompt>,
    /// The "files already exist" question, when the saved policy is 询问 and
    /// the destination really has something in the way. `None` the rest of the
    /// time — including for an 询问 run with nothing to conflict with, which
    /// therefore starts without asking anything.
    conflict_prompt: Option<ConflictPrompt>,
    /// The "this run is over your extract limit" question, when it is on
    /// screen. Asked before a run whose size is already known to cross the
    /// limit; `None` otherwise.
    quota_prompt: Option<QuotaPrompt>,
    /// Last custom extract limit the user typed (MB), remembered across the
    /// 自定义/无限制 toggle so switching back does not lose their number.
    extract_limit_mb_cache: Option<u64>,
    /// The extract request the running or last job belongs to, so a password
    /// refused after the job started can be answered without losing what the
    /// user picked.
    last_extract: Option<ExtractRequest>,
    /// The in-place edit (add files / remove entries) the running or last
    /// job belongs to, so a password refusal can be answered and the edit
    /// replayed with the password the user typed.
    last_update: Option<UpdateRequest>,
    /// Set when a double-clicked entry is being unpacked so it can be handed to
    /// its own program: the entry path inside the archive. Consumed by the job
    /// result, which launches the file instead of drawing a progress window.
    open_after_extract: Option<String>,
    /// Scratch folder the last double-clicked entry was unpacked into. Removed
    /// when the next entry opens so per-session folders do not pile up.
    open_entry_dir: Option<String>,
    /// What the archive-wide filter box holds. Non-empty means `rows` is a
    /// search result, not the contents of `cwd`.
    search: String,
    /// 搜索框最后一次被敲字的时刻。输入停顿 150ms 才真正过滤一次，否则每敲一个
    /// 字都会把整份条目列表过一遍。
    search_typed_at: Option<std::time::Instant>,
    /// 有任务在跑时被挡下的那一次翻目录 / 搜索。任务一结束就补上，否则搜索框里
    /// 是新词、列表还是旧词的结果，用户只能再敲一次才看得到。
    pending_view: Option<PendingView>,
    cwd: String,
    rows: Vec<EntryDto>,
    selected: std::collections::HashSet<String>,
    /// Which column the list is sorted by and in which direction. Directories
    /// always lead; this only orders rows inside a group.
    sort_key: SortKey,
    sort_asc: bool,
    /// Row index the last plain or Ctrl click landed on, for Shift ranges. It
    /// indexes the *sorted* list, so sorting or navigating clears it.
    anchor: Option<usize>,
    /// Keyboard cursor: the row the arrow keys last landed on. Separate from
    /// [`Self::anchor`] on purpose — the anchor is where a Shift range started,
    /// the cursor is where focus is now, and Explorer keeps them apart too.
    /// `None` until the first key press, so mouse-only users never see a ring.
    cursor: Option<usize>,
    /// Draw the focus ring? True only while the keyboard is driving the list;
    /// any mouse click in the list turns it off, which is the "keyboard ring
    /// appears only after keyboard use" rule.
    keyboard_nav: bool,
    /// The row context menu that is on screen, if any. Rebuilt every frame so
    /// it survives the row scrolling out of the visible range.
    row_menu_click: Option<RowMenu>,
    /// An edit finished; reopen the archive on the next frame that has no job.
    reopen_after_update_pending: bool,
    /// Paths a one-click verb still has to process, drained as each job ends.
    /// Explorer passes every selected file to one command line, and the UI can
    /// only hold one archive open at a time, so multi-select becomes a queue.
    quick_extract_queue: Vec<(String, QuickExtract)>,
    quick_add_queue: Vec<String>,
    /// The "remove these entries?" confirmation, when it is on screen. Deleting
    /// from an archive is destructive and irreversible (the rewritten file
    /// replaces the original), so it always asks.
    confirm_remove: bool,
    /// The names the pending confirmation is about, captured when it opened so
    /// the question and the deletion cannot disagree (the selection can change
    /// under a repaint).
    confirm_remove_names: Vec<String>,
    /// Files the last extraction could not mark as downloaded (A5): the
    /// destination filesystem has no alternate data streams. Reported, not a
    /// failure — the files are all there.
    motw_unmarked: u64,
    /// The "files or folder?" chooser behind 添加文件… is on screen.
    add_files_choice: Option<bool>,
    error: Option<String>,
    /// The i18n key behind `error` (when the failure came from one), so the
    /// diagnostics report can name the key without the translated text or any
    /// path it may carry.
    error_key: Option<String>,
    notice: Option<String>,
    /// When the current notice should disappear on its own. Only success
    /// notices get one: an error lives in a dialog the user dismisses, while a
    /// "done" line that never leaves stops being information after a moment.
    notice_until: Option<std::time::Instant>,
    /// A finished job asked for a taskbar flash. Set by `poll_jobs` (a worker
    /// thread's event), sent as a viewport command by `logic` on the UI thread.
    flash_taskbar: bool,
    /// Backup path of a settings file that could not be parsed at startup, so
    /// the `settings.corrupt` notice can name it. `None` on a normal start.
    settings_backup: Option<String>,
    /// When the diagnostics report was last copied, so the Settings dialog can
    /// show a short "已复制" confirmation instead of a silent button.
    copied_at: Option<std::time::Instant>,
    lang: String,
    open_picker: bool,
    // jobs
    jobs: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    job: Option<JobState>,
    // dialogs
    show_extract: bool,
    extract_dest: String,
    extract_skipped: u64,
    /// `(name in the archive, name on disk)` for entries the last extraction
    /// had to rewrite so they could be written at all.
    renamed_entries: Vec<(String, String)>,
    /// `(name in the archive, name on disk)` for entries the run moved aside as
    /// `name (2).ext` because the destination already held the name. Separate
    /// from `renamed_entries` on purpose — the reason differs, and so does the
    /// sentence the user needs.
    conflict_renamed_entries: Vec<(String, String)>,
    /// 上一次创建时因为是指向别处的链接而没有进包的条目：`(路径, 是否目录)`。
    /// 由 `create_skipped` 事件填，与 `renamed_entries` 一样属于「那一次任务」，
    /// 新任务开始时清空。
    skipped_links: Vec<(String, bool)>,
    /// Extra lines under an error message: which entries failed and why. Kept
    /// apart from `error` so a failure dialog can list them.
    error_detail: Vec<String>,
    /// "Also delete the source archive" — a checkbox in the extract dialog, not
    /// a third button beside the primary action: a destructive action sitting
    /// next to the one the user meant to click is one slip away from data loss.
    delete_source: bool,
    show_create: bool,
    create_sources: Vec<String>,
    create_dest: String,
    create_format: String,
    create_level: String,
    create_method: String,
    create_password: String,
    /// Second entry of the same password. Typing an encrypted archive's key
    /// wrong is not recoverable — the data is on disk and nobody holds it — so
    /// the wizard asks twice before it starts.
    create_password_confirm: String,
    /// Set when 开始创建 was pressed on a destination that already exists: the
    /// replacement is irreversible, so it takes a second, explicit click.
    ///
    /// 分卷时被替换的是 `<dest>.001`、`.002`…，不带后缀的 `dest` 从不生成 ——
    /// 这道确认必须分开问，否则分卷覆盖别人的旧卷序列时一个字都不提示。
    create_confirm_overwrite: bool,
    /// 当前这道确认说的是哪个分卷序列：0 表示问的是不带后缀的那个文件，大于 0
    /// 表示问的是那串已有分卷，文案里的 N 就是提出问题时数到的卷数。存下来是
    /// 为了让文案与用户按下开始创建那一刻看到的情况一致。
    create_confirm_volumes: u32,
    /// 提出这道确认时 `create_dest` 是什么。目标框在确认框挂着时仍然可以用
    /// 「浏览…」改掉，换了位置 `create_confirm_volumes` 里的 N 就成了旧地方的
    /// 数字 —— 比对一下，不相同就撤掉问题，让用户在新位置再按一次。
    create_confirm_dest: String,
    create_encrypt_names: bool,
    create_volume: String,
    create_custom_volume: String,
    create_sfx: bool,
    show_settings: bool,
    /// The settings as they were when the Settings page opened. The page edits
    /// `self.settings` directly (every chip and checkbox binds to it), so this
    /// is what Cancel restores: without it a cancelled edit stayed in memory and
    /// was persisted by the next save.
    settings_snapshot: Option<zipnest_ipc::settings::Settings>,
    /// Per-extension state for the Settings status line (is Windows' recorded
    /// handler ours?), re-read whenever the page opens, after a save, and
    /// after a takeover.
    assoc_rows: Vec<zipnest_ipc::shell::AssocState>,
    show_donate: bool,
    /// A help hint the user clicked on: `(field label, explanation)`.
    help_popup: Option<(String, String)>,
    // assets
    qr_wechat: Option<egui::TextureHandle>,
    qr_alipay: Option<egui::TextureHandle>,
    /// Windows shell icons for the file list, keyed by [`shell_icon_key`]. A
    /// key the shell could not answer for is cached as `None` too, so the
    /// shell is asked at most once per key.
    icons: std::collections::HashMap<String, Option<egui::TextureHandle>>,
    /// Insertion order of `icons`, oldest first, so eviction can free the
    /// oldest texture instead of letting the cache grow without bound.
    icon_order: std::collections::VecDeque<String>,
    /// Listings already fetched for a directory of the open archive, keyed by
    /// the normalized directory. Every navigation used to rescan the whole
    /// entry list; walking back and forth into the same folder should not.
    /// Cleared when a different archive opens.
    dir_cache: std::collections::HashMap<String, Vec<EntryDto>>,
    /// Local-time text for an entry's modification time, keyed by the raw
    /// timestamp. Producing it costs two Win32 calls plus a `format!`, and a
    /// visible row is redrawn every frame, so the same timestamp was converted
    /// ~60 times a second for as long as the folder stayed on screen.
    mtime_cache: std::collections::HashMap<u64, String>,
    // auto-update
    update: UpdateHandle,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        launch_request: Option<single_instance::LaunchRequest>,
        is_primary: bool,
    ) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let mut app = Self::init(cc);
        app.launch_request = launch_request;
        app.is_primary = is_primary;
        app
    }

    fn init(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        let jobs: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Default::default();
        let emit_jobs = Arc::clone(&jobs);
        let repaint = cc.egui_ctx.clone();
        let svc = Arc::new(IpcService::new(
            Arc::new(move |name: &str, payload: serde_json::Value| {
                emit_jobs.lock().unwrap().push((name.to_string(), payload));
                // Events arrive from job worker threads. Wake the UI so progress
                // actually advances on screen (otherwise egui stays idle until
                // the user moves the mouse — looks like "no progress bar").
                repaint.request_repaint();
            }),
            std::time::Duration::from_millis(100),
        ));
        let settings = svc.settings_get().unwrap_or_default();
        // First launch on a machine that has never recorded an integration
        // decision: claim the archive handlers and the context menus now. On an
        // installed copy the installer already ran this, so in practice this
        // path is the portable zip. A failure (a locked-down machine) must not
        // stop the app from starting.
        let boot = apply_integration(&svc, false);
        let mut settings = settings;
        if let Some(r) = &boot {
            settings.associate = r.associate;
            settings.context_menu = r.context_menu;
            settings.integration_applied = true;
        }
        // The one launch that claimed the associations on a fresh profile.
        // `apply_integration` already records "this happened" in
        // `integration_applied`, so the notice needs no setting of its own.
        let first_run = boot.as_ref().is_some_and(|r| r.associate);
        let assoc_rows = zipnest_ipc::shell::assoc_states(&zipnest_ipc::shell::WindowsRegistry);
        // Theme: light, dark, or whatever the system is set to. Applied here
        // rather than next to install_fonts because it needs the settings.
        theme::apply_setting(&cc.egui_ctx, &settings.theme_mode);
        // Downloads live under %LOCALAPPDATA%\ZipNest\updates (not %TEMP%, which
        // Disk Cleanup empties under us and where a freshly downloaded exe is the
        // most-scanned file on the system). Nothing is kept unconditionally:
        // the version running now has no download worth keeping *because* it is
        // running, and after an update `updates/<new version>` holds the setup
        // that just ran.
        //
        // What must survive is decided by the two records:
        //   * a pending install (a watcher may be about to elevate its setup),
        //   * a verified, not-yet-installed download ("ready").
        // `clean_stale` additionally spares anything touched in the last hour,
        // which covers a download running in another process. Dropping the
        // directory of the running version is what makes repeated updates not
        // pile up ~5 MB per release.
        let pending_version = zipnest_update::install::read_pending().map(|p| p.version);
        let ready_version = zipnest_update::install::read_ready().map(|r| r.version);
        let mut keep: Vec<&str> = Vec::new();
        if let Some(v) = pending_version.as_deref() {
            keep.push(v);
        }
        if let Some(v) = ready_version.as_deref() {
            keep.push(v);
        }
        zipnest_update::install::clean_stale(&keep);
        let _ = std::fs::remove_file(std::env::temp_dir().join("zipnest-update-setup.exe"));
        // Fixed zoom from settings, applied ONCE at startup. Never re-zoom per
        // frame — that feedback loop made fullscreen flicker badly.
        cc.egui_ctx
            .set_zoom_factor(settings.ui_zoom.clamp(100, 200) as f32 / 100.0);
        // One wheel notch should travel three rows, like Explorer. egui turns a
        // native `LineDelta` notch into `Options::line_scroll_speed` points (40
        // by default, about 1.5 rows here), which is why the list crawled.
        // Raising that option instead of rescaling
        // `InputState::smooth_scroll_delta` leaves the ScrollArea, scrollbar
        // dragging, keyboard navigation and selection untouched, and it only
        // affects real notches: touchpad / high-resolution `Point` deltas are
        // already proportional and stay as they are.
        cc.egui_ctx.options_mut(|o| {
            o.input_options.line_scroll_speed = scroll_points_per_notch(Self::ROW_H)
        });
        let lang = match settings.language.as_str() {
            "zh-CN" => "zh-CN",
            "en-US" => "en-US",
            _ => i18n::os_language(),
        }
        .to_string();
        let qr_wechat = i18n::load_image(include_bytes!("assets/donate/wechat.jpg")).map(|img| {
            cc.egui_ctx
                .load_texture("wechat", img, egui::TextureOptions::NEAREST)
        });
        let qr_alipay = i18n::load_image(include_bytes!("assets/donate/alipay.jpg")).map(|img| {
            cc.egui_ctx
                .load_texture("alipay", img, egui::TextureOptions::NEAREST)
        });
        let update: UpdateHandle = Default::default();
        // An update install took this process down a moment ago and the watcher
        // started us again. Say whether it worked, once: the whole complaint
        // behind v0.3.3 was "it closed and the version never changed", and the
        // old flow had no way to tell the user what happened.
        if let Some(pending) = zipnest_update::install::read_pending() {
            let version = pending.version.clone();
            // A record with neither an exit code nor a launch error is the
            // marker `start_install` writes *before* the watcher runs: the
            // install has started and its outcome is not known yet. Reporting
            // that as "the installer did not finish" was a false failure for
            // anyone who reopened ZipNest while the UAC prompt was still up.
            // Leave the record alone; the watcher overwrites it with the result.
            // ...unless the record has been sitting there for longer than the
            // watcher could possibly need: then it was killed (reboot, Task
            // Manager), no result is coming, and the honest answer is "it did
            // not finish" rather than a progress message that never ends.
            let in_flight = pending.exit_code.is_none()
                && pending.launch_error.is_none()
                && zipnest_update::install::pending_age()
                    .is_some_and(|age| age < zipnest_update::install::PENDING_STALE);
            if in_flight {
                update.lock().unwrap().state = UpdateState::Notice(i18n::tr(
                    &lang,
                    "update.pending",
                ));
            } else {
                // Only report the attempt that belongs to *this* build: a record
                // written by a failed attempt still says the old version was not
                // replaced, and its message is the useful part.
                let (key, version) = match (pending.exit_code, pending.launch_error.as_deref()) {
                    (Some(code), _) => {
                        let result = zipnest_update::install::InstallResult::from_exit_code(code);
                        match result.message_key() {
                            Some(k) => (k.to_string(), version),
                            None => ("update.installed".to_string(), version),
                        }
                    }
                    (None, Some("cancelled")) => {
                        ("update.error.cancelled".to_string(), version)
                    }
                    (None, _) => ("update.failed.installer".to_string(), version),
                };
                // The key carries a {version} placeholder only for the success line.
                let text = i18n::tr(&lang, &key).replace("{version}", &version);
                update.lock().unwrap().state = UpdateState::Notice(text);
                zipnest_update::install::clear_pending();
            }
        }
        // Auto-check is user-controllable in Settings (on by default). It is
        // silent: no window, no spinner, no error dialog — only a real newer
        // release opens anything (see spawn_update_check).
        //
        // A verified installer from an earlier session takes precedence over a
        // new check: the user was already told it is downloaded, so re-offering
        // it is one click instead of a 5 MB re-download. A record whose file is
        // missing (cleaned out behind our back) or no longer hashes correctly is
        // dropped, and the normal check runs as usual.
        let restored = restore_ready_install(&update);
        if settings.auto_check_update && !restored {
            let check = Arc::clone(&update);
            // The result is written from a worker thread; egui sleeps while the
            // window is idle, so without this wake the "new version" dialog
            // would not appear until the user happened to move the mouse.
            let wake = ctx.clone();
            let check_lang = lang.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(1));
                spawn_update_check(check, false, None, check_lang, wake);
            });
        }
        // Wake the UI when a later launch leaves a request in the queue: egui
        // sleeps while the window is idle, so nothing would read it otherwise.
        {
            let wake = cc.egui_ctx.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(400));
                if single_instance::queue_has_items() {
                    wake.request_repaint();
                }
            });
        }
        // A settings file that could not be parsed has already been moved
        // aside by the store; say so once, with the path the old file went to.
        // Without this the app simply started with every preference reset and
        // no explanation of why. The file may also have been reset while the
        // backup could not be kept (no backup path): that is still a reset the
        // user has to hear about, so the notice keys on `corrupt_settings()`
        // itself, and the path is only substituted when there is one.
        let corrupt = svc.corrupt_settings();
        let settings_backup = corrupt
            .as_ref()
            .and_then(|c| c.backup.clone())
            .map(|p| p.display().to_string());
        let settings_corrupt = corrupt.is_some();
        // first frame. maximized_saved starts at the stored value so the first
        Self {
            ctx,
            svc,
            settings,
            launch_request: None,
            pending_open: None,
            is_primary: false,
            published_busy: None,
            show_on_first_frame: true,
            close_at: None,
            last_job_kind: JobKind::Extract,
            primary_retry_at: std::time::Instant::now(),
            saved_geometry: None,
            geometry_saved_at: None,

            archive: None,
            archive_path: String::new(),
            open_after_extract: None,
            open_entry_dir: None,
            search: String::new(),
            search_typed_at: None,
            pending_view: None,
            cwd: String::new(),
            rows: Vec::new(),
            archive_password: None,
            password_prompt: None,
            conflict_prompt: None,
            quota_prompt: None,
            extract_limit_mb_cache: None,
            last_extract: None,
            last_update: None,
            selected: Default::default(),
            sort_key: SortKey::Name,
            sort_asc: true,
            anchor: None,
            cursor: None,
            keyboard_nav: false,
            row_menu_click: None,
            reopen_after_update_pending: false,
            quick_extract_queue: Vec::new(),
            quick_add_queue: Vec::new(),
            confirm_remove: false,
            confirm_remove_names: Vec::new(),
            motw_unmarked: 0,
            add_files_choice: None,
            error: None,
            error_key: None,
            notice_until: None,
            flash_taskbar: false,
            notice: settings_corrupt
                .then(|| "settings.corrupt".to_string())
                .or_else(|| first_run.then(|| "first_run.default_set".to_string())),
            settings_backup,
            copied_at: None,
            lang,
            open_picker: false,
            jobs,
            job: None,
            show_extract: false,
            extract_dest: String::new(),
            extract_skipped: 0,
            renamed_entries: Vec::new(),
            conflict_renamed_entries: Vec::new(),
            skipped_links: Vec::new(),
            error_detail: Vec::new(),
            delete_source: false,
            show_create: false,
            create_sources: Vec::new(),
            create_dest: String::new(),
            create_format: "zip".into(),
            create_level: "normal".into(),
            create_method: "auto".into(),
            create_password: String::new(),
            create_password_confirm: String::new(),
            create_confirm_overwrite: false,
            create_confirm_volumes: 0,
            create_confirm_dest: String::new(),
            create_encrypt_names: false,
            create_volume: "off".into(),
            create_custom_volume: String::new(),
            create_sfx: false,
            show_settings: false,
            settings_snapshot: None,
            assoc_rows,
            show_donate: false,
            help_popup: None,
            qr_wechat,
            qr_alipay,
            icons: Default::default(),
            icon_order: Default::default(),
            dir_cache: Default::default(),
            mtime_cache: Default::default(),
            update,
        }
    }

    fn t(&self, key: &str) -> String {
        i18n::tr(&self.lang, key)
    }

    /// The text behind 设置 → 帮助与反馈. One source for the clipboard button and
    /// the mail body, so what a user sends is exactly what the button showed.
    ///
    /// Built by [`zipnest_ipc::diagnostics`], which is where the privacy rules
    /// live: version, OS build, the exe path with the account name masked, the
    /// integration flags, the engine state and the last error *key* — never a
    /// file name, an archive entry or anything else about the user's work.
    fn diagnostics_report(&self) -> String {
        zipnest_ipc::diagnostics::render(&zipnest_ipc::Diagnostics {
            version: CURRENT_VERSION.to_string(),
            os: windows_version_string(),
            exe: std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            profile_dir: std::env::var("USERPROFILE").ok(),
            engine_ok: zipnest_ipc::engine_available(),
            settings: self.settings.clone(),
            // The key, never the translated text: the text can carry a path or
            // an entry name (error windows embed them), which this report
            // promises never to contain.
            last_error: self
                .error_key
                .clone()
                .or_else(|| self.notice.clone().filter(|n| n.starts_with("error."))),
        })
    }

    /// Copy the report and open the user's mail client with it prefilled.
    ///
    /// The clipboard comes first on purpose: plenty of Windows installs have no
    /// mail client configured, in which case the `mailto:` does nothing at all —
    /// and the user still has the text ready to paste into webmail.
    fn send_feedback_mail(&mut self, ctx: &egui::Context) {
        let report = self.diagnostics_report();
        ctx.copy_text(report.clone());
        self.copied_at = Some(std::time::Instant::now());
        let subject = format!(
            "[ZipNest v{CURRENT_VERSION}] {}",
            self.t("settings.feedback.mail_subject")
        );
        open_shell_url(&zipnest_ipc::mailto_url(
            &feedback_email(),
            &subject,
            &report,
        ));
    }

    /// Status text for the last job. `job.ok_skipped` carries the count as
    /// `{count}`; native i18n has no interpolator, so it is substituted here.
    /// The one-line verdict for Settings -> Integration.
    ///
    /// Three states a user can be in, and each needs different words: we are not
    /// claiming anything (checkbox off), we are the default, or Windows has
    /// already given these extensions to another program and only the user can
    /// change that.
    /// What the takeover would have to fix: the formats Windows still records
    /// as somebody else's.
    fn assoc_status(&self) -> (&'static str, Option<String>) {
        if !self.settings.associate {
            return ("settings.shell.status_off", None);
        }
        // Only the formats this click would actually claim: a format the user
        // unticked (or an open-with-only one) cannot be fixed by the button, so
        // listing it here would leave a warning that never clears.
        let claimed = claimed_extensions(&self.settings.assoc_extensions);
        let blocked: Vec<String> = self
            .assoc_rows
            .iter()
            .filter(|row| claimed.iter().any(|ext| ext.eq_ignore_ascii_case(&row.ext)))
            .filter(|row| row.needs_user_choice())
            .map(|row| format!(".{}", row.ext))
            .collect();
        if blocked.is_empty() {
            return ("settings.shell.status_ours", None);
        }
        ("settings.shell.blocked", Some(blocked.join(" ")))
    }

    /// Re-read what Windows currently resolves, so the verdict above is never a
    /// stale guess (the user may have changed the default in Windows Settings
    /// while ZipNest was open).
    fn refresh_assoc_status(&mut self) {
        self.assoc_rows = zipnest_ipc::shell::assoc_states(&zipnest_ipc::shell::WindowsRegistry);
    }

    /// Take the archive formats over as the default handler, right now.
    ///
    /// This is the whole "one click to default" feature, and it needs no help
    /// from Windows Settings: the recorded handler lives in a `UserChoice` key
    /// that Windows denies *value writes* to but lets the owner delete, and the
    /// hash that protects it is derivable — see [`zipnest_ipc::user_choice`].
    /// So the work is quiet, instant, and cannot leave the user staring at a
    /// page wondering what to click.
    ///
    /// Windows still wins the long game: if the user later picks another
    /// archiver in "打开方式", that becomes the new default, and this button (or
    /// a reinstall) takes it back.
    fn force_default_now(&mut self) {
        let failed = claim_default_formats(&self.settings.assoc_extensions);
        self.refresh_assoc_status();
        self.notice = Some(if failed.is_empty() {
            "settings.shell.claim_ok".into()
        } else {
            "settings.shell.claim_partial".into()
        });
    }

    fn notice_text(&self) -> Option<String> {
        let key = self.notice.as_deref()?;
        Some(self.expand_result_key(key))
    }

    /// Render a result key with its `{count}` / `{path}` placeholders filled
    /// from the current job. Shared by the status-bar toast and the result
    /// window, which must say the same thing even after the toast is gone.
    fn expand_result_key(&self, key: &str) -> String {
        let mut text = self.t(key);
        if key == "job.ok_skipped" {
            let n = self.job.as_ref().map(|j| j.skipped).unwrap_or(0);
            text = text.replace("{count}", &n.to_string());
        }
        if key == "job.test.ok" {
            let n = self.job.as_ref().map(|j| j.test_verified).unwrap_or(0);
            text = text.replace("{count}", &n.to_string());
        }
        if key == "job.ok_conflict_renamed" {
            let n = self.job.as_ref().map(|j| j.conflict_renamed).unwrap_or(0);
            text = text.replace("{count}", &n.to_string());
        }
        if key == "job.ok_renamed" {
            let n = self.job.as_ref().map(|j| j.renamed).unwrap_or(0);
            text = text.replace("{count}", &n.to_string());
        }
        if key == "job.ok_create_skipped" {
            let n = self.job.as_ref().map(|j| j.create_skipped).unwrap_or(0);
            text = text.replace("{count}", &n.to_string());
        }
        if key == "settings.corrupt" {
            match self.settings_backup.clone() {
                Some(path) => text = text.replace("{path}", &path),
                // No backup path (the old file could not be moved aside): say
                // the file is unreadable and defaults are in use, without
                // pointing at a path that does not exist.
                None if self.lang == "zh-CN" => {
                    text = "设置文件读不出来，已按默认设置启动；原设置文件无法保留。".to_string();
                }
                None => {
                    text = "Your settings file could not be read, so ZipNest started with defaults. The old file could not be preserved.".to_string();
                }
            }
        }
        text
    }

    /// Attach an explanation to a field's help mark.
    ///
    /// The mark itself is drawn by `theme::field`, beside the caption. Hovering
    /// shows the text at once; clicking pins it in a small popup, because a
    /// hover-only hint silently does nothing for anyone who (as most people do)
    /// clicks the mark instead of hovering it.
    fn help_hint(&mut self, ui: &egui::Ui, mark: Option<egui::Response>, label: &str, text: &str) {
        let Some(mark) = mark else { return };
        let mark = mark.on_hover_ui(|ui| {
            ui.set_max_width(380.0);
            ui.label(text);
        });
        if mark.clicked() {
            self.help_popup = Some((label.to_string(), text.to_string()));
        }
        let _ = ui;
    }

    /// The clicked help hint, shown until it is closed.
    fn help_window(&mut self, ctx: &egui::Context) {
        let Some((label, text)) = self.help_popup.clone() else {
            return;
        };
        let title = format!("{} · {}", self.t("help.title"), label);
        let close_label = self.t("job.close");
        let mut open = true;
        egui::Window::new(title.clone())
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .open(&mut open)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, &title, Some(&self.t("job.close"))) {
                    self.help_popup = None;
                }
                ui.set_max_width(400.0);
                ui.label(text);
                ui.separator();
                if ui.button(close_label).clicked() {
                    self.help_popup = None;
                }
            });
        if !open {
            self.help_popup = None;
        }
    }

    /// Keep the output path sensible while the user has not chosen one: beside
    /// the first source, named after it. A path the user browsed for is never
    /// overwritten.
    fn refresh_default_dest(&mut self) {
        if self.create_dest.trim().is_empty() {
            if let Some(path) = default_archive_path(&self.create_sources, &self.create_format) {
                self.create_dest = path;
            }
        }
    }

    /// Drain job events emitted by the service into UI state.
    fn poll_jobs(&mut self) {
        let pending: Vec<_> = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for (name, payload) in pending {
            match name.as_str() {
                "job_progress" => {
                    // Events can trail in after the user cancelled (the job
                    // thread reports a last tick on its way out). Rebuilding a
                    // job from one would pop the window back up — and with
                    // `JobState::default()` it would look like an Extract,
                    // which is how a cancelled test could still quit the app.
                    // A report is only ever an update of a job that exists —
                    // and of the job it was emitted for: a tick from the job
                    // the user just cancelled must not drive the progress bar
                    // of the new job they started a moment later.
                    let Some(j) = self.job.as_mut() else { continue };
                    if let Some(event_id) = payload["job_id"].as_u64() {
                        if j.job_id != event_id {
                            continue;
                        }
                    }
                    j.done_items = payload["done_items"].as_u64().unwrap_or(0);
                    j.total_items = payload["total_items"].as_u64().unwrap_or(0);
                    j.done_bytes = payload["done_bytes"].as_u64().unwrap_or(0);
                    j.total_bytes = payload["total_bytes"].as_u64().unwrap_or(0);
                    j.speed_bps = payload["speed_bps"].as_u64().unwrap_or(0);
                    j.eta_secs = payload["eta_secs"].as_u64().unwrap_or(0);
                    if let Some(path) = payload["current_path"].as_str() {
                        if !path.is_empty() {
                            j.current_path = path.to_string();
                        }
                    }
                }
                "extract_skipped" => {
                    self.extract_skipped = payload["count"].as_u64().unwrap_or(0);
                }
                "extract_renamed" => {
                    // The entries are on disk under a different name. Keep the
                    // pairs so the job window can show exactly what changed.
                    let pairs: Vec<(String, String)> = payload["entries"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|e| {
                                    (
                                        e["from"].as_str().unwrap_or_default().to_string(),
                                        e["to"].as_str().unwrap_or_default().to_string(),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let count = payload["count"].as_u64().unwrap_or(0);
                    if let Some(j) = self.job.as_mut() {
                        j.renamed = count;
                    }
                    self.renamed_entries = pairs;
                }
                "archive_updated" => {
                    // The rewritten file replaced the one the UI is showing, so
                    // its listing is the old archive; reopen it once the job
                    // lets go of the mutex (handled in `logic`).
                    self.reopen_after_update_pending = true;
                }
                "extract_motw_unmarked" => {
                    // Files extracted without the "came from the internet" mark
                    // because the destination filesystem cannot hold one. Not a
                    // failure; worth one line in the result window.
                    self.motw_unmarked = payload["count"].as_u64().unwrap_or(0);
                }
                "extract_conflict_renamed" => {
                    // The destination already had these names; the files are
                    // on disk as `name (2).ext`. A one-click verb has no
                    // dialog to show that afterwards, so the result window
                    // must list them or the rename happened invisibly.
                    let pairs: Vec<(String, String)> = payload["entries"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|e| {
                                    (
                                        e["from"].as_str().unwrap_or_default().to_string(),
                                        e["to"].as_str().unwrap_or_default().to_string(),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let count = payload["count"].as_u64().unwrap_or(0);
                    if let Some(j) = self.job.as_mut() {
                        j.conflict_renamed = count;
                    }
                    self.conflict_renamed_entries = pairs;
                }
                "create_skipped" => {
                    // 符号链接 / 目录联接没有进包。和 `extract_renamed` 同一套
                    // 写法：整份列表留在这里，结果窗口逐条列出，条数另记一份供
                    // 文案用（列表可能被截断）。
                    let links: Vec<(String, bool)> = payload["entries"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|e| {
                                    (
                                        e["path"].as_str().unwrap_or_default().to_string(),
                                        e["is_dir"].as_bool().unwrap_or(false),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let count = payload["count"].as_u64().unwrap_or(0);
                    if let Some(j) = self.job.as_mut() {
                        j.create_skipped = count;
                    }
                    self.skipped_links = links;
                }
                "test_finished" => {
                    // A clean test run. The count is what the result window
                    // says instead of "extraction complete".
                    let verified = payload["verified"].as_u64().unwrap_or(0);
                    if let Some(j) = self.job.as_mut() {
                        j.test_verified = verified;
                    }
                }
                "extract_failed" => {
                    // Files are missing. Build the lines the error dialog shows:
                    // the OS's own words (when it had any) plus one line per
                    // entry with the reason it could not be written.
                    let mut lines: Vec<String> = Vec::new();
                    if let Some(d) = payload["detail"].as_str() {
                        if !d.trim().is_empty() {
                            lines.push(d.to_string());
                        }
                    }
                    for e in payload["entries"].as_array().into_iter().flatten() {
                        let path = e["path"].as_str().unwrap_or_default();
                        let reason = e["reason"].as_str().unwrap_or("error.io");
                        let reason_text = self.t(reason);
                        let detail = e["detail"].as_str().unwrap_or_default();
                        // The OS's own words go on their own line: "(被占用 /
                        // 无权限)" followed by "(os error 183)" reads badly.
                        lines.push(match (path.is_empty(), detail.trim().is_empty()) {
                            (true, true) => reason_text,
                            (true, false) => format!("{reason_text}\n    {detail}"),
                            (false, true) => format!("{path}    {reason_text}"),
                            (false, false) => format!("{path}    {reason_text}\n    {detail}"),
                        });
                    }
                    self.error_detail = lines;
                }
                "job_finished" => {
                    let ok = payload["ok"].as_bool().unwrap_or(false);
                    let err_key = payload["error_key"].as_str().map(|s| s.to_string());
                    // A job the user cancelled is still winding down for a
                    // moment, and its `job_finished` can land after a new job
                    // was already started. Marking that new job as finished-
                    // cancelled would freeze its progress bar and lose its
                    // cancel button while the work carries on in the
                    // background. Only the event for the job on screen may
                    // change it; a stale one (current job has a different id)
                    // is dropped.
                    if let (Some(event_id), Some(j)) = (payload["job_id"].as_u64(), self.job.as_ref()) {
                        if j.job_id != event_id {
                            continue;
                        }
                    }
                    let skipped = self.extract_skipped;
                    // A window the user dismissed is gone for good: a late
                    // cancel result must not pop it back up as a fresh
                    // "done" box. Only a job that is still on screen (or one
                    // this event itself creates, below) may be updated.
                    if let Some(j) = self.job.as_mut() {
                        j.ok = ok;
                        j.finished = true;
                        j.error_key = err_key.clone();
                        j.skipped = skipped;
                    }
                    let cancelled = !ok && err_key.as_deref() == Some("error.cancelled");
                    let delete_archive =
                        self.job.as_ref().map(|j| j.delete_archive).unwrap_or(false);
                    let archive_released = (ok && delete_archive)
                        || (!ok && err_key.as_deref() == Some("error.archive_delete"));
                    // The tab closes on success, on cancel, and on any real
                    // failure (the box is drawn and then left behind).
                    let silent = self
                        .last_extract
                        .as_ref()
                        .map(|r| r.silent)
                        .unwrap_or(false);
                    if ok && silent {
                        // A double-clicked entry was unpacked only so its own
                        // program could open it. There is nothing to report:
                        // hand the file over and leave no window behind.
                        let name = self.open_after_extract.take();
                        let dest = self
                            .job
                            .as_ref()
                            .map(|j| j.dest.clone())
                            .unwrap_or_default();
                        self.job = None;
                        self.notice = None;
                        self.last_extract = None;
                        if let Some(name) = name {
                            // A name Windows could not store was rewritten on
                            // the way out; the pair list says what it became.
                            let name = self
                                .renamed_entries
                                .iter()
                                .find(|(from, _)| *from == name)
                                .map(|(_, to)| to.clone())
                                .unwrap_or(name);
                            let file = std::path::Path::new(&dest).join(name);
                            open_with_default_app(&file.to_string_lossy());
                        }
                        self.extract_skipped = 0;
                        if archive_released {
                            self.clear_archive_view();
                        }
                        continue;
                    }
                    self.open_after_extract = None;
                    if ok {
                        // A finished job the user is not watching deserves a
                        // taskbar flash; that is the whole point (a long
                        // extract whose window is behind another app). The
                        // focus test and the command itself happen in `logic`.
                        self.flash_taskbar = true;
                        let renamed = self.job.as_ref().map(|j| j.renamed).unwrap_or(0);
                        let skipped_links =
                            self.job.as_ref().map(|j| j.create_skipped).unwrap_or(0);
                        let conflict_renamed = self
                            .job
                            .as_ref()
                            .map(|j| j.conflict_renamed)
                            .unwrap_or(0);
                        let is_update = self
                            .job
                            .as_ref()
                            .map(|j| j.kind == JobKind::Update)
                            .unwrap_or(false);
                        let is_test = self
                            .job
                            .as_ref()
                            .map(|j| j.kind == JobKind::Test)
                            .unwrap_or(false);
                        let result_key: &str = if is_update {
                                "job.update.ok"
                            } else if is_test {
                                // A test does not unpack anything, so none of
                                // the extraction wordings fit: "done" here
                                // means "every entry decoded and its CRC
                                // matched".
                                "job.test.ok"
                            } else if delete_archive {
                                "job.ok_deleted"
                            } else if skipped_links > 0 {
                                // 创建成功，但包是「缺了一部分」的：链接没跟进。
                                // 用单独一句话说清楚，不能只报「完成」。
                                "job.ok_create_skipped"
                            } else if renamed > 0 {
                                "job.ok_renamed"
                            } else if conflict_renamed > 0 {
                                "job.ok_conflict_renamed"
                            } else if skipped > 0 {
                                "job.ok_skipped"
                            } else {
                                "job.ok"
                            };
                        self.notice = Some(result_key.into());
                        // The result window outlives the toast below, so it
                        // gets its own copy of the wording.
                        if let Some(j) = self.job.as_mut() {
                            j.result_key = Some(result_key.into());
                        }
                        // Three seconds, then the line goes away. The result
                        // window (still open, if the user has not closed it)
                        // holds the same words plus the destination, so
                        // nothing is lost when the strip clears.
                        self.notice_until =
                            Some(std::time::Instant::now() + NOTICE_TTL);
                    } else if cancelled {
                        // The user pressed 取消. Reporting it through the error
                        // dialog told them the app had hit a problem when it had
                        // done exactly what they asked, and the progress window
                        // they had just dismissed came back with it.
                        self.notice = Some("error.cancelled".into());
                        self.job = None;
                        // A cancelled extract is over: its request must not
                        // linger for a later job's password retry to replay.
                        self.last_extract = None;
                        self.last_update = None;
                    } else {
                        let key = err_key
                            .filter(|k| k.starts_with("error."))
                            .unwrap_or_else(|| "error.engine".into());
                        // A password refused mid-job is not a failure to report:
                        // it is the same question the pre-flight check asks, and
                        // the request is still around to replay it. This is the
                        // ZIP-with-AES case, where the names are readable but
                        // the contents are not.
                        let update_req = self.last_update.clone();
                        let extract_req = self.last_extract.clone();
                        match (is_password_key(&key), update_req, extract_req) {
                            (true, Some(req), _) => {
                                self.password_prompt = Some(PasswordPrompt {
                                    path: self.archive_path.clone(),
                                    text: String::new(),
                                    retry: true,
                                    focus: true,
                                    then: PasswordThen::Update(req),
                                });
                                self.job = None;
                                self.notice = None;
                            }
                            (true, None, Some(req)) => {
                                self.password_prompt = Some(PasswordPrompt {
                                    path: self.archive_path.clone(),
                                    text: String::new(),
                                    retry: true,
                                    focus: true,
                                    then: PasswordThen::Extract(req),
                                });
                                // The retry replaces it; leaving the failed
                                // progress window up would talk over the prompt.
                                self.job = None;
                                self.notice = None;
                            }
                            _ => {
                                self.notice = Some(key.clone());
                                // Pop a dialog so a failure is never missed.
                                self.error_key = Some(key.to_string());
                                self.error = Some(self.t(&key));
                            }
                        }
                    }
                    // Done or cancelled: close only when the user asked for it.
                    // The window carries the "done" message (and the output
                    // path), so disappearing on its own hides the result.
                    //
                    // 有链接没进包时窗口不自动关：那几条路径和「哪些没打进去」
                    // 只在这个窗口里，两秒后就没了，用户会以为备份是完整的。
                    //
                    // 测试同样不自动关：测完的那句话（哪些文件坏了）正是用户
                    // 决定「要不要真解压」所看的，关掉等于把问题答案一起关掉。
                    // 就地增删也不关：窗口关了用户就得自己把包重新打开一遍。
                    let kind = self.job.as_ref().map(|j| j.kind).unwrap_or(self.last_job_kind);
                    let incomplete = self
                        .job
                        .as_ref()
                        .map(|j| j.create_skipped > 0)
                        .unwrap_or(false);
                    if should_close_when_done(
                        self.settings.auto_close_after_job,
                        kind,
                        ok,
                        cancelled,
                        incomplete,
                    ) {
                        self.close_at =
                            Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
                    }
                    self.extract_skipped = 0;
                    // The request has been answered (success, cancel or
                    // failure) — a stale one must not survive into the next
                    // job's silent check or password retry.
                    self.last_extract = None;
                    self.last_update = None;
                    if archive_released {
                        self.clear_archive_view();
                    }
                }
                _ => {}
            }
        }
    }

    /// A heavy job still owns the archive mutex, so opening another archive
    /// while one runs would block the UI thread until it finishes.
    fn job_running(&self) -> bool {
        self.job.as_ref().map(|j| !j.finished).unwrap_or(false)
    }

    /// The same file reaches us with mixed separators and case depending on who
    /// launched us (Explorer, a shortcut, the command line).
    fn same_archive(&self, path: &str) -> bool {
        fn norm(p: &str) -> String {
            p.replace('/', "\\").to_lowercase()
        }
        !self.archive_path.is_empty() && norm(&self.archive_path) == norm(path)
    }

    /// Act on a launch request — our own command line, or one a later launch
    /// forwarded through the single-instance queue.
    fn apply_launch(&mut self, request: single_instance::LaunchRequest) {
        match request {
            single_instance::LaunchRequest::Open(path) => {
                self.apply_open(path, false);
            }
            single_instance::LaunchRequest::Extract(path) => {
                self.apply_open(path, true);
            }
            single_instance::LaunchRequest::Add(paths) => {
                self.create_sources = paths;
                self.create_dest = String::new();
                self.show_create = true;
                self.clear_create_secrets();
                self.refresh_default_dest();
            }
            single_instance::LaunchRequest::ExtractHere(paths) => {
                self.quick_extract(paths, QuickExtract::Here);
            }
            single_instance::LaunchRequest::ExtractToSubdir(paths) => {
                self.quick_extract(paths, QuickExtract::Subdir);
            }
            single_instance::LaunchRequest::AddHere(paths) => {
                self.quick_add(paths);
            }
        }
    }

    /// 解压到当前文件夹 / 解压到 <包名> 文件夹 — the two one-click verbs.
    ///
    /// Each archive in the request is opened in turn and unpacked with the
    /// destination decided here. Multiple paths are handled by opening the
    /// first and queueing the rest in [`Self::quick_extract_queue`], because the
    /// UI only ever holds one archive open; the queue drains as each job ends.
    ///
    /// Existing files still get the v0.4.39 question: [`Self::request_extract`]
    /// counts what is really in the destination and only asks when something is
    /// there — never a silent overwrite, and never a question about an empty
    /// folder.
    fn quick_extract(&mut self, mut paths: Vec<String>, how: QuickExtract) {
        if paths.is_empty() {
            return;
        }
        // A prompt or a job owns the single open archive; queue behind it
        // instead of closing the archive the prompt is asking about.
        if self.job_running()
            || self.conflict_prompt.is_some()
            || self.quota_prompt.is_some()
            || self.password_prompt.is_some()
        {
            self.quick_extract_queue
                .extend(paths.into_iter().map(|p| (p, how)));
            return;
        }
        let first = paths.remove(0);
        self.quick_extract_queue
            .extend(paths.into_iter().map(|p| (p, how)));
        self.quick_extract_one(&first, how);
    }

    fn quick_extract_one(&mut self, path: &str, how: QuickExtract) {
        if self.job_running()
            || self.conflict_prompt.is_some()
            || self.quota_prompt.is_some()
            || self.password_prompt.is_some()
        {
            // One job at a time is the app's own rule; wait for it and then
            // run this request like any other queued one.
            self.quick_extract_queue.push((path.to_string(), how));
            return;
        }
        self.open_archive(path);
        if self.archive.is_none() {
            // Name-encrypted archive: `open_archive` put up the password
            // prompt. Tell it to run the extract once the password unlocks the
            // archive, or the verb would end as a plain "open".
            if let Some(prompt) = self.password_prompt.as_mut() {
                if prompt.path == path {
                    prompt.then = PasswordThen::QuickExtract {
                        path: path.to_string(),
                        how,
                    };
                }
            }
            return;
        }
        self.quick_extract_open_archive(path, how);
    }

    /// Run the one-click extract on the archive that is already open.
    fn quick_extract_open_archive(&mut self, path: &str, how: QuickExtract) {
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            return;
        };
        // The directory the one-click verbs unpack into, from the archive's
        // own location. `default_extract_dest` is the dialog's default and
        // honours the user's configured root; these verbs deliberately do not
        // ("当前文件夹" means the folder the archive is in).
        let parent = self.current_archive_dir();
        let dest = match how {
            QuickExtract::Here => parent,
            QuickExtract::Subdir => {
                let stem = std::path::Path::new(path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if parent.is_empty() {
                    stem
                } else {
                    join_native(&parent, &stem)
                }
            }
        };
        if dest.trim().is_empty() || !std::path::Path::new(&dest).is_absolute() {
            self.error_key = Some("error.io".to_string()); self.error = Some(self.t("error.io"));
            return;
        }
        self.request_extract(ExtractRequest {
            archive_id: id,
            sources: Vec::new(), // the whole archive
            dest,
            on_conflict: String::new(), // decided by request_extract
            delete_archive: false,
            silent: false,
        });
    }

    /// 添加到 <名>.zip — pack each path into a zip beside it, no wizard.
    ///
    /// Never overwrites: an existing `<name>.zip` moves the output to
    /// `<name> (2).zip`, and the result window says which name it used. That
    /// is the difference between this verb and the create wizard's explicit
    /// overwrite confirmation — a one-click action must not be able to destroy
    /// an archive the user never named.
    fn quick_add(&mut self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        if self.job_running()
            || self.conflict_prompt.is_some()
            || self.quota_prompt.is_some()
            || self.password_prompt.is_some()
        {
            self.quick_add_queue.extend(paths);
            return;
        }
        let first = paths[0].clone();
        self.quick_add_queue.extend(paths.into_iter().skip(1));
        let Some(dest) = free_zip_beside(&first) else {
            self.error_key = Some("error.io".to_string()); self.error = Some(self.t("error.io"));
            return;
        };
        if !std::path::Path::new(&dest).is_absolute() {
            self.error_key = Some("error.io".to_string()); self.error = Some(self.t("error.io"));
            return;
        }
        let folder = std::path::Path::new(&dest)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.begin_job(JobState {
            job_id: 0,
            kind: JobKind::Create,
            title: self.t("create.title"),
            dest: folder,
            output_file: dest.clone(),
            ..Default::default()
        });
        self.skipped_links.clear();
        let req = CreateRequest {
            format: "zip".into(),
            level: "normal".into(),
            method: "auto".into(),
            password: None,
            encrypt_names: None,
            volume_bytes: None,
            sfx: None,
        };
        match self.svc.create_archive(vec![first], dest, req) {
            Ok(jid) => {
                if let Some(job) = self.job.as_mut() {
                    job.job_id = jid;
                }
            }
            Err(e) => {
                self.job = None;
                self.error_key = Some(e.key.to_string()); self.error = Some(self.t(&e.key));
            }
        }
    }

    /// 添加文件… — pick what to append to the open archive.
    ///
    /// The button opens a small chooser instead of two pickers back to back:
    /// the first version called "pick files" and then *unconditionally* "pick
    /// folder", so cancelling the files dialog opened a second one the user had
    /// not asked for. One question, two answers.
    fn add_files_to_archive(&mut self) {
        if self.archive.is_none() || self.job_running() {
            return;
        }
        self.add_files_choice = Some(true);
    }

    /// Run the picker the user chose in [`Self::add_files_to_archive`].
    fn pick_and_add(&mut self, files: bool) {
        let picked: Vec<String> = if files {
            let all = self.t("pick.all");
            rfd::FileDialog::new()
                .add_filter(all, &["*"])
                .pick_files()
                .map(|v| {
                    v.iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            rfd::FileDialog::new()
                .pick_folder()
                .map(|p| vec![p.to_string_lossy().into_owned()])
                .unwrap_or_default()
        };
        if picked.is_empty() {
            return;
        }
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            return;
        };
        self.begin_update(id, picked, Vec::new());
    }

    /// The little "files or folder?" chooser behind 添加文件….
    fn add_files_choice_dialog(&mut self, ctx: &egui::Context) {
        if self.add_files_choice.is_none() {
            return;
        }
        let mut open = true;
        let mut dismissed = false;
        let mut files = false;
        let mut folder = false;
        let title = self.t("edit.add_files.choice_title");
        let center = ctx.content_rect().center() - egui::vec2(190.0, 60.0);
        egui::Window::new(title.clone())
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .default_width(380.0)
            .default_pos(center)
            .open(&mut open)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, &title, Some(&self.t("job.close"))) {
                    dismissed = true;
                }
                ui.label(self.t("edit.add_files.choice_body"));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, &self.t("create.add_files")).clicked() {
                        files = true;
                    }
                    if ui.button(self.t("create.add_folder")).clicked() {
                        folder = true;
                    }
                    if ui.button(self.t("extract.cancel")).clicked() {
                        self.add_files_choice = None;
                    }
                });
            });
        if files || folder {
            self.add_files_choice = None;
            self.pick_and_add(files);
        } else if dismissed || !open {
            self.add_files_choice = None;
        }
    }

    /// Start the in-place edit job. An AES-encrypted ZIP opens without a
    /// password (only its contents are encrypted), so the edit asks for one
    /// up front when the archive has encrypted entries and none is known.
    fn begin_update(&mut self, id: u64, add: Vec<String>, remove: Vec<String>) {
        let req = UpdateRequest { id, add, remove };
        let needs_password = self.selection_needs_password() && self.archive_password.is_none();
        if needs_password {
            self.password_prompt = Some(PasswordPrompt {
                path: self.archive_path.clone(),
                text: String::new(),
                retry: false,
                focus: true,
                then: PasswordThen::Update(req),
            });
            return;
        }
        self.start_update(req, self.archive_password.clone());
    }

    fn start_update(&mut self, req: UpdateRequest, password: Option<String>) {
        self.last_update = Some(req.clone());
        self.begin_job(JobState {
            job_id: 0,
            kind: JobKind::Update,
            title: self.t("edit.title"),
            ..Default::default()
        });
        match self.svc.update_archive(req.id, req.add, req.remove, password) {
            Ok(jid) => {
                if let Some(job) = self.job.as_mut() {
                    job.job_id = jid;
                }
            }
            Err(e) => {
                self.job = None;
                self.last_update = None;
                self.error_key = Some(e.key.to_string());
                self.error = Some(self.t(&e.key));
            }
        }
    }

    /// Reopen the archive after an edit: the listing on screen is the one the
    /// edit replaced.
    fn reopen_after_update(&mut self) {
        if self.archive.is_none() {
            return;
        }
        let path = self.archive_path.clone();
        let password = self.archive_password.clone();
        let cwd = self.cwd.clone();
        self.open_archive_with_password(&path, password);
        if !cwd.is_empty() && self.archive.is_some() {
            self.navigate(&cwd);
        }
    }

    /// The "remove entries?" confirmation. Deleting from an archive rewrites
    /// the file and cannot be undone, so it always asks and lists what it is
    /// about to remove.
    fn remove_confirm_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_remove {
            return;
        }
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            self.confirm_remove = false;
            return;
        };
        let mut open = true;
        let mut yes = false;
        let mut no = false;
        let names = self.confirm_remove_names.clone();
        let mut body = self
            .t("edit.remove.body")
            .replace("{count}", &names.len().to_string());
        let shown: Vec<String> = names.iter().take(10).cloned().collect();
        for n in &shown {
            body.push('\n');
            body.push_str("  * ");
            body.push_str(n);
        }
        if names.len() > shown.len() {
            body.push('\n');
            body.push_str(
                &self
                    .t("edit.remove.more")
                    .replace("{count}", &(names.len() - shown.len()).to_string()),
            );
        }
        let title = self.t("edit.remove.title");
        let center = ctx.content_rect().center() - egui::vec2(220.0, 110.0);
        egui::Window::new(title.clone())
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .default_width(440.0)
            .default_pos(center)
            .open(&mut open)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, &title, Some(&self.t("job.close"))) {
                    no = true;
                }
                ui.add(egui::Label::new(body).wrap());
                ui.add_space(14.0);
                let clicked = ui
                    .allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), theme::CONTROL_H),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if ui.button(self.t("extract.cancel")).clicked() {
                                no = true;
                            }
                            ui.add(
                                egui::Button::new(
                                    egui::RichText::new(self.t("edit.remove.confirm"))
                                        .color(theme::on_accent(ui)),
                                )
                                .fill(error_color(ui))
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
                                .stroke(egui::Stroke::NONE),
                            )
                            .clicked()
                        },
                    )
                    .inner;
                yes = clicked;
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    no = true;
                }
            });
        if yes {
            self.confirm_remove = false;
            self.begin_update(id, Vec::new(), names);
            self.selected.clear();
            self.anchor = None;
            self.cursor = None;
        } else if no || !open {
            self.confirm_remove = false;
        }
    }

    /// After a quick-extract / quick-add job ends: run the next queued path.
    fn drain_quick_queues(&mut self) {
        if self.job_running()
            || self.conflict_prompt.is_some()
            || self.quota_prompt.is_some()
            || self.password_prompt.is_some()
        {
            return;
        }
        if let Some((path, how)) = self.quick_extract_queue.first().cloned() {
            self.quick_extract_queue.remove(0);
            self.quick_extract_one(&path, how);
            return;
        }
        if !self.quick_add_queue.is_empty() {
            let next = std::mem::take(&mut self.quick_add_queue);
            self.quick_add(next);
        }
    }

    /// Open an archive for a launch request, queueing it while a job runs.
    /// `then_extract` brings the destination dialog up afterwards — the
    /// "解压到…" context-menu verb, which has to survive the queue too.
    fn apply_open(&mut self, path: String, then_extract: bool) {
        if self.job_running() {
            // Remember it and open it once the job is done.
            self.pending_open = Some((path, then_extract));
            return;
        }
        // Already showing this archive: the caller only wanted the window
        // raised, so the selection and any open dialog stay.
        if !self.same_archive(&path) {
            self.open_archive(&path);
        }
        if then_extract && self.archive.is_some() {
            self.begin_extract_dialog();
        }
    }

    /// The IPC layer already released this source after a successful
    /// extract-and-delete (or a deletion that failed). Forget its UI state;
    /// the job result window stays visible.
    fn clear_archive_view(&mut self) {
        self.archive = None;
        self.archive_path.clear();
        self.archive_password = None;
        self.password_prompt = None;
        self.last_extract = None;
        self.last_update = None;
        self.row_menu_click = None;
        self.cwd.clear();
        self.search.clear();
        self.search_typed_at = None;
        self.pending_view = None;
        self.rows.clear();
        self.selected.clear();
        self.anchor = None;
        self.dir_cache.clear();
        self.mtime_cache.clear();
        self.show_extract = false;
        // A pending question refers to the archive being closed; keep it no
        // longer than the request it was asked about.
        self.quota_prompt = None;
    }

    fn open_archive(&mut self, path: &str) {
        self.open_archive_with_password(path, None);
    }

    /// Open an archive, optionally with a password.
    ///
    /// An archive whose *names* are encrypted cannot even be listed without the
    /// password: the engine refuses during `Open`, which surfaces as
    /// `error.password_required`. That is not a failure to report — it is a
    /// question to ask — so it opens the password prompt with this path queued
    /// for a retry. Any other error is a real one and goes to the error dialog.
    fn open_archive_with_password(&mut self, path: &str, password: Option<String>) {
        // Release whatever we are replacing first: the engine, the source file
        // handle and the session password all live inside that archive, and
        // nothing else closes it (see `IpcService::close_archive`). The cached
        // listings belong to that archive too.
        if let Some(old) = self.archive.take() {
            self.svc.close_archive(old.id);
        }
        self.dir_cache.clear();
        // A row context menu belongs to the archive being replaced.
        self.row_menu_click = None;
        // The previous archive's password dies with it; a successful open below
        // sets the one this archive was unlocked with.
        self.archive_password = None;
        match self.svc.open_archive(path.to_string(), password.clone()) {
            Ok(res) => {
                // The open already computed the root listing; reusing it here
                // saves a second full scan of every entry in the archive.
                let root = res.entries.clone();
                self.archive = Some(res);
                self.archive_path = path.to_string();
                self.archive_password = password;
                self.password_prompt = None;
                self.cwd = String::new();
                // The old archive's filter means nothing for this one.
                self.search.clear();
                self.search_typed_at = None;
                // 上一个归档里被挡下的翻目录对新归档毫无意义。
                self.pending_view = None;
                self.dir_cache.insert(String::new(), root.clone());
                self.rows = root;
                self.selected.clear();
                self.resort();
                self.error = None;
            }
            Err(e) => {
                if is_password_key(&e.key) {
                    // A password was tried and refused, or none was given at
                    // all: either way the answer is the same prompt, with the
                    // "wrong password" line shown only in the first case.
                    self.password_prompt = Some(PasswordPrompt {
                        path: path.to_string(),
                        text: String::new(),
                        retry: password.is_some() || e.key == "error.password_incorrect",
                        focus: true,
                        then: PasswordThen::Open,
                    });
                    self.error = None;
                } else {
                    self.error_key = Some(e.key.to_string()); self.error = Some(self.t(&e.key));
                }
            }
        }
    }

    /// Apply the current sort to `rows`. Called wherever `rows` is replaced and
    /// when a column header is clicked; the Shift anchor indexes the sorted
    /// list, so it cannot survive either.
    fn resort(&mut self) {
        sort_rows(&mut self.rows, self.sort_key, self.sort_asc);
        self.anchor = None;
    }

    /// The one place that changes the browsed directory. Descending, the up and
    /// root buttons, a breadcrumb click and Backspace all funnel through here,
    /// so `cwd` and `rows` can never disagree about where we are.
    fn navigate(&mut self, dir: &str) {
        let dir = normalize_dir(dir);
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            return;
        };
        // A context menu opened on a row of the folder we are leaving must not
        // hover over the new listing: its actions carry the old entry's path
        // and would act on whatever the new folder happens to have there.
        self.row_menu_click = None;
        // A heavy job still owns the archive engine. Listing goes through the
        // open-time entry cache now and can no longer block, but while a job
        // runs the view stays where it is: moving it would leave the user
        // looking at a folder whose files are being written underneath them.
        if self.job_running() {
            self.notice = Some("browser.busy".into());
            // 任务一结束就把这次翻目录补上。
            self.pending_view = Some(PendingView::Dir(dir));
            return;
        }
        self.pending_view = None;
        // Walking into a folder from a search result means the user is done
        // searching: leave the box empty so the breadcrumb comes back and the
        // listing below is that folder, not a stale set of hits.
        self.search.clear();
        self.rows = match self.dir_cache.get(&dir) {
            Some(cached) => cached.clone(),
            None => {
                let rows = self.svc.list_children(id, dir.clone()).unwrap_or_default();
                // Bounded: clearing on overflow costs one re-scan later, and
                // keeps a deep walk through a huge archive from caching every
                // listing it passed through.
                if self.dir_cache.len() >= Self::DIR_CACHE_MAX {
                    self.dir_cache.clear();
                }
                self.dir_cache.insert(dir.clone(), rows.clone());
                rows
            }
        };
        self.cwd = dir;
        self.selected.clear();
        self.resort();
    }

    /// Local-time text for an entry's modification time, memoized by the
    /// timestamp. Every row is repainted each frame, and formatting one needs
    /// two Win32 calls, so a folder left on screen was re-converting the same
    /// timestamps sixty times a second.
    fn mtime_text(&mut self, mtime_ms: Option<u64>) -> &str {
        const DASH: &str = "-";
        let Some(ms) = mtime_ms else {
            return DASH;
        };
        if !self.mtime_cache.contains_key(&ms) {
            let text = format_mtime_local(ms).unwrap_or_else(|| DASH.to_string());
            // A directory can hold more distinct timestamps than are worth
            // remembering; start over rather than grow without bound.
            if self.mtime_cache.len() >= 8192 {
                self.mtime_cache.clear();
            }
            self.mtime_cache.insert(ms, text);
        }
        self.mtime_cache
            .get(&ms)
            .map(String::as_str)
            .unwrap_or(DASH)
    }

    /// Backspace and the "up" button. At the root there is nowhere to go, so
    /// this does nothing rather than clearing the current view.
    fn go_up(&mut self) {
        if let Some(up) = parent_dir(&self.cwd) {
            self.navigate(&up);
        }
    }

    /// Up / root / breadcrumb strip, drawn above the file list once we are
    /// inside the archive (at the root all three controls would be dead). The
    /// archive-wide search box shares the row, right-aligned, because it is
    /// available everywhere — including the root, where this row otherwise
    /// draws nothing.
    fn nav_row(&mut self, ui: &mut egui::Ui) {
        let mut target: Option<String> = None;
        let mut clear = false;
        let mut search_changed = false;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 42.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if self.searching() {
                    let hits = self
                        .t("browser.search.hits")
                        .replace("{count}", &self.rows.len().to_string());
                    ui.label(
                        egui::RichText::new(hits)
                            .size(theme::TEXT_SMALL)
                            .color(theme::secondary(ui)),
                    );
                } else if !self.cwd.is_empty() {
                    if nav_icon_button(ui, "\u{E74A}", &self.t("browser.up_hint")).clicked() {
                        target = parent_dir(&self.cwd);
                    }
                    if nav_icon_button(ui, "\u{E8B7}", &self.t("browser.root")).clicked() {
                        target = Some(String::new());
                    }
                    ui.add_space(6.0);
                    if crumb_button(ui, &self.t("browser.root_crumb")).clicked() {
                        target = Some(String::new());
                    }
                    for (label, path) in breadcrumb_segments(&self.cwd) {
                        ui.label(egui::RichText::new("/").weak());
                        if crumb_button(ui, &label).clicked() {
                            target = Some(path);
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint = self.t("browser.search.hint");
                    let border = ui.visuals().widgets.inactive.bg_stroke.color;
                    let fill = ui.visuals().faint_bg_color;
                    egui::Frame::NONE
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0_f32, border))
                        .corner_radius(egui::CornerRadius::same(theme::pill_radius(32.0)))
                        .inner_margin(egui::Margin::symmetric(10, 3))
                        .show(ui, |ui| {
                            ui.set_width(184.0);
                            // A text edit is as tall as `interact_size.y`, and
                            // the theme's 32 would make the pill fill its 42pt
                            // row edge to edge. 24 gives it the same breathing
                            // room the toolbar buttons have in their bar.
                            ui.spacing_mut().interact_size.y = 24.0;
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        egui::RichText::new("\u{E721}")
                                            .size(14.0)
                                            .color(theme::secondary(ui)),
                                    );
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.search)
                                            .desired_width(134.0)
                                            .align(egui::Align2::LEFT_CENTER)
                                            .hint_text(hint)
                                            .frame(egui::Frame::NONE),
                                    );
                                    if resp.changed() {
                                        search_changed = true;
                                    }
                                    // The clear slot is allocated in both states:
                                    // when it only existed while searching, the
                                    // first keystroke widened the pill and
                                    // shifted the text under the caret.
                                    if self.searching() {
                                        let text_id = resp.id;
                                        let clear_button = ui.add(
                                            egui::Button::new(
                                                egui::RichText::new("\u{E711}")
                                                    .size(12.0)
                                                    .color(theme::secondary(ui)),
                                            )
                                            .frame(false)
                                            .min_size(egui::vec2(24.0, 24.0)),
                                        );
                                        if clear_button
                                            .on_hover_text(self.t("browser.search.clear"))
                                            .clicked()
                                        {
                                            clear = true;
                                            ui.memory_mut(|m| m.request_focus(text_id));
                                        }
                                    } else {
                                        ui.allocate_space(egui::vec2(24.0, 24.0));
                                    }
                                },
                            );
                        });
                });
            },
        );
        if let Some(dir) = target {
            self.navigate(&dir);
        }
        // Record the keystroke; the filter itself runs once typing pauses (see
        // App::run_search). egui sleeps while nothing happens, so the repaint
        // request below is what makes the debounced pass actually run.
        if search_changed {
            self.search_typed_at = Some(std::time::Instant::now());
            self.run_search();
            self.ctx.request_repaint_after(Self::SEARCH_DEBOUNCE);
        }
        if clear {
            self.search.clear();
            // 点 × 是明确的一次操作，不等防抖。
            self.search_typed_at = None;
            self.run_search();
        }
    }

    /// A search is showing instead of a directory listing.
    fn searching(&self) -> bool {
        !self.search.trim().is_empty()
    }

    /// Recompute the list for the current query. An empty query restores the
    /// directory the user was in.
    ///
    /// 输入停顿 `SEARCH_DEBOUNCE` 之后才真正过滤：每敲一个字都过一遍整份条目
    /// 列表，在大压缩包上是白白加重每一次按键的负担。防抖只影响"什么时候算"，
    /// 不影响算出来的结果。
    fn run_search(&mut self) {
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            return;
        };
        if !self.searching() {
            let cwd = self.cwd.clone();
            self.navigate(&cwd);
            return;
        }
        if self
            .search_typed_at
            .is_some_and(|t| t.elapsed() < Self::SEARCH_DEBOUNCE)
        {
            // 还停在输入里：等这一轮打字结束再算。
            return;
        }
        self.search_typed_at = None;
        if self.job_running() {
            // Same rule as `navigate`: the rows stay as they were, and the
            // user is told why instead of watching a frozen window.
            self.notice = Some("browser.busy".into());
            self.pending_view = Some(PendingView::Search);
            return;
        }
        self.pending_view = None;
        // A search is a flat list from the whole archive, so it has no
        // directory to be "in": the breadcrumb goes away with it.
        self.rows = self
            .svc
            .search_entries(id, self.search.clone(), Self::SEARCH_MAX)
            .unwrap_or_default();
        self.selected.clear();
        self.resort();
    }

    fn current_archive_dir(&self) -> String {
        parent_dir_native(&self.archive_path)
    }

    /// Default extract location: a subfolder named after the archive, so files
    /// don't scatter into the archive's own folder (matches WinRAR/7-Zip).
    /// `settings.default_extract_dir` replaces "next to the archive" as the
    /// parent folder when the user configured one.
    fn default_extract_dest(&self) -> String {
        default_extract_dest_for(&self.archive_path, &self.settings.default_extract_dir)
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        theme::top_bar(ui, |ui| {
            ui.horizontal(|ui| {
                let open = format!("\u{E838}  {}", self.t("app.open"));
                if theme::outline_button(ui, &open).clicked() {
                    self.open_picker = true;
                }
                let new = format!("\u{E710}  {}", self.t("create.new"));
                if theme::ghost_button(ui, &new).clicked() {
                    self.show_create = true;
                    self.create_sources.clear();
                    // Empty, not the current archive's folder: the field holds
                    // a whole archive path and refresh_default_dest only fills it
                    // while it is blank. Seeding it with a bare directory left
                    // 开始创建 enabled (a directory is absolute) and the job
                    // failing for certain — and the field is read-only, so the
                    // user could not even repair it by typing a file name.
                    self.create_dest = String::new();
                    self.clear_create_secrets();
                }
                toolbar_separator(ui);
                let extract_enabled = self.archive.is_some();
                let extract = format!("\u{E896}  {}", self.t("extract.start"));
                if theme::primary_button_enabled(ui, &extract, extract_enabled)
                    .on_hover_text(if self.selected.is_empty() {
                        self.t("extract.all_hint")
                    } else {
                        String::new()
                    })
                    .clicked()
                {
                    self.begin_extract_dialog();
                }
                let test = format!("\u{E73E}  {}", self.t("test.start"));
                if theme::ghost_button_enabled(ui, &test, extract_enabled)
                    .on_hover_text(if self.selected.is_empty() {
                        self.t("test.all_hint")
                    } else {
                        String::new()
                    })
                    .clicked()
                {
                    self.start_test();
                }
                // Editing only exists for ZIP and 7z. The flag comes from the
                // *container* the engine opened, not the extension: a .zip that
                // is really a 7z is still a 7z.
                let editable = self.archive.as_ref().is_some_and(|a| {
                    matches!(a.container.as_str(), "zip" | "7z")
                });
                if editable {
                    toolbar_separator(ui);
                    let add = format!("\u{E710}  {}", self.t("edit.add_files"));
                    if theme::ghost_button(ui, &add).clicked() {
                        self.add_files_to_archive();
                    }
                    let can_remove = !self.selected.is_empty()
                        && !self.searching()
                        && self.archive.is_some();
                    let remove = format!("\u{E711}  {}", self.t("edit.remove"));
                    if theme::ghost_button_enabled(ui, &remove, can_remove)
                        .on_hover_text(if self.selected.is_empty() {
                            self.t("edit.remove.hint")
                        } else {
                            String::new()
                        })
                        .clicked()
                    {
                        // Capture what the question is about right now: the
                        // selection can change under a repaint, and a
                        // confirmation that says "0 items" is worse than none.
                        self.confirm_remove_names =
                            self.selected.iter().cloned().collect();
                        self.confirm_remove = true;
                    }
                }
                // The right-hand cluster is laid out against the edge itself
                // instead of being pushed there by a spacer, so a narrow window
                // can never leave a strip of empty toolbar to its right.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let donate = format!("\u{EB51}  {}", self.t("settings.donate"));
                    if theme::ghost_button(ui, &donate).clicked() {
                        self.show_donate = true;
                    }
                    let lang_text = if self.lang == "zh-CN" { "EN" } else { "中文" };
                    if theme::lang_pill(ui, lang_text).clicked() {
                        self.lang = if self.lang == "zh-CN" {
                            "en-US"
                        } else {
                            "zh-CN"
                        }
                        .into();
                        self.settings.language = self.lang.clone();
                        let _ = self.svc.settings_set(SettingsPatch {
                            language: Some(self.lang.clone()),
                            ..Default::default()
                        });
                    }
                    let settings = format!("\u{E713}  {}", self.t("settings.title"));
                    if theme::ghost_button(ui, &settings).clicked() {
                        self.settings_snapshot = Some(self.settings.clone());
                        self.show_settings = true;
                        // The user may have changed the default in Windows
                        // Settings since we last looked; refresh instead of
                        // showing a stale verdict.
                        self.refresh_assoc_status();
                    }
                });
            });
        });
    }

    /// The slim archive summary strip under the toolbar: a white tile with the
    /// archive glyph, the file name as the page heading, and its format pill.
    fn archive_summary(&mut self, ui: &mut egui::Ui) {
        theme::top_bar(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let (tile_rect, _) =
                    ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                paint_archive_tile(ui.painter(), tile_rect, ui.visuals());
                let path = self.archive_path.clone();
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone());
                let format = self
                    .archive
                    .as_ref()
                    .map(|a| a.format.to_ascii_uppercase())
                    .unwrap_or_default();
                // Reserve the format pill before sizing the name so a long
                // archive name cannot push it off the right edge.
                let name_w = (ui.available_width() - 72.0).clamp(60.0, 620.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(name_w, 32.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(theme::emphasis(name).size(20.0)).truncate(),
                        )
                        .on_hover_text(path);
                    },
                );
                format_pill(ui, &format);
            });
        });
    }

    /// Column widths (points) shared by the table header and every row, so the
    /// two can never drift apart — the old header laid itself out right-to-left
    /// with ad-hoc paddings while rows used another mechanism, and the lock
    /// icon was painted at a fixed offset from the row start.
    const COL_SIZE: f32 = 96.0;
    const COL_MTIME: f32 = 168.0;
    const COL_ENC: f32 = 64.0;
    const ROW_H: f32 = 52.0;

    /// Shell icons resolved per frame (see `entry_icon`).
    const ICONS_PER_FRAME: usize = 4;
    /// Hard cap on cached icons. Textures are freed as their key is evicted,
    /// so browsing a huge archive cannot leak GPU memory.
    const ICON_CACHE_MAX: usize = 256;
    /// Directories remembered per open archive. Old enough to cover normal
    /// back-and-forth browsing, small enough that a deep walk through a huge
    /// archive cannot hold a copy of every listing it ever showed.
    const DIR_CACHE_MAX: usize = 64;
    /// Rows a search may return. A one-letter query in a huge archive matches
    /// thousands of entries; drawing all of them costs more than the filter is
    /// worth, and no one scrolls past the first screenful anyway.
    const SEARCH_MAX: usize = 1000;
    /// 搜索框输入停顿多久才真正过滤一次。手打一个字大约 100–200ms 一个，150ms
    /// 让连续输入只算最后一次，停顿一下又不会觉得卡。
    const SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

    /// Drop the oldest cached icons. Runs at the start of the list, before any
    /// row is painted: egui frees a texture when its last handle goes, so
    /// evicting in the middle of the row loop could free one that a row has
    /// already queued for this frame. A key evicted here is simply reloaded if
    /// a later row asks for it again.
    fn trim_icons(&mut self) {
        while self.icon_order.len() > Self::ICON_CACHE_MAX {
            if let Some(oldest) = self.icon_order.pop_front() {
                self.icons.remove(&oldest);
            }
        }
    }

    /// The shell icon for one row, resolving at most `budget` new keys per
    /// frame. `None` means "not resolved yet, or the shell has no icon for it"
    /// — the caller paints the fallback badge then.
    fn entry_icon(
        &mut self,
        ctx: &egui::Context,
        e: &EntryDto,
        budget: &mut usize,
    ) -> Option<egui::TextureHandle> {
        let key = shell_icon_key(e);
        if let Some(cached) = self.icons.get(&key) {
            return cached.clone();
        }
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let tex = load_shell_icon(ctx, &key);
        self.icons.insert(key.clone(), tex.clone());
        self.icon_order.push_back(key);
        tex
    }

    fn browser(&mut self, ui: &mut egui::Ui) {
        theme::card(ui, |ui| {
            let full_w = ui.available_width();
            let size_x = (full_w - Self::COL_ENC - Self::COL_MTIME - Self::COL_SIZE).max(140.0);
            let mtime_x = size_x + Self::COL_SIZE;
            let enc_x = mtime_x + Self::COL_MTIME;
            let weak = theme::secondary(ui);
            let text_color = ui.visuals().text_color();
            let hairline = theme::divider(ui);

            self.trim_icons();
            self.nav_row(ui);

            // ---- header ----
            // Each of the three sortable column titles is a button: clicking it
            // sorts by that column, clicking it again flips the direction, the
            // way Explorer and 7-Zip behave.
            let (head, _) = ui.allocate_exact_size(egui::vec2(full_w, 40.0), egui::Sense::hover());
            let mut sort_click: Option<SortKey> = None;
            let mut arrow_at: Option<egui::Pos2> = None;
            {
                // The name column owns everything left of the size column, which
                // is why its hit box starts at the card edge and not at its
                // label.
                let columns = [
                    (
                        egui::Rect::from_min_max(
                            head.left_top(),
                            egui::pos2(size_x, head.bottom()),
                        ),
                        0usize,
                        SortKey::Name,
                    ),
                    (
                        egui::Rect::from_min_max(
                            egui::pos2(size_x, head.top()),
                            egui::pos2(mtime_x, head.bottom()),
                        ),
                        1usize,
                        SortKey::Size,
                    ),
                    (
                        egui::Rect::from_min_max(
                            egui::pos2(mtime_x, head.top()),
                            egui::pos2(enc_x, head.bottom()),
                        ),
                        2usize,
                        SortKey::Mtime,
                    ),
                ];
                for (rect, slot, key) in columns {
                    let clicked = ui
                        .interact(
                            rect,
                            ui.scope_id().with(("sort-column", slot)),
                            egui::Sense::click(),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked();
                    if clicked {
                        sort_click = Some(key);
                    }
                    if key == self.sort_key {
                        // Park the triangle where it cannot touch the label: the
                        // far side of the name column, the left edge of the size
                        // column (its label is right-aligned), and the far side
                        // of the time column.
                        let x = match key {
                            SortKey::Name => size_x - 8.0,
                            SortKey::Size => size_x + 8.0,
                            SortKey::Mtime => enc_x - 8.0,
                        };
                        arrow_at = Some(egui::pos2(x, rect.center().y));
                    }
                }
                let p = ui.painter();
                let f = egui::FontId::proportional(theme::TEXT_SMALL);
                p.text(
                    egui::pos2(head.left() + 22.0, head.center().y),
                    egui::Align2::LEFT_CENTER,
                    self.t("browser.columns.name"),
                    f.clone(),
                    weak,
                );
                p.text(
                    egui::pos2(mtime_x - 10.0, head.center().y),
                    egui::Align2::RIGHT_CENTER,
                    self.t("browser.columns.size"),
                    f.clone(),
                    weak,
                );
                p.text(
                    egui::pos2(mtime_x + 2.0, head.center().y),
                    egui::Align2::LEFT_CENTER,
                    self.t("browser.columns.mtime"),
                    f.clone(),
                    weak,
                );
                p.text(
                    egui::pos2(enc_x + Self::COL_ENC * 0.5, head.center().y),
                    egui::Align2::CENTER_CENTER,
                    self.t("browser.columns.encrypted"),
                    f,
                    weak,
                );
                if let Some(pos) = arrow_at {
                    // Up means ascending (A to Z, small to large), down is the
                    // reverse. An 8-point-wide, 6-point-tall triangle.
                    let base = if self.sort_asc { 3.0 } else { -3.0 };
                    p.add(egui::Shape::convex_polygon(
                        vec![
                            egui::pos2(pos.x - 4.0, pos.y + base),
                            egui::pos2(pos.x + 4.0, pos.y + base),
                            egui::pos2(pos.x, pos.y - base),
                        ],
                        text_color,
                        egui::Stroke::NONE,
                    ));
                }
            }
            if let Some(key) = sort_click {
                if self.sort_key == key {
                    self.sort_asc = !self.sort_asc;
                } else {
                    self.sort_key = key;
                    self.sort_asc = true;
                }
                self.resort();
            }
            let sep_y = ui.cursor().top();
            ui.painter().hline(
                ui.max_rect().x_range(),
                sep_y,
                egui::Stroke::new(1.0_f32, hairline),
            );
            ui.add_space(4.0);

            // ---- rows ----
            let mut click_dir: Option<String> = None;
            let mut dbl: Option<String> = None;
            // A double-clicked file: unpack it into a temp folder and let the
            // OS open it, instead of opening the extract dialog.
            let mut dbl_file: Option<String> = None;
            // A flat list of hits shows the folder beside each name; a
            // directory listing does not need to repeat where it is.
            let search_hit = self.searching();
            // Shell icons cost a Win32 round trip each; resolve a handful per
            // frame and let the painted badge stand in until a row's turn
            // comes, so a 10 000-entry directory cannot stall the UI thread.
            let mut icon_budget = Self::ICONS_PER_FRAME;
            // Keyboard navigation runs before the rows are laid out, so the
            // ring is drawn on the row it just moved to and `scroll_to_rect`
            // sees the landing row this frame. The list is not an egui focus
            // target (rows are `Sense::click()`), so egui's spatial navigation
            // never competes for the arrow keys; a text field or dialog owning
            // the keyboard turns the whole thing off instead.
            let mut scroll_to_cursor = false;
            // Keyboard navigation is handled before `self.rows` is moved into
            // the scroll area (below), so it borrows the rows directly: no
            // per-frame copy of every path. The old code cloned the whole
            // listing into `nav_rows`/`nav_is_dir` on every frame — on a
            // 10 000-entry folder that was the ~1 MB of allocation the
            // `std::mem::take` below exists to avoid — even when no key was
            // pressed.
            if !ui.ctx().egui_wants_keyboard_input()
                && !self.show_extract
                && !self.show_create
                && !self.show_settings
                && self.password_prompt.is_none()
                && self.conflict_prompt.is_none()
                && self.quota_prompt.is_none()
            {
                // The shift state is read from `i.modifiers` (the live state
                // for this frame), *not* from the event's own `modifiers`: the
                // Shift key-down event itself arrives with `modifiers.shift`
                // still false, and the arrow event that follows is the one that
                // matters. Using the event's copy made Shift+Arrow behave like a
                // plain move — the first version of this selected one row.
                let (nav, shift, enter, space, mouse_moved) = ui.ctx().input(|i| {
                    (
                        i.events.iter().find_map(|e| match e {
                            egui::Event::Key { key, pressed: true, .. } => {
                                NavKey::from_key(*key)
                            }
                            _ => None,
                        }),
                        i.modifiers.shift,
                        i.key_pressed(egui::Key::Enter),
                        i.key_pressed(egui::Key::Space),
                        i.pointer.any_pressed(),
                    )
                });
                // A click anywhere takes the ring away: it is a keyboard
                // affordance, and leaving it behind the pointer makes it read
                // as a selection.
                if mouse_moved {
                    self.keyboard_nav = false;
                }
                let page = page_rows(ui.available_height(), Self::ROW_H);
                if let Some(key) = nav {
                    if let Some(target) = nav_target(self.cursor, key, self.rows.len(), page) {
                        let (cursor, anchor, sel) = apply_nav_selection(
                            &self.rows,
                            self.cursor,
                            self.anchor,
                            target,
                            shift,
                        );
                        self.cursor = Some(cursor);
                        self.anchor = Some(anchor);
                        self.selected = sel;
                        self.keyboard_nav = true;
                        scroll_to_cursor = true;
                    }
                } else if self.keyboard_nav && (enter || space) {
                    if let Some(cur) = self.cursor.filter(|c| *c < self.rows.len()) {
                        let path = self.rows[cur].path.clone();
                        let is_dir = self.rows[cur].is_dir;
                        if space {
                            if !self.selected.remove(&path) {
                                self.selected.insert(path.clone());
                            }
                            self.anchor = Some(cur);
                        } else if is_dir {
                            click_dir = Some(path);
                        } else {
                            dbl_file = Some(path);
                        }
                    }
                }
            }
            // The loop needs `&mut self` (icons) *and* the list that
            // `self.rows` owns. Copying the whole list every frame was the old
            // way out: a 10 000-entry directory cloned ~1 MB of paths and
            // strings on every repaint. Move it out for the duration of the
            // loop instead and put it back before the actions below run, so
            // they still see a whole `self`.
            let rows = std::mem::take(&mut self.rows);
            // `show_rows` touches only the rows inside the viewport: the old
            // code allocated a rect and laid out four text runs for every
            // entry in the archive on every frame, which is what made a big
            // directory feel heavy.
            // Each row allocates `ROW_H` and spends 2pt of it on its own inner
            // inset, so egui's default item spacing became an extra 8pt of gap:
            // the real pitch was 60 while `page_rows`,
            // `scroll_points_per_notch` and the keyboard cursor all budget
            // `ROW_H`, which made PageDown overshoot and the wheel drift.
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                // egui keeps each scroll area's offset under its own id, so
                // salting the id with the folder gives every folder its own
                // remembered position: walking down and back up no longer
                // lands at the top of a listing the user had scrolled.
                .id_salt(("zipnest-rows", &self.cwd, self.searching()))
                .show_rows(ui, Self::ROW_H, rows.len(), |ui, range| {
                    for i in range {
                        let e = &rows[i];
                        let selected = self.selected.contains(&e.path);
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(full_w, Self::ROW_H),
                            egui::Sense::click(),
                        );
                        // Bring the keyboard cursor's row into view from inside
                        // the scroll area: `scroll_to_rect` writes a target the
                        // enclosing ScrollArea consumes at its end, so calling
                        // it after `show_rows` returned (the old code) did
                        // nothing — the target was reset before any scroll area
                        // could read it, and the cursor walked off screen.
                        if scroll_to_cursor && self.cursor == Some(i) {
                            ui.scroll_to_rect(rect, Some(egui::Align::Center));
                        }
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);

                        // Selection beats hover; a resting row is transparent and only
                        // carries the hairline below it. No zebra stripes: at
                        // these row heights the alternation reads as noise.
                        let visuals = ui.visuals();
                        let dark = visuals.dark_mode;
                        let row_rect = egui::Rect::from_min_size(
                            rect.min + egui::vec2(4.0, 2.0),
                            egui::vec2((full_w - 8.0).max(0.0), Self::ROW_H - 4.0),
                        );
                        let painter = ui.painter().clone();
                        if selected {
                            painter.rect_filled(
                                row_rect,
                                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                                visuals.selection.bg_fill,
                            );
                            painter.rect_stroke(
                                row_rect,
                                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                                egui::Stroke::new(1.0_f32, theme::selection_border(ui)),
                                egui::StrokeKind::Inside,
                            );
                            painter.rect_filled(
                                egui::Rect::from_center_size(
                                    egui::pos2(row_rect.left() + 1.0, row_rect.center().y),
                                    egui::vec2(3.0, 22.0),
                                ),
                                egui::CornerRadius::same(theme::pill_radius(3.0)),
                                visuals.hyperlink_color,
                            );
                        } else if resp.hovered() {
                            painter.rect_filled(
                                row_rect,
                                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                                visuals.widgets.hovered.weak_bg_fill,
                            );
                        } else {
                            painter.hline(
                                row_rect.left() + 20.0..=row_rect.right() - 20.0,
                                row_rect.bottom(),
                                egui::Stroke::new(1.0_f32, theme::divider(ui)),
                            );
                        }

                        let icon_rect = egui::Rect::from_min_size(
                            row_rect.min
                                + egui::vec2(14.0, ((row_rect.height() - 24.0) * 0.5).max(0.0)),
                            egui::vec2(24.0, 24.0),
                        );
                        // The real Explorer-style icon when Windows gives us
                        // one; the painted badge is the fallback, never a blank
                        // square. Icons are RGBA and drawn untinted, so they
                        // read on both themes.
                        match self.entry_icon(ui.ctx(), e, &mut icon_budget) {
                            Some(tex) => {
                                painter.image(
                                    tex.id(),
                                    egui::Rect::from_center_size(
                                        icon_rect.center(),
                                        egui::Vec2::splat(icon_rect.height() - 2.0),
                                    ),
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                            None => paint_entry_icon(&painter, icon_rect, e, dark),
                        }

                        // Name: one line, ellipsised inside its column. In a
                        // search result the name alone would not say where the
                        // file lives, so the folder follows it in weak text.
                        let name_rect = egui::Rect::from_min_max(
                            egui::pos2(icon_rect.right() + 12.0, row_rect.top()),
                            egui::pos2(size_x - 12.0, row_rect.bottom()),
                        );
                        let name_font = if selected {
                            egui::FontId::new(theme::TEXT_BODY, theme::bold_family())
                        } else {
                            egui::FontId::proportional(theme::TEXT_BODY)
                        };
                        let dir_of = search_hit
                            .then(|| {
                                std::path::Path::new(&e.path)
                                    .parent()
                                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                                    .unwrap_or_default()
                            })
                            .filter(|d| !d.is_empty());
                        match dir_of {
                            Some(dir) => {
                                let font = name_font.clone();
                                let name_w = ui
                                    .painter()
                                    .layout_no_wrap(e.name.clone(), font.clone(), text_color)
                                    .size()
                                    .x
                                    .min(name_rect.width());
                                paint_elided(
                                    ui,
                                    egui::Rect::from_min_max(
                                        name_rect.min,
                                        egui::pos2(
                                            name_rect.left() + name_w + 1.0,
                                            name_rect.bottom(),
                                        ),
                                    ),
                                    &e.name,
                                    font.clone(),
                                    text_color,
                                    egui::Align2::LEFT_CENTER,
                                );
                                paint_elided(
                                    ui,
                                    egui::Rect::from_min_max(
                                        egui::pos2(
                                            name_rect.left() + name_w + 8.0,
                                            name_rect.top(),
                                        ),
                                        name_rect.max,
                                    ),
                                    &format!("· {dir}"),
                                    egui::FontId::proportional(theme::TEXT_SMALL),
                                    weak,
                                    egui::Align2::LEFT_CENTER,
                                );
                            }
                            None => paint_elided(
                                ui,
                                name_rect,
                                &e.name,
                                name_font,
                                text_color,
                                egui::Align2::LEFT_CENTER,
                            ),
                        }

                        // Size: right-aligned against its column.
                        if !e.is_dir {
                            paint_elided(
                                ui,
                                egui::Rect::from_min_max(
                                    egui::pos2(size_x - 10.0, row_rect.top()),
                                    egui::pos2(mtime_x - 8.0, row_rect.bottom()),
                                ),
                                &pretty_size(e.size),
                                egui::FontId::proportional(theme::TEXT_BODY),
                                weak,
                                egui::Align2::RIGHT_CENTER,
                            );
                        }

                        // Modification time: the column existed but was never
                        // filled in before. Memoized — see `mtime_text`.
                        let mtime = self.mtime_text(e.mtime_ms);
                        paint_elided(
                            ui,
                            egui::Rect::from_min_max(
                                egui::pos2(mtime_x + 2.0, row_rect.top()),
                                egui::pos2(enc_x - 4.0, row_rect.bottom()),
                            ),
                            mtime,
                            egui::FontId::proportional(theme::TEXT_BODY),
                            weak,
                            egui::Align2::LEFT_CENTER,
                        );

                        if e.encrypted {
                            paint_lock(
                                &painter,
                                egui::pos2(enc_x + Self::COL_ENC * 0.5, row_rect.center().y),
                            );
                        }

                        // Secondary click: select the row it landed on (unless
                        // it is already part of the selection, so a right-click
                        // on one of five selected rows keeps all five) and open
                        // the row menu there.
                        if resp.secondary_clicked() {
                            if !selected {
                                self.selected.clear();
                                self.selected.insert(e.path.clone());
                                self.anchor = Some(i);
                            }
                            self.cursor = Some(i);
                            self.keyboard_nav = false;
                            self.row_menu_click = Some(RowMenu {
                                at: resp
                                    .interact_pointer_pos()
                                    .unwrap_or_else(|| rect.left_bottom()),
                                opened_at: ui.ctx().cumulative_frame_nr(),
                                path: e.path.clone(),
                                is_dir: e.is_dir,
                                selection: self.selected.iter().cloned().collect(),
                            });
                        }
                        // The keyboard focus ring: theme blue, 1px, only while
                        // the keyboard is driving. Drawn over the row fill.
                        if self.keyboard_nav && self.cursor == Some(i) {
                            painter.rect_stroke(
                                row_rect.shrink(1.0),
                                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                                egui::Stroke::new(1.0_f32, ui.visuals().hyperlink_color),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if resp.double_clicked() && e.is_dir {
                            dbl = Some(e.path.clone());
                        } else if resp.double_clicked() {
                            dbl_file = Some(e.path.clone());
                        } else if resp.clicked() {
                            // Ctrl toggles one row, Shift extends from the last
                            // clicked one, a plain click replaces the selection.
                            // A plain click on a directory still descends into
                            // it, which is how this list has always behaved;
                            // Ctrl and Shift on a directory only select it.
                            let mods = ui.input(|i| i.modifiers);
                            if mods.shift {
                                let start = match self.anchor {
                                    Some(a) if a < rows.len() => a,
                                    _ => i,
                                };
                                let (lo, hi) = if start <= i { (start, i) } else { (i, start) };
                                if !mods.command {
                                    self.selected.clear();
                                }
                                for row in &rows[lo..=hi] {
                                    self.selected.insert(row.path.clone());
                                }
                                if self.anchor.is_none() {
                                    self.anchor = Some(i);
                                }
                            } else if mods.command {
                                if !self.selected.remove(&e.path) {
                                    self.selected.insert(e.path.clone());
                                }
                                self.anchor = Some(i);
                            } else if e.is_dir {
                                click_dir = Some(e.path.clone());
                            } else {
                                self.selected.clear();
                                self.selected.insert(e.path.clone());
                                self.anchor = Some(i);
                            }
                        }
                    }
                });
            // Put the list back before acting on a click: `navigate` replaces
            // `self.rows` itself, and selecting needs the field intact.
            self.rows = rows;
            // (The keyboard cursor's scroll request is issued inside the
            // ScrollArea above, on the row's own rect — see there.)
            self.show_row_menu(ui.ctx());
            if let Some(d) = dbl.or(click_dir) {
                self.navigate(&d);
            }
            if let Some(path) = dbl_file {
                self.open_entry(path);
            }
        });
    }

    /// One row's context menu: the actions a user reaches for without
    /// double-clicking first.
    ///
    /// A persistent popup area, not `Response::context_menu`: the rows are laid
    /// out by `ScrollArea::show_rows`, which only builds the visible range, so a
    /// menu tied to one row's `Response` disappears the moment that row scrolls
    /// out of the range. The popup is redrawn each frame from
    /// [`Self::row_menu_click`] and closes on Escape, on a click outside it, or
    /// when an item is chosen.
    fn show_row_menu(&mut self, ctx: &egui::Context) {
        let Some(menu) = self.row_menu_click.clone() else {
            return;
        };
        let mut open = true;
        egui::Area::new(egui::Id::unique("zipnest-row-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(menu.at)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(200.0);
                    let item = |ui: &mut egui::Ui, text: &str| -> bool {
                        ui.add(
                            egui::Button::new(text)
                                .frame(false)
                                .min_size(egui::vec2(190.0, 24.0)),
                        )
                        .clicked()
                    };
                    let open_label = self.t("rowmenu.open");
                    if item(ui, &open_label) {
                        if menu.is_dir {
                            self.navigate(&menu.path);
                        } else {
                            self.open_entry(menu.path.clone());
                        }
                        open = false;
                    }
                    let extract_label = self.t("rowmenu.extract");
                    if item(ui, &extract_label) {
                        // The selection is already the scope the dialog reads.
                        self.begin_extract_dialog();
                        open = false;
                    }
                    if self.arch_is_editable() {
                        let remove_label = self.t("rowmenu.remove");
                        if item(ui, &remove_label) {
                            self.confirm_remove_names = menu.selection.clone();
                            self.confirm_remove = true;
                            open = false;
                        }
                    }
                    let copy_label = if menu.selection.len() > 1 {
                        self.t("rowmenu.copy_paths")
                            .replace("{n}", &menu.selection.len().to_string())
                    } else {
                        self.t("rowmenu.copy_path")
                    };
                    if item(ui, &copy_label) {
                        // Archive-internal paths — what the list shows — one per
                        // line, so pasting into Explorer's address bar or a
                        // shell gets the whole set.
                        let mut paths: Vec<String> = menu.selection.to_vec();
                        paths.sort();
                        ui.ctx().copy_text(paths.join("\n"));
                        self.notice = Some("rowmenu.copied".into());
                        open = false;
                    }
                    // Clicking anywhere outside the popup dismisses it, the way
                    // a real context menu behaves. The opening click itself is
                    // skipped: it happened before this rect existed.
                    let opening_frame = ui.ctx().cumulative_frame_nr() == menu.opened_at;
                    if !opening_frame
                        && ui.input(|i| i.pointer.any_click())
                        && !ui.rect_contains_pointer(ui.max_rect())
                    {
                        open = false;
                    }
                });
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.row_menu_click = None;
        }
    }

    /// Double-click on a file inside the archive: unpack just that entry into a
    /// scratch folder and hand the result to its own program.
    ///
    /// The alternative — the extract dialog — asks the user where to put a file
    /// they only wanted to look at. WinRAR and 7-Zip both do it this way.
    fn open_entry(&mut self, path: String) {
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            return;
        };
        if self.job_running() {
            return;
        }
        // A per-session folder (pid + a counter + the clock) under the temp
        // dir: predictable `%TEMP%\ZipNest-open\<stem>` names let another
        // process pre-create the folder as a junction pointing elsewhere, and
        // let two archives with the same stem share scratch files.
        let stem = std::path::Path::new(&self.archive_path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir()
            .join("ZipNest-open")
            .join(format!(
                "{}-{}-{nonce}",
                std::process::id(),
                if stem.is_empty() { "archive" } else { &stem }
            ));
        let dir = dir.to_string_lossy().into_owned();
        if let Some(old) = self.open_entry_dir.replace(dir.clone()) {
            if old != dir {
                let _ = std::fs::remove_dir_all(&old);
            }
        }
        let req = ExtractRequest {
            archive_id: id,
            sources: vec![path.clone()],
            dest: dir,
            // Looking at a file twice must not stop on a "file exists"
            // question: the copy in a scratch folder is ours to replace.
            on_conflict: "overwrite".into(),
            delete_archive: false,
            // Not a real extract: no dialog asked for a destination, so the
            // result window would report a place the user never chose.
            silent: true,
        };
        // The archive's own path for the entry, not its file name: extraction
        // keeps the folder structure, so `docs/notes.txt` lands at
        // `<dest>/docs/notes.txt` and joining only the name finds nothing.
        self.open_after_extract = Some(path);
        match self.begin_extract(req.clone(), self.archive_password.clone()) {
            None => {}
            Some(key) if is_password_key(&key) => {
                // Encrypted archive, no password yet: ask, and replay this.
                self.open_after_extract = None;
                self.password_prompt = Some(PasswordPrompt {
                    path: self.archive_path.clone(),
                    text: String::new(),
                    retry: key == "error.password_incorrect",
                    focus: true,
                    then: PasswordThen::Extract(req),
                });
            }
            Some(key) => {
                self.open_after_extract = None;
                self.job = None;
                self.error_key = Some(key.to_string()); self.error = Some(self.t(&key));
            }
        }
    }

    /// Shown when nothing is open. The window has always accepted drops, but
    /// nothing told the user so — this is that signpost.
    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size();
        if avail.x < 80.0 || avail.y < 80.0 {
            return;
        }
        let (outer, _) = ui.allocate_exact_size(avail, egui::Sense::hover());
        let card = outer.shrink2(egui::vec2(0.0, 2.0));
        let radius = egui::CornerRadius::same(theme::RADIUS_CARD);
        let dark = ui.visuals().dark_mode;
        let painter = ui.painter().clone();
        painter.add(
            egui::epaint::Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: egui::Color32::from_black_alpha(if dark { 80 } else { 16 }),
            }
            .as_shape(card, radius),
        );
        painter.rect_filled(card, radius, ui.visuals().window_fill);
        painter.rect_stroke(
            card,
            radius,
            egui::Stroke::new(1.0_f32, ui.visuals().window_stroke.color),
            egui::StrokeKind::Inside,
        );

        let border = egui::Rect::from_center_size(
            card.center(),
            egui::vec2(
                (card.width() - 80.0).clamp(240.0, 720.0),
                (card.height() - 80.0).max(260.0),
            ),
        );
        let accent = ui.visuals().hyperlink_color;
        let weak = theme::secondary(ui);
        let text = ui.visuals().text_color();
        painter.rect_filled(
            border,
            egui::CornerRadius::same(theme::RADIUS_CARD),
            theme::tint(accent, ui.visuals().panel_fill, 0.04),
        );
        dashed_rect(
            &painter,
            border,
            theme::RADIUS_CARD as f32,
            theme::tint(accent, ui.visuals().panel_fill, 0.34),
        );

        let icon_rect =
            egui::Rect::from_center_size(border.center() - egui::vec2(0.0, 62.0), egui::vec2(64.0, 64.0));
        painter.rect_filled(
            icon_rect,
            egui::CornerRadius::same(theme::tile_radius(64.0)),
            theme::tint(accent, ui.visuals().window_fill, 0.08),
        );
        painter.rect_stroke(
            icon_rect,
            egui::CornerRadius::same(theme::tile_radius(64.0)),
            egui::Stroke::new(1.0_f32, theme::tint(accent, ui.visuals().window_fill, 0.22)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            icon_rect.center(),
            egui::Align2::CENTER_CENTER,
            "\u{E896}",
            egui::FontId::proportional(30.0),
            accent,
        );
        painter.text(
            border.center() - egui::vec2(0.0, 2.0),
            egui::Align2::CENTER_CENTER,
            self.t("browser.drop_title"),
            egui::FontId::new(22.0, theme::bold_family()),
            text,
        );
        painter.text(
            border.center() + egui::vec2(0.0, 28.0),
            egui::Align2::CENTER_CENTER,
            self.t("browser.drop_hint"),
            egui::FontId::proportional(13.0),
            weak,
        );

        let open_rect = egui::Rect::from_center_size(
            border.center() + egui::vec2(-82.0, 68.0),
            egui::vec2(152.0, 36.0),
        );
        let open_label = format!("\u{E838}  {}", self.t("app.open"));
        let open = ui.put(
            open_rect,
            egui::Button::new(egui::RichText::new(open_label).color(theme::on_accent(ui)))
                .fill(accent)
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
                .stroke(egui::Stroke::NONE),
        );
        if open.clicked() {
            self.open_picker = true;
        }
        let new_rect = egui::Rect::from_center_size(
            border.center() + egui::vec2(82.0, 68.0),
            egui::vec2(152.0, 36.0),
        );
        let new_label = format!("\u{E710}  {}", self.t("create.new"));
        let new = ui.put(
            new_rect,
            egui::Button::new(egui::RichText::new(new_label).color(text))
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL)),
        );
        if new.clicked() {
            self.show_create = true;
            self.create_sources.clear();
            self.create_dest = String::new();
            self.clear_create_secrets();
        }

        if border.height() > 340.0 {
            let line_y = border.bottom() - 54.0;
            painter.hline(
                border.center().x - 180.0..=border.center().x + 180.0,
                line_y,
                egui::Stroke::new(1.0_f32, theme::divider(ui)),
            );
            painter.text(
                egui::pos2(border.center().x, border.bottom() - 28.0),
                egui::Align2::CENTER_CENTER,
                self.t("browser.formats"),
                egui::FontId::proportional(11.5),
                weak,
            );
        }
    }

    fn statusbar(&mut self, ui: &mut egui::Ui) {
        theme::status_bar(ui, |ui| {
            ui.horizontal(|ui| {
                let status = self.notice_text().unwrap_or_else(|| {
                    if self.archive.is_none() {
                        return String::new();
                    }
                    // A bare number told the user nothing; say what it counts.
                    if self.selected.is_empty() {
                        self.t("browser.count")
                            .replace("{count}", &self.rows.len().to_string())
                    } else {
                        self.t("browser.count_selected")
                            .replace("{selected}", &self.selected.len().to_string())
                            .replace("{count}", &self.rows.len().to_string())
                    }
                });
                ui.add(egui::Label::new(
                    egui::RichText::new(status).color(theme::secondary(ui)),
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let upd = self.update.lock().unwrap().state.clone();
                    if matches!(upd, UpdateState::Idle) {
                        if theme::ghost_button(ui, &self.t("update.check")).clicked() {
                            // A manual check ignores the 6-hour interval; the
                            // user asked for it now.
                            spawn_update_check(
                                Arc::clone(&self.update),
                                true,
                                None,
                                self.lang.clone(),
                                ui.ctx().clone(),
                            );
                        }
                    } else if matches!(upd, UpdateState::Checking) {
                        ui.add(egui::Spinner::new());
                    }
                    if theme::ghost_button(ui, &self.t("settings.donate")).clicked() {
                        self.show_donate = true;
                    }
                });
            });
        });
    }

    /// Start an extract request, routing a password refusal into its prompt.
    ///
    /// Shared by the extract dialog and the conflict question so a request that
    /// reaches either one behaves identically — including keeping everything it
    /// collected when the archive turns out to need a password.
    fn start_extract(&mut self, req: ExtractRequest, password: Option<String>) {
        match self.begin_extract(req.clone(), password) {
            None => {}
            Some(key) if is_password_key(&key) => {
                self.password_prompt = Some(PasswordPrompt {
                    path: self.archive_path.clone(),
                    text: String::new(),
                    retry: key == "error.password_incorrect",
                    focus: true,
                    then: PasswordThen::Extract(req),
                });
            }
            Some(key) => {
                self.error_key = Some(key.to_string());
                self.error = Some(self.t(&key));
            }
        }
    }

    /// Open the extract dialog with its defaults filled in. Shared by the
    /// toolbar button and the "解压到…" context-menu verb so the two cannot
    /// drift: the destination and the overwrite default are decided here once.
    fn begin_extract_dialog(&mut self) {
        self.extract_dest = self.default_extract_dest();
        // Deleting the source is destructive, so it never starts ticked: the
        // answer to "which folder" must not also authorise a deletion the user
        // did not ask for.
        self.delete_source = false;
        // No selection → extract the whole archive (empty paths tells the
        // engine to unpack everything).
        self.show_extract = true;
    }

    fn extract_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.show_extract;
        let mut close = false;
        // Filled inside the window closure; acted on below, where the conflict
        // question can consult the destination folder.
        let mut pending_extract: Option<ExtractRequest> = None;
        let arch_id = self.archive.as_ref().map(|a| a.id).unwrap_or(0);
        if self.archive.is_none() {
            self.show_extract = false;
            return;
        }
        let srcs = self.selected.clone();
        let t = self.t("extract.title");
        let center = ctx.content_rect().center() - egui::vec2(215.0, 110.0);
        egui::Window::new(t.clone())
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .default_width(430.0)
            .default_pos(center)
            .open(&mut open)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, &t, Some(&self.t("job.close"))) {
                    close = true;
                }
                // Selection is now a scope, not just a highlight: say so before the
                // fields, because "Extract" with rows selected means "these rows".
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(if srcs.is_empty() {
                            self.t("extract.scope_all")
                        } else {
                            self.t("extract.scope_selected")
                                .replace("{n}", &srcs.len().to_string())
                        })
                        .size(theme::TEXT_BODY)
                        .color(theme::secondary(ui)),
                    )
                    .wrap(),
                );
                ui.add_space(12.0);
                // Caption above the field, field across the whole width: a
                // destination path is the one thing here the user has to read in
                // full, and a caption column beside it spent a third of the dialog
                // on empty space and still cut long paths off.
                let label = self.t("extract.dest");
                theme::caption(ui, &label);
                // Right-to-left: the button is placed first and the field takes
                // the rest, so a long path can never squeeze it out. Laid out
                // in a box exactly one control tall, because `with_layout`
                // otherwise claims every point the window has and the dialog
                // grows a hand's width of empty space below the form.
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), theme::CONTROL_H),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if ui
                            .add_sized(
                                [72.0, theme::CONTROL_H],
                                egui::Button::new(self.t("extract.browse")),
                            )
                            .clicked()
                        {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                self.extract_dest = dir.to_str().unwrap_or("").to_string();
                            }
                        }
                        let field_w = (ui.available_width() - 8.0).max(80.0);
                        ui.add_sized(
                            [field_w, theme::CONTROL_H],
                            egui::TextEdit::singleline(&mut self.extract_dest),
                        );
                    },
                );
                let can = std::path::Path::new(self.extract_dest.trim()).is_absolute();
                // A relative path is refused by the service too, but saying so here
                // is the only place the user can act on it: a bare folder name used
                // to extract into the process's own working directory and still
                // report 完成.
                if !self.extract_dest.trim().is_empty() && !can {
                    // Red, not the usual dim hint: extracting into the wrong folder
                    // is a mistake the user can still fix, not a footnote.
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(self.t("extract.dest_absolute"))
                                .size(theme::TEXT_SMALL)
                                .color(error_color(ui)),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(theme::FIELD_GAP);
                // What happens to files that already exist is *not* a setting
                // and not a second decision here: it is asked once, when the
                // run actually starts (see `conflict_dialog`), because that is
                // the only moment the answer has a destination to apply to.
                // Deleting the source is only safe when everything in it is being
                // extracted; a partial selection would lose the rest. It is a
                // checkbox rather than a third button: a destructive action
                // sitting next to the one the user meant to press is one slip
                // away from losing the archive.
                let whole_archive = srcs.is_empty();
                if !whole_archive {
                    // A partially selected extract cannot delete the archive:
                    // the rest of it would go with it.
                    self.delete_source = false;
                }
                let delete_label = self.t("extract.delete");
                ui.add_enabled(
                    can && whole_archive,
                    egui::Checkbox::new(&mut self.delete_source, delete_label),
                )
                .on_hover_text(self.t("extract.delete_hint"));
                ui.add_space(24.0);
                // Windows' own order, left to right: the affirmative action
                // first, Cancel last. The group sits against the dialog's right
                // edge, which is where every Win11 dialog puts its actions.
                // No separator: 24 points of air already say "these are the
                // actions", and the old hairline also carried [取消] away on its
                // own line below the form.
                let clicked = ui
                    .allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), theme::CONTROL_H),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if ui.button(self.t("extract.cancel")).clicked() {
                                close = true;
                            }
                            theme::primary_button_enabled(ui, &self.t("extract.start"), can)
                                .clicked()
                        },
                    )
                    .inner;
                // Enter confirms (that is what a dialog is expected to do) — but not
                // while the password prompt is up: that prompt owns the keyboard,
                // and a shared Enter would start the extract behind its back.
                let prompt_open = self.password_prompt.is_some();
                let enter = !prompt_open && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if clicked || (can && enter) {
                    // Built here, acted on after the window closes: the answer
                    // depends on what is on disk, and a disk query does not
                    // belong inside the frame that draws the dialog.
                    pending_extract = Some(ExtractRequest {
                        archive_id: arch_id,
                        sources: srcs.iter().cloned().collect(),
                        dest: self.extract_dest.clone(),
                        // Filled in by `request_extract`, which knows whether
                        // there is anything to ask about.
                        on_conflict: String::new(),
                        delete_archive: self.delete_source,
                        silent: false,
                    });
                    close = true;
                }
                if !prompt_open && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
        // Cancel used to set `show_extract` inside the closure, which the line
        // below then overwrote — the button did nothing at all.
        self.show_extract = open && !close && self.job.is_none();
        if let Some(req) = pending_extract {
            self.request_extract(req);
        }
    }

    /// Act on 开始解压: ask about existing files *only if* there are some.
    ///
    /// Until v0.4.39 the conflict question was opened by the button press
    /// itself, so a brand-new destination — nothing in it at all — still got a
    /// "文件已存在" window. The question now comes from what is actually on
    /// disk: the service checks every name the run would write and reports how
    /// many are already taken.
    ///
    /// With nothing in the way the run starts immediately and carries
    /// `rename`. That is not an answer the user gave — nobody was asked — so it
    /// has to be the one that cannot destroy anything: the folder could be
    /// written to between the check and the first byte (two copies of ZipNest,
    /// or another program), and `rename` still never replaces a file. An
    /// `overwrite` default here would silently replace something nobody agreed
    /// to replace, which is the exact failure mode the v0.4.38 dialog existed to
    /// prevent.
    fn request_extract(&mut self, req: ExtractRequest) {
        let password = self.archive_password.clone();
        // Size guard first: a run already known to exceed the limit gets the
        // question *before* anything is written, instead of failing at the cap
        // after copying gigabytes.
        if let Some(limit) = self.svc.extract_limit() {
            match self
                .svc
                .count_extract_bytes(req.archive_id, req.sources.clone())
            {
                Ok(need) if need > limit => {
                    self.quota_prompt = Some(QuotaPrompt {
                        req,
                        password,
                        need_bytes: need,
                        limit_bytes: limit,
                    });
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    self.error_key = Some(e.key.to_string());
                    self.error = Some(self.t(&e.key));
                    return;
                }
            }
        }
        self.ask_conflicts_and_start(req, password);
    }

    /// The conflict question (when there is one) and then the run itself —
    /// shared by `request_extract` and the quota dialog's "continue anyway".
    fn ask_conflicts_and_start(&mut self, mut req: ExtractRequest, password: Option<String>) {
        match self
            .svc
            .count_conflicts(req.archive_id, req.sources.clone(), req.dest.clone())
        {
            // Nothing to ask about: straight to the progress window.
            Ok(0) => {
                req.on_conflict = "rename".into();
                self.start_extract(req, password);
            }
            Ok(_) => self.conflict_prompt = Some(ConflictPrompt { req, password }),
            // The question could not be asked (the archive went away, the
            // destination is not a full path). Reporting the reason is better
            // than starting a run whose conflict answer was never collected.
            Err(e) => {
                self.error_key = Some(e.key.to_string());
                self.error = Some(self.t(&e.key));
            }
        }
    }

    /// The "this run is over your extract limit" question.
    ///
    /// Two answers: remove the limit and continue (persisted, so the run and
    /// the next one go through), or cancel (nothing starts, nothing changes).
    fn quota_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.quota_prompt.take() else {
            return;
        };
        let mut cancel = false;
        let mut proceed = false;
        let title = self.t("quota.title");
        let body = self
            .t("quota.body")
            .replace("{size}", &format_size(prompt.need_bytes))
            .replace("{limit}", &format_size(prompt.limit_bytes));
        let response = egui::Modal::new(egui::Id::unique("zipnest-quota-window"))
            .frame(theme::dialog_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(452.0);
                ui.horizontal(|ui| {
                    let ink = ui.visuals().hyperlink_color;
                    let (tile, _) =
                        ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(
                        tile,
                        egui::CornerRadius::same(theme::tile_radius(34.0)),
                        theme::tint(ink, ui.visuals().window_fill, 0.10),
                    );
                    p.rect_stroke(
                        tile,
                        egui::CornerRadius::same(theme::tile_radius(34.0)),
                        egui::Stroke::new(
                            1.0_f32,
                            theme::tint(ink, ui.visuals().window_fill, 0.27),
                        ),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        tile.center(),
                        egui::Align2::CENTER_CENTER,
                        "\u{E946}",
                        egui::FontId::proportional(17.0),
                        ink,
                    );
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        ui.label(theme::emphasis(title.clone()).size(18.0));
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(body.clone())
                                    .size(12.5)
                                    .color(theme::secondary(ui)),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.add_space(20.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), theme::CONTROL_H),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if theme::outline_button(ui, &self.t("quota.cancel")).clicked() {
                            cancel = true;
                        }
                        if theme::primary_button(ui, &self.t("quota.continue")).clicked() {
                            proceed = true;
                        }
                    },
                );
            });
        if response.backdrop_response.clicked() {
            cancel = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if cancel {
            return;
        }
        if proceed {
            // Persist the "no limit" answer: the same run (and any next run of
            // the same archive) must not be cut short by the old cap.
            if let Err(e) = self.svc.clear_extract_limit() {
                self.error_key = Some(e.key.to_string());
                self.error = Some(self.t(&e.key));
                return;
            }
            self.settings.max_extract_bytes = zipnest_ipc::EXTRACT_LIMIT_UNLIMITED;
            let password = prompt.password.take();
            self.ask_conflicts_and_start(prompt.req, password);
            return;
        }
        // No answer yet (the window was simply repainted): keep asking.
        self.quota_prompt = Some(prompt);
    }

    /// Put a job on screen. Every start goes through here so a timer left over
    /// from the previous job cannot close the window out from under this one:
    /// `close_at` is two seconds away at the end of an auto-closed run, and a
    /// new job begun inside that window used to inherit it and vanish mid-run.
    fn begin_job(&mut self, job: JobState) {
        self.close_at = None;
        self.last_job_kind = job.kind;
        // Every result window is a fresh snapshot of one job: lists left from
        // the previous job (extract renames, conflict renames, skipped links,
        // MOTW counts, failed-entry detail) must not leak into it.
        self.renamed_entries.clear();
        self.conflict_renamed_entries.clear();
        self.motw_unmarked = 0;
        self.error_detail.clear();
        self.skipped_links.clear();
        self.job = Some(job);
    }

    /// Start an extract job and point the progress window at it.
    ///
    /// Returns the error key when the job was refused. A refusal for want of a
    /// password is left to the caller: that caller has the dialog's inputs and
    /// can reopen the password prompt with them intact, instead of showing an
    /// error the user can do nothing about.
    fn begin_extract(&mut self, req: ExtractRequest, password: Option<String>) -> Option<String> {
        self.last_extract = Some(req.clone());
        self.begin_job(JobState {
            job_id: 0,
            title: self.t("extract.title"),
            delete_archive: req.delete_archive,
            dest: req.dest.clone(),
            ..Default::default()
        });
        match self.svc.extract_with_delete(
            req.archive_id,
            req.sources,
            req.dest,
            Some(req.on_conflict),
            password,
            req.delete_archive,
        ) {
            Ok(jid) => {
                if let Some(job) = self.job.as_mut() {
                    job.job_id = jid;
                }
                None
            }
            Err(e) => {
                self.job = None;
                Some(e.key)
            }
        }
    }

    /// Start a CRC test job and point the progress window at it.
    ///
    /// Returns the error key when the job was refused; a password refusal is
    /// left to the caller, which re-arms the prompt with the request intact.
    fn begin_test(&mut self, req: TestRequest, password: Option<String>) -> Option<String> {
        self.begin_job(JobState {
            job_id: 0,
            kind: JobKind::Test,
            title: self.t("test.title"),
            ..Default::default()
        });
        match self.svc.test_archive(req.archive_id, req.sources, password) {
            Ok(jid) => {
                if let Some(job) = self.job.as_mut() {
                    job.job_id = jid;
                }
                None
            }
            Err(e) => {
                self.job = None;
                Some(e.key)
            }
        }
    }

    /// Toolbar / context-menu entry for the test: start it, or ask for the
    /// password first when the selection is encrypted and none is known.
    fn start_test(&mut self) {
        let Some(id) = self.archive.as_ref().map(|a| a.id) else {
            return;
        };
        if self.job_running() {
            return;
        }
        let req = TestRequest {
            archive_id: id,
            sources: if self.selected.is_empty() {
                Vec::new()
            } else {
                self.selected.iter().cloned().collect()
            },
        };
        // The selection decides whether a password is needed, and the service
        // refuses *before* the job starts — same rule as extraction. Ask here
        // so the prompt owns the keyboard instead of a job failing behind it.
        let any_encrypted = self
            .archive
            .as_ref()
            .map(|_| self.selection_needs_password())
            .unwrap_or(false);
        if any_encrypted && self.archive_password.is_none() {
            self.password_prompt = Some(PasswordPrompt {
                path: self.archive_path.clone(),
                text: String::new(),
                retry: false,
                focus: true,
                then: PasswordThen::Test(req),
            });
            return;
        }
        match self.begin_test(req.clone(), self.archive_password.clone()) {
            None => {}
            Some(key) if is_password_key(&key) => {
                self.password_prompt = Some(PasswordPrompt {
                    path: self.archive_path.clone(),
                    text: String::new(),
                    retry: key == "error.password_incorrect",
                    focus: true,
                    then: PasswordThen::Test(req),
                });
            }
            Some(key) => {
                self.error_key = Some(key.to_string());
                self.error = Some(self.t(&key));
            }
        }
    }

    /// Is the open archive one the app can edit in place (ZIP / 7z)?
    fn arch_is_editable(&self) -> bool {
        self.archive
            .as_ref()
            .is_some_and(|a| matches!(a.container.as_str(), "zip" | "7z"))
    }

    /// Does the current selection contain an encrypted entry the archive was
    /// not opened with a password for?
    ///
    /// The UI only holds the root listing (`archive.entries`), so the answer
    /// has to come from the service's cached full list. The cheap honest answer
    /// here is the archive-level flag: if the archive was opened without a
    /// password and has any encrypted entry anywhere, the run will be refused.
    fn selection_needs_password(&self) -> bool {
        self.archive.as_ref().map(|a| a.encrypted).unwrap_or(false)
    }

    /// The password prompt.
    ///
    /// Shown whenever the engine needs a password to open an archive or to
    /// extract from one. It remembers what the user was doing, so one password
    /// is enough: the open or the extract that triggered it runs again as soon
    /// as the field is submitted.
    fn password_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.password_prompt.take() else {
            return;
        };
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        let title = self.t("password.title");
        let center = ctx.content_rect().center() - egui::vec2(190.0, 60.0);
        egui::Window::new(title.clone())
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .default_width(380.0)
            .default_pos(center)
            .open(&mut open)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, &title, Some(&self.t("job.close"))) {
                    cancel = true;
                }
                ui.add(egui::Label::new(self.t("password.prompt")).wrap());
                // Which archive is asking. Names are the only thing the user
                // can match against the window they dragged in.
                let name = prompt
                    .path
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(&prompt.path)
                    .to_string();
                ui.label(
                    egui::RichText::new(name)
                        .size(theme::TEXT_SMALL)
                        .color(theme::secondary(ui)),
                );
                if prompt.retry {
                    ui.colored_label(error_color(ui), self.t("password.wrong"));
                }
                let field = ui.add_sized(
                    [ui.available_width(), theme::CONTROL_H],
                    egui::TextEdit::singleline(&mut prompt.text)
                        .password(true)
                        .hint_text(self.t("password.hint")),
                );
                if prompt.focus {
                    field.request_focus();
                    prompt.focus = false;
                }
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let can = !prompt.text.is_empty();
                ui.add_space(14.0);
                ui.separator();
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if theme::primary_button_enabled(ui, &self.t("password.ok"), can).clicked() {
                        submit = true;
                    }
                    if ui.button(self.t("password.cancel")).clicked() {
                        cancel = true;
                    }
                });
                if entered && can {
                    submit = true;
                }
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if submit {
            let password = std::mem::take(&mut prompt.text);
            let then = std::mem::replace(&mut prompt.then, PasswordThen::Open);
            match then {
                PasswordThen::Open => {
                    // A refusal re-arms the prompt from inside here, so nothing
                    // is restored afterwards.
                    let path = prompt.path.clone();
                    self.open_archive_with_password(&path, Some(password));
                }
                PasswordThen::QuickExtract { path, how } => {
                    let target = prompt.path.clone();
                    self.open_archive_with_password(&target, Some(password));
                    if self.archive.is_some() {
                        self.quick_extract_open_archive(&path, how);
                    }
                }
                PasswordThen::Extract(req) => {
                    self.show_extract = false;
                    // The run still has to pass the size guard: a big archive
                    // unlocked by a password must get the same pre-flight
                    // question as one that was already open.
                    self.request_extract(req);
                }
                PasswordThen::Update(req) => {
                    self.start_update(req, Some(password));
                }
                PasswordThen::Test(req) => {
                    match self.begin_test(req.clone(), Some(password)) {
                        None => {}
                        Some(key) if is_password_key(&key) => {
                            self.password_prompt = Some(PasswordPrompt {
                                path: prompt.path.clone(),
                                text: String::new(),
                                retry: true,
                                focus: true,
                                then: PasswordThen::Test(req),
                            });
                        }
                        Some(key) => {
                            self.error_key = Some(key.to_string());
                            self.error = Some(self.t(&key));
                        }
                    }
                }
            }
            return;
        }
        // Cancelled, closed with the window button, or simply repainted: only
        // the first two drop the prompt.
        if cancel || !open {
            return;
        }
        self.password_prompt = Some(prompt);
    }

    /// Put the "these files already exist" question, when there is one.
    ///
    /// This is the only point in the app where a conflict is decided. It opens
    /// only when the destination really holds one of the names this run would
    /// write — decided by [`Self::request_extract`] from a listing of every
    /// destination folder — so a run with nothing in the way starts without
    /// this window appearing at all.
    ///
    /// Three answers, all of them real engine policies, plus Cancel. Cancel is
    /// a real answer too: the extraction does not start.
    fn conflict_dialog(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.conflict_prompt.take() else {
            return;
        };
        let mut cancel = false;
        let title = self.t("conflict.title");
        let response = egui::Modal::new(egui::Id::unique("zipnest-conflict-window"))
            .frame(theme::dialog_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(452.0);
                ui.horizontal(|ui| {
                    let ink = ui.visuals().hyperlink_color;
                    let (tile, _) =
                        ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(
                        tile,
                        egui::CornerRadius::same(theme::tile_radius(34.0)),
                        theme::tint(ink, ui.visuals().window_fill, 0.10),
                    );
                    p.rect_stroke(
                        tile,
                        egui::CornerRadius::same(theme::tile_radius(34.0)),
                        egui::Stroke::new(
                            1.0_f32,
                            theme::tint(ink, ui.visuals().window_fill, 0.27),
                        ),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        tile.center(),
                        egui::Align2::CENTER_CENTER,
                        "\u{E946}",
                        egui::FontId::proportional(17.0),
                        ink,
                    );
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        ui.label(theme::emphasis(title.clone()).size(18.0));
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(self.t("conflict.body"))
                                    .size(12.5)
                                    .color(theme::secondary(ui)),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.add_space(20.0);
                // Windows' order and Win11's placement: the actions against the
                // right edge, the affirmative one first, Cancel last and
                // separated by air rather than a hairline.
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), theme::CONTROL_H),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if theme::outline_button(ui, &self.t("extract.cancel")).clicked() {
                            cancel = true;
                        }
                        let mut set = None;
                        for (value, key) in CONFLICT_CHOICES {
                            let response = if value == "rename" {
                                theme::primary_button(ui, &self.t(key))
                            } else {
                                theme::outline_button(ui, &self.t(key))
                            };
                            if response.clicked() {
                                set = Some(value);
                            }
                        }
                        set
                    },
                )
                .inner
            });
        let answer = response.inner;
        if response.backdrop_response.clicked() {
            cancel = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if cancel {
            return;
        }
        match answer {
            Some(policy) => {
                let mut req = prompt.req;
                req.on_conflict = policy.to_string();
                self.start_extract(req, prompt.password);
            }
            // No answer yet (the window was simply repainted): keep asking.
            None => self.conflict_prompt = Some(prompt),
        }
    }

    /// Draw the create page, in the main window, instead of the archive view.
    /// It is a page rather than a window: the toolbar becomes the Back row, the
    /// archive list gives way to the form, and the app keeps showing exactly one
    /// window. It arrived here by way of two dead ends, both worth remembering:
    /// an embedded `egui::Window` was clipped by the archive list in a small
    /// window (the bottom rows and the start button fell outside the frame), and
    /// the separate OS window that replaced it (v0.4.34–v0.4.36) had to be
    /// re-centred on the main window every frame it was open, because an
    /// immediate viewport's builder is patched per frame and a position
    /// recomputed from the main window's rect emits an `OuterPosition` command
    /// whenever the main window moves — so the wizard snapped back to the middle
    /// mid-drag. A page has none of those problems: it cannot drift away from
    /// the window it belongs to, cannot be occluded by it, and takes no taskbar
    /// button. Settings has been a page since v0.4.14 for the same reasons.
    ///
    /// Returns true when it is done — started, or cancelled.
    fn create_page(&mut self, ui: &mut egui::Ui) -> bool {
        // Same panel ids as the archive page ("toolbar" / "status"): only one of
        // the branches draws per frame, so the page takes those seats over
        // instead of stacking bars underneath them.
        let panel_fill = ui.visuals().panel_fill;
        let back = egui::Panel::top("toolbar")
            .frame(egui::Frame::NONE.fill(panel_fill))
            .show(ui, |ui| self.create_header(ui))
            .inner;
        let mut finished = false;
        egui::Panel::bottom("status")
            .frame(egui::Frame::NONE.fill(panel_fill))
            .show(ui, |ui| {
                // Same strip as the archive page's status bar; the buttons that
                // start or abandon the job live here, where they cannot scroll out
                // of reach behind a tall form.
                theme::status_bar(ui, |ui| finished = self.create_actions(ui));
            });
        // A scroll area, not a bare panel: the form grows when the password
        // confirmation appears, and a short window must scroll it rather than
        // clip it.
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(panel_fill))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Capped and centred, like Settings: past a readable
                        // measure the extra width would sit as a dead strip on
                        // the right.
                        let avail = ui.available_width();
                        let col = avail.min(720.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(avail, f32::INFINITY),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(col, f32::INFINITY),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| self.create_form(ui),
                                );
                            },
                        );
                    });
            });
        finished || back
    }

    /// The create page's top row: Back, then the page title — the same shape as
    /// the Settings header.
    fn create_header(&mut self, ui: &mut egui::Ui) -> bool {
        let mut back = false;
        theme::top_bar(ui, |ui| {
            ui.horizontal(|ui| {
                let back_label = format!("\u{E72B}  {}", self.t("settings.back"));
                if theme::ghost_button(ui, &back_label).clicked() {
                    back = true;
                }
                ui.add_space(4.0);
                ui.add(egui::Label::new(
                    theme::emphasis(self.t("create.title")).size(22.0),
                ));
            });
        });
        back
    }

    /// Leave the create page and hand the frame back to the archive view.
    ///
    /// The overwrite question goes with it: it is about one destination the page
    /// was pointing at, and reopening the page on a different one must not
    /// inherit it.
    fn cancel_create(&mut self) {
        self.show_create = false;
        self.create_confirm_overwrite = false;
        self.create_confirm_volumes = 0;
        self.create_confirm_dest.clear();
        // The wizard is over: a password typed for it must not stay in memory
        // to pre-fill the next one (a new archive silently encrypted with a
        // forgotten password, or the dots on screen revealing it was typed).
        self.clear_create_secrets();
    }

    /// Drop the create wizard's password fields. Called wherever the wizard is
    /// closed or reopened, and once a job has taken the values over.
    fn clear_create_secrets(&mut self) {
        self.create_password.clear();
        self.create_password_confirm.clear();
    }

    /// Everything the create page is for: sources, destination, format, level,
    /// method, password, volume, and the two 7z-only extras. The actions that
    /// start or abandon the job sit in the page's footer, not here, so the start
    /// button stays reachable on a short window.
    fn create_form(&mut self, ui: &mut egui::Ui) {
            ui.label(self.t("create.sources"));
            // Side by side, and the list scrolls on its own: a hundred-file
            // source list must not push the format and password rows out of
            // reach.
            ui.horizontal(|ui| {
                if ui.button(self.t("create.add_files")).clicked() {
                    let all = self.t("pick.all");
                    if let Some(files) = rfd::FileDialog::new().add_filter(all, &["*"]).pick_files()
                    {
                        for f in files {
                            if let Some(s) = f.to_str() {
                                if !self.create_sources.contains(&s.to_string()) {
                                    self.create_sources.push(s.to_string());
                                }
                            }
                        }
                    }
                    self.refresh_default_dest();
                }
                if ui.button(self.t("create.add_folder")).clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        if let Some(s) = dir.to_str() {
                            if !self.create_sources.contains(&s.to_string()) {
                                self.create_sources.push(s.to_string());
                            }
                        }
                    }
                    self.refresh_default_dest();
                }
            });
            if !self.create_sources.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("zipnest-create-sources")
                    .max_height(72.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for s in &self.create_sources.clone() {
                            ui.label(format!("• {s}"));
                        }
                    });
            }
            ui.add_space(12.0);
            let dest_label = self.t("create.dest");
            // Read-only on purpose. A bare name typed here used to be handed to
            // the engine as-is, so the archive was written relative to whatever
            // working directory the shell happened to pass us and the user could
            // not find it. The path is now always picked with 浏览…, or filled in
            // next to the sources before the dialog opens.
            let dest_hint = self.t("create.dest_hint");
            theme::caption(ui, &dest_label);
            // Right-to-left, in a box exactly one control tall: egui's
            // `with_layout` takes every point left in the ui, and inside a
            // field that meant the row grew to fill the window. The button is
            // placed first and the field takes the rest, so no translated
            // label can push the button off the edge ("Browse…" in English
            // used to).
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), theme::CONTROL_H),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    let browse_w = 72.0;
                    if ui
                        .add_sized(
                            [browse_w, theme::CONTROL_H],
                            egui::Button::new(self.t("extract.browse")),
                        )
                        .clicked()
                    {
                        // The Save-As dialog used to open with an empty file name and
                        // an "All files" filter, so 保存 did nothing until the user
                        // typed a name themselves — which reads as "browse cannot
                        // select anything". Pre-fill a sensible name, match the
                        // format.
                        let format = self.create_format.clone();
                        let (desc_key, exts) = format_filter(&format);
                        let desc = self.t(desc_key);
                        let picked = rfd::FileDialog::new()
                            .set_file_name(suggested_archive_name(&self.create_sources, &format))
                            .add_filter(desc, exts)
                            .save_file();
                        if let Some(p) = picked {
                            self.create_dest = p.to_str().unwrap_or("").to_string();
                        }
                    }
                    let field_w = (ui.available_width() - 8.0).max(80.0);
                    ui.add_sized(
                        [field_w, theme::CONTROL_H],
                        egui::TextEdit::singleline(&mut self.create_dest)
                            .interactive(false)
                            .hint_text(dest_hint),
                    );
                },
            );
            ui.add_space(theme::FIELD_GAP);
            // From here down every row is `theme::field`: caption, then the
            // control across the full width. `horizontal_wrapped` is what lets
            // the six format chips wrap onto a second line in a narrow window
            // instead of running off the right edge — tar.xz used to be cut in
            // half at the wizard's own minimum width.
            let label = self.t("create.format");
            let hint = self.t("help.format");
            let (_, mark) = theme::field(ui, &label, true, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for f in ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz"] {
                        let sel = self.create_format == f;
                        if theme::chip(ui, sel, f).clicked() {
                            self.create_format = f.to_string();
                            // Format-specific extras must not survive a format
                            // that cannot use them: SFX and split volumes are
                            // 7z/ZIP-only, header encryption is 7z-only, and
                            // the TAR family cannot encrypt at all. Leaving
                            // them set made the engine refuse the whole job
                            // with a generic "operation failed".
                            if f != "7z" {
                                self.create_encrypt_names = false;
                                self.create_sfx = false;
                            }
                            if !matches!(f, "zip" | "7z") {
                                self.create_volume = "off".into();
                            }
                            if matches!(f, "tar" | "tar.gz" | "tar.bz2" | "tar.xz") {
                                self.create_password.clear();
                                self.create_password_confirm.clear();
                            }
                            self.create_dest = retarget_archive_ext(&self.create_dest, f);
                            self.refresh_default_dest();
                        }
                    }
                });
            });
            self.help_hint(ui, mark, &label, &hint);
            let label = self.t("create.level");
            let hint = self.t("help.level");
            let (_, mark) = theme::field(ui, &label, true, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for l in ["store", "fastest", "normal", "maximum", "ultra"] {
                        let sel = self.create_level == l;
                        let lbl = self.t(&format!("create.level.{l}"));
                        if theme::chip(ui, sel, &lbl).clicked() {
                            self.create_level = l.to_string();
                        }
                    }
                });
            });
            self.help_hint(ui, mark, &label, &hint);
            let label = self.t("create.method");
            let hint = self.t("help.method");
            let (_, mark) = theme::field(ui, &label, true, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for m in ["auto", "copy", "deflate", "lzma2", "bzip2"] {
                        let sel = self.create_method == m;
                        let lbl = self.t(&format!("create.method.{m}"));
                        if theme::chip(ui, sel, &lbl).clicked() {
                            self.create_method = m.to_string();
                        }
                    }
                });
            });
            self.help_hint(ui, mark, &label, &hint);
            let label = self.t("create.password");
            let hint = self.t("help.password");
            let (_, mark) = theme::field(ui, &label, true, |ui| {
                // 220 rather than the full width: a password field wider than
                // the eye can follow reads as a text area, and the row would
                // stretch to the window edge for nothing.
                ui.add_sized(
                    [220.0, theme::CONTROL_H],
                    egui::TextEdit::singleline(&mut self.create_password).password(true),
                );
            });
            self.help_hint(ui, mark, &label, &hint);
            if !self.create_password.is_empty() {
                // A typo here produces an archive nobody can open, and the
                // mistake stays invisible until someone tries. The password
                // itself is never stored anywhere, so there is no way to
                // recover it after the fact.
                let confirm = self.t("create.password_confirm");
                theme::caption(ui, &confirm);
                ui.add_sized(
                    [220.0, theme::CONTROL_H],
                    egui::TextEdit::singleline(&mut self.create_password_confirm).password(true),
                );
                if self.create_password != self.create_password_confirm
                    && !self.create_password_confirm.is_empty()
                {
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(
                        egui::RichText::new(self.t("create.password_mismatch"))
                            .size(theme::TEXT_SMALL)
                            .color(error_color(ui)),
                    ));
                }
                ui.add_space(theme::FIELD_GAP);
            }
            if self.create_format == "7z" {
                let lbl = self.t("create.encrypt_names");
                let hint = self.t("help.encrypt_names");
                let mark = theme::check_field(ui, &lbl, &mut self.create_encrypt_names, true);
                self.help_hint(ui, mark, &lbl, &hint);
            }
            // Volumes exist for ZIP and 7z only. Showing the chips for the TAR
            // family let the user pick one and then fail at the engine with a
            // generic error, so the row only appears where it applies.
            if matches!(self.create_format.as_str(), "zip" | "7z") {
                let label = self.t("create.volume");
                let hint = self.t("help.volume");
                let (_, mark) = theme::field(ui, &label, true, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for v in ["off", "10m", "100m", "1g", "custom"] {
                            let sel = self.create_volume == v;
                            let lbl = self.t(&format!("create.volume.{v}"));
                            if theme::chip(ui, sel, &lbl).clicked() {
                                self.create_volume = v.to_string();
                            }
                        }
                        if self.create_volume == "custom" {
                            ui.add_sized(
                                [80.0, theme::CONTROL_H],
                                egui::TextEdit::singleline(&mut self.create_custom_volume),
                            );
                        }
                    });
                });
                self.help_hint(ui, mark, &label, &hint);
            }
            if self.create_format == "7z" {
                let lbl = self.t("create.sfx");
                if theme::check_field(ui, &lbl.clone(), &mut self.create_sfx, false).is_some_and(|r| r.changed()) {
                    // A self-extracting archive is an .exe by nature: keep the
                    // destination's extension in step so double-clicking the
                    // result runs it instead of reopening it in ZipNest.
                    self.create_dest = retarget_archive_ext(&self.create_dest, if self.create_sfx { "exe" } else { "7z" });
                    if self.create_sfx && self.create_volume != "off" {
                        self.create_volume = "off".into();
                    }
                }
            }
    }

    /// The create page's footer: the overwrite question when one is pending,
    /// otherwise why 开始创建 is grey plus that button and 取消. Returns true when
    /// the page is done — started, or cancelled.
    ///
    /// It is a panel of its own rather than the tail of the form for the reason
    /// the page exists at all: the form is taller than a normal window, and a
    /// start button that scrolls out of reach is the original complaint.
    fn create_actions(&mut self, ui: &mut egui::Ui) -> bool {
        let svc = self.svc.clone();
        let mut finished = false;
        {
            ui.add_space(6.0);
            // The engine resolves a relative destination against the process
            // working directory, which for a shell-launched window is nowhere
            // the user would look, so only a full path may start a job.
            let dest = self.create_dest.trim().to_string();
            let dest_absolute = std::path::Path::new(&dest).is_absolute();
            let password_ok = self.create_password.is_empty()
                || self.create_password == self.create_password_confirm;
            // A custom volume size that does not parse (or is below the floor)
            // is not "no volumes": it is a value the user typed and must fix.
            // Silently dropping to a single file hid the mistake.
            let custom_volume_bad = self.create_volume == "custom"
                && parse_volume(&self.create_custom_volume).is_none();
            let can = !self.create_sources.is_empty()
                && dest_absolute
                && password_ok
                && !custom_volume_bad;
            // Writing over an existing archive replaces it atomically and
            // irreversibly: `create.rs` renames the finished temp file onto the
            // target, so the old one is gone whatever the user meant. The
            // destination is pre-filled next to the sources, which is exactly
            // where an earlier archive of the same name usually sits, so this
            // is a realistic accident rather than a corner case.
            //
            // 分卷时落盘的是 `<dest>.001`、`.002`…，不带后缀的 `dest` 既不生成
            // 也不会被碰 —— 只看那个文件，分卷覆盖掉别人的整串旧卷时一个字都
            // 不会提示。所以两支互斥：不分卷问那个文件，分卷问那串同名卷。
            let replaces_file = dest_absolute && std::path::Path::new(&dest).is_file();
                            let volume_bytes = if matches!(self.create_format.as_str(), "zip" | "7z") {
                                match self.create_volume.as_str() {
                                    "off" => None,
                                    "10m" => Some(10 * 1024 * 1024),
                                    "100m" => Some(100 * 1024 * 1024),
                                    "1g" => Some(1024 * 1024 * 1024),
                                    "custom" => parse_volume(&self.create_custom_volume),
                                    _ => None,
                                }
                            } else {
                                None
                            };
            // A destination that vanished between frames must not leave the
            // question standing. 分卷那一支也是：确认框挂着的每一帧都会走到这里，
            // 所以这里只查一个 `.001` 的 metadata，不扫目录 —— 数卷只在用户
            // 按下开始创建的那一刻做一次。用户把分卷关掉也撤掉这个问题。
            if self.create_confirm_overwrite {
                let still = if self.create_confirm_volumes > 0 {
                    volume_bytes.is_some()
                        && self.create_confirm_dest == dest
                        && std::path::Path::new(&format!("{dest}.001")).is_file()
                } else {
                    volume_bytes.is_none() && replaces_file
                };
                if !still {
                    self.create_confirm_overwrite = false;
                    self.create_confirm_volumes = 0;
                    self.create_confirm_dest.clear();
                }
            }
            // Pressing 开始创建 onto an existing archive swaps the button for
            // the confirmation row rather than adding a row below it: this
            // wizard is already tall enough to run past the window edge, and a
            // confirmation whose own buttons fall outside the dialog is worse
            // than no confirmation at all.
            let mut proceed = false;
            let mut start_clicked = false;
            let mut cancel_clicked = false;
            if self.create_confirm_overwrite {
                // 分卷与单文件是两件事，文案必须分开：单文件那份说的是「这里
                // 已经有一个压缩包」，对着五个 `.001..005` 说这句会让用户以为
                // 要动的只是一样东西。
                let warning = if self.create_confirm_volumes > 0 {
                    self.t("create.overwrite_warning_volumes")
                        .replace("{path}", &dest)
                        .replace("{count}", &self.create_confirm_volumes.to_string())
                } else {
                    self.t("create.overwrite_warning").replace("{path}", &dest)
                };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(warning)
                            .size(theme::TEXT_SMALL)
                            .color(error_color(ui)),
                    )
                    .wrap(),
                );
                let (yes, no) = ui
                    .horizontal(|ui| {
                        (
                            ui.button(self.t("create.overwrite_confirm")).clicked(),
                            ui.button(self.t("create.overwrite_cancel")).clicked(),
                        )
                    })
                    .inner;
                if no {
                    // Only the question is dismissed. Closing the wizard would
                    // throw away the source list, and reopening it clears that
                    // list too — so the answer to "not here" must leave the
                    // work in place for the user to point somewhere else.
                    self.create_confirm_overwrite = false;
                    self.create_confirm_volumes = 0;
                    self.create_confirm_dest.clear();
                }
                proceed = can && yes;
            } else {
                // Actions against the right edge, in Windows' order: the
                // affirmative one first, then Cancel. The reason the main button
                // is grey sits to their left, on the same line, so the user does
                // not have to look somewhere else to find out why.
                ui.horizontal(|ui| {
                    // Why the button is grey, said where it is grey rather than
                    // left for the user to work out.
                    if !can {
                        let why = if self.create_sources.is_empty() {
                            "create.need_sources"
                        } else if !dest_absolute {
                            "create.need_dest"
                        } else if !password_ok {
                            "create.need_password"
                        } else {
                            "create.need_volume"
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(self.t(why))
                                    .size(theme::TEXT_SMALL)
                                    .color(theme::secondary(ui)),
                            )
                            .truncate(),
                        );
                    }
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), theme::CONTROL_H),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            cancel_clicked = ui.button(self.t("extract.cancel")).clicked();
                            start_clicked =
                                theme::primary_button_enabled(ui, &self.t("create.start"), can)
                                    .clicked();
                        },
                    );
                });
                let enter = can && ui.input(|i| i.key_pressed(egui::Key::Enter));
                // 扫目录只发生在「用户按下开始创建」这一刻：每帧都数一遍会在
                // 拖动窗口里反复 IO。分卷时只看那串卷（不带后缀的 `dest` 这一支
                // 不会被写，问了反而是假警报），否则只看那个文件。
                if start_clicked || enter {
                    let volumes = if volume_bytes.is_some() {
                        existing_volumes(&dest)
                    } else {
                        0
                    };
                    let collides = if volume_bytes.is_some() {
                        volumes > 0
                    } else {
                        replaces_file
                    };
                    if collides {
                        self.create_confirm_overwrite = true;
                        self.create_confirm_volumes = volumes;
                        self.create_confirm_dest = dest.clone();
                    } else {
                        proceed = true;
                    }
                }
            }
            if proceed {
                self.create_confirm_overwrite = false;
                self.create_confirm_volumes = 0;
                self.create_confirm_dest.clear();
                let req = CreateRequest {
                    format: self.create_format.clone(),
                    level: self.create_level.clone(),
                    method: self.create_method.clone(),
                    password: if self.create_password.is_empty() {
                        None
                    } else {
                        Some(self.create_password.clone())
                    },
                    encrypt_names: if self.create_encrypt_names {
                        Some(true)
                    } else {
                        None
                    },
                    volume_bytes,
                    sfx: if self.create_sfx {
                        Some("gui".into())
                    } else {
                        None
                    },
                };
                self.begin_job(JobState {
                    job_id: 0,
                    kind: JobKind::Create,
                    title: self.t("create.title"),
                    // The archive itself is the result, but the button next to
                    // it opens a folder, so remember the folder it lands in.
                    dest: std::path::Path::new(&self.create_dest)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ..Default::default()
                });
                // 上一次任务的跳过列表属于上一次任务。
                self.skipped_links.clear();
                match svc.create_archive(self.create_sources.clone(), self.create_dest.clone(), req)
                {
                    Ok(jid) => {
                        if let Some(job) = self.job.as_mut() {
                            job.job_id = jid;
                        }
                    }
                    Err(e) => {
                        self.error_key = Some(e.key.to_string()); self.error = Some(self.t(&e.key));
                        self.job = None;
                    }
                }
                // The job takes over from here: the progress window reports it
                // and the form has said everything it has to say. The password
                // has been handed to the job; the form must not keep it.
                self.clear_create_secrets();
                finished = true;
            }
            if cancel_clicked || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                finished = true;
            }
        }
        finished
    }

    /// The scrolling half of the Settings page.
    ///
    /// It draws nothing else: the header and the Save/Cancel row are separate
    /// panels of the same window, so this body may take every point left over
    /// without pushing the footer out of sight.
    fn settings_body(&mut self, ui: &mut egui::Ui) {
        // Padding only: the page owns the whole window now, so it needs the
        // gutters the card used to supply, but not its border or rounding.
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(28, 10))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // The column follows the window, and when the window is
                        // wider than a readable measure it is *centred* rather
                        // than pinned left. Pinned left, every point past the cap
                        // piled up on the right as a dead strip; centred, the same
                        // gap is split evenly and reads as a margin.
                        let avail = ui.available_width();
                        let col = avail.min(900.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(avail, f32::INFINITY),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(col, f32::INFINITY),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                theme::section(ui, &self.t("settings.section.general"));
                                theme::group(ui, |ui| {
                                    let label = self.t("settings.language");
                                    theme::field(ui, &label, false, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for (v, k) in [
                                                ("system", "settings.language.system"),
                                                ("zh-CN", "settings.language.zh"),
                                                ("en-US", "settings.language.en"),
                                            ] {
                                                let sel = self.settings.language == v;
                                                if theme::chip(ui, sel, &self.t(k)).clicked() {
                                                    self.settings.language = v.to_string();
                                                }
                                            }
                                        });
                                    });
                                    let label = self.t("settings.theme");
                                    theme::field(ui, &label, false, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for (v, k) in [
                                                ("system", "settings.theme.system"),
                                                ("light", "settings.theme.light"),
                                                ("dark", "settings.theme.dark"),
                                            ] {
                                                let sel = self.settings.theme_mode == v;
                                                if theme::chip(ui, sel, &self.t(k)).clicked() {
                                                    self.settings.theme_mode = v.to_string();
                                                    // Apply at once so the choice is visible.
                                                    theme::apply_setting(&self.ctx.clone(), v);
                                                }
                                            }
                                        });
                                    });
                                    let label = self.t("settings.ui_zoom");
                                    theme::field(ui, &label, false, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for z in [100u32, 125, 150, 175, 200] {
                                                let sel = self.settings.ui_zoom == z;
                                                let text = self
                                                    .t("settings.ui_zoom.percent")
                                                    .replace("{percent}", &z.to_string());
                                                if theme::chip(ui, sel, &text).clicked() {
                                                    self.settings.ui_zoom = z;
                                                    self.ctx.set_zoom_factor(z as f32 / 100.0);
                                                    // The floor is in native points, so a zoom
                                                    // change moves it: without this, raising the
                                                    // zoom left the old floor behind and the
                                                    // toolbar could be squeezed past its minimum.
                                                    self.ctx.send_viewport_cmd(
                                                        egui::ViewportCommand::MinInnerSize(
                                                            min_inner_size(z as f32 / 100.0),
                                                        ),
                                                    );
                                                }
                                            }
                                        });
                                    });
                                    // Whether a finished job takes its own window with it.
                                    // Applies to create and extract alike.
                                    let auto_close_label = self.t("settings.auto_close");
                                    ui.checkbox(
                                        &mut self.settings.auto_close_after_job,
                                        auto_close_label,
                                    );
                                    ui.add_space(4.0);
                                    theme::hint(ui, &self.t("settings.auto_close.hint"));
                                });

                                theme::section(ui, &self.t("settings.section.extract"));
                                theme::group(ui, |ui| {
                                    let label = self.t("settings.default_dir");
                                    theme::field(ui, &label, false, |ui| {
                                        // Right-to-left, same reason as the wizard's
                                        // destination row: the button is placed first
                                        // and the field takes what is left, so no
                                        // translated label can push the button off the
                                        // edge.
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let browse_w = 72.0;
                                                if ui
                                                    .add_sized(
                                                        [browse_w, theme::CONTROL_H],
                                                        egui::Button::new(self.t("extract.browse")),
                                                    )
                                                    .clicked()
                                                {
                                                    if let Some(dir) =
                                                        rfd::FileDialog::new().pick_folder()
                                                    {
                                                        self.settings.default_extract_dir =
                                                            dir.to_str().unwrap_or("").to_string();
                                                    }
                                                }
                                                let field_w =
                                                    (ui.available_width() - 8.0).max(80.0);
                                                ui.add_sized(
                                                    [field_w, theme::CONTROL_H],
                                                    egui::TextEdit::singleline(
                                                        &mut self.settings.default_extract_dir,
                                                    ),
                                                );
                                            },
                                        );
                                    });
                                    theme::hint(ui, &self.t("settings.default_dir.hint"));
                                    ui.add_space(theme::FIELD_GAP);
                                    // 同名文件怎么处理不再是一个设置项：它在
                                    // 每次开始解压时问一次（见 conflict_dialog），
                                    // 因为答案取决于这一次解压到哪里。
                                    // 单次解压上限：三选一 —— 默认 64 GiB / 自定义（MB）/ 无限制。
                                    // 存的是同一个 max_extract_bytes；「无限制」用
                                    // EXTRACT_LIMIT_UNLIMITED 哨兵值表示，见 settings.rs。
                                    let label = self.t("settings.max_extract");
                                    let hint = self.t("settings.max_extract.hint");
                                    let unlimited = zipnest_ipc::EXTRACT_LIMIT_UNLIMITED;
                                    let (_, mark) = theme::field(ui, &label, true, |ui| {
                                        let cur = self.settings.max_extract_bytes;
                                        let is_default = cur == 64 * 1024 * 1024 * 1024;
                                        let is_unlimited = cur == unlimited;
                                        // 记住上次自定义的值，切到无限制再切回来时不用重填。
                                        if !is_default && !is_unlimited {
                                            self.extract_limit_mb_cache =
                                                Some((cur / (1024 * 1024)).clamp(1, 16 * 1024 * 1024));
                                        }
                                        // 与创建向导的分卷大小同一套 chip 控件：同一件事
                                        // 出现在两个页面上，样子和手感要一致。
                                        ui.horizontal(|ui| {
                                            for (mode, key) in [
                                                (0u8, "settings.max_extract.default"),
                                                (1, "settings.max_extract.custom"),
                                                (2, "settings.max_extract.unlimited"),
                                            ] {
                                                let sel = match mode {
                                                    0 => is_default,
                                                    2 => is_unlimited,
                                                    _ => !is_default && !is_unlimited,
                                                };
                                                if theme::chip(ui, sel, &self.t(key)).clicked() {
                                                    match mode {
                                                        0 => {
                                                            self.settings.max_extract_bytes =
                                                                64 * 1024 * 1024 * 1024;
                                                        }
                                                        2 => {
                                                            self.settings.max_extract_bytes =
                                                                unlimited;
                                                        }
                                                        _ => {
                                                            let mb = self
                                                                .extract_limit_mb_cache
                                                                .unwrap_or(65536);
                                                            self.settings.max_extract_bytes =
                                                                mb.saturating_mul(1024 * 1024);
                                                        }
                                                    }
                                                }
                                            }
                                        });
                                        if !is_default && !is_unlimited {
                                            let mut mb =
                                                (cur / (1024 * 1024)).clamp(1, 16 * 1024 * 1024);
                                            ui.horizontal(|ui| {
                                                if ui
                                                    .add(
                                                        egui::DragValue::new(&mut mb)
                                                            .speed(256.0)
                                                            .range(1..=16 * 1024 * 1024),
                                                    )
                                                    .changed()
                                                {
                                                    self.extract_limit_mb_cache = Some(mb);
                                                    self.settings.max_extract_bytes =
                                                        mb.saturating_mul(1024 * 1024);
                                                }
                                                ui.label("MB");
                                                theme::hint(
                                                    ui,
                                                    &self.t("settings.max_extract.range"),
                                                );
                                            });
                                        }
                                    });
                                    self.help_hint(ui, mark, &label, &hint);
                                    ui.add_space(theme::FIELD_GAP);
                                    // A5: keep SmartScreen / Office's "came from
                                    // the internet" mark on extracted files.
                                    let motw_label = self.t("settings.motw");
                                    let motw_hint = self.t("settings.motw.hint");
                                    let mark = theme::check_field(
                                        ui,
                                        &motw_label,
                                        &mut self.settings.preserve_motw,
                                        true,
                                    );
                                    self.help_hint(ui, mark, &motw_label, &motw_hint);
                                });

                                theme::section(ui, &self.t("settings.section.integration"));
                                theme::group(ui, |ui| {
                                    // The label belongs *in* the checkbox: an empty label left
                                    // a stray tick floating above its own text.
                                    let associate_label = self.t("settings.shell.associate");
                                    ui.checkbox(&mut self.settings.associate, associate_label);
                                    ui.add_space(4.0);
                                    theme::hint(ui, &self.t("settings.shell.assoc_hint"));
                                    // The default-handler status and its button belong to
                                    // the association box above, so they sit directly under
                                    // it. They used to come after 右键菜单, which made the
                                    // line read as a claim about the context menu and sent
                                    // anyone whose default was still another app looking in
                                    // the wrong place.
                                    if self.settings.associate {
                                        // The button is the whole feature: it rewrites the
                                        // OS's own recorded handler for every format we
                                        // claim -- hash and all -- so nothing here sends the
                                        // user off to a Settings page they would have to
                                        // work out by themselves.
                                        ui.add_space(8.0);
                                        let (status_key, status_exts) = self.assoc_status();
                                        match status_exts {
                                            Some(exts) => {
                                                let msg =
                                                    self.t(status_key).replace("{exts}", &exts);
                                                theme::hint(ui, &msg);
                                            }
                                            None => {
                                                ui.label(self.t(status_key));
                                            }
                                        }
                                        ui.add_space(8.0);
                                        if theme::primary_button(
                                            ui,
                                            &self.t("settings.shell.set_default"),
                                        )
                                        .clicked()
                                        {
                                            self.force_default_now();
                                        }
                                        ui.add_space(6.0);
                                        theme::hint(ui, &self.t("settings.shell.set_default.hint"));
                                    }
                                    // B6: which formats ZipNest claims, one
                                    // tick per extension. `assoc_extensions`
                                    // existed in the settings model long before
                                    // there was a way to see it; this is it.
                                    // The open-with-only formats (.msi/.chm/.cab)
                                    // are listed too, marked so, because a user
                                    // who wonders "and .cab?" deserves an answer
                                    // rather than a missing row.
                                    theme::caption(ui, &self.t("settings.shell.formats"));
                                    ui.add_space(6.0);
                                    self.assoc_grid(ui);
                                    ui.add_space(theme::FIELD_GAP);
                                    let menu_label = self.t("settings.shell.context_menu");
                                    ui.checkbox(&mut self.settings.context_menu, menu_label);
                                });

                                theme::section(ui, &self.t("settings.section.about"));
                                theme::group(ui, |ui| {
                                    let update_label = self.t("settings.auto_update");
                                    ui.checkbox(&mut self.settings.auto_check_update, update_label);
                                    ui.add_space(theme::FIELD_GAP);
                                    let label = self.t("settings.version");
                                    theme::field(ui, &label, false, |ui| {
                                        ui.label(
                                            theme::emphasis(format!("v{CURRENT_VERSION}")),
                                        );
                                    });
                                });

                                theme::section(ui, &self.t("settings.section.feedback"));
                                theme::group(ui, |ui| {
                                    theme::hint(ui, &self.t("settings.feedback.hint"));
                                    ui.add_space(theme::FIELD_GAP);
                                    ui.horizontal(|ui| {
                                        if ui.button(self.t("settings.feedback.copy")).clicked() {
                                            // Everything the maintainer asks for first, and
                                            // nothing about what the user was working on.
                                            let report = self.diagnostics_report();
                                            ui.ctx().copy_text(report);
                                            self.copied_at = Some(std::time::Instant::now());
                                        }
                                        if let Some(at) = self.copied_at {
                                            if at.elapsed() < std::time::Duration::from_secs(4) {
                                                ui.label(
                                                    egui::RichText::new(
                                                        self.t("settings.feedback.copied"),
                                                    )
                                                    .italics(),
                                                );
                                            }
                                        }
                                    });
                                    ui.add_space(theme::FIELD_GAP);
                                    let label = self.t("settings.feedback.email");
                                    theme::field(ui, &label, false, |ui| {
                                        // Shown with the `@` broken up: a bare address in a UI
                                        // string is a ready-made scrape target. Selectable so
                                        // the user can copy it, with the real one only inside
                                        // the mailto link.
                                        let shown = format!(
                                            "{FEEDBACK_EMAIL_USER} @ {FEEDBACK_EMAIL_DOMAIN}"
                                        );
                                        ui.add(
                                            egui::Label::new(theme::emphasis(shown))
                                                .selectable(true),
                                        );
                                        if ui
                                            .button(self.t("settings.feedback.copy_email"))
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(feedback_email());
                                            self.copied_at = Some(std::time::Instant::now());
                                        }
                                    });
                                    if ui.button(self.t("settings.feedback.mail")).clicked() {
                                        self.send_feedback_mail(ui.ctx());
                                    }
                                });
                                ui.add_space(16.0);
                            },
                        );
                            },
                        );
                    });
            });
    }

    /// The per-format claim grid (B6).
    ///
    /// Ticking an extension writes it into `settings.assoc_extensions`, which is
    /// what `save_settings` hands to `shell_register`: ticked → claimed as the
    /// default handler, unticked → released. Open-with-only formats cannot be
    /// ticked at all (their row says why): `.msi` must keep installing when
    /// double-clicked, `.chm` must keep opening help.
    fn assoc_grid(&mut self, ui: &mut egui::Ui) {
        let open_with_only = archive_core::format::open_with_only();
        let mut ticked: std::collections::HashSet<String> = self
            .settings
            .assoc_extensions
            .iter()
            .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
            .collect();
        // An empty list is a real state ("nothing ticked") and is shown as
        // such: every box unticked. A fresh profile never starts empty
        // (`Settings::default` lists every default-claim format explicitly), so
        // there is nothing to fall back to here — the old fallback re-mapped
        // the empty list onto itself and showed the wrong thing anyway.
        let mut changed = false;
        // Four equal cells per row when the column can afford it, three when it
        // cannot: the widest cell (SquashFS plus its extension and the
        // open-with tag) needs about 160pt, and four of those plus the gaps do
        // not fit the 628pt a 720pt window leaves inside the group. The old
        // grid put three formats per row but handed every third cell to the
        // open-with-only explanation, so the columns drifted right and the
        // section took twenty rows. The reason is a tooltip now; a two-word tag
        // keeps the fact visible without stealing a column.
        let avail = ui.available_width();
        let columns = if avail >= 700.0 { 4 } else { 3 };
        let gap = 20.0;
        let cell_w = (avail - gap * (columns as f32 - 1.0)) / columns as f32;
        // Rows are one 24pt line each and 6pt apart, which is what keeps nine
        // of them inside one screenful. The theme's 32pt control height would
        // make every row a toolbar button tall. Both values are restored below
        // so the rest of the page keeps its own rhythm.
        let row_gap = ui.spacing().item_spacing.y;
        let row_h = ui.spacing().interact_size.y;
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.spacing_mut().interact_size.y = 24.0;
        for chunk in archive_core::FORMATS.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for row in chunk {
                    let ext = row.ext;
                    let disabled = open_with_only.contains(&ext);
                    ui.allocate_ui_with_layout(
                        egui::vec2(cell_w, 24.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            // `allocate_ui_with_layout` only offers the width; a
                            // cell whose contents are shorter than `cell_w`
                            // shrinks back to its text and the columns drift.
                            ui.set_min_width(cell_w);
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if disabled {
                                // Not a checkbox: an inert row with the reason
                                // on hover, so the absence is visible but does
                                // not widen every row.
                                let mut off = false;
                                let reason = self.t("settings.shell.open_with_only");
                                ui.add_enabled(
                                    false,
                                    egui::Checkbox::new(&mut off, row.label),
                                )
                                .on_hover_text(reason);
                            } else {
                                let mut on = ticked.contains(ext);
                                let resp = ui.checkbox(&mut on, row.label);
                                if resp.changed() {
                                    if on {
                                        ticked.insert(ext.to_string());
                                    } else {
                                        ticked.remove(ext);
                                    }
                                    changed = true;
                                }
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(".{ext}"))
                                        .size(theme::TEXT_SMALL)
                                        .color(theme::secondary(ui)),
                                ),
                            );
                            if disabled {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(
                                            self.t("settings.shell.open_with_only.short"),
                                        )
                                        .size(theme::TEXT_TINY)
                                        .color(theme::secondary(ui)),
                                    ),
                                );
                            }
                        },
                    );
                }
            });
        }
        ui.spacing_mut().item_spacing.y = row_gap;
        ui.spacing_mut().interact_size.y = row_h;
        if changed {
            // Stored as a sorted list in the canonical table order, which is
            // what `normalise_extensions` produces anyway.
            self.settings.assoc_extensions = archive_core::all_extensions()
                .into_iter()
                .filter(|e| ticked.contains(*e))
                .map(str::to_string)
                .collect();
        }
    }

    /// The Settings page's header row: a Back button and the page title, drawn
    /// in the same seat the toolbar occupies on the archive page.
    ///
    /// Returns `true` when the user asked to leave.
    fn settings_header(&mut self, ui: &mut egui::Ui) -> bool {
        let mut back = false;
        theme::top_bar(ui, |ui| {
            ui.horizontal(|ui| {
                let back_label = format!("\u{E72B}  {}", self.t("settings.back"));
                if theme::ghost_button(ui, &back_label).clicked() {
                    back = true;
                }
                ui.add_space(4.0);
                ui.add(egui::Label::new(
                    theme::emphasis(self.t("settings.title")).size(22.0),
                ));
                toolbar_separator(ui);
                ui.label(
                    egui::RichText::new(self.t("settings.subtitle"))
                        .size(12.5)
                        .color(theme::secondary(ui)),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("ZipNest {CURRENT_VERSION}"))
                            .size(11.5)
                            .color(theme::secondary(ui)),
                    );
                });
            });
        });
        back
    }

    /// The Settings page's footer: Cancel and Save on the right, a quiet
    /// reminder on the left. Returns `(save, close)`.
    fn settings_footer(&mut self, ui: &mut egui::Ui) -> (bool, bool) {
        let mut save = false;
        let mut close = false;
        theme::status_bar(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(self.t("settings.footer_hint"))
                        .size(theme::TEXT_SMALL)
                        .color(theme::secondary(ui)),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::primary_button(ui, &self.t("settings.save")).clicked() {
                        save = true;
                    }
                    if theme::outline_button(ui, &self.t("extract.cancel")).clicked() {
                        close = true;
                    }
                    if let Some(text) = self.notice_text() {
                        ui.add(
                            egui::Label::new(egui::RichText::new(text).color(theme::secondary(ui)))
                                .truncate(),
                        );
                    }
                });
            });
        });
        (save, close)
    }

    /// Write what the page edits back to the service and to Windows.
    ///
    /// Kept apart from the rendering so the Save button and the Enter key reach
    /// exactly the same code.
    fn save_settings(&mut self) {
        let svc = self.svc.clone();
        let assoc = self.settings.associate;
        let menu = self.settings.context_menu;
        // What the user ticked, canonicalised once: the same list decides
        // what `shell_register` writes, what `claim_default_formats` takes
        // over and what `release_defaults_for` hands back.
        let ticked = claimed_extensions(&self.settings.assoc_extensions);
        let exe = std::env::current_exe().unwrap_or_default();
        match svc.shell_register(
            &exe,
            ShellOptions {
                associate: assoc,
                context_menu: menu,
                // The ticked extensions; unticked ones are released.
                extensions: self.settings.assoc_extensions.clone(),
            },
            &zipnest_ipc::shell::WindowsRegistry,
            &zipnest_ipc::shell::WindowsRegistry,
        ) {
            Ok(r) => {
                // Reflect what the OS actually accepted: a hardened
                // machine can deny one menu target and allow the
                // others, so the checkboxes must not claim more than
                // the registry holds.
                self.settings.associate = r.associate;
                self.settings.context_menu = r.context_menu;
                self.notice = r.warnings.first().cloned();
                if r.associate {
                    // Registering `Classes` is only half of it: where Windows
                    // has already recorded a handler for a format, the OS keeps
                    // using that until the record itself is replaced.
                    let failed = claim_default_formats(&ticked);
                    if !failed.is_empty() && self.notice.is_none() {
                        self.notice = Some("settings.shell.claim_partial".into());
                    }
                    // ...and the other half of "unticking hands one straight
                    // back": the UserChoice record Windows actually follows is
                    // not touched by `assoc_ops_for`'s Classes cleanup, so every
                    // format the user did not tick is released here. The
                    // release is conditional on the record still being ours, so
                    // it can never take a format the user gave to another app.
                    let unticked: Vec<String> = zipnest_ipc::shell::default_claim_extensions()
                        .into_iter()
                        .filter(|ext| !ticked.iter().any(|t| t == ext))
                        .map(str::to_string)
                        .collect();
                    let _ = zipnest_ipc::shell::release_defaults_for(
                        unticked.iter().map(String::as_str),
                    );
                } else {
                    // Associations off (or the Classes registration was
                    // refused): give every format we still own back, including
                    // the `FileExts` record, so Windows stops opening archives
                    // with a ProgID we just removed.
                    let _ = zipnest_ipc::shell::release_defaults();
                }
                // The rows are a snapshot of the registry: re-read them so
                // the status line reflects this very save.
                self.refresh_assoc_status();
            }
            Err(e) => self.notice = Some(e.key),
        }
        if let Err(e) = svc.settings_set(SettingsPatch {
            assoc_extensions: Some(self.settings.assoc_extensions.clone()),
            associate: Some(self.settings.associate),
            context_menu: Some(self.settings.context_menu),
            language: Some(self.settings.language.clone()),
            default_extract_dir: Some(self.settings.default_extract_dir.clone()),
            preview_max_bytes: Some(self.settings.preview_max_bytes),
            max_extract_bytes: Some(self.settings.max_extract_bytes),
            preserve_motw: Some(self.settings.preserve_motw),
            theme_mode: Some(self.settings.theme_mode.clone()),
            ui_zoom: Some(self.settings.ui_zoom),
            auto_check_update: Some(self.settings.auto_check_update),
            auto_close_after_job: Some(self.settings.auto_close_after_job),
            ..Default::default()
        }) {
            // The file could not be written (unreadable at startup, disk full,
            // read-only). Say so and keep the page open instead of closing as
            // if the change had been saved.
            self.notice = Some(e.key);
            return;
        }
        // "Follow the system" is a real language choice: switching back to it
        // has to take effect now, not on the next launch.
        self.lang = match self.settings.language.as_str() {
            "zh-CN" | "en-US" => self.settings.language.clone(),
            _ => i18n::os_language().to_string(),
        };
        self.settings_snapshot = None;
        self.show_settings = false;
    }

    /// Leave the Settings page without saving: put back the settings as they
    /// were when the page opened, including the theme and zoom the chips
    /// applied on click.
    fn cancel_settings(&mut self) {
        if let Some(snapshot) = self.settings_snapshot.take() {
            let look_changed = snapshot.theme_mode != self.settings.theme_mode
                || snapshot.ui_zoom != self.settings.ui_zoom;
            self.settings = snapshot;
            if look_changed {
                let ctx = self.ctx.clone();
                theme::apply_setting(&ctx, &self.settings.theme_mode);
                let zoom = self.settings.ui_zoom.clamp(100, 200) as f32 / 100.0;
                ctx.set_zoom_factor(zoom);
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(
                    min_inner_size(zoom),
                ));
            }
        }
        self.show_settings = false;
    }

    /// Draw the Settings page, in the main window, instead of the archive view.
    ///
    /// It is a page rather than a dialog: the toolbar becomes the Back row, the
    /// archive list gives way to the settings body, and the status bar becomes
    /// the Save/Cancel footer. The application therefore keeps showing exactly
    /// one window, and the page gets the whole frame instead of being clipped by
    /// or floating above an archive list — which is what an embedded dialog did
    /// wrong, and why it briefly grew a window of its own before this.
    ///
    /// Returns `(save, close)`.
    fn settings_page(&mut self, ui: &mut egui::Ui) -> (bool, bool) {
        let ctx = ui.ctx().clone();
        // The panel ids are the archive page's own ("toolbar" / "status"): only
        // one of the two branches draws per frame, so the page simply takes the
        // seats over instead of stacking extra bars underneath them.
        let panel_fill = ui.visuals().panel_fill;
        let back = egui::Panel::top("toolbar")
            .frame(egui::Frame::NONE.fill(panel_fill))
            .show(ui, |ui| self.settings_header(ui))
            .inner;
        let (save, close) = egui::Panel::bottom("status")
            .frame(egui::Frame::NONE.fill(panel_fill))
            .show(ui, |ui| self.settings_footer(ui))
            .inner;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(panel_fill))
            .show(ui, |ui| {
                // No card: Settings fills the window edge to edge, like a page of
                // the app rather than a panel floating inside it. The rounded,
                // bordered surface it used to sit on read as "a second window
                // opened", which is the impression v0.4.14 set out to remove and
                // only half did.
                self.settings_body(ui);
            });
        // Escape leaves, Enter saves — what a settings surface is expected to
        // do. Keys are consumed so they do not also close another dialog that
        // happens to be open, and Enter inside a text field (a path being
        // typed) commits the field instead of saving the whole page.
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let enter = !ctx.egui_wants_keyboard_input()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        (save || enter, close || back || escape)
    }

    fn donate_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.show_donate;
        let mut dismissed = false;
        egui::Window::new(self.t("settings.donate.title"))
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .open(&mut open)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, &self.t("settings.donate.title"), Some(&self.t("job.close"))) {
                    dismissed = true;
                }
                ui.label(self.t("settings.donate.body"));
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.qr_wechat {
                        ui.image((tex.id(), egui::Vec2::new(240.0, 240.0)));
                    }
                    if let Some(tex) = &self.qr_alipay {
                        ui.image((tex.id(), egui::Vec2::new(240.0, 240.0)));
                    }
                });
                if ui.button(self.t("extract.cancel")).clicked() {
                    self.show_donate = false;
                }
            });
        self.show_donate = open && !dismissed;
    }

    fn update_window(&mut self, ctx: &egui::Context) {
        let st = self.update.lock().unwrap().state.clone();
        match st {
            UpdateState::Idle => {}
            UpdateState::Checking => {
                let mut open = true;
                let mut dismissed = false;
                egui::Window::new(self.t("update.title"))
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        if theme::dialog_header(ui, &self.t("update.title"), Some(&self.t("job.close"))) {
                            dismissed = true;
                        }
                        ui.add(egui::Spinner::new());
                        ui.label(self.t("update.checking"));
                    });
                if !open || dismissed {
                    let mut g = self.update.lock().unwrap();
                    // The worker may still be blocked in the network. Invalidate
                    // its generation so a late response cannot reopen the dialog.
                    if matches!(g.state, UpdateState::Checking) {
                        g.check_generation = g.check_generation.wrapping_add(1);
                        g.state = UpdateState::Idle;
                    }
                }
            }
            UpdateState::Found {
                version,
                notes,
                size,
                in_app,
            } => {
                let update = Arc::clone(&self.update);
                let repaint = ctx.clone();
                let mut open = true;
                let mut dismissed = false;
                let title = self.t("update.title");
                let found = self
                    .t("update.found")
                    .replace("{version}", &version);
                let hint = if in_app {
                    self.t("update.hint")
                } else {
                    self.t("update.portable_hint")
                };
                egui::Window::new(title.clone())
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .default_width(410.0)
                    .default_pos(ctx.content_rect().center() - egui::vec2(205.0, 90.0))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        if theme::dialog_header(ui, &title, Some(&self.t("job.close"))) {
                            dismissed = true;
                        }
                        ui.label(found);
                        ui.label(format!("{}  {}", self.t("update.size"), zipnest_update::pretty_size(size)));
                        if !notes.is_empty() {
                            ui.separator();
                            ui.label(notes);
                        }
                        ui.label(hint);
                        ui.horizontal(|ui| {
                            if in_app {
                                if ui.button(self.t("update.download")).clicked() {
                                    spawn_update_download(
                                        Arc::clone(&update),
                                        version.clone(),
                                        repaint.clone(),
                                    );
                                }
                            } else if ui.button(self.t("update.browser")).clicked() {
                                open_shell_url(RELEASES_PAGE);
                            }
                            if ui.button(self.t("extract.cancel")).clicked() {
                                update.lock().unwrap().state = UpdateState::Idle;
                            }
                        });
                    });
                if !open || dismissed {
                    self.update.lock().unwrap().state = UpdateState::Idle;
                }
            }
            UpdateState::Downloading {
                done,
                total,
                source,
            } => {
                let update = Arc::clone(&self.update);
                let mut open = true;
                let mut dismissed = false;
                let fraction = if total == 0 {
                    0.0
                } else {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                };
                egui::Window::new(self.t("update.title"))
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        if theme::dialog_header(ui, &self.t("update.title"), Some(&self.t("job.close"))) {
                            dismissed = true;
                        }
                        ui.label(self.t("update.downloading"));
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .fill(ui.visuals().hyperlink_color)
                                .show_percentage(),
                        );
                        ui.label(format!(
                            "{} / {} · {} {}",
                            zipnest_update::pretty_size(done),
                            zipnest_update::pretty_size(total),
                            self.t("update.source"),
                            source
                        ));
                        if ui.button(self.t("extract.cancel")).clicked() {
                            update.lock().unwrap().cancel.cancel();
                        }
                    });
                if !open || dismissed {
                    self.update.lock().unwrap().cancel.cancel();
                    self.update.lock().unwrap().state = UpdateState::Idle;
                }
            }
            UpdateState::Ready {
                path,
                version,
                sha256,
            } => {
                let update = Arc::clone(&self.update);
                let mut open = true;
                let mut dismissed = false;
                let mut install = false;
                let mut redownload = false;
                // The update is meant to be hands-off: download, verify, then
                // install. Nothing is asked of the user except the one Windows
                // elevation prompt the NSIS installer always raises — that
                // prompt is the OS's, not ours, and cannot be skipped by any
                // amount of code.
                //
                // The only reason to stop and ask is a job in flight: the
                // installer force-closes ZipNest, which would destroy an
                // extraction midway. Then the dialog explains it and offers the
                // button for after the job ends.
                let busy = self.job_running();
                // The file can still disappear between download and click:
                // Disk Cleanup, an antivirus quarantine, or another copy of
                // ZipNest cleaning `updates/` from under us. Checking here means
                // the user gets a button that actually works, not a one-way
                // "找不到已下载的安装包".
                let present = std::path::Path::new(path.as_str()).is_file();
                if take_auto_install(&mut self.update.lock().unwrap(), present, busy) {
                    install = true;
                }
                egui::Window::new(self.t("update.title"))
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        if theme::dialog_header(ui, &self.t("update.title"), Some(&self.t("job.close"))) {
                            dismissed = true;
                        }
                        ui.label(self.t(if present {
                            "update.ready"
                        } else {
                            "update.error.install"
                        }));
                        if present {
                            ui.label(format!("v{version}"));
                        }
                        ui.horizontal(|ui| {
                            if present {
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(self.t("update.install")),
                                    )
                                    .clicked()
                                {
                                    install = true;
                                }
                            } else if ui.button(self.t("update.download_again")).clicked() {
                                redownload = true;
                            }
                            if ui.button(self.t("extract.cancel")).clicked() {
                                update.lock().unwrap().state = UpdateState::Idle;
                            }
                        });
                        if present && busy {
                            ui.label(self.t("update.error.busy"));
                        }
                    });
                // Belt and braces: the button is already disabled above, but a
                // job that starts in this same frame must not slip through.
                if redownload {
                    // The record is stale (that is why the label says so); drop
                    // it and fetch the same version again into the same folder.
                    zipnest_update::install::clear_ready();
                    spawn_update_download(
                        Arc::clone(&self.update),
                        version.clone(),
                        ctx.clone(),
                    );
                } else if install && self.job_running() {
                    self.update.lock().unwrap().state =
                        UpdateState::Failed("update.error.busy".to_string());
                } else if install {
                    match start_install(Arc::clone(&self.update), &path, &version, &sha256) {
                        Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(key) => self.update.lock().unwrap().state = UpdateState::Failed(key),
                    }
                } else if !open || dismissed {
                    self.update.lock().unwrap().state = UpdateState::Idle;
                }
            }
            UpdateState::Installing => {
                egui::Window::new(self.t("update.title"))
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .show(ctx, |ui| {
                        theme::dialog_header(ui, &self.t("update.title"), None);
                        ui.add(egui::Spinner::new());
                        ui.label(self.t("update.installing"));
                    });
            }
            UpdateState::Notice(text) => {
                let update = Arc::clone(&self.update);
                let mut open = true;
                let mut dismissed = false;
                egui::Window::new(self.t("update.title"))
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .default_width(420.0)
                    .open(&mut open)
                    .show(ctx, |ui| {
                        if theme::dialog_header(ui, &self.t("update.title"), Some(&self.t("job.close"))) {
                            dismissed = true;
                        }
                        ui.label(text);
                        if ui.button(self.t("job.close")).clicked() {
                            update.lock().unwrap().state = UpdateState::Idle;
                        }
                    });
                if !open || dismissed {
                    self.update.lock().unwrap().state = UpdateState::Idle;
                }
            }
            UpdateState::Failed(key) => {
                let update = Arc::clone(&self.update);
                let mut open = true;
                let mut dismissed = false;
                egui::Window::new(self.t("update.title"))
                    .collapsible(false)
                    .resizable(false)
                    .title_bar(false)
                    .frame(theme::dialog_frame(ctx))
                    .default_width(420.0)
                    .open(&mut open)
                    .show(ctx, |ui| {
                        if theme::dialog_header(ui, &self.t("update.title"), Some(&self.t("job.close"))) {
                            dismissed = true;
                        }
                        ui.colored_label(error_color(ui), self.t("update.failed"));
                        ui.label(self.t(&key));
                        if ui.button(self.t("job.close")).clicked() {
                            update.lock().unwrap().state = UpdateState::Idle;
                        }
                    });
                if !open || dismissed {
                    self.update.lock().unwrap().state = UpdateState::Idle;
                }
            }
        }
    }

    fn error_window(&mut self, ctx: &egui::Context) {
        if let Some(err) = self.error.clone() {
            // A Modal, like the job window: the job window is `egui::Modal`
            // (Foreground order + full-screen backdrop), and a plain
            // `egui::Window` (Middle order) drawn "after" it sat *under* that
            // backdrop and could not be clicked. A failed extract keeps the
            // job window up and opens this one with the per-entry reasons, so
            // the list was unreachable until the job window was dismissed.
            // Same layer, drawn later ⇒ on top of the job window.
            let mut dismissed = false;
            let mut close = false;
            let title = self.t("error.title");
            let frame = theme::dialog_frame(ctx);
            let dark = ctx.style_of(ctx.theme()).visuals.dark_mode;
            let response = egui::Modal::new(egui::Id::unique("zipnest-error-window"))
                .backdrop_color(egui::Color32::from_black_alpha(if dark { 120 } else { 70 }))
                .frame(frame)
                .show(ctx, |ui| {
                    ui.set_width(430.0);
                    if theme::dialog_header(ui, &title, Some(&self.t("job.close"))) {
                        dismissed = true;
                    }
                    ui.colored_label(error_color(ui), err);
                    // Which entries were not written, and why. A failure that
                    // only says "something failed" is not good enough when files
                    // are missing.
                    if !self.error_detail.is_empty() {
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .id_salt("zipnest-error-detail")
                            .max_height(220.0)
                            .show(ui, |ui| {
                                for line in &self.error_detail {
                                    ui.label(line);
                                }
                            });
                    }
                    if ui.button(self.t("job.close")).clicked() {
                        close = true;
                    }
                });
            let backdrop = response.backdrop_response.clicked();
            if close || dismissed || backdrop {
                self.error = None;
                self.error_detail.clear();
            }
        }
    }

    /// 列出没有进包的链接（符号链接 / 目录联接）。
    ///
    /// 与 `job.renamed.header` 那块同一个画法：一句说明加一个有高度的滚动
    /// 列表。链接很多时（一个装满 junction 的目录）不滚动的话窗口会被撑到
    /// 屏幕外；条数再多也只在滚动区里画前 [`SKIPPED_LIST_MAX`] 条，剩下的用
    /// 一行「还有 N 项」带过 —— 每帧画一万个标签比看不见更糟。
    fn skipped_links_list(&self, ui: &mut egui::Ui, links: &[(String, bool)]) {
        ui.separator();
        let header = self
            .t("job.create_skipped.header")
            .replace("{count}", &links.len().to_string());
        ui.add(egui::Label::new(egui::RichText::new(header).color(warning_color(ui))).wrap());
        egui::ScrollArea::vertical()
            .id_salt("zipnest-create-skipped-list")
            .max_height(140.0)
            .show(ui, |ui| {
                for (path, is_dir) in links.iter().take(SKIPPED_LIST_MAX) {
                    // 目录联接和文件链接对用户是两件事：前者「整个文件夹没进包」。
                    let line = if *is_dir {
                        format!("{path}  {}", self.t("job.create_skipped.dir"))
                    } else {
                        path.clone()
                    };
                    ui.add(egui::Label::new(line).wrap());
                }
                if links.len() > SKIPPED_LIST_MAX {
                    let rest = (links.len() - SKIPPED_LIST_MAX).to_string();
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                self.t("job.create_skipped.more").replace("{count}", &rest),
                            )
                            .color(theme::secondary(ui)),
                        )
                        .wrap(),
                    );
                }
            });
    }

    fn job_window(&mut self, ctx: &egui::Context) {
        let Some(j) = self.job.clone() else {
            return;
        };
        let mut cancel = false;
        let mut close = false;
        // 本任务要列出的跳过项先拷一份快照：窗口闭包里同时要用它和 `self` 上的
        // 翻译方法，快照让借用关系简单，也不怕闭包执行期间列表被清空。
        let skipped_links = self.skipped_links.clone();
        let width = 556.0;
        let title = match (j.kind, j.finished, j.ok) {
            (JobKind::Extract, true, true) => self.t("extract.success"),
            (JobKind::Extract, true, false) => self.t("job.extract_failed"),
            (JobKind::Extract, false, _) => self.t("job.extracting"),
            _ => j.title.clone(),
        };
        let archive_name = std::path::Path::new(&self.archive_path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.archive_path.clone());
        let subtitle = if j.finished {
            if j.ok {
                let result = j
                    .result_key
                    .as_deref()
                    .map(|k| self.expand_result_key(k))
                    .unwrap_or_else(|| self.t("job.ok"));
                let generic = if j.kind == JobKind::Extract {
                    self.t("extract.success")
                } else {
                    self.t("job.ok")
                };
                if j.kind == JobKind::Extract
                    && (result == generic || result == self.t("job.ok"))
                {
                    let count = j.done_items.max(j.total_items);
                    self.t("job.all_written")
                        .replace("{count}", &count.to_string())
                } else {
                    result
                }
            } else if j.kind == JobKind::Extract {
                archive_name
            } else {
                j.title.clone()
            }
        } else if j.kind == JobKind::Extract {
            if j.total_items > 0 {
                format!(
                    "{} · {}",
                    archive_name,
                    self.t("browser.count")
                        .replace("{count}", &j.total_items.to_string())
                )
            } else {
                archive_name
            }
        } else {
            j.title.clone()
        };

        let frame = theme::dialog_frame(ctx);
        let dark = ctx.style_of(ctx.theme()).visuals.dark_mode;

        egui::Modal::new(egui::Id::unique("zipnest-job-window"))
            .backdrop_color(egui::Color32::from_black_alpha(if dark { 120 } else { 70 }))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(width - 52.0);

                let (icon_ink, icon_glyph) = if j.finished {
                    if j.ok {
                        (ok_color(ui), "\u{E73E}")
                    } else {
                        (error_color(ui), "\u{E711}")
                    }
                } else {
                    (
                        ui.visuals().hyperlink_color,
                        if j.kind == JobKind::Create {
                            "\u{E8B7}"
                        } else {
                            "\u{E896}"
                        },
                    )
                };
                let icon_bg = theme::tint(icon_ink, ui.visuals().window_fill, 0.10);
                let icon_border = theme::tint(icon_ink, ui.visuals().window_fill, 0.27);

                ui.horizontal(|ui| {
                    let (tile, _) =
                        ui.allocate_exact_size(egui::vec2(42.0, 42.0), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(tile, egui::CornerRadius::same(theme::tile_radius(42.0)), icon_bg);
                    p.rect_stroke(
                        tile,
                        egui::CornerRadius::same(theme::tile_radius(42.0)),
                        egui::Stroke::new(1.0_f32, icon_border),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        tile.center(),
                        egui::Align2::CENTER_CENTER,
                        icon_glyph,
                        egui::FontId::proportional(21.0),
                        icon_ink,
                    );
                    ui.add_space(11.0);
                    ui.vertical(|ui| {
                        ui.label(theme::emphasis(title.clone()).size(19.0));
                        if !subtitle.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(subtitle.clone())
                                        .size(12.5)
                                        .color(theme::secondary(ui)),
                                )
                                .wrap(),
                            );
                        }
                    });
                });
                ui.add_space(20.0);

                if j.finished {
                    if j.ok {
                        if !j.dest.is_empty() && j.kind != JobKind::Test {
                            let shown = if j.output_file.is_empty() {
                                j.dest.as_str()
                            } else {
                                j.output_file.as_str()
                            };
                            job_path_box(ui, &self.t("job.output"), shown);
                            ui.add_space(12.0);
                            let count = j.done_items.max(j.total_items);
                            let bytes = if j.done_bytes > 0 {
                                j.done_bytes
                            } else {
                                j.total_bytes
                            };
                            ui.horizontal(|ui| {
                                meta_pill(
                                    ui,
                                    &self.t("browser.count")
                                        .replace("{count}", &count.to_string()),
                                );
                                if bytes > 0 {
                                    meta_pill(ui, &pretty_size(bytes));
                                }
                            });
                            ui.add_space(14.0);
                        }

                        if !skipped_links.is_empty() {
                            self.skipped_links_list(ui, &skipped_links);
                        }
                        if self.motw_unmarked > 0 {
                            ui.add_space(2.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        self.t("job.motw_unmarked").replace(
                                            "{count}",
                                            &self.motw_unmarked.to_string(),
                                        ),
                                    )
                                    .size(theme::TEXT_SMALL)
                                    .color(theme::secondary(ui)),
                                )
                                .wrap(),
                            );
                        }
                        if !self.conflict_renamed_entries.is_empty() {
                            ui.add_space(8.0);
                            ui.separator();
                            ui.label(self.t("job.conflict_renamed.header"));
                            egui::ScrollArea::vertical()
                                .id_salt("zipnest-conflict-renamed-list")
                                .max_height(140.0)
                                .show(ui, |ui| {
                                    for (from, to) in &self.conflict_renamed_entries {
                                        ui.label(format!("{from}  ->  {to}"));
                                    }
                                });
                        }
                        if !self.renamed_entries.is_empty() {
                            ui.add_space(8.0);
                            ui.separator();
                            ui.label(self.t("job.renamed.header"));
                            egui::ScrollArea::vertical()
                                .id_salt("zipnest-renamed-list")
                                .max_height(140.0)
                                .show(ui, |ui| {
                                    for (from, to) in &self.renamed_entries {
                                        ui.label(format!("{from}  →  {to}"));
                                    }
                                });
                        }

                        ui.add_space(22.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), theme::CONTROL_H),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if !j.dest.is_empty() && j.kind != JobKind::Test {
                                    let open = format!(
                                        "\u{E8B7}  {}",
                                        self.t("job.open_folder")
                                    );
                                    if theme::primary_button(ui, &open).clicked() {
                                        open_path_in_explorer(&j.dest);
                                    }
                                }
                                let done_label = finished_button_label(j.kind, j.ok);
                                if theme::outline_button(ui, &self.t(done_label)).clicked() {
                                    close = true;
                                }
                            },
                        );
                    } else {
                        let k = j.error_key.clone().unwrap_or_else(|| "error.engine".into());
                        // 测试失败先说一句人话，再给引擎的具体原因（已损坏 /
                        // 密码错误…）：只印 error.corrupt 读起来像解压失败。
                        if j.kind == JobKind::Test && k != "error.cancelled" {
                            ui.colored_label(error_color(ui), self.t("job.test.failed"));
                            ui.colored_label(error_color(ui), self.t(&k));
                        } else {
                            ui.colored_label(error_color(ui), self.t(&k));
                        }
                        if !skipped_links.is_empty() {
                            self.skipped_links_list(ui, &skipped_links);
                        }
                        ui.add_space(22.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), theme::CONTROL_H),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if theme::outline_button(ui, &self.t("job.close")).clicked() {
                                    close = true;
                                }
                            },
                        );
                    }
                } else {
                    let bar = j.pct();
                    let accent = ui.visuals().hyperlink_color;
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(self.t("job.progress"))
                                .size(12.5)
                                .color(theme::secondary(ui)),
                        );
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    theme::emphasis(format!("{:.0}%", bar * 100.0))
                                        .size(24.0)
                                        .color(accent),
                                );
                            },
                        );
                    });
                    let (track, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 9.0),
                        egui::Sense::hover(),
                    );
                    let p = ui.painter();
                    p.rect_filled(
                        track,
                        egui::CornerRadius::same(theme::pill_radius(track.height())),
                        theme::progress_track(ui),
                    );
                    let fill_w = track.width() * bar;
                    if fill_w > 0.0 {
                        p.rect_filled(
                            egui::Rect::from_min_size(
                                track.min,
                                egui::vec2(fill_w, track.height()),
                            ),
                            egui::CornerRadius::same(theme::pill_radius(track.height())),
                            accent,
                        );
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let left = if j.total_bytes > 0 {
                            format!(
                                "{} / {}",
                                pretty_size(j.done_bytes),
                                pretty_size(j.total_bytes)
                            )
                        } else {
                            format!("{} / {}", j.done_items, j.total_items)
                        };
                        ui.label(
                            egui::RichText::new(left)
                                .size(12.5)
                                .color(theme::secondary(ui)),
                        );
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let mut right = String::new();
                                if j.speed_bps > 0 {
                                    right.push_str(&format!("{}/s", pretty_size(j.speed_bps)));
                                }
                                if let Some(eta) = j.eta_text(&self.lang) {
                                    if !right.is_empty() {
                                        right.push_str(" · ");
                                    }
                                    right.push_str(&eta);
                                }
                                if !right.is_empty() {
                                    ui.label(
                                        egui::RichText::new(right)
                                            .size(12.5)
                                            .color(theme::secondary(ui)),
                                    );
                                }
                            },
                        );
                    });
                    ui.add_space(18.0);
                    let prefix = match j.kind {
                        JobKind::Create => self.t("job.current_create"),
                        JobKind::Update => self.t("job.current_update"),
                        _ => self.t("job.current_extract"),
                    };
                    let current = if j.current_path.is_empty() {
                        j.title.clone()
                    } else {
                        j.current_path.clone()
                    };
                    egui::Frame::NONE
                        .fill(ui.visuals().faint_bg_color)
                        .stroke(egui::Stroke::new(1.0_f32, theme::divider(ui)))
                        .corner_radius(egui::CornerRadius::same(theme::RADIUS_INSET))
                        .inner_margin(egui::Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("\u{E7C3}")
                                        .size(16.0)
                                        .color(theme::secondary(ui)),
                                );
                                ui.label(
                                    egui::RichText::new(&prefix)
                                        .size(12.0)
                                        .color(theme::secondary(ui)),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(current)
                                            .size(13.0)
                                            .color(ui.visuals().text_color()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&j.current_path);
                            });
                        });

                    ui.add_space(18.0);
                    if !j.dest.is_empty() {
                        job_path_box(ui, &self.t("extract.dest"), &j.dest);
                    }
                    ui.add_space(24.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), theme::CONTROL_H),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if theme::outline_button(ui, &self.t("job.canceled")).clicked() {
                                cancel = true;
                            }
                        },
                    );
                }
            });

        if cancel {
            if j.job_id != 0 {
                let _ = self.svc.cancel(j.job_id);
            }
            self.job = None;
            // A cancelled *test* is over: tear its window down now instead of
            // waiting for the job_finished event to flip it to a result view.
            // Clearing self.job above is what made the event find no job at
            // all — it then fell back to the default Extract, and with
            // auto-close on, the whole window quit two seconds later.
            if j.kind == JobKind::Test {
                self.notice = Some("error.cancelled".into());
            }
        }
        if close {
            self.job = None;
            // Dismissing a finished window only ends the process for the two
            // job kinds the auto-close switch is about (create / extract),
            // and only when it is on. A test's 完成 must never take the app
            // with it: the user is still browsing the archive to decide what
            // to extract, and an in-place edit leaves them in the listing.
            if self.settings.auto_close_after_job && closes_window(j.kind) {
                self.close_at = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                // Do not make the user wait for the next scheduled frame: an
                // idle egui loop only wakes up on its own timer, which is what
                // made a click on 关闭 look like a two-second hang.
                ctx.request_repaint();
            }
        }
    }
}

/// 任务窗里的一个浅色信息块：小标题在上，路径在下，超长时截断并带悬停全文。
fn job_path_box(ui: &mut egui::Ui, label: &str, path: &str) {
    egui::Frame::NONE
        .fill(ui.visuals().faint_bg_color)
        .stroke(egui::Stroke::new(1.0_f32, theme::divider(ui)))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_INSET))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(label)
                        .size(11.5)
                        .color(theme::secondary(ui)),
                );
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(path)
                            .size(12.5)
                            .color(ui.visuals().text_color()),
                    )
                    .truncate(),
                )
                .on_hover_text(path);
            });
        });
}

/// 结果页的小胶囊：条目数、总字节数这类短事实。
fn meta_pill(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(ui.visuals().faint_bg_color)
        .stroke(egui::Stroke::new(1.0_f32, theme::divider(ui)))
        .corner_radius(egui::CornerRadius::same(theme::pill_radius(26.0)))
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(12.0)
                    .color(theme::secondary(ui)),
            );
        });
}

fn pretty_size(b: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if b >= GB {
        format!("{:.1}G", b as f64 / GB as f64)
    } else if b >= MB {
        format!("{:.1}M", b as f64 / MB as f64)
    } else if b >= KB {
        format!("{:.0}K", b as f64 / KB as f64)
    } else {
        format!("{b}B")
    }
}

/// Does this path name an archive ZipNest can open?
///
/// The table lives in the engine (`archive_core::format`) so the drag-and-drop
/// decision, the open dialog's filter and the registry claim cannot drift
/// apart — three copies of this list is how `.zst` was unopenable while the
/// engine supported it.
fn looks_like_archive(path: &str) -> bool {
    archive_core::looks_like_archive(path)
}

/// The extension list the open dialog filters on: every format the engine can
/// open, plus the numeric volume suffixes the create wizard can produce.
fn open_dialog_extensions() -> Vec<&'static str> {
    let mut v = archive_core::all_extensions();
    v.extend(["001", "002", "003", "004", "005"]);
    v
}

/// Color + short label used on the painted file icon, by extension.
fn entry_accent(ext: &str) -> (egui::Color32, Option<&'static str>) {
    match ext {
        "exe" | "msi" | "bat" | "cmd" => (egui::Color32::from_rgb(0, 103, 192), Some("EXE")),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "svg" => {
            (egui::Color32::from_rgb(56, 142, 98), Some("IMG"))
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "mid" => {
            (egui::Color32::from_rgb(121, 85, 196), Some("AU"))
        }
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" => {
            (egui::Color32::from_rgb(198, 66, 110), Some("VI"))
        }
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "iso" | "tgz" => {
            (egui::Color32::from_rgb(236, 143, 60), Some("ZIP"))
        }
        "pdf" => (egui::Color32::from_rgb(210, 60, 60), Some("PDF")),
        "doc" | "docx" | "txt" | "md" => (egui::Color32::from_rgb(90, 110, 220), Some("TXT")),
        "xls" | "xlsx" | "csv" => (egui::Color32::from_rgb(46, 125, 90), Some("XL")),
        _ => (egui::Color32::from_rgb(121, 128, 140), None),
    }
}

/// rfd filter for a create format: `(i18n key of the description, extensions)`.
///
/// The description is shown verbatim in the Windows file dialog, so it is a
/// translation key the caller resolves -- it used to be English-only.
fn format_filter(format: &str) -> (&'static str, &'static [&'static str]) {
    match format {
        "7z" => ("format.7z", &["7z"]),
        "tar" => ("format.tar", &["tar"]),
        "tar.gz" => ("format.tar.gz", &["gz"]),
        "tar.bz2" => ("format.tar.bz2", &["bz2"]),
        "tar.xz" => ("format.tar.xz", &["xz"]),
        _ => ("format.zip", &["zip"]),
    }
}

/// The name to pre-fill in the Save-As dialog: the single source's own name, or
/// the folder holding several sources, plus the format's extension. The create
/// formats are also their extensions (`zip`, `tar.gz`, ...).
fn suggested_archive_name(sources: &[String], format: &str) -> String {
    let stem = match sources {
        [] => "archive".to_string(),
        [one] => std::path::Path::new(one)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".to_string()),
        [first, ..] => std::path::Path::new(first)
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".to_string()),
    };
    format!("{stem}.{format}")
}

/// Suggested output path: alongside the first source, named after it (or after
/// the folder holding several). `None` when there is nothing to derive the
/// location from, so the field stays empty and the hint asks for 浏览… instead.
fn default_archive_path(sources: &[String], format: &str) -> Option<String> {
    let first = sources.first()?;
    let dir = std::path::Path::new(first).parent()?;
    if dir.as_os_str().is_empty() {
        return None;
    }
    Some(
        dir.join(suggested_archive_name(sources, format))
            .to_string_lossy()
            .into_owned(),
    )
}

/// Swap a known archive extension in `dest` for the one `format` needs, so
/// switching the format after browsing does not leave `out.zip` behind while
/// writing 7z data. Paths without a known extension are left untouched.
fn retarget_archive_ext(dest: &str, format: &str) -> String {
    const KNOWN: [&str; 7] = ["tar.bz2", "tar.gz", "tar.xz", "zip", "7z", "tar", "exe"];
    let lower = dest.to_ascii_lowercase();
    for ext in KNOWN {
        let suffix = format!(".{ext}");
        if lower.ends_with(&suffix) {
            return format!("{}.{}", &dest[..dest.len() - suffix.len()], format);
        }
    }
    dest.to_string()
}

/// Smallest custom volume size accepted, in bytes. A bare "100" used to mean
/// 100 bytes per volume — a 100 MB archive became a million tiny files. The
/// unit-less number is now read as megabytes (matching how people type
/// "100" in a "分卷大小 (MB)" field), and anything below this floor is refused.
const MIN_VOLUME_BYTES: u64 = 64 * 1024;

/// Parse a custom volume size: `100m`, `1g`, `512k`, or a bare number read as
/// megabytes. Fractions are accepted with an explicit unit (`1.5g`); NaN,
/// infinity and values that overflow are rejected instead of saturating to
/// `u64::MAX`.
fn parse_volume(input: &str) -> Option<u64> {
    let s = input.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = if let Some(rest) = s.strip_suffix('k') {
        (rest, 1024u64)
    } else if let Some(rest) = s.strip_suffix('m') {
        (rest, 1024 * 1024)
    } else if let Some(rest) = s.strip_suffix('g') {
        (rest, 1024 * 1024 * 1024)
    } else {
        // No unit: megabytes, the unit the hint and the presets use.
        (s.as_str(), 1024 * 1024)
    };
    let n = num.trim().parse::<f64>().ok()?;
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let bytes = n * mult as f64;
    if !bytes.is_finite() || bytes > u64::MAX as f64 {
        return None;
    }
    let bytes = bytes as u64;
    (bytes >= MIN_VOLUME_BYTES).then_some(bytes)
}

/// 目标位置上已有的、下一次分卷压缩会替换掉的卷数量。
///
/// 为什么界面得自己数：分卷时真正落盘的是 `<dest>.001`、`.002`…，不带后缀的
/// `dest` 从不生成，所以「目标已存在」不能只看那个文件。判定必须和后端
/// `outstream::clear_volumes` 一致 —— 一边是「用户确认要替换的东西」，另一边
/// 是「真的会被删掉的东西」，两者不一致就会出现「没问就把人东西删了」或
/// 「问了却什么也没删」：
/// - `dest` 必须是绝对路径（相对路径下「同目录」没有确定含义，后端同样拒绝）；
/// - 只认文件名形如 `<dest 的文件名>.<3 位以上 ASCII 数字>` 的**普通文件**，
///   文件名部分大小写不敏感（Windows 文件系统本来如此，这里显式折叠一次，
///   不依赖文件系统的行为）；
/// - 只数从 `.001` 起连续的那一段：缺号就停，数字更长（`.0001`）或更短
///   （`.01`）都不算，同名目录/链接也到此为止，间隔之外的编号留给别人。
///
/// 返回 0 表示没有会被替换的分卷，也包括目录读不了、名字不是 UTF-8 这类拿不
/// 准的情况：拿不准就不吓唬用户，后端动手前自己还会做一遍同样的判断。
fn existing_volumes(dest: &str) -> u32 {
    let dest = std::path::Path::new(dest);
    if !dest.is_absolute() {
        return 0;
    }
    let Some(name) = dest.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    let Some(dir) = dest.parent() else {
        return 0;
    };
    let prefix = format!("{}.", name.to_ascii_lowercase());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    // 先把符合「<文件名>.<3 位以上纯数字>」的编号收起来，再用编号顺序走连续
    // 性，这样 `.001` 之外的东西（`.999`、`.0001`、`.bak`）混不进序列。
    let mut present = std::collections::HashSet::new();
    for entry in entries.flatten() {
        // 只数普通文件：同名目录或链接不算。`file_type` 不跟随链接，和后端用的
        // `symlink_metadata` 是同一个口径：看到的是链接本身，不是它指向的目标。
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let Some(suffix) = lower.strip_prefix(&prefix) else {
            continue;
        };
        if suffix.len() >= 3 && suffix.bytes().all(|b| b.is_ascii_digit()) {
            present.insert(suffix.to_string());
        }
    }
    // 卷名是 `{:03}`：1..=999 是三位、1000 起是四位，用格式化后的字符串去查
    // 表，两种长度都对（与后端同一算法）。
    let mut count = 0u32;
    while present.contains(&format!("{:03}", count + 1)) {
        count += 1;
    }
    count
}

#[cfg(test)]
mod overwrite_volume_tests {
    use super::existing_volumes;
    use std::path::{Path, PathBuf};

    /// 现建现删的临时目录：带上进程号，并行跑的测试也不会撞名。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zn-volask-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        std::fs::write(path, b"x").unwrap();
    }

    /// 目录里的 `name` 作为目标时，会被替换的分卷数。
    fn count(dir: &Path, name: &str) -> u32 {
        existing_volumes(&dir.join(name).to_string_lossy())
    }

    #[test]
    fn a_contiguous_run_counts_every_volume() {
        let dir = temp_dir("run");
        touch(&dir.join("backup.7z.001"));
        touch(&dir.join("backup.7z.002"));
        assert_eq!(count(&dir, "backup.7z"), 2);
        touch(&dir.join("backup.7z.003"));
        assert_eq!(count(&dir, "backup.7z"), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_count_stops_at_the_first_missing_number() {
        // 缺号之后是别人的卷，后端删到缺号就停，所以这里也只能数到那里。
        let dir = temp_dir("gap");
        touch(&dir.join("backup.7z.001"));
        touch(&dir.join("backup.7z.002"));
        touch(&dir.join("backup.7z.004"));
        assert_eq!(count(&dir, "backup.7z"), 2);
        // 缺的正好是 `.001`：一段卷序列都提示不了。
        let lone = temp_dir("gap2");
        touch(&lone.join("backup.7z.002"));
        assert_eq!(count(&lone, "backup.7z"), 0);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&lone);
    }

    #[test]
    fn a_name_that_only_looks_like_a_volume_is_ignored() {
        let dir = temp_dir("lookalike");
        touch(&dir.join("backup.7z.bak"));
        touch(&dir.join("backup.7z.01"));
        touch(&dir.join("backup.7z.0001"));
        touch(&dir.join("backup.7z.0010"));
        touch(&dir.join("other.7z.001"));
        touch(&dir.join("backup.7z2.001"));
        assert_eq!(count(&dir, "backup.7z"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_is_not_a_volume() {
        let dir = temp_dir("dir");
        // 同名文件夹不能被当成「第 1 卷」去提示用户替换。
        std::fs::create_dir_all(dir.join("backup.7z.001")).unwrap();
        assert_eq!(count(&dir, "backup.7z"), 0);
        std::fs::remove_dir_all(dir.join("backup.7z.001")).unwrap();
        // 序列中间冒出目录：从那里往后都不算数。
        touch(&dir.join("backup.7z.001"));
        std::fs::create_dir_all(dir.join("backup.7z.002")).unwrap();
        touch(&dir.join("backup.7z.003"));
        assert_eq!(count(&dir, "backup.7z"), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_name_comparison_ignores_ascii_case() {
        let dir = temp_dir("case");
        touch(&dir.join("BACKUP.7Z.001"));
        touch(&dir.join("Backup.7z.002"));
        // Windows 上这些本来就是同一个目标文件。
        assert_eq!(count(&dir, "backup.7z"), 2);
        // 反过来也一样：目标全大写，磁盘上的名字全小写。
        assert_eq!(count(&dir, "BACKUP.7Z"), 2);
        touch(&dir.join("backup.7z.003"));
        assert_eq!(count(&dir, "BACKUP.7Z"), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_relative_destination_never_asks() {
        // 相对路径下「同一个目录」没有确定含义，后端也直接拒绝它。
        assert_eq!(existing_volumes("backup.7z"), 0);
        assert_eq!(existing_volumes(r"volumes\backup.7z"), 0);
    }

    #[test]
    fn a_destination_without_a_file_name_never_asks() {
        assert_eq!(existing_volumes(r"C:\"), 0);
    }

    #[test]
    fn a_destination_in_the_root_of_a_drive_is_readable() {
        // `C:\backup.7z` 的父目录是 `C:\` 本身：这里既不能因为 parent 特殊就
        // panic，也不能 join 出怪路径。只读一个不存在的名字，不需要写权限。
        let temp = std::env::temp_dir();
        let root = temp
            .ancestors()
            .find(|p| !p.as_os_str().is_empty() && p.parent().is_none())
            .expect("temp dir has a drive root");
        let dest = root.join(format!("zipnest-vol-test-{}.7z", std::process::id()));
        assert!(dest.is_absolute());
        assert_eq!(existing_volumes(&dest.to_string_lossy()), 0);
    }
}

impl eframe::App for App {
    // 0.34 split the old `update` into `logic` (no ui, may run while hidden)
    // and `ui`. Everything this app does before drawing — polling jobs, taking
    // launch requests, syncing the window geometry — belongs in `logic` so it
    // keeps running while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_jobs();
        // The job finished while the window was not in front: flash the
        // taskbar. `Informational`, not `Critical` — this is news, not an
        // alarm, and Critical keeps flashing until the user clicks it.
        if std::mem::take(&mut self.flash_taskbar) {
            // `input(|i| i.focused)` reports the OS focus of *this* viewport.
            // Flashing a window the user is already looking at is noise.
            if !ctx.input(|i| i.focused) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
                // egui sleeps while idle; wake once more so the clear below
                // runs even if nothing else happens.
                ctx.request_repaint_after(std::time::Duration::from_secs(1));
            }
        }
        // A success notice is a toast: three seconds and it is gone. Only the
        // notice the timer was started for is cleared: a later notice (a
        // "copied" confirmation, a busy line, a new result) overwrote the
        // text without touching the timer, and the stale deadline then wiped
        // that new message the moment it fired.
        if self
            .notice_until
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.notice_until = None;
            if self.notice.as_deref().is_some_and(|n| n.starts_with("job.")) {
                self.notice = None;
            }
            // One more frame to repaint the strip without the line.
            ctx.request_repaint();
        } else if self.notice_until.is_some() {
            // Keep frames coming so the expiry actually fires on time.
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        // 防抖到期的那一帧在这里补跑一次搜索：输入时的 `run_search` 只会返回，
        // 真正过滤由这一行完成。`run_search` 自己会把 `search_typed_at` 清掉，
        // 所以每个字最多只补一次。
        if self
            .search_typed_at
            .is_some_and(|t| t.elapsed() >= Self::SEARCH_DEBOUNCE)
        {
            self.run_search();
        }
        // 任务跑着时被挡下的那次翻目录 / 搜索，任务一结束就补上。放在这里而不是
        // `job_finished` 分支里：任务可能结束于任何一条路径（成功、取消、失败、
        // 清空视图），只在一帧里判断"没有任务在跑"就不会漏。
        if !self.job_running() {
            if let Some(pending) = self.pending_view.take() {
                if self.archive.is_some() {
                    match pending {
                        PendingView::Dir(dir) => {
                            self.navigate(&dir);
                        }
                        PendingView::Search => {
                            self.run_search();
                        }
                    }
                    // 只收掉"正忙"这条提示；任务刚结束时状态栏可能正显示完成信息，
                    // 那不是我们该清的。
                    if self.pending_view.is_none() && self.notice.as_deref() == Some("browser.busy") {
                        self.notice = None;
                    }
                }
            }
        }

        if self.show_on_first_frame {
            self.show_on_first_frame = false;
            // The size is applied by now, so the window can appear at its final
            // geometry instead of flashing a small default first.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            // The exe's own icon, both sizes, on every window this process owns.
            // See `window_icon` for why winit's `with_icon` was not enough (the
            // taskbar fell back to a blank class icon whenever a window other
            // than the main one was the one Windows focused).
            window_icon::apply_to_all_windows();
        }

        // Remember the window geometry so the next launch opens where the user
        // left it. Debounced: dragging fires this every frame, and a maximised
        // window keeps the last normal size instead of overwriting it.
        let viewport = ctx.input(|i| i.viewport().clone());
        // Deliberately NOT remembered: restoring a maximized window makes it
        // appear small for a moment before it is maximized, which reads as a
        // flash. So this keeps the last *normal* size, and every launch opens as
        // a normal window the user can maximize themselves.
        if viewport.maximized != Some(true) {
            if let Some(rect) = viewport.inner_rect {
                // Native DPI scale, *not* `ctx.pixels_per_point()`: the viewport
                // rects are native points, so the zoom must not be applied here
                // or the value written back is the window size times the zoom.
                let dpi = system_dpi_scale();
                let (size, fallback_pos) = physical_geometry(rect, rect.min, dpi);
                let pos = viewport
                    .outer_rect
                    .map(|r| physical_geometry(rect, r.min, dpi).1)
                    .unwrap_or(fallback_pos);
                {
                    let due = self
                        .geometry_saved_at
                        .map(|t| t.elapsed().as_secs() >= 2)
                        .unwrap_or(true);
                    if self.saved_geometry != Some((size, pos)) && due {
                        self.saved_geometry = Some((size, pos));
                        self.geometry_saved_at = Some(std::time::Instant::now());
                        let _ = self.svc.settings_set(SettingsPatch {
                            window_width: Some(size.0),
                            window_height: Some(size.1),
                            window_x: Some(pos.0),
                            window_y: Some(pos.1),
                            ..Default::default()
                        });
                    }
                }
            }
        }

        // Take the primary role if it is free: the window that holds it is the
        // one later launches reuse, so an existing window should pick it up
        // after the previous holder closed instead of forcing a new window.
        if !self.is_primary && std::time::Instant::now() >= self.primary_retry_at {
            self.primary_retry_at = std::time::Instant::now() + std::time::Duration::from_secs(1);
            if single_instance::claim().is_some() {
                self.is_primary = true;
            }
        }
        // Publish "busy" on edges only: later launches read the marker to pick
        // between reusing this window and opening their own.
        if self.is_primary {
            let busy_now = self.job_running();
            if self.published_busy != Some(busy_now) {
                single_instance::set_busy(busy_now);
                self.published_busy = Some(busy_now);
            }
        }
        // A window opened for a shell request leaves once its job is over, after
        // keeping the result on screen long enough to read.
        if let Some(at) = self.close_at {
            if std::time::Instant::now() >= at {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }

        // Consume launch intents: our own command line plus anything a later
        // launch forwarded through the single-instance queue (only the primary
        // window owns that queue).
        if let Some(request) = self.launch_request.take() {
            self.apply_launch(request);
        }
        if self.is_primary {
            for request in single_instance::take_queue() {
                self.apply_launch(request);
            }
        }
        // An edit replaced the archive file: reopen it so the list shows what
        // is really in there now.
        if self.reopen_after_update_pending && !self.job_running() {
            self.reopen_after_update_pending = false;
            self.reopen_after_update();
        }
        // One-click verbs that were queued behind a running job run now. A
        // pending conflict or password question owns the open archive, so the
        // next queued archive waits until it is answered.
        if !self.job_running()
            && self.conflict_prompt.is_none()
            && self.quota_prompt.is_none()
            && self.password_prompt.is_none()
            && (!self.quick_extract_queue.is_empty() || !self.quick_add_queue.is_empty())
        {
            self.drain_quick_queues();
        }
        // A request that arrived while a job was running waits for it.
        if !self.job_running() {
            if let Some((path, then_extract)) = self.pending_open.take() {
                self.apply_open(path, then_extract);
            }
        }

        // Drag & drop: files/folders dropped onto the window open the create
        // wizard pre-filled (pack them), archives open directly.
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        });
        if !dropped.is_empty() {
            let all_archives = dropped.iter().all(|p| looks_like_archive(p));
            if all_archives && dropped.len() == 1 {
                self.open_archive(&dropped[0]);
            } else {
                self.create_sources = dropped;
                self.create_dest = String::new();
                self.show_create = true;
                self.clear_create_secrets();
                self.refresh_default_dest();
            }
        }

        // Backspace is the keyboard twin of the "up" button. Skipped while a
        // text field owns the keyboard (a dialog is open), so editing a path
        // never navigates the browser behind the dialog.
        if self.archive.is_some()
            && !self.cwd.is_empty()
            // The create page is what is on screen; navigating the archive
            // behind it would change the view the user returns to, from a
            // keystroke they aimed at the form.
            && !self.show_create
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Backspace))
        {
            self.go_up();
        }

        // Ctrl+A selects every entry in the directory, the shortcut half of the
        // new multi-selection. Skipped for the same reason as Backspace: a text
        // field (or the settings page) owns the keyboard then.
        if self.archive.is_some()
            && !self.show_settings
            // An open dialog decides what gets extracted (or created) from the
            // selection, so it must not change under it: Ctrl+A while the
            // extract dialog is up would silently widen the scope.
            && !self.show_extract
            && !self.show_create
            && self.password_prompt.is_none()
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A))
        {
            self.selected = self.rows.iter().map(|e| e.path.clone()).collect();
            self.anchor = if self.rows.is_empty() { None } else { Some(0) };
        }

    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // The panels below are shown *inside* the root ui, which is what 0.34
        // changed them to take. The floating windows still want the context.
        let ctx = ui.ctx().clone();
        let ctx = &ctx;

        if self.show_settings {
            // Settings is a page of this window, so it draws *instead of* the
            // archive view rather than on top of it.
            let (save, close) = self.settings_page(ui);
            if save {
                self.save_settings();
            } else if close {
                self.cancel_settings();
            }
        } else if self.show_create {
            // The create wizard is a page too (see `create_page`): one window,
            // no dialog that can be left behind the main one or dragged onto a
            // second monitor by accident.
            if self.create_page(ui) {
                self.cancel_create();
            }
        } else {
            let panel_fill = ui.visuals().panel_fill;
            egui::Panel::top("toolbar")
                .frame(egui::Frame::NONE.fill(panel_fill))
                .show(ui, |ui| {
                    self.toolbar(ui);
                });
            if self.archive.is_some() {
                egui::Panel::top("archive_summary")
                    .frame(egui::Frame::NONE.fill(panel_fill))
                    .show(ui, |ui| {
                        self.archive_summary(ui);
                    });
            }
            egui::Panel::bottom("status")
                .frame(egui::Frame::NONE.fill(panel_fill))
                .show(ui, |ui| {
                    self.statusbar(ui);
                });
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(panel_fill)
                        .inner_margin(egui::Margin::symmetric(28, 6)),
                )
                .show(ui, |ui| {
                    // Browser only — the preview side panel was removed (it showed
                    // raw hex/text that users found noisy; not worth the space).
                    if self.archive.is_none() {
                        self.empty_state(ui);
                    } else if self.rows.is_empty() {
                        theme::card(ui, |ui| {
                            // A card that stops where its one line ends reads as
                            // a list that broke off. Fill the panel like the
                            // drop-zone card does, and centre the message in
                            // whatever the navigation row leaves.
                            let inner_h = ui.available_height();
                            ui.set_min_height(inner_h);
                            // The navigation row stays: an empty folder — or a
                            // search with no hits — is exactly where a user needs
                            // a way back out.
                            self.nav_row(ui);
                            let empty = if self.searching() {
                                self.t("browser.search.none")
                            } else {
                                self.t("browser.empty_dir")
                            };
                            let rest = ui.available_height();
                            ui.add_space(((rest - 20.0) / 2.0).max(0.0));
                            ui.vertical_centered(|ui| theme::hint(ui, &empty));
                        });
                    } else {
                        self.browser(ui);
                    }
                });
        }

        if self.open_picker {
            self.open_picker = false;
            let archives = self.t("pick.archives");
            if let Some(path) = rfd::FileDialog::new()
                // The numeric volume suffix is there because the create wizard
                // can produce split archives: its second volume is
                // `photos.7z.002`, and the engine opens the set from any
                // member. Without these filters the app could not reopen what
                // it had just written.
                .add_filter(archives, &open_dialog_extensions())
                .pick_file()
            {
                self.open_archive(path.to_str().unwrap_or(""));
            }
        }

        self.extract_dialog(ctx);
        self.conflict_dialog(ctx);
        self.quota_dialog(ctx);
        self.password_dialog(ctx);
        self.donate_dialog(ctx);
        self.help_window(ctx);
        self.job_window(ctx);
        self.update_window(ctx);
        self.error_window(ctx);
        self.remove_confirm_dialog(ctx);
        self.add_files_choice_dialog(ctx);
    }
}

/// Whether an error key means "a password is needed", rather than a failure
/// worth an error dialog.
///
/// The engine separates the two cases: `required` when nothing was supplied,
/// `incorrect` when what was supplied did not work. Both are answered the same
/// way — ask again — so every place that has to choose between asking and
/// reporting shares this rule. `unsupported` is deliberately not here: the
/// engine cannot handle that encryption at all, and asking again would only
/// waste the user's time.
fn is_password_key(key: &str) -> bool {
    key == "error.password_required" || key == "error.password_incorrect"
}

#[cfg(test)]
mod password_key_tests {
    use super::is_password_key;

    #[test]
    fn only_the_two_password_keys_ask_again() {
        assert!(is_password_key("error.password_required"));
        assert!(is_password_key("error.password_incorrect"));
        // Asking again cannot fix an encryption the engine does not support,
        // and the remaining keys are ordinary failures.
        assert!(!is_password_key("error.password_unsupported"));
        assert!(!is_password_key("error.engine"));
        assert!(!is_password_key("error.cancelled"));
        assert!(!is_password_key("error.not_an_archive"));
        // 数据坏了再输密码也没用：这条必须在「不再问密码」那一侧，
        // 否则用户会对着一个坏掉的包反复输密码。
        assert!(!is_password_key("error.corrupt"));
    }
}

// ---------------------------------------------------------------------------
// Archive paths
// ---------------------------------------------------------------------------

/// Archive paths are `/`-separated and carry no leading or trailing separator.
/// Entry paths do not always arrive in that shape (a stored name may use `\`,
/// a directory entry is often written with a trailing `/`), so every path the
/// UI shows or compares against is normalised here first.
fn normalize_dir(dir: &str) -> String {
    dir.replace('\\', "/").trim_matches('/').to_string()
}

/// The parent of an archive directory, or `None` when it is the root — the
/// caller then leaves the view alone instead of navigating off the tree.
fn parent_dir(cwd: &str) -> Option<String> {
    let cwd = normalize_dir(cwd);
    if cwd.is_empty() {
        return None;
    }
    Some(match cwd.rsplit_once('/') {
        Some((head, _)) => head.to_string(),
        // One level below the root: the parent *is* the root.
        None => String::new(),
    })
}

/// One level deeper. Used to build breadcrumb targets, so the path a crumb
/// jumps to is exactly the path descending would have produced.
fn join_dir(parent: &str, name: &str) -> String {
    let parent = normalize_dir(parent);
    let name = normalize_dir(name);
    match (parent.is_empty(), name.is_empty()) {
        (_, true) => parent,
        (true, _) => name,
        (false, _) => format!("{parent}/{name}"),
    }
}

/// `(label, path)` for every level of `cwd`, root first, so each crumb can jump
/// to the level it names. Empty at the root, where there is nothing to show.
fn breadcrumb_segments(cwd: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut path = String::new();
    for segment in normalize_dir(cwd).split('/').filter(|s| !s.is_empty()) {
        path = join_dir(&path, segment);
        out.push((segment.to_string(), path.clone()));
    }
    out
}

/// A breadcrumb chip: text only, like the toolbar's ghost buttons, but with a
/// smaller font because a deep path puts many of them in one row.
fn crumb_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(egui::RichText::new(text).size(theme::TEXT_SMALL)).frame(false))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A 1-pixel separator with air on both sides for the toolbar.
fn toolbar_separator(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, 20.0), egui::Sense::hover());
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::ZERO,
        ui.visuals().widgets.inactive.bg_stroke.color,
    );
    ui.add_space(4.0);
}

/// A borderless icon button for the breadcrumb row.
fn nav_icon_button(ui: &mut egui::Ui, icon: &str, tooltip: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(icon).size(16.0))
            .frame(false)
            .min_size(egui::vec2(28.0, 28.0)),
    )
    .on_hover_text(tooltip)
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A pill-shaped format label ("ZIP", "7Z") next to the archive title.
fn format_pill(ui: &mut egui::Ui, text: &str) {
    let accent = ui.visuals().hyperlink_color;
    let surface = ui.visuals().window_fill;
    egui::Frame::NONE
        .fill(theme::tint(accent, surface, 0.10))
        .stroke(egui::Stroke::new(
            1.0_f32,
            theme::tint(accent, surface, 0.28),
        ))
        .corner_radius(egui::CornerRadius::same(theme::pill_radius(24.0)))
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(theme::emphasis(text).size(10.5).color(accent));
        });
}

/// The archive tile at the left of the summary strip: a white card with the
/// same box glyph the list uses, drawn in the accent colour.
fn paint_archive_tile(p: &egui::Painter, rect: egui::Rect, visuals: &egui::Visuals) {
    let radius = egui::CornerRadius::same(theme::tile_radius(rect.width()));
    p.rect_filled(rect, radius, visuals.window_fill);
    p.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0_f32, visuals.window_stroke.color),
        egui::StrokeKind::Inside,
    );
    let accent = visuals.hyperlink_color;
    let icon = egui::Rect::from_center_size(rect.center(), egui::vec2(22.0, 22.0));
    let stroke = egui::Stroke::new(1.7_f32, accent);
    p.rect_stroke(
        icon,
        egui::CornerRadius::same(theme::tile_radius(icon.width())),
        stroke,
        egui::StrokeKind::Inside,
    );
    let y = icon.top() + 7.5;
    p.hline(icon.left() + 1.0..=icon.right() - 1.0, y, stroke);
    p.vline(icon.center().x, y..=icon.bottom() - 1.5, stroke);
    let tick = egui::Stroke::new(1.3_f32, accent);
    p.hline(icon.center().x + 2.0..=icon.center().x + 6.0, y + 5.6, tick);
    p.hline(icon.center().x + 2.0..=icon.center().x + 6.0, y + 10.4, tick);
}

/// How far one wheel notch should travel: three rows, the Windows default.
/// egui's own default (`Options::line_scroll_speed`, 40 points) is about one
/// and a half rows of this list.
fn scroll_points_per_notch(row_height: f32) -> f32 {
    row_height * 3.0
}

// ---------------------------------------------------------------------------
// Table painting helpers
// ---------------------------------------------------------------------------

/// The badge's paper. Light in both themes on purpose: the type colours were
/// chosen against a white page, and a dark page would need a second palette.
const BADGE_PAGE_LIGHT: egui::Color32 = egui::Color32::from_rgb(250, 250, 252);
const BADGE_PAGE_DARK: egui::Color32 = egui::Color32::from_rgb(226, 228, 234);

/// How far the type colour is darkened for the three letters on the badge.
///
/// Any factor from 0.4 to 0.6 keeps every type colour above 4.5:1 against both
/// pages; 0.55 is the point where the lightest of them (ZIP's orange) still
/// clears it in the darker *theme* — 6.52:1 on the light page, 5.35:1 on the
/// dark one — while the badge label stays visibly the colour of its type
/// rather than a grey. Lower factors only lose the hue.
const BADGE_LABEL_SHADE: f32 = 0.55;

/// Paints the folder / file badge for one row.
///
/// The badge's page is light in **both** themes, so the three-letter label is
/// the type colour darkened towards it — see [`BADGE_LABEL_SHADE`].
fn paint_entry_icon(p: &egui::Painter, icon_rect: egui::Rect, e: &EntryDto, dark: bool) {
    if e.is_dir {
        let amber = egui::Color32::from_rgb(236, 184, 70);
        p.rect_filled(
            egui::Rect::from_min_size(icon_rect.min + egui::vec2(3.0, 5.0), egui::vec2(16.0, 12.0)),
            egui::CornerRadius::same(2),
            amber,
        );
        p.rect_filled(
            egui::Rect::from_min_size(icon_rect.min + egui::vec2(3.0, 3.0), egui::vec2(6.0, 3.0)),
            egui::CornerRadius::same(1),
            amber,
        );
        return;
    }
    let ext = e
        .name
        .rsplit_once('.')
        .map(|(_, s)| s.to_lowercase())
        .unwrap_or_default();
    let (accent, label) = entry_accent(&ext);
    let page =
        egui::Rect::from_min_size(icon_rect.min + egui::vec2(4.0, 2.0), egui::vec2(14.0, 16.0));
    let (fill, outline) = if dark {
        (BADGE_PAGE_DARK, egui::Color32::from_rgb(120, 124, 132))
    } else {
        (BADGE_PAGE_LIGHT, egui::Color32::from_rgb(160, 160, 170))
    };
    p.rect_filled(page, egui::CornerRadius::same(2), fill);
    p.rect_stroke(
        page,
        egui::CornerRadius::same(2),
        egui::Stroke::new(1.0_f32, outline),
        egui::StrokeKind::Inside,
    );
    p.rect_filled(
        egui::Rect::from_min_size(page.min + egui::vec2(2.0, 2.0), egui::vec2(10.0, 4.0)),
        egui::CornerRadius::same(1),
        accent,
    );
    if let Some(txt) = label {
        // The type colour darkened towards the page it sits on, and *darker*
        // than the colour of the bar above it, which stays full accent.
        //
        // Opaque, not translucent: `Color32` is premultiplied, so
        // `gamma_multiply(0.6)` dims alpha too and the label composites as
        // 0.6·accent + 0.4·page — it moves towards the page it was meant to
        // move away from, ending fainter than plain accent. That was measured:
        // the ZIP label read 1.66:1 light / 1.50:1 dark, against 2.35 / 1.93 at
        // full accent. At [`BADGE_LABEL_SHADE`] it is 6.52:1 light / 5.35:1
        // dark, and every other type colour is darker still (EXE 11.2 / 9.2,
        // the neutral grey 9.1 / 7.4) — the badge label is now the least
        // legible *per-type* ink in the app, and still above 4.5:1.
        p.text(
            page.center() + egui::vec2(1.0, 5.0),
            egui::Align2::CENTER_CENTER,
            txt,
            egui::FontId::proportional(theme::TEXT_BADGE),
            theme::shade(accent, BADGE_LABEL_SHADE),
        );
    }
}

// ---------------------------------------------------------------------------
// Windows shell icons
// ---------------------------------------------------------------------------

/// Cache key for a row's shell icon.
///
/// An entry lives *inside* the archive, so the shell can never inspect the real
/// file's embedded resources: `SHGFI_USEFILEATTRIBUTES` is the only mode that
/// works here, and it resolves icons by file *type*. Keying by extension is
/// therefore both correct and cheap — two files with the same extension share
/// one texture, and all directories share the folder icon. A real `.exe` or
/// `.lnk` would need its own path looked up on disk, which an archive entry
/// does not have, so those fall back to the per-type icon as well.
fn shell_icon_key(e: &EntryDto) -> String {
    if e.is_dir {
        return "dir".to_string();
    }
    let ext = e
        .name
        .rsplit_once('.')
        .map(|(_, s)| s.to_lowercase())
        .unwrap_or_default();
    format!("ext:{ext}")
}

/// Resolve a [`shell_icon_key`] into a texture. `None` on non-Windows builds
/// and whenever the shell has no icon of its own to offer.
fn load_shell_icon(ctx: &egui::Context, key: &str) -> Option<egui::TextureHandle> {
    let (size, rgba) = shell_icon_rgba(key)?;
    let image = egui::ColorImage::from_rgba_unmultiplied([size.0, size.1], &rgba);
    Some(ctx.load_texture(
        format!("shell-icon:{key}"),
        image,
        egui::TextureOptions::LINEAR,
    ))
}

/// Ask the Windows shell for the small icon of a directory, or of a file whose
/// extension follows `ext:`. Must be called from the UI thread — the texture
/// upload needs the egui context anyway, and `SHGetFileInfoW` is not documented
/// as safe to call concurrently.
#[cfg(windows)]
fn shell_icon_rgba(key: &str) -> Option<((usize, usize), Vec<u8>)> {
    use std::mem::zeroed;

    const SHGFI_ICON: u32 = 0x0000_0100;
    const SHGFI_SMALLICON: u32 = 0x0000_0001;
    const SHGFI_USEFILEATTRIBUTES: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

    #[repr(C)]
    struct ShFileInfoW {
        hicon: isize,
        iicon: i32,
        attributes: u32,
        display_name: [u16; 260],
        type_name: [u16; 80],
    }

    #[repr(C)]
    struct IconInfo {
        is_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        mask: isize,
        color: isize,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetFileInfoW(
            path: *const u16,
            attributes: u32,
            info: *mut ShFileInfoW,
            info_size: u32,
            flags: u32,
        ) -> usize;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetIconInfo(icon: isize, info: *mut IconInfo) -> i32;
        fn DestroyIcon(icon: isize) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        // The two bitmaps behind an HICON are ours to release.
        fn DeleteObject(object: isize) -> i32;
    }

    // Nothing is looked up on disk: we hand the shell a plausible *name* plus
    // the attribute it should pretend the file has. That is what keeps this
    // cheap on a directory with thousands of entries.
    let (name, attributes) = if key == "dir" {
        ("folder".to_string(), FILE_ATTRIBUTE_DIRECTORY)
    } else {
        let ext = key.strip_prefix("ext:").unwrap_or("");
        let name = if ext.is_empty() {
            "x".to_string()
        } else {
            format!("x.{ext}")
        };
        (name, FILE_ATTRIBUTE_NORMAL)
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut info: ShFileInfoW = zeroed();
        let found = SHGetFileInfoW(
            wide.as_ptr(),
            attributes,
            &mut info,
            std::mem::size_of::<ShFileInfoW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        );
        if found == 0 || info.hicon == 0 {
            return None;
        }
        let hicon = info.hicon;
        let mut icon_info: IconInfo = zeroed();
        let rgba = if GetIconInfo(hicon, &mut icon_info) == 0 {
            None
        } else {
            let rgba = icon_bitmaps_to_rgba(icon_info.color, icon_info.mask);
            // Both bitmaps belong to us once `GetIconInfo` returned.
            if icon_info.color != 0 {
                DeleteObject(icon_info.color);
            }
            if icon_info.mask != 0 {
                DeleteObject(icon_info.mask);
            }
            rgba
        };
        // The HICON is ours as well (SHGFI_ICON hands over a copy).
        DestroyIcon(hicon);
        rgba
    }
}

/// Non-Windows: there is no shell to ask, so the caller keeps painting the
/// coloured badge and nothing renders blank.
#[cfg(not(windows))]
fn shell_icon_rgba(_key: &str) -> Option<((usize, usize), Vec<u8>)> {
    None
}

/// Fold one icon's colour bitmap and 1bpp AND mask into straight RGBA. Modern
/// icons carry a real alpha channel, legacy ones only the mask, so which of the
/// two is authoritative is decided per icon.
#[cfg(windows)]
unsafe fn icon_bitmaps_to_rgba(color: isize, mask: isize) -> Option<((usize, usize), Vec<u8>)> {
    use std::ffi::c_void;
    use std::mem::zeroed;

    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    // No icon is anywhere near this big; a bogus bitmap size must not allocate.
    const MAX_SIDE: i32 = 256;

    #[repr(C)]
    struct Bitmap {
        kind: u32,
        width: i32,
        height: i32,
        width_bytes: u32,
        planes: u16,
        bits_per_pixel: u16,
        bits: *mut u8,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pels_per_meter: i32,
        y_pels_per_meter: i32,
        colors_used: u32,
        colors_important: u32,
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(dc: isize) -> isize;
        fn DeleteDC(dc: isize) -> i32;
        fn GetDIBits(
            dc: isize,
            bitmap: isize,
            start: u32,
            lines: u32,
            bits: *mut u8,
            header: *mut BitmapInfoHeader,
            usage: u32,
        ) -> i32;
        fn GetObjectW(object: isize, size: i32, out: *mut c_void) -> i32;
    }

    let mut bitmap: Bitmap = zeroed();
    if color == 0
        || GetObjectW(
            color,
            std::mem::size_of::<Bitmap>() as i32,
            &mut bitmap as *mut Bitmap as *mut c_void,
        ) == 0
    {
        return None;
    }
    let (w, h) = (bitmap.width, bitmap.height);
    if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let (w, h) = (w as usize, h as usize);

    // GetDIBits needs a device context, and any one will do: the screen DC's
    // compatible context keeps us from having to release a shared handle.
    let dc = CreateCompatibleDC(0);
    if dc == 0 {
        return None;
    }
    let header = |w: usize, h: usize| BitmapInfoHeader {
        size: std::mem::size_of::<BitmapInfoHeader>() as u32,
        width: w as i32,
        // Positive height: GDI hands the rows back bottom-up, flipped below.
        height: h as i32,
        planes: 1,
        bit_count: 32,
        compression: BI_RGB,
        size_image: 0,
        x_pels_per_meter: 0,
        y_pels_per_meter: 0,
        colors_used: 0,
        colors_important: 0,
    };
    let mut color_px = vec![0u8; w * h * 4];
    let mut mask_px = vec![0u8; w * h * 4];
    let mut color_header = header(w, h);
    let got_color = GetDIBits(
        dc,
        color,
        0,
        h as u32,
        color_px.as_mut_ptr(),
        &mut color_header,
        DIB_RGB_COLORS,
    );
    let mut got_mask = 0;
    if mask != 0 {
        // A 1bpp mask asked for as 32bpp comes back as black/white, which is
        // easier to combine than the padded bit rows.
        let mut mask_header = header(w, h);
        got_mask = GetDIBits(
            dc,
            mask,
            0,
            h as u32,
            mask_px.as_mut_ptr(),
            &mut mask_header,
            DIB_RGB_COLORS,
        );
    }
    DeleteDC(dc);
    if got_color == 0 {
        return None;
    }

    let mut out = vec![0u8; w * h * 4];
    // An icon either carries a real alpha channel (modern) or leans on its
    // legacy 1bpp AND mask. Which one is decided once per icon: a 32bpp icon
    // may legitimately have alpha 0 on a pixel whose mask bit is clear, and
    // reading that as "opaque" paints those pixels black.
    let has_alpha = color_px.iter().skip(3).step_by(4).any(|a| *a != 0);
    // GDI hands the rows back bottom-up; walk them in reverse so the texture
    // comes out top-down like every other image we upload.
    for y in (0..h).rev() {
        let row = y * w * 4;
        for x in 0..w {
            let s = row + x * 4;
            let alpha = if has_alpha {
                color_px[s + 3]
            } else if got_mask != 0 && mask_px[s] != 0 {
                0
            } else {
                255
            };
            // GDI stores BGRA.
            out[row + x * 4] = color_px[s + 2];
            out[row + x * 4 + 1] = color_px[s + 1];
            out[row + x * 4 + 2] = color_px[s];
            out[row + x * 4 + 3] = alpha;
        }
    }
    Some(((w, h), out))
}

/// The little red padlock for encrypted entries, centred in its column.
fn paint_lock(p: &egui::Painter, center: egui::Pos2) {
    let red = egui::Color32::from_rgb(200, 60, 60);
    p.rect_filled(
        egui::Rect::from_center_size(center, egui::vec2(7.0, 6.0)),
        egui::CornerRadius::same(1),
        red,
    );
    p.circle_stroke(
        center + egui::vec2(0.0, -4.0),
        3.0,
        egui::Stroke::new(1.5_f32, red),
    );
}

/// One line of text inside `rect`, ellipsised when it does not fit.
fn paint_elided(
    ui: &egui::Ui,
    rect: egui::Rect,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    align: egui::Align2,
) {
    if text.is_empty() || rect.width() <= 2.0 {
        return;
    }
    let job = egui::text::LayoutJob {
        text: text.to_string(),
        sections: vec![egui::text::LayoutSection {
            leading_space: 0.0,
            byte_range: egui::text::ByteIndex(0)..egui::text::ByteIndex(text.len()),
            format: egui::TextFormat {
                font_id: font,
                color,
                ..Default::default()
            },
        }],
        wrap: egui::text::TextWrapping {
            max_width: rect.width(),
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        },
        ..Default::default()
    };
    // 0.37 hands out a shared `FontsView`, so layout through the painter,
    // which takes the mutable borrow egui already holds for this frame.
    let galley = ui.painter().layout_job(job);
    // `anchor_size` anchors around a point, so pick the point the alignment
    // refers to (left edge, right edge or centre of the cell).
    let anchor = if align == egui::Align2::LEFT_CENTER {
        rect.left_center()
    } else if align == egui::Align2::RIGHT_CENTER {
        rect.right_center()
    } else {
        rect.center()
    };
    let pos = align.anchor_size(anchor, galley.size()).min;
    ui.painter().galley(pos, galley, color);
}

/// A dashed rectangle: egui has no dashed stroke, so the edges are drawn as
/// short segments.
fn dashed_rect(p: &egui::Painter, rect: egui::Rect, radius: f32, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.5_f32, color);
    // The dashes follow the same rounded corner as the surface underneath:
    // tracing the four straight edges left a square corner sitting outside a
    // rounded fill, which is the one place the drop zone did not line up.
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let quarter = std::f32::consts::FRAC_PI_2;
    let mut points = Vec::with_capacity(4 * 9);
    for (center, start) in [
        (
            egui::pos2(rect.right() - r, rect.top() + r),
            -std::f32::consts::FRAC_PI_2,
        ),
        (egui::pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (
            egui::pos2(rect.left() + r, rect.bottom() - r),
            std::f32::consts::FRAC_PI_2,
        ),
        (egui::pos2(rect.left() + r, rect.top() + r), std::f32::consts::PI),
    ] {
        for step in 0..=6 {
            let angle = start + quarter * (step as f32 / 6.0);
            points.push(center + egui::vec2(angle.cos(), angle.sin()) * r);
        }
    }
    points.push(points[0]);
    for shape in egui::Shape::dashed_line(&points, stroke, 7.0, 5.0) {
        p.add(shape);
    }
}

/// "Done" green — brightened for dark mode so it stays readable.
/// Green for "done". Both themes are dark enough to read as text: the light
/// value is 7.27:1 on a white card and 6.55:1 on the panel. It used to be
/// rgb(40,140,60), which was 4.28:1 — fainter than the secondary text beside it,
/// so the one line that says "it worked" was the weakest thing in the window.
fn ok_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(94, 200, 126)
    } else {
        egui::Color32::from_rgb(22, 100, 42)
    }
}

/// Error red — brightened for dark mode for the same reason.
///
/// Darkened in light mode along with the green and the amber: rgb(200,60,40)
/// was 4.58:1 on the panel and dimmer than the secondary text it sits above,
/// which for the one colour that means "this went wrong" was backwards.
/// rgb(160,30,15) is 7.04:1 on the panel and 7.81:1 on a card, and its L* (34.9)
/// sits *below* the green (36.8) and the amber (39.8), so "error" also reads as
/// the heaviest of the three in greyscale.
fn error_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(255, 122, 102)
    } else {
        egui::Color32::from_rgb(160, 30, 15)
    }
}

/// Amber for "it worked, but not all of it" — a run that finished with content
/// left out. Neither the done-green nor the failure-red is honest for that.
///
/// Darkened for the same reason as `ok_color`: rgb(176,112,10) was 4.06:1 on a
/// white card — dimmer than the helper text below it. rgb(138,80,2) is 6.5:1,
/// and its L* (39.8) is now well below the green's (36.8) only in hue, so a
/// red-green colour-blind reader still sees two different final states.
fn warning_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(240, 186, 92)
    } else {
        egui::Color32::from_rgb(138, 80, 2)
    }
}

/// Window geometry in **physical pixels** — the one unit with no ambiguity.
///
/// egui reports points; multiplying by its pixels-per-point gives pixels, which
/// is also what the OS (`GetSystemMetrics`, `GetWindowRect`) uses. Persisting
/// points instead made the value depend on the UI zoom: at 125% every launch
/// stored a window a fifth smaller than reality, and the window shrank on each
/// start until it hit the minimum size.
fn physical_geometry(
    inner: egui::Rect,
    outer_min: egui::Pos2,
    pixels_per_point: f32,
) -> ((u32, u32), (i32, i32)) {
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point
    } else {
        1.0
    };
    let size = (
        (inner.width() * ppp).round().max(1.0) as u32,
        (inner.height() * ppp).round().max(1.0) as u32,
    );
    let pos = (
        (outer_min.x * ppp).round() as i32,
        (outer_min.y * ppp).round() as i32,
    );
    (size, pos)
}

/// Stored physical pixels -> the logical points `ViewportBuilder` wants,
/// using the monitor DPI scale.
fn physical_to_logical(physical: f32, dpi_scale: f32) -> f32 {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    physical / scale
}

/// DPI scale of the primary monitor, read straight from Windows so the window
/// can be created at the right size on the very first frame (no visible jump).
#[cfg(windows)]
fn system_dpi_scale() -> f32 {
    #[link(name = "user32")]
    extern "system" {
        fn GetDpiForSystem() -> u32;
    }
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

#[cfg(not(windows))]
fn system_dpi_scale() -> f32 {
    1.0
}

#[cfg(test)]
mod archive_path_tests {
    use super::{breadcrumb_segments, join_dir, looks_like_archive, normalize_dir, parent_dir};

    #[test]
    fn a_format_extension_is_an_archive() {
        for p in ["a.zip", "A.7Z", r"C:\x\b.tar", r"C:\x\c.tar.gz", "d.iso"] {
            assert!(looks_like_archive(p), "{p} should be an archive");
        }
    }

    #[test]
    fn a_numbered_volume_is_an_archive() {
        // The create wizard writes these, so the app has to be able to open
        // what it produced.
        assert!(looks_like_archive(r"D:\out\photos.7z.001"));
        assert!(looks_like_archive(r"D:\out\photos.7z.0002"));
    }

    #[test]
    fn a_numbered_file_that_is_not_a_volume_is_not_an_archive() {
        // `photo.001` is a raw camera frame, and plain `.txt` is not anything.
        assert!(!looks_like_archive(r"D:\shots\photo.001"));
        assert!(!looks_like_archive(r"D:\docs\notes.txt"));
        assert!(!looks_like_archive(r"D:\docs\no-extension"));
    }

    #[test]
    fn one_separator_shape_is_used_everywhere() {
        assert_eq!(normalize_dir(""), "");
        assert_eq!(normalize_dir("/"), "");
        assert_eq!(normalize_dir("photos/"), "photos");
        // Entries stored by other tools carry backslashes.
        assert_eq!(normalize_dir(r"\photos\2024\"), "photos/2024");
    }

    #[test]
    fn the_parent_of_a_top_level_folder_is_the_root() {
        assert_eq!(normalize_dir("photos"), "photos");
        assert_eq!(parent_dir("photos").as_deref(), Some(""));
        assert_eq!(parent_dir("photos/2024/a").as_deref(), Some("photos/2024"));
        // Same answer whatever shape the entry path arrived in.
        assert_eq!(parent_dir(r"photos\2024\").as_deref(), Some("photos"));
        // At the root there is nowhere to go up to.
        assert_eq!(parent_dir(""), None);
        assert_eq!(parent_dir("/"), None);
    }

    #[test]
    fn joining_builds_the_path_the_browser_would_list() {
        assert_eq!(join_dir("", "photos"), "photos");
        assert_eq!(join_dir("photos", "2024"), "photos/2024");
        assert_eq!(join_dir("photos/", "/2024"), "photos/2024");
        assert_eq!(join_dir("photos", ""), "photos");
        assert_eq!(join_dir("", ""), "");
    }

    #[test]
    fn every_breadcrumb_names_a_level_it_can_jump_to() {
        let crumbs = breadcrumb_segments("photos/2024/a b");
        assert_eq!(
            crumbs,
            vec![
                ("photos".to_string(), "photos".to_string()),
                ("2024".to_string(), "photos/2024".to_string()),
                ("a b".to_string(), "photos/2024/a b".to_string()),
            ]
        );
        // Each crumb path is exactly what joining the labels gives, which is
        // also what descending into that level would set as `cwd`.
        assert_eq!(crumbs.last().unwrap().1, join_dir("photos/2024", "a b"));
        // At the root there is nothing to show.
        assert!(breadcrumb_segments("").is_empty());
        assert!(breadcrumb_segments("/").is_empty());
    }
}

#[cfg(test)]
mod shell_icon_tests {
    use super::{shell_icon_key, EntryDto};

    fn entry(name: &str, is_dir: bool) -> EntryDto {
        EntryDto {
            path: name.to_string(),
            name: name.to_string(),
            is_dir,
            size: 0,
            mtime_ms: None,
            encrypted: false,
        }
    }

    #[test]
    fn the_icon_cache_key_is_the_file_type() {
        // Every directory shares one icon, whatever it is called.
        assert_eq!(shell_icon_key(&entry("photos", true)), "dir");
        assert_eq!(shell_icon_key(&entry("photos", false)), "ext:");
        // Case is irrelevant to the shell, so it must be irrelevant to the key:
        // otherwise the same icon is cached and uploaded twice.
        assert_eq!(shell_icon_key(&entry("A.ZIP", false)), "ext:zip");
        assert_eq!(shell_icon_key(&entry("b.zip", false)), "ext:zip");
        // Only the last dot counts.
        assert_eq!(shell_icon_key(&entry("a.tar.gz", false)), "ext:gz");
    }

    /// The ROP chain (HICON -> DIBs -> straight RGBA) is the part that silently
    /// produces garbage when a constant or a row order is wrong, and it is the
    /// part no unit test of the key can see. Windows only — elsewhere the
    /// loader is compiled out and the painted badge is the icon.
    #[cfg(windows)]
    #[test]
    fn a_real_shell_icon_comes_back_as_rgba() {
        for key in ["dir", "ext:txt"] {
            let (size, rgba) = super::shell_icon_rgba(key).expect("shell icon");
            assert!(size.0 > 0 && size.1 > 0 && size.0 <= 64 && size.1 <= 64);
            assert_eq!(rgba.len(), size.0 * size.1 * 4);
            // An icon is mostly opaque; an all-transparent buffer would mean
            // the AND mask was folded the wrong way round.
            let opaque = rgba.iter().skip(3).step_by(4).filter(|a| **a > 0).count();
            assert!(
                opaque * 2 > size.0 * size.1,
                "{key}: only {opaque} of {} pixels opaque",
                size.0 * size.1
            );
        }
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::{scroll_points_per_notch, App};

    #[test]
    fn one_wheel_notch_travels_three_rows() {
        // Explorer's default is three lines per notch. egui would move the
        // list `Options::line_scroll_speed` points (40 on native), about a row
        // and a half, so the option has to be raised to this value.
        assert_eq!(scroll_points_per_notch(App::ROW_H), 156.0);
        assert!(scroll_points_per_notch(App::ROW_H) > 40.0);
        // Degenerate row heights must not produce a nonsense speed.
        assert_eq!(scroll_points_per_notch(0.0), 0.0);
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::{physical_geometry, physical_to_logical};

    #[test]
    fn a_stored_geometry_survives_a_round_trip_at_any_dpi() {
        for dpi in [1.0_f32, 1.25, 1.5, 2.0] {
            // Save: native points -> physical pixels.
            let inner = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 620.0));
            let (size, pos) = physical_geometry(inner, egui::pos2(120.0, 80.0), dpi);
            assert_eq!(size.0 as f32, 900.0 * dpi);
            assert_eq!(size.1 as f32, 620.0 * dpi);
            // Restore: physical pixels -> native points gives the window back.
            assert_eq!(physical_to_logical(size.0 as f32, dpi), 900.0);
            assert_eq!(physical_to_logical(size.1 as f32, dpi), 620.0);
            assert_eq!(physical_to_logical(pos.0 as f32, dpi), 120.0);
            assert_eq!(physical_to_logical(pos.1 as f32, dpi), 80.0);
        }
    }

    #[test]
    fn egui_points_become_physical_pixels() {
        // Measured on a 125%-zoom, 100%-DPI setup: egui reports 720x608 points
        // while the window really is 900x760 pixels.
        let inner = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(720.0, 608.0));
        let (size, _) = physical_geometry(inner, egui::Pos2::ZERO, 1.25);
        assert_eq!(size, (900, 760));
    }

    #[test]
    fn unzoomed_geometry_is_unchanged() {
        let inner = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 650.0));
        let (size, pos) = physical_geometry(inner, egui::pos2(120.0, 80.0), 1.0);
        assert_eq!(size, (900, 650));
        assert_eq!(pos, (120, 80));
    }

    #[test]
    fn a_broken_scale_does_not_corrupt_the_geometry() {
        let inner = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        for ppp in [0.0, -1.0, f32::NAN] {
            assert_eq!(
                physical_geometry(inner, egui::Pos2::ZERO, ppp).0,
                (800, 600)
            );
        }
        assert_eq!(physical_to_logical(900.0, 1.25), 720.0);
        for scale in [0.0, -1.0, f32::NAN] {
            assert_eq!(physical_to_logical(900.0, scale), 900.0);
        }
    }

    #[test]
    fn a_saved_size_round_trips_through_both_conversions() {
        let inner = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(720.0, 608.0));
        let (size, _) = physical_geometry(inner, egui::Pos2::ZERO, 1.25);
        let logical = (
            physical_to_logical(size.0 as f32, 1.0),
            physical_to_logical(size.1 as f32, 1.0),
        );
        assert_eq!((logical.0 as u32, logical.1 as u32), size);
    }
}

#[cfg(test)]
mod open_folder_path_tests {
    use super::{default_extract_dest_for, join_native, parent_dir_native};

    #[test]
    fn folder_paths_use_backslashes() {
        assert_eq!(parent_dir_native(r"D:\claude\foo.zip"), r"D:\claude");
        // A path that arrived with `/` still comes back native.
        assert_eq!(parent_dir_native("D:/claude/foo.zip"), r"D:\claude");
        assert_eq!(parent_dir_native(r"\\server\share\a\foo.zip"), r"\\server\share\a");
        assert_eq!(parent_dir_native(r"foo.zip"), "");
        assert_eq!(join_native(r"D:\claude", "foo"), r"D:\claude\foo");
        assert_eq!(join_native("D:/claude/", "foo"), r"D:\claude\foo");
        assert_eq!(join_native("", "foo"), "foo");
    }

    #[test]
    fn default_extract_destination_is_native() {
        assert_eq!(
            default_extract_dest_for(r"D:\claude\foo.zip", ""),
            r"D:\claude\foo"
        );
        assert_eq!(
            default_extract_dest_for("D:/claude/foo.zip", ""),
            r"D:\claude\foo"
        );
        // A configured root is honoured whichever slash it was typed with.
        assert_eq!(
            default_extract_dest_for(r"D:\claude\foo.zip", "E:/out/"),
            r"E:\out\foo"
        );
        // An archive at a drive root extracts into the root folder itself.
        assert_eq!(default_extract_dest_for(r"D:\foo.zip", ""), r"D:\foo");
    }
}

#[cfg(test)]
mod create_form_tests {
    use super::{default_archive_path, retarget_archive_ext, suggested_archive_name};

    #[test]
    fn the_suggested_output_path_sits_beside_the_source() {
        let dir = vec![r"C:\tmp\my folder".to_string()];
        assert_eq!(
            default_archive_path(&dir, "zip").as_deref(),
            Some(r"C:\tmp\my folder.zip")
        );
        let file = vec![r"C:\tmp\photo.png".to_string()];
        assert_eq!(
            default_archive_path(&file, "7z").as_deref(),
            Some(r"C:\tmp\photo.7z")
        );
        // Several sources are named after the folder that holds them.
        let many = vec![r"C:\tmp\a.txt".to_string(), r"D:\other\b.txt".to_string()];
        assert_eq!(
            default_archive_path(&many, "zip").as_deref(),
            Some(r"C:\tmp\tmp.zip")
        );
        // Nothing to derive a location from, so the field stays empty and the
        // hint tells the user to browse.
        assert_eq!(default_archive_path(&[], "zip"), None);
        assert_eq!(default_archive_path(&["bare.txt".to_string()], "zip"), None);
    }

    #[test]
    fn the_suggested_name_comes_from_the_source() {
        let file = vec![r"C:\tmp\photos.zip".to_string()];
        assert_eq!(suggested_archive_name(&file, "7z"), "photos.7z");
        let dir = vec![r"C:\tmp\my folder".to_string()];
        assert_eq!(suggested_archive_name(&dir, "zip"), "my folder.zip");
        // Several sources: name it after the folder that holds them.
        let many = vec![r"C:\tmp\a.txt".to_string(), r"C:\tmp\b.txt".to_string()];
        assert_eq!(suggested_archive_name(&many, "tar.gz"), "tmp.tar.gz");
        // Nothing picked yet: still a usable name, never an empty dialog box.
        assert_eq!(suggested_archive_name(&[], "zip"), "archive.zip");
    }

    #[test]
    fn the_extension_follows_the_chosen_format() {
        assert_eq!(retarget_archive_ext(r"C:\out\a.zip", "7z"), r"C:\out\a.7z");
        assert_eq!(
            retarget_archive_ext(r"C:\out\a.7z", "tar.gz"),
            r"C:\out\a.tar.gz"
        );
        assert_eq!(
            retarget_archive_ext(r"C:\out\a.tar.gz", "zip"),
            r"C:\out\a.zip"
        );
        assert_eq!(
            retarget_archive_ext(r"C:\out\a.TAR.XZ", "zip"),
            r"C:\out\a.zip"
        );
        // A name the user typed themselves is left alone.
        assert_eq!(retarget_archive_ext(r"C:\out\notes", "7z"), r"C:\out\notes");
        assert_eq!(retarget_archive_ext("", "zip"), "");
    }
}

#[cfg(test)]
mod integration_tests {
    use super::{integration_plan, ShellOptions};

    fn settings(applied: bool, associate: bool, context_menu: bool) -> zipnest_ipc::Settings {
        zipnest_ipc::Settings {
            integration_applied: applied,
            associate,
            context_menu,
            ..Default::default()
        }
    }

    /// Every extension we ship a handler for: what a fresh profile claims.
    fn all_exts() -> Vec<String> {
        zipnest_ipc::shell::default_claim_extensions()
            .iter()
            .map(|e| (*e).to_string())
            .collect()
    }

    #[test]
    fn a_fresh_machine_is_claimed_even_if_the_flags_were_off() {
        // The v0.4.7 file on a real machine says `associate: false` because
        // that used to be the default. Treating it as a decision is exactly how
        // a fresh install stayed unclaimed; the first claim ignores it.
        let plan = integration_plan(&settings(false, false, false), false).unwrap();
        assert_eq!(
            plan,
            ShellOptions {
                associate: true,
                context_menu: true,
                extensions: all_exts()
            }
        );
    }

    #[test]
    fn a_normal_launch_never_touches_a_recorded_decision() {
        // Once the decision exists, launching the app must not re-register:
        // that is what makes unticking the box stick.
        assert!(integration_plan(&settings(true, true, true), false).is_none());
        assert!(integration_plan(&settings(true, false, false), false).is_none());
    }

    #[test]
    fn the_installer_reapplies_a_recorded_decision() {
        // `--register-integration` (force) restores a registration that went
        // missing, using the settings the user already has. Without this, a
        // reinstall could never bring the associations back.
        let plan = integration_plan(&settings(true, true, true), true).unwrap();
        assert_eq!(
            plan,
            ShellOptions {
                associate: true,
                context_menu: true,
                extensions: all_exts()
            }
        );
        // ... and an explicit opt-out still wins over the installer.
        let off = integration_plan(&settings(true, false, false), true).unwrap();
        assert_eq!(
            off,
            ShellOptions {
                associate: false,
                context_menu: false,
                extensions: all_exts()
            }
        );
        // Half-registered is a state the user can legitimately choose.
        let partial = integration_plan(&settings(true, true, false), true).unwrap();
        assert_eq!(
            partial,
            ShellOptions {
                associate: true,
                context_menu: false,
                extensions: all_exts()
            }
        );
    }

    #[test]
    fn a_per_extension_selection_is_reapplied_verbatim() {
        // Someone who keeps .tar with their own tools must get exactly that
        // back after a reinstall, not "all archives".
        let mut s = settings(true, true, true);
        s.assoc_extensions = vec!["zip".to_string(), "7z".to_string()];
        let plan = integration_plan(&s, true).unwrap();
        assert_eq!(plan.extensions, vec!["zip".to_string(), "7z".to_string()]);
    }
}

#[cfg(test)]
mod feedback_tests {
    use super::{feedback_email, FEEDBACK_EMAIL_DOMAIN, FEEDBACK_EMAIL_USER};

    #[test]
    fn the_feedback_address_is_a_usable_mailbox() {
        // A typo here (a space, a doubled `@`, an empty half) is a channel that
        // silently swallows every report, so it is worth asserting.
        let addr = feedback_email();
        assert_eq!(addr.matches('@').count(), 1, "exactly one @: {addr}");
        assert!(
            !addr.contains(char::is_whitespace),
            "no spaces in an address"
        );
        let (user, domain) = addr.split_once('@').unwrap();
        assert!(!user.is_empty(), "local part is empty");
        assert!(domain.contains('.'), "domain has no dot: {domain}");
        assert!(!addr.contains(".."), "doubled dot: {addr}");
    }

    #[test]
    fn the_ui_never_prints_the_joined_address() {
        // The Settings dialog shows `user @ domain`; only the `mailto:` link and
        // the copy button build the real thing. This is what keeps a scrape of
        // the UI/executable strings from getting a working address.
        let shown = format!("{FEEDBACK_EMAIL_USER} @ {FEEDBACK_EMAIL_DOMAIN}");
        let real = feedback_email();
        assert_ne!(shown, real);
        assert!(
            !shown.contains(&real),
            "split form must not contain the whole address"
        );
    }

    #[test]
    fn the_mail_link_targets_that_mailbox() {
        let url = zipnest_ipc::mailto_url(&feedback_email(), "[ZipNest v0.4.9] test", "body");
        assert!(
            url.starts_with(&format!("mailto:{}?", feedback_email())),
            "mailto must point at the feedback mailbox: {url}"
        );
        assert!(url.contains("subject=") && url.contains("&body="));
    }
}

#[cfg(test)]
mod eta_tests {
    use super::JobState;

    fn job(done: u64, total: u64, eta: u64) -> JobState {
        JobState {
            done_bytes: done,
            total_bytes: total,
            eta_secs: eta,
            ..Default::default()
        }
    }

    #[test]
    fn the_eta_is_hidden_until_there_is_a_real_sample() {
        // A 300 MB job one megabyte in has a "rate" measured over a few
        // milliseconds; showing it produced "还剩 43 分钟" on ten seconds of
        // work.
        assert!(job(1 << 20, 300 << 20, 2600).eta_text("zh-CN").is_none());
        // Nothing to divide by, or nothing left to do.
        assert!(job(0, 100, 30).eta_text("zh-CN").is_none());
        assert!(job(100, 100, 1).eta_text("zh-CN").is_none());
        assert!(job(50, 100, 0).eta_text("zh-CN").is_none());
    }

    #[test]
    fn the_eta_reads_as_time_and_goes_away_when_finished() {
        assert_eq!(
            job(50, 100, 45).eta_text("zh-CN").as_deref(),
            Some("还剩 45s")
        );
        assert_eq!(
            job(50, 100, 95).eta_text("zh-CN").as_deref(),
            Some("还剩 1m 35s")
        );
        assert_eq!(
            job(50, 100, 3725).eta_text("zh-CN").as_deref(),
            Some("还剩 1h 2m")
        );
        assert_eq!(
            job(50, 100, 45).eta_text("en-US").as_deref(),
            Some("45s left")
        );
        let mut done = job(50, 100, 45);
        done.finished = true;
        assert!(done.eta_text("zh-CN").is_none());
    }
}

#[cfg(test)]
mod sort_tests {
    use super::{natural_cmp, sort_rows, EntryDto, SortKey};
    use std::cmp::Ordering;

    fn entry(name: &str, is_dir: bool, size: u64, mtime: Option<u64>) -> EntryDto {
        EntryDto {
            path: name.to_string(),
            name: name.to_string(),
            is_dir,
            size,
            mtime_ms: mtime,
            encrypted: false,
        }
    }

    fn names(rows: &[EntryDto]) -> Vec<&str> {
        rows.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn names_sort_numerically_not_lexically() {
        // The whole reason this is not a plain `str::cmp`: a file manager has to
        // put `file2` before `file10`, and `Chapter 2` before `Chapter 10`.
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "file2"), Ordering::Greater);
        assert_eq!(natural_cmp("报告2", "报告10"), Ordering::Less);
        // Padding zeros are not magnitude.
        assert_eq!(natural_cmp("a0007", "a8"), Ordering::Less);
        // Case does not decide the order of two otherwise equal names.
        assert_eq!(natural_cmp("a", "A"), Ordering::Equal);
        assert_eq!(natural_cmp("", "a"), Ordering::Less);
        // A name that is a prefix of another sorts first, and a digit run in the
        // middle of a name counts as a number too.
        assert_eq!(natural_cmp("a", "a1"), Ordering::Less);
        assert_eq!(natural_cmp("x2y", "x10y"), Ordering::Less);
        // Zero padding is only a tie-break, so the ordering is deterministic
        // instead of depending on which one the sort happened to see first.
        assert_eq!(natural_cmp("007", "7"), Ordering::Greater);
    }

    #[test]
    fn directories_lead_whatever_the_column_says() {
        let mut rows = vec![
            entry("b.txt", false, 300, Some(3)),
            entry("zz", true, 0, None),
            entry("a.txt", false, 100, Some(1)),
        ];
        sort_rows(&mut rows, SortKey::Size, true);
        assert_eq!(names(&rows), ["zz", "a.txt", "b.txt"]);
        // Descending reverses the files but the directory stays on top.
        sort_rows(&mut rows, SortKey::Size, false);
        assert_eq!(names(&rows), ["zz", "b.txt", "a.txt"]);
    }

    #[test]
    fn a_missing_timestamp_counts_as_the_oldest() {
        let mut rows = vec![
            entry("b.txt", false, 0, Some(20)),
            entry("a.txt", false, 0, None),
            entry("c.txt", false, 0, Some(10)),
        ];
        sort_rows(&mut rows, SortKey::Mtime, true);
        assert_eq!(names(&rows), ["a.txt", "c.txt", "b.txt"]);
    }

    #[test]
    fn the_name_order_is_stable_for_names_differing_only_in_case() {
        let mut rows = vec![
            entry("b.txt", false, 0, None),
            entry("B.txt", false, 0, None),
        ];
        sort_rows(&mut rows, SortKey::Name, true);
        // `natural_cmp` calls these equal, so the tie-break has to decide, and
        // it has to decide the same way every time: uppercase sorts first.
        assert_eq!(names(&rows), ["B.txt", "b.txt"]);
    }
}

#[cfg(test)]
mod badge_contrast_tests {
    use super::{entry_accent, BADGE_LABEL_SHADE, BADGE_PAGE_DARK, BADGE_PAGE_LIGHT};
    use crate::theme::{self, contrast::ratio};

    /// 徽标上的三字母标签是应用里唯一一处「按文件类型着色」的文字，它的对比度
    /// 已经被算错过两次（满色一次、`gamma_multiply` 一次），两次都是凭感觉改颜色
    /// 而不是算数。这个测试把数字钉住：每个类型色、两种主题的纸面，都必须 ≥ 4.5:1。
    #[test]
    fn every_type_colour_is_readable_on_both_badge_pages() {
        // One extension per palette entry, plus the neutral fallback.
        let types = [
            "exe", "png", "mp3", "mp4", "zip", "pdf", "docx", "xlsx", "dat",
        ];
        for ext in types {
            let (accent, label) = entry_accent(ext);
            if ext == "dat" {
                assert!(label.is_none(), "the fallback has no label to paint");
                continue;
            }
            assert!(label.is_some(), "{ext} paints no label");
            let ink = theme::shade(accent, BADGE_LABEL_SHADE);
            for (page, name) in [(BADGE_PAGE_LIGHT, "light"), (BADGE_PAGE_DARK, "dark")] {
                let measured = ratio(ink, page);
                assert!(
                    measured >= 4.5,
                    "{ext} on the {name} page is {measured:.2}:1"
                );
            }
        }
    }

    /// `shade` must not scale alpha — that was the whole defect. A translucent
    /// result would composite with the page and read as a *lighter* colour.
    #[test]
    fn shading_keeps_the_ink_opaque() {
        for ext in ["exe", "png", "mp3", "mp4", "zip", "pdf", "docx", "xlsx"] {
            let (accent, _) = entry_accent(ext);
            assert_eq!(theme::shade(accent, BADGE_LABEL_SHADE).a(), 255);
        }
    }
}

#[cfg(test)]
mod conflict_choice_tests {
    use super::CONFLICT_CHOICES;
    use crate::i18n;

    /// 「文件已存在」只给三个答案，而且每一个都必须是引擎认识的真策略。
    ///
    /// `"ask"` 绝不能出现在这里：`OnConflict::from_policy` 把认不出的字符串当成
    /// 「覆盖」，一旦传下去就是在用户没同意的情况下替换文件。旧版本的四项设置
    /// 正是这样错的——「询问」被一个默认不勾的复选框替答成了「跳过」。
    #[test]
    fn the_question_offers_only_real_policies() {
        assert_eq!(
            CONFLICT_CHOICES.map(|(value, _)| value),
            ["rename", "skip", "overwrite"]
        );
        assert!(
            !CONFLICT_CHOICES.iter().any(|(value, _)| *value == "ask"),
            "the question must never answer itself with a policy the engine does not have"
        );
    }

    /// 三个按钮的文字两种语言都得有，否则界面上会出现裸的 key。
    #[test]
    fn every_choice_is_translated_in_both_languages() {
        for (_, key) in CONFLICT_CHOICES {
            assert_ne!(i18n::tr("zh-CN", key), key, "zh-CN lacks {key}");
            assert_ne!(i18n::tr("en-US", key), key, "en-US lacks {key}");
        }
    }
}

#[cfg(test)]
mod quota_dialog_tests {
    use super::format_size;
    use crate::i18n;

    /// 弹窗里的大小要按人话显示：整 GiB 不带小数，零头保留一位。
    #[test]
    fn sizes_are_shown_in_the_unit_a_user_thinks_in() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(64 * 1024 * 1024), "64 MB");
        assert_eq!(format_size(64 * 1024 * 1024 * 1024), "64 GB");
        // 74.80 GB 的包 = 74.8 GB 不是 74 GB。
        assert_eq!(format_size(80_335_133_688), "74.8 GB");
    }

    /// 超限确认框的四个词条两种语言都得有。
    #[test]
    fn the_quota_dialog_is_translated_in_both_languages() {
        for key in ["quota.title", "quota.body", "quota.continue", "quota.cancel"] {
            assert_ne!(i18n::tr("zh-CN", key), key, "zh-CN lacks {key}");
            assert_ne!(i18n::tr("en-US", key), key, "en-US lacks {key}");
        }
    }
}

// ---------------------------------------------------------------------------
// Keyboard navigation in the file list
// ---------------------------------------------------------------------------

/// Which folder a one-click unpack writes into.
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuickExtract {
    /// The archive's own folder ("解压到当前文件夹").
    Here,
    /// A sibling folder named after the archive ("解压到 <包名> 文件夹").
    Subdir,
}

/// `<name>.zip` beside `path`, with a free ` (n)` suffix when the plain name is
/// already taken. `None` only when there is no usable parent directory.
///
/// One-click "added to a zip" must never replace an existing archive: the
/// create path's temp-file rename would silently destroy it, and nobody named
/// that file in this run.
fn free_zip_beside(path: &str) -> Option<String> {
    let p = std::path::Path::new(path);
    let parent = p.parent().filter(|d| !d.as_os_str().is_empty())?;
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    for n in 1..10_000u32 {
        let name = if n == 1 {
            format!("{stem}.zip")
        } else {
            format!("{stem} ({n}).zip")
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// The row context menu waiting to be drawn (or currently drawn).
#[derive(Clone)]
struct RowMenu {
    at: egui::Pos2,
    /// Frame the secondary click landed on. The click that opens the menu is
    /// itself a pointer click *outside* the menu's rect (the rect did not exist
    /// yet), so without this the popup closed on its own first frame.
    opened_at: u64,
    /// The row that was right-clicked.
    path: String,
    is_dir: bool,
    /// Everything highlighted at the moment of the click.
    selection: Vec<String>,
}

/// Which way a navigation key moves the cursor.
///
/// The mapping is plain data so the whole keyboard contract can be unit-tested
/// without an egui context: the list itself owns the cursor (it is not an egui
/// focus target), so the only thing worth pinning is where the key takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavKey {
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

impl NavKey {
    /// The key that produced this movement, if any. Space and Enter are not
    /// movements and are handled by the caller.
    fn from_key(key: egui::Key) -> Option<Self> {
        match key {
            egui::Key::ArrowUp => Some(NavKey::Up),
            egui::Key::ArrowDown => Some(NavKey::Down),
            egui::Key::Home => Some(NavKey::Home),
            egui::Key::End => Some(NavKey::End),
            egui::Key::PageUp => Some(NavKey::PageUp),
            egui::Key::PageDown => Some(NavKey::PageDown),
            _ => None,
        }
    }
}

/// Where a navigation key lands, given the current cursor, the list length and
/// how many rows one page covers.
///
/// `?` in / `?` out: an empty list has no cursor, and the caller must not draw
/// a focus ring over nothing. Every other case returns a row inside
/// `0..len`; moving past either end stops at the end rather than wrapping,
/// which is what Explorer and 7-Zip do (wrapping loses the user's place).
fn nav_target(
    current: Option<usize>,
    key: NavKey,
    len: usize,
    page: usize,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = len - 1;
    let page = page.max(1);
    let current = current.filter(|c| *c < len);
    let next = match key {
        NavKey::Up => current.map(|c| c.saturating_sub(1)).unwrap_or(0),
        NavKey::Down => current.map(|c| (c + 1).min(last)).unwrap_or(0),
        NavKey::Home => 0,
        NavKey::End => last,
        NavKey::PageUp => current.map(|c| c.saturating_sub(page)).unwrap_or(0),
        NavKey::PageDown => current.map(|c| (c + page).min(last)).unwrap_or(last),
    };
    Some(next)
}

/// How many whole rows a page covers in a list `viewport_h` points tall.
///
/// At least one, so PgDn always makes progress even in a window squeezed below
/// one row — a page key that does nothing looks broken.
fn page_rows(viewport_h: f32, row_h: f32) -> usize {
    if row_h <= 0.0 {
        return 1;
    }
    ((viewport_h / row_h).floor() as usize).max(1)
}

/// Apply a cursor landing to the selection the way Explorer does: a plain
/// move replaces the selection with the one row, a Shift move extends from the
/// anchor (the row the selection started at) to the new one.
///
/// Returns the new `(cursor, anchor, selected paths)`; the caller assigns them.
///
/// `paths` is anything whose items expose a `path: String` field (the real
/// rows are `EntryDto`), so the keyboard handler can pass the live row list
/// without copying every path into a throwaway `Vec<String>` each frame.
fn apply_nav_selection<T: NavPath>(
    paths: &[T],
    current: Option<usize>,
    anchor: Option<usize>,
    target: usize,
    shift: bool,
) -> (usize, usize, std::collections::HashSet<String>) {
    let mut selected = std::collections::HashSet::new();
    let (lo, hi, anchor_out) = if shift {
        let start = anchor
            .unwrap_or(current.unwrap_or(target))
            .min(paths.len() - 1);
        (start.min(target), start.max(target), start)
    } else {
        (target, target, target)
    };
    for row in &paths[lo..=hi] {
        selected.insert(row.nav_path().to_string());
    }
    (target, anchor_out, selected)
}

/// What [`apply_nav_selection`] needs from a row.
trait NavPath {
    fn nav_path(&self) -> &str;
}

impl NavPath for String {
    fn nav_path(&self) -> &str {
        self
    }
}

impl NavPath for zipnest_ipc::EntryDto {
    fn nav_path(&self) -> &str {
        &self.path
    }
}

#[cfg(test)]
mod nav_tests {
    use super::{apply_nav_selection, nav_target, page_rows, NavKey};

    #[test]
    fn arrows_move_one_row_and_stop_at_the_ends() {
        assert_eq!(nav_target(None, NavKey::Down, 5, 3), Some(0));
        assert_eq!(nav_target(Some(2), NavKey::Down, 5, 3), Some(3));
        assert_eq!(nav_target(Some(4), NavKey::Down, 5, 3), Some(4), "no wrap");
        assert_eq!(nav_target(Some(0), NavKey::Up, 5, 3), Some(0), "no wrap");
        assert_eq!(nav_target(Some(3), NavKey::Up, 5, 3), Some(2));
    }

    #[test]
    fn home_end_and_pages_are_clamped_and_never_wrap() {
        assert_eq!(nav_target(Some(3), NavKey::Home, 10, 4), Some(0));
        assert_eq!(nav_target(Some(3), NavKey::End, 10, 4), Some(9));
        assert_eq!(nav_target(Some(5), NavKey::PageUp, 10, 4), Some(1));
        assert_eq!(nav_target(Some(1), NavKey::PageUp, 10, 4), Some(0));
        assert_eq!(nav_target(Some(5), NavKey::PageDown, 10, 4), Some(9));
        assert_eq!(nav_target(Some(8), NavKey::PageDown, 10, 4), Some(9));
        // From nothing, a page lands at the start / end respectively.
        assert_eq!(nav_target(None, NavKey::PageUp, 10, 4), Some(0));
        assert_eq!(nav_target(None, NavKey::PageDown, 10, 4), Some(9));
        // A stale cursor past the end behaves like "no cursor".
        assert_eq!(nav_target(Some(99), NavKey::Down, 5, 3), Some(0));
    }

    #[test]
    fn an_empty_list_has_no_cursor() {
        for key in [
            NavKey::Up,
            NavKey::Down,
            NavKey::Home,
            NavKey::End,
            NavKey::PageUp,
            NavKey::PageDown,
        ] {
            assert_eq!(nav_target(None, key, 0, 5), None);
        }
    }

    #[test]
    fn a_page_always_covers_at_least_one_row() {
        assert_eq!(page_rows(260.0, 26.0), 10);
        assert_eq!(page_rows(30.0, 26.0), 1);
        assert_eq!(page_rows(10.0, 26.0), 1);
        assert_eq!(page_rows(100.0, 0.0), 1, "a zero row height must not divide by zero");
    }

    fn row(name: &str) -> String {
        name.to_string()
    }

    #[test]
    fn a_plain_move_replaces_the_selection_with_the_landed_row() {
        let rows: Vec<_> = ["a", "b", "c", "d"].iter().map(|n| row(n)).collect();
        let (cursor, anchor, sel) = apply_nav_selection(&rows, Some(0), Some(0), 2, false);
        assert_eq!(cursor, 2);
        assert_eq!(anchor, 2);
        assert_eq!(sel.len(), 1);
        assert!(sel.contains("c"));
    }

    #[test]
    fn a_shift_move_extends_from_the_anchor_in_both_directions() {
        let rows: Vec<_> = ["a", "b", "c", "d", "e"].iter().map(|n| row(n)).collect();
        // Anchor at 1, extend down to 3.
        let (cursor, anchor, sel) = apply_nav_selection(&rows, Some(1), Some(1), 3, true);
        assert_eq!((cursor, anchor), (3, 1));
        let mut names: Vec<_> = sel.iter().cloned().collect();
        names.sort();
        assert_eq!(names, vec!["b", "c", "d"]);
        // ... and back up from the same anchor to 0.
        let (_, _, sel) = apply_nav_selection(&rows, Some(3), Some(1), 0, true);
        let mut names: Vec<_> = sel.iter().cloned().collect();
        names.sort();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn a_shift_move_with_nothing_selected_extends_from_the_landing_row() {
        // No cursor and no anchor: the first keyboard action is a "from here"
        // selection, so it selects exactly the row it lands on rather than
        // dragging in everything above it.
        let rows: Vec<_> = ["a", "b", "c"].iter().map(|n| row(n)).collect();
        let (_, anchor, sel) = apply_nav_selection(&rows, None, None, 1, true);
        assert_eq!(anchor, 1);
        let names: Vec<_> = sel.iter().cloned().collect();
        assert_eq!(names, vec!["b"]);
    }
}

#[cfg(test)]
mod auto_close_tests {
    use super::{closes_window, finished_button_label, should_close_when_done, JobKind};

    #[test]
    fn a_finished_test_never_closes_the_window() {
        // 测试的结论就是用户决定「要不要真解压」的依据，自动关窗等于把答案
        // 一起关掉。设置项自己写的是「压缩或解压完成后」，测试不在其中。
        for ok in [true, false] {
            for cancelled in [true, false] {
                assert!(
                    !should_close_when_done(true, JobKind::Test, ok, cancelled, false),
                    "test job must stay open (ok={ok}, cancelled={cancelled})"
                );
            }
        }
        assert!(!closes_window(JobKind::Test));
    }

    #[test]
    fn an_in_place_edit_never_closes_the_window() {
        // 增删条目之后用户还站在那个包的列表上；窗口一关，得自己重新打开。
        assert!(!should_close_when_done(true, JobKind::Update, true, false, false));
        assert!(!closes_window(JobKind::Update));
    }

    #[test]
    fn extract_and_create_still_close_when_the_setting_is_on() {
        for kind in [JobKind::Extract, JobKind::Create] {
            assert!(should_close_when_done(true, kind, true, false, false), "{kind:?}");
            // A cancel is the user's own doing; it keeps the old behaviour.
            assert!(should_close_when_done(true, kind, false, true, false), "{kind:?}");
        }
    }

    #[test]
    fn the_setting_off_means_nothing_closes() {
        for kind in [
            JobKind::Extract,
            JobKind::Create,
            JobKind::Test,
            JobKind::Update,
        ] {
            assert!(!should_close_when_done(false, kind, true, false, false), "{kind:?}");
        }
    }

    #[test]
    fn a_failure_or_an_incomplete_create_keeps_the_window() {
        // 失败要人看错误；有链接没进包时那几条路径只在这个窗口里。
        assert!(!should_close_when_done(true, JobKind::Extract, false, false, false));
        assert!(!should_close_when_done(true, JobKind::Create, true, false, true));
    }

    #[test]
    fn a_cancelled_job_still_follows_its_own_kind() {
        // 点「取消」之后 `self.job` 立刻清空，`job_finished` 到得比界面晚；
        // 判断种类必须回退到 `last_job_kind`。不然一次取消掉的测试会被当成
        // 默认的解压：开着自动关闭时，用户只是想停下测试，整个软件却退了。
        assert!(!should_close_when_done(true, JobKind::Test, false, true, false));
        assert!(!should_close_when_done(true, JobKind::Update, false, true, false));
        assert!(should_close_when_done(true, JobKind::Extract, false, true, false));
        assert!(should_close_when_done(true, JobKind::Create, false, true, false));
    }

    #[test]
    fn the_finished_button_says_done_for_a_test_and_close_otherwise() {
        // 测试窗口的按钮是「完成」：它只收起窗口。压缩/解压仍然是「关闭」，
        // 那个按钮在自动关闭开关打开时结束进程，是用户自己选的行为。
        for kind in [JobKind::Extract, JobKind::Create, JobKind::Update] {
            assert_eq!(finished_button_label(kind, true), "job.close", "{kind:?}");
        }
        assert_eq!(finished_button_label(JobKind::Test, true), "job.done");
        // 测试失败时按钮仍是「关闭」——"完成"会读成"通过"。
        assert_eq!(finished_button_label(JobKind::Test, false), "job.close");
    }
}

#[cfg(test)]
mod notice_ttl_tests {
    use super::NOTICE_TTL;

    /// 状态栏的成功提示是"非模态 toast"：出现时记一个到期时刻，到点自己消失。
    /// 这条测试钉住的是过期判定的语义（`now >= at` 就清），而不是去等三秒。
    #[test]
    fn a_notice_expires_at_its_deadline_and_not_before() {
        let at = std::time::Instant::now() + NOTICE_TTL;
        let just_before = at - std::time::Duration::from_millis(1);
        assert!(just_before < at, "still showing one millisecond before");
        assert!(
            std::time::Instant::now() + NOTICE_TTL >= at,
            "a later deadline is the same instant"
        );
        // The exact predicate `logic` uses.
        let expired = |now: std::time::Instant, deadline: std::time::Instant| now >= deadline;
        assert!(!expired(std::time::Instant::now(), at));
        assert!(expired(at, at));
        assert!(expired(at + NOTICE_TTL, at));
    }

    /// 三秒是用户能读完一句"完成"的时长；改成别的值应该是有意的决定。
    #[test]
    fn the_toast_lives_for_three_seconds() {
        assert_eq!(NOTICE_TTL, std::time::Duration::from_secs(3));
    }
}

#[cfg(test)]
mod quick_verb_tests {
    use super::free_zip_beside;
    use std::path::PathBuf;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zn-quick-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 一次点击的"添加到 zip"绝不能覆盖已有的包：同名的存在就退到 `(2)`，
    /// 与解压侧 `unique_dest` 的命名规则一致（用户看到的两种"自动改名"是
    /// 同一个形状）。
    #[test]
    fn a_one_click_zip_never_replaces_an_existing_archive() {
        let d = dir("replace");
        let src = d.join("photos");
        std::fs::create_dir_all(&src).unwrap();
        assert_eq!(
            PathBuf::from(free_zip_beside(&src.to_string_lossy()).unwrap()),
            d.join("photos.zip")
        );
        std::fs::write(d.join("photos.zip"), b"old").unwrap();
        assert_eq!(
            PathBuf::from(free_zip_beside(&src.to_string_lossy()).unwrap()),
            d.join("photos (2).zip")
        );
        std::fs::write(d.join("photos (2).zip"), b"old").unwrap();
        assert_eq!(
            PathBuf::from(free_zip_beside(&src.to_string_lossy()).unwrap()),
            d.join("photos (3).zip")
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 没有父目录就报错而不是往当前目录里写 —— 和创建向导的"必须是完整路径"
    /// 同一条规则。
    #[test]
    fn a_bare_name_has_no_place_to_land() {
        assert!(free_zip_beside("photos").is_none());
        assert!(free_zip_beside("").is_none());
    }
}
