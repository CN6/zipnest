//! `Archive`: open/list entries through the 7z.dll `IInArchive` COM object.

use crate::com::callbacks::OpenCallbackOwner;
use crate::com::instream::{self, FileStreamOwner};
use crate::com::propvariant::{
    PropVariant, ERRFLAGS_ENCRYPTED_HEADERS_ERROR, ERRFLAGS_IS_NOT_ARC, KPID_CRC, KPID_ENCRYPTED,
    KPID_ERROR_FLAGS, KPID_IS_DIR, KPID_MTIME, KPID_PATH, KPID_SIZE, VT_BOOL, VT_UI4, VT_UI8,
};
use crate::com::vtables::{InArchiveGetStreamVt, InArchiveVt, InStreamVt};
use crate::com::{CLSID_FORMAT_SPLIT, CLSID_FORMAT_ZIP, Guid, IID_IIN_ARCHIVE_GET_STREAM, S_OK};
use crate::dll;
use crate::error::{hr_failed, ZipnestError};
use crate::types::{ArchiveEntry, ArchiveOpenOptions, ExtractOptions, ExtractProgress, ExtractStats};
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Cap on the initial `Vec` capacity used by [`Archive::entries`]: the item
/// count comes from the archive header and must never drive an allocation
/// proportional to a hostile number.
const MAX_PREALLOC_ENTRIES: u32 = 4096;

pub struct Archive {
    raw: *mut c_void,   // IInArchive (owned)
    stream: *mut c_void, // IInStream retained by the handler (owned)
    /// The `Split` handler that assembled a multi-volume set, when this archive
    /// was opened from `<base>.001`.
    ///
    /// It must stay open for as long as the archive is used: the combined
    /// `IInStream` obtained through `IInArchiveGetStream` is a `CMultiStream`
    /// that reads its volumes *through the Split handler's own state*.
    /// 7-Zip 26.06 changed this — calling `Close` on the Split archive right
    /// after `GetStream` (which is what this code did, and what 26.03–26.04
    /// tolerated) makes every later decode of that stream fail as
    /// `S_FALSE` + `IsNotArc`. CI caught it because the runner image carries
    /// 26.06; the local machine had 26.04. Closed in `Drop`, after `raw` and
    /// after the combined stream has been released.
    split: Option<*mut c_void>,
    /// Full listing, enumerated on first use and shared from then on.
    ///
    /// Every entry costs six `GetProperty` round trips, and callers re-list on
    /// each navigation step (list children, preview, extract). The archive is
    /// read-only for as long as it is open, so a cached list cannot go stale
    /// and the enumeration only ever has to happen once.
    entries: OnceLock<Arc<Vec<ArchiveEntry>>>,
    /// 这个 handler 在解码每条数据之前会先校验密钥。
    ///
    /// 只有 ZIP 家族为真：WinZip AES 条目带 2 字节密钥校验值，ZipCrypto 带检查
    /// 字节，7-Zip 的 Zip 解码器在它们对不上时报 `kWrongPassword`(9)，因此
    /// 走到 `kDataError`/`kCRCError` 时密钥一定是对的，坏的是数据。
    /// 7z 没有这类校验值，错密钥会直接漏成 2/3，两者无法区分。
    /// 实测见 `crates/archive-core/src/extract.rs` 的 `map_op_res`。
    key_verified: bool,
    /// The file this archive was opened from, for callers that need to look at
    /// it rather than its contents (the web mark, A5, lives on the source file's
    /// own ADS).
    source: std::path::PathBuf,
    /// The handler CLSID that actually opened this file.
    ///
    /// `container_name` reads it: the extension can lie (a 7z named `.zip`, a
    /// `.docx` that is a zip), and "can this be edited" must be answered from
    /// what the engine decoded, not from the name on disk.
    clsid: Option<Guid>,
    /// True when the engine had to be given a password just to *open* the
    /// archive — 7z header encryption (`he=on`). The rewritten archive must
    /// keep that state: dropping it exposes every file name to anyone who can
    /// list the archive without a password.
    header_encrypted: bool,
    _not_send: *mut (),  // keep !Send/!Sync: IInArchive is not thread-safe
}

/// 这个 handler 会不会在解码数据**之前**校验密钥？
///
/// 只有 ZIP 家族会：WinZip AES 条目带 2 字节密钥校验值，ZipCrypto 条目带检查
/// 字节，两者的密钥不对时 Zip 解码器报 `kWrongPassword`(9) 而不是数据错误。
/// 因此 ZIP 走到 `kDataError`/`kCRCError` 时，密钥已通过校验，坏的是数据。
///
/// 7z / RAR / TAR / ISO 等没有这类校验值：错密钥会直接漏成数据错误或 CRC 错误，
/// 和真的数据损坏无法区分。这条判定的依据是实测（Zip 家族用错密码 400/400 次
/// 全报 9，7z 用错密码 20/20 次全报 2/3），不是读文档猜的。
///
/// 只按格式判定，不看密码：本条只用于把「密钥已确认正确」这个结论传下去。
fn key_verified_for(clsid: &Guid) -> bool {
    *clsid == CLSID_FORMAT_ZIP
}

/// Strip a numeric multi-volume suffix (`.001`, `.0001`, ...). 7-Zip's
/// `Split` handler needs at least two digits, so we require the same.
fn strip_volume_suffix(name: &str) -> Option<String> {
    let dot = name.rfind('.')?;
    let suffix = &name[dot + 1..];
    if suffix.len() >= 2 && suffix.bytes().all(|b| b.is_ascii_digit()) {
        Some(name[..dot].to_string())
    } else {
        None
    }
}

/// Path of the first volume's logical archive: `<base>.7z.001` → `<base>.7z`.
/// `None` when `path` is not a numbered volume.
fn volume_base(path: &Path) -> Option<std::path::PathBuf> {
    let name = path.file_name()?.to_str()?;
    let stem = strip_volume_suffix(name)?;
    if stem.is_empty() || !stem.contains('.') {
        return None;
    }
    Some(path.with_file_name(stem))
}

/// Candidate handler CLSIDs for a file path (first success wins).
///
/// The extension proposes a handler; an unknown one proposes nothing, and the
/// caller falls back to probing handlers against the *bytes* (see
/// [`crate::format::signature_probe_order`]). A trailing volume suffix is
/// ignored so `<base>.7z.001` selects the 7z handler.
fn clsid_candidates(path: &Path) -> Vec<Guid> {
    let ext = path
        .file_name()
        .map(|n| {
            let lower = n.to_string_lossy().to_lowercase();
            strip_volume_suffix(&lower).unwrap_or(lower)
        })
        .and_then(|name| name.rsplit('.').next().map(str::to_string))
        .unwrap_or_default();
    crate::format::candidates_for(&ext)
}

impl Archive {
    /// Open an archive (decode headers; may prompt for a password via
    /// `opts.password`).
    pub fn open(path: &Path, opts: ArchiveOpenOptions) -> Result<Archive, ZipnestError> {
        // A numbered volume (`<base>.7z.001`) must first be assembled by the
        // `Split` handler, then re-opened with the real format handler.
        if volume_base(path).is_some() && !clsid_candidates(path).is_empty() {
            return Self::open_volumes(path, opts);
        }

        let dll = dll::load()?;
        let named = clsid_candidates(path);
        // An extension the table does not know (or none at all) does not mean
        // "not an archive": ask each handler whether the bytes are its own.
        // This is what makes a `.docx` or an extensionless download open as
        // what it really is. The signature order is *appended* after the
        // extension's own candidate, never replacing it, so the common case
        // costs one probe and a file whose extension lies still opens: the
        // named handler rejects it, then the probe finds the real one.
        let mut candidates = named.clone();
        for c in crate::format::signature_probe_order() {
            if !candidates.contains(&c) {
                candidates.push(c);
            }
        }
        if candidates.is_empty() {
            return Err(ZipnestError::NotAnArchive);
        }
        // Validate the file is readable once; each candidate below opens its
        // own handle.
        std::fs::File::open(path)?;
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let mut last_err = ZipnestError::NotAnArchive;
        for clsid in &candidates {
            // A fresh handle per handler, not `try_clone()`: on Windows a
            // duplicated handle shares the file pointer, so the second
            // candidate would start reading where the first one stopped and
            // reject a file whose bytes it would have recognised. That is
            // invisible for a common extension (one candidate, no prior read)
            // and breaks every probe for an extension the table does not know
            // — an extensionless `.zst` failed every handler including zstd's
            // own, CI 2026-11-27).
            let stream = FileStreamOwner::new(std::fs::File::open(path)?)?;
            let mut raw: *mut c_void = std::ptr::null_mut();
            let hr = unsafe {
                dll.create_object(
                    clsid,
                    &crate::com::IID_IIN_ARCHIVE,
                    &mut raw,
                )
            };
            if hr_failed(hr) || raw.is_null() {
                unsafe { stream.release_own() };
                last_err = crate::error::map_hresult(hr);
                continue;
            }

            let cb = OpenCallbackOwner::new(
                opts.password.clone(),
                dir.clone(),
                file_name.clone(),
                true,
            );
            let state = std::sync::Arc::clone(cb.state());
            let hr = unsafe {
                let vt = &**(raw as *const *const InArchiveVt);
                (vt.open)(raw, stream.as_void(), std::ptr::null(), cb.as_void())
            };
            unsafe { cb.release_own() };

            // `Open` is the one method where S_FALSE is *not* a soft success:
            // 7-Zip's handlers return it for "this is not my format" (cf.
            // `OpenForSize`: "S_FALSE - is not archive", IArchive.h), which is
            // what makes the RAR5 -> legacy-RAR fallback work. Accepting
            // S_FALSE here would return an Archive for a corrupt file.
            if hr == S_OK {
                let header_encrypted = state.asked.load(std::sync::atomic::Ordering::SeqCst) == 1;
                return Ok(Archive {
                    raw,
                    stream: stream.into_raw(),
                    split: None,
                    entries: OnceLock::new(),
                    key_verified: key_verified_for(clsid),
                    source: path.to_path_buf(),
                    clsid: Some(*clsid),
                    header_encrypted,
                    _not_send: std::ptr::null_mut(),
                });
            }
            // Failed: read the engine's error flags while the object is still
            // alive (they carry the real reason), then drop both objects,
            // remember the error, try next candidate.
            let error_flags = unsafe { archive_error_flags(raw) };
            unsafe {
                let vt = &**(raw as *const *const InArchiveVt);
                (vt.close)(raw);
                (vt.release)(raw);
                stream.release_own();
            }
            let err = map_open_error(hr, &state, error_flags);
            // A handler that recognised the file and asked for a password has
            // answered the question. The signature probe that follows exists
            // to find a handler for a file whose *extension* said nothing —
            // letting an unrelated handler overwrite "password required" with
            // "not an archive" would hide the only actionable answer.
            if matches!(
                err,
                ZipnestError::PasswordRequired | ZipnestError::PasswordIncorrect
            ) {
                return Err(err);
            }
            last_err = err;
        }
        Err(last_err)
    }

    /// Open `<base>.7z.001` / `<base>.zip.001`: let the engine's `Split`
    /// handler read every volume through our `IArchiveOpenVolumeCallback`,
    /// take the concatenated stream it exposes via `IInArchiveGetStream`, and
    /// decode that stream with the real handler chosen from `<base>`.
    fn open_volumes(path: &Path, opts: ArchiveOpenOptions) -> Result<Archive, ZipnestError> {
        let dll = dll::load()?;
        let candidates = clsid_candidates(path);
        if candidates.is_empty() {
            return Err(ZipnestError::NotAnArchive);
        }
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        // --- Stage 1: assemble the volumes with the `Split` handler. ---
        let file = std::fs::File::open(path)?;
        let stream = FileStreamOwner::new(file)?;
        let mut split_raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            dll.create_object(&CLSID_FORMAT_SPLIT, &crate::com::IID_IIN_ARCHIVE, &mut split_raw)
        };
        if hr_failed(hr) || split_raw.is_null() {
            unsafe { stream.release_own() };
            return Err(crate::error::map_hresult(hr));
        }
        let cb = OpenCallbackOwner::new(opts.password.clone(), dir.clone(), file_name.clone(), true);
        let state = std::sync::Arc::clone(cb.state());
        let hr = unsafe {
            let vt = &**(split_raw as *const *const InArchiveVt);
            (vt.open)(split_raw, stream.as_void(), std::ptr::null(), cb.as_void())
        };
        // Same S_FALSE rule as above, so only read the flags on a failure.
        let error_flags = if hr == S_OK {
            0
        } else {
            unsafe { archive_error_flags(split_raw) }
        };
        unsafe {
            cb.release_own();
            stream.release_own();
        }
        let close_split = |raw: *mut c_void| unsafe {
            let vt = &**(raw as *const *const InArchiveVt);
            (vt.close)(raw);
            (vt.release)(raw);
        };
        if hr != S_OK {
            close_split(split_raw);
            // This is where a volume that exists but cannot be read (locked,
            // ACL-denied) surfaces: the callback recorded the real cause.
            return Err(map_open_error(hr, &state, error_flags));
        }

        // --- Stage 2: fetch the combined, seekable stream. ---
        // The Split archive is NOT closed here: `combined` reads its volumes
        // through that object's state (see `Archive::split`). It moves into the
        // returned `Archive` and is closed in `Drop`.
        let mut combined: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            let qi_vt = &**(split_raw as *const *const InArchiveVt);
            let mut gs_iface: *mut c_void = std::ptr::null_mut();
            let qhr =
                (qi_vt.query_interface)(split_raw, &IID_IIN_ARCHIVE_GET_STREAM, &mut gs_iface);
            // QueryInterface must answer S_OK or an error (`S_FALSE` is not a
            // success for it), so the strict test is deliberate here.
            if qhr != S_OK || gs_iface.is_null() {
                (qi_vt.close)(split_raw);
                (qi_vt.release)(split_raw);
                return Err(ZipnestError::NotAnArchive);
            }
            let gs_vt = &**(gs_iface as *const *const InArchiveGetStreamVt);
            let ghr = (gs_vt.get_stream)(gs_iface, 0, &mut combined);
            (gs_vt.release)(gs_iface);
            ghr
        };
        if hr_failed(hr) || combined.is_null() {
            close_split(split_raw);
            return Err(ZipnestError::NotAnArchive);
        }

        // --- Stage 3: decode the combined stream with the real handler. ---
        let mut last_err = ZipnestError::NotAnArchive;
        for clsid in &candidates {
            // A failed attempt may have moved the shared stream; rewind.
            unsafe {
                let vt = &**(combined as *const *const InStreamVt);
                (vt.seek)(combined, 0, 0, std::ptr::null_mut());
            }
            let mut raw: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { dll.create_object(clsid, &crate::com::IID_IIN_ARCHIVE, &mut raw) };
            if hr_failed(hr) || raw.is_null() {
                last_err = crate::error::map_hresult(hr);
                continue;
            }
            let cb = OpenCallbackOwner::new(
                opts.password.clone(),
                dir.clone(),
                file_name.clone(),
                false,
            );
            let state = std::sync::Arc::clone(cb.state());
            let hr = unsafe {
                let vt = &**(raw as *const *const InArchiveVt);
                (vt.open)(raw, combined, std::ptr::null(), cb.as_void())
            };
            unsafe { cb.release_own() };
            if hr == S_OK {
                let header_encrypted = state.asked.load(std::sync::atomic::Ordering::SeqCst) == 1;
                return Ok(Archive {
                    raw,
                    stream: combined,
                    // Ownership passes to the Archive: `Drop` closes this after
                    // the combined stream has been released.
                    split: Some(split_raw),
                    entries: OnceLock::new(),
                    key_verified: key_verified_for(clsid),
                    source: path.to_path_buf(),
                    clsid: Some(*clsid),
                    header_encrypted,
                    _not_send: std::ptr::null_mut(),
                });
            }
            let error_flags = unsafe { archive_error_flags(raw) };
            unsafe {
                let vt = &**(raw as *const *const InArchiveVt);
                (vt.close)(raw);
                (vt.release)(raw);
            }
            last_err = map_open_error(hr, &state, error_flags);
        }
        // Same order as `Drop`: the combined stream is released while the
        // Split handler it reads through is still open.
        unsafe { instream::release_raw(combined) };
        close_split(split_raw);
        Err(last_err)
    }

    /// Item count as reported by the handler, or `0` when the handler fails to
    /// report one. This is a display helper (`len`/`is_empty`/`Debug`); it has
    /// no error channel, so callers that need the count to be truthful must use
    /// [`Self::entries`], which re-reads it and surfaces the engine's error.
    pub fn len(&self) -> u32 {
        unsafe {
            let vt = &**(self.raw as *const *const InArchiveVt);
            let mut n: u32 = 0;
            if hr_failed((vt.get_number_of_items)(self.raw, &mut n)) {
                0
            } else {
                n
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Enumerate all entries with metadata (Task 6), walking the archive at
    /// most once and sharing the result from then on.
    ///
    /// A property read the engine reports as failed becomes an error: turning it
    /// into an empty path / `size = 0` / "no timestamp" would hand the caller a
    /// list that quietly lies about the archive. A failed walk is deliberately
    /// left uncached, so a transient I/O error does not condemn the archive.
    pub fn entries_arc(&self) -> Result<Arc<Vec<ArchiveEntry>>, ZipnestError> {
        if let Some(cached) = self.entries.get() {
            return Ok(Arc::clone(cached));
        }
        let fresh = Arc::new(self.enumerate_entries()?);
        // `get_or_init` hands back whichever value won, so the cache always
        // holds exactly one list even if two callers ever raced here.
        Ok(Arc::clone(self.entries.get_or_init(|| fresh)))
    }

    /// Enumerate all entries with metadata (Task 6).
    ///
    /// Owned-copy flavour of [`Self::entries_arc`], for callers that want their
    /// own list: the expensive engine walk is still shared, only the
    /// allocation-only copy is paid per call.
    pub fn entries(&self) -> Result<Vec<ArchiveEntry>, ZipnestError> {
        self.entries_arc().map(|entries| entries.as_ref().clone())
    }

    /// The uncached walk behind [`Self::entries_arc`]: ask the handler for the
    /// item count, then pull each item's six properties out of it.
    fn enumerate_entries(&self) -> Result<Vec<ArchiveEntry>, ZipnestError> {
        let count = unsafe {
            let vt = &**(self.raw as *const *const InArchiveVt);
            let mut n: u32 = 0;
            let hr = (vt.get_number_of_items)(self.raw, &mut n);
            if hr_failed(hr) {
                return Err(crate::error::map_hresult(hr));
            }
            n
        };
        if count == 0 {
            // A handler with a weak signature check can report "opened" for a
            // foreign file; its own error flags decide. This mirrors what
            // 7-Zip's client does with `kpidErrorFlags` after `Open`.
            let flags = unsafe { archive_error_flags(self.raw) };
            if let Some(e) = error_flags_error(flags, false) {
                return Err(e);
            }
        }
        // The item count is attacker-controlled: a header claiming 4 billion
        // entries must not turn into a 4-billion-element allocation. Grow on
        // demand past the cap instead.
        let mut out = Vec::with_capacity(count.min(MAX_PREALLOC_ENTRIES) as usize);
        for index in 0..count {
            unsafe {
                let vt = &**(self.raw as *const *const InArchiveVt);
                // kpidPath
                let mut path_pv = read_property(vt, self.raw, index, KPID_PATH)?;
                let path = path_pv.take_bstr().unwrap_or_default();
                path_pv.clear();
                // kpidIsDir
                let mut dir_pv = read_property(vt, self.raw, index, KPID_IS_DIR)?;
                let is_dir = dir_pv.vt == VT_BOOL && dir_pv.as_bool();
                dir_pv.clear();
                // kpidSize
                let mut size_pv = read_property(vt, self.raw, index, KPID_SIZE)?;
                let size = if size_pv.vt == VT_UI8 {
                    size_pv.as_u64()
                } else {
                    0
                };
                size_pv.clear();
                // kpidCRC
                let mut crc_pv = read_property(vt, self.raw, index, KPID_CRC)?;
                let crc = if crc_pv.vt == VT_UI4 {
                    Some(crc_pv.as_u64() as u32)
                } else {
                    None
                };
                crc_pv.clear();
                // kpidMTime
                let mut mtime_pv = read_property(vt, self.raw, index, KPID_MTIME)?;
                let mtime = mtime_pv.as_system_time();
                mtime_pv.clear();
                // kpidEncrypted
                let mut enc_pv = read_property(vt, self.raw, index, KPID_ENCRYPTED)?;
                let encrypted = enc_pv.vt == VT_BOOL && enc_pv.as_bool();
                enc_pv.clear();
                out.push(ArchiveEntry {
                    index,
                    path,
                    is_dir,
                    size,
                    crc,
                    mtime,
                    encrypted,
                });
            }
        }
        Ok(out)
    }

    /// Read one entry fully into memory (Task 7).
    pub fn read_entry(
        &self,
        index: u32,
        opts: &ArchiveOpenOptions,
        max_bytes: Option<u64>,
    ) -> Result<Vec<u8>, ZipnestError> {
        crate::extract::read_entry(self, index, opts.password.clone(), max_bytes)
    }

    /// 这个 handler 是否在解码每条数据前校验过密钥（见 [`key_verified_for`]）。
    pub(crate) fn key_verified(&self) -> bool {
        self.key_verified
    }

    /// Extract entries to disk with security/progress/cancel (Task 8).
    pub fn extract(
        &self,
        opts: &ExtractOptions,
        password: Option<&str>,
        progress: &mut dyn FnMut(&ExtractProgress) -> bool,
    ) -> Result<ExtractStats, ZipnestError> {
        crate::extract::extract_to_disk(self, opts, password, progress)
    }

    /// The container this handler is extracting (`zip`, `7z`, `rar`, …), from
    /// the CLSID that actually opened the file.
    ///
    /// The handler itself does not report a name for the *container* on this
    /// 7z.dll: a probe over every archive property id (2026-11-27) returned
    /// only numbers, no format string. The CLSID is the authoritative answer
    /// anyway — it is the handler that decoded the bytes, so a `.zip` that is
    /// really a 7z or a `.docx` (a zip) is named by what it is, which is
    /// exactly what "edit this archive" has to decide on.
    ///
    /// `None` for the multi-volume path: editing a split archive is out of
    /// scope (a rewrite of `.001` would be a complete single-file archive
    /// sitting next to the stale `.002…`, and the next open would splice the
    /// old tail onto it). Returning `None` here is what makes every caller's
    /// "is this editable" check refuse it.
    pub fn container_name(&self) -> Option<String> {
        if self.split.is_some() {
            return None;
        }
        let name = match self.clsid {
            Some(c) if c == crate::com::CLSID_FORMAT_ZIP => "zip",
            Some(c) if c == crate::com::CLSID_FORMAT_7Z => "7z",
            Some(c) if c == crate::com::CLSID_FORMAT_TAR => "tar",
            Some(c) if c == crate::com::CLSID_FORMAT_GZIP => "gz",
            Some(c) if c == crate::com::CLSID_FORMAT_BZIP2 => "bz2",
            Some(c) if c == crate::com::CLSID_FORMAT_XZ => "xz",
            // A UDF disc is what a user calls an ISO image: `.iso` files are
            // routed to the Udf handler first (see `format::candidates_for`),
            // so without this arm `container_name` would be empty for exactly
            // the discs the Iso handler cannot read.
            Some(c)
                if c == crate::com::CLSID_FORMAT_ISO || c == crate::com::CLSID_FORMAT_UDF =>
            {
                "iso"
            }
            Some(c) if c == crate::com::CLSID_FORMAT_RAR5 || c == crate::com::CLSID_FORMAT_RAR => {
                "rar"
            }
            _ => return None,
        };
        Some(name.to_string())
    }

    /// Rewrite this archive's source file with `plan` applied (see
    /// [`crate::update::update_archive`]).
    pub fn update(
        &self,
        dest: &std::path::Path,
        plan: &crate::update::UpdatePlan,
        opts: &crate::update::UpdateOptions,
        progress: &mut dyn FnMut(&crate::types::CreateProgress) -> bool,
    ) -> Result<crate::types::ExtractedEditStats, ZipnestError> {
        crate::update::update_archive(self, dest, plan, opts, progress)
    }

    /// True when the archive's index is encrypted too (7z `he=on`): the engine
    /// asked for a password during `Open`. An in-place rewrite must keep it.
    pub fn header_encrypted(&self) -> bool {
        self.header_encrypted
    }

    /// This archive was opened from a numbered volume set (`<base>.7z.001`).
    /// Editing one in place is refused: see [`Self::container_name`].
    pub fn is_multi_volume(&self) -> bool {
        self.split.is_some()
    }

    /// The file this archive was opened from.
    pub fn source_path(&self) -> &std::path::Path {
        &self.source
    }

    pub(crate) fn raw(&self) -> *mut c_void {
        self.raw
    }
}

/// Read one `IInArchive::GetProperty` value, or the engine's error.
///
/// `hr < 0` is reported instead of being turned into a default value; `hr >= 0`
/// with `VT_EMPTY` is the engine's way of saying "that property is not set".
unsafe fn read_property(
    vt: &InArchiveVt,
    raw: *mut c_void,
    index: u32,
    prop_id: u32,
) -> Result<PropVariant, ZipnestError> {
    let mut pv = PropVariant::empty();
    let hr = (vt.get_property)(raw, index, prop_id, &mut pv);
    if hr_failed(hr) {
        pv.clear();
        return Err(crate::error::map_hresult(hr));
    }
    Ok(pv)
}

/// `IInArchive::GetArchiveProperty(kpidErrorFlags)` → its `VT_UI4` bits, or `0`
/// when the handler does not report them.
unsafe fn archive_error_flags(raw: *mut c_void) -> u32 {
    let vt = &**(raw as *const *const InArchiveVt);
    let mut pv = PropVariant::empty();
    let hr = (vt.get_archive_property)(raw, KPID_ERROR_FLAGS, &mut pv);
    let flags = if !hr_failed(hr) && pv.vt == VT_UI4 {
        pv.as_u64() as u32
    } else {
        0
    };
    pv.clear();
    flags
}

/// Map the hard bits of `kpidErrorFlags` onto the errors the UI knows.
///
/// Only the two unambiguous cases are mapped; the other bits (header warnings,
/// `UnexpectedEnd`, CRC, …) leave the archive usable, exactly as 7-Zip's own
/// client treats them after `Open`.
fn error_flags_error(flags: u32, password_supplied: bool) -> Option<ZipnestError> {
    if flags & ERRFLAGS_ENCRYPTED_HEADERS_ERROR != 0 {
        return Some(if password_supplied {
            ZipnestError::PasswordIncorrect
        } else {
            ZipnestError::PasswordRequired
        });
    }
    if flags & ERRFLAGS_IS_NOT_ARC != 0 {
        return Some(ZipnestError::NotAnArchive);
    }
    None
}

fn map_open_error(
    hr: i32,
    state: &crate::com::callbacks::OpenState,
    error_flags: u32,
) -> ZipnestError {
    // E_ABORT and friends go through the single mapping table first.
    if !matches!(crate::error::map_hresult(hr), ZipnestError::Engine(_)) {
        return crate::error::map_hresult(hr);
    }
    // A callback-level I/O failure (a volume that exists but could not be
    // opened) is the actionable cause: report it rather than "not an archive".
    let volume_io_error = match state.io_error.lock() {
        Ok(mut slot) => slot.take(),
        Err(p) => p.into_inner().take(),
    };
    if let Some(e) = volume_io_error {
        return ZipnestError::Io(e);
    }
    // The engine asked for a password during Open:
    //  - none supplied  -> password required
    //  - supplied but Open still failed -> it was rejected
    // (header-encrypted 7z asks before decoding anything; the ask flag is
    // the reliable discriminator across handlers.)
    let asked = state.asked.load(std::sync::atomic::Ordering::SeqCst) == 1;
    if asked {
        return if state.password.is_some() {
            ZipnestError::PasswordIncorrect
        } else {
            ZipnestError::PasswordRequired
        };
    }
    // Handlers that never ask still report encrypted headers through
    // `kpidErrorFlags`; without the flags that case is indistinguishable from
    // "not an archive".
    if let Some(e) = error_flags_error(error_flags, state.password.is_some()) {
        return e;
    }
    ZipnestError::NotAnArchive
}

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archive")
            .field("items", &self.len())
            .finish()
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        unsafe {
            let vt = &**(self.raw as *const *const InArchiveVt);
            (vt.close)(self.raw);
            (vt.release)(self.raw);
            // Release the retained input stream before the Split handler it
            // reads through: the stream's destructor may still touch it. Then
            // the Split archive, which must have stayed alive for every read
            // of that stream (see `Archive::split`).
            instream::release_raw(self.stream);
            if let Some(split) = self.split.take() {
                let svt = &**(split as *const *const InArchiveVt);
                (svt.close)(split);
                (svt.release)(split);
            }
        }
    }
}

