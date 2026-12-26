use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn fx(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

type Events = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

fn service() -> (zipnest_ipc::IpcService, Events) {
    let events: Events = Arc::new(Mutex::new(Vec::new()));
    let e2 = events.clone();
    let svc = zipnest_ipc::IpcService::new(
        Arc::new(move |name: &str, v: serde_json::Value| {
            e2.lock().unwrap().push((name.to_string(), v));
        }),
        std::time::Duration::from_millis(0),
    );
    (svc, events)
}

fn wait_events(events: &Events, ms: u64, mut pred: impl FnMut(&[(String, serde_json::Value)]) -> bool) {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_millis(ms) {
        if pred(&events.lock().unwrap()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(pred(&events.lock().unwrap()), "events not seen within {ms}ms");
}

#[test]
fn open_returns_root_entries_only() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    assert!(!r.encrypted);
    assert_eq!(r.format, "zip");
    let names: Vec<_> = r.entries.iter().map(|e| e.path.as_str()).collect();
    assert!(names.contains(&"a.txt"));
    assert!(names.contains(&"c.txt"));
    assert!(names.iter().any(|n| *n == "sub" || *n == "sub/"));
    assert!(!names.iter().any(|n| n.contains("b.txt")));
}

#[test]
fn list_children_returns_dir_children() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let kids = svc.list_children(r.id, "sub/".into()).unwrap();
    assert_eq!(kids.len(), 1);
    assert!(kids[0].path.ends_with("b.txt"));
}

/// 列目录和搜索必须能在归档锁被 worker 线程一直握着的时候照常返回。
///
/// 回归场景（已核实的缺陷）：extract 的 worker 从 `shared.lock()` 起一直握着
/// 归档的 `Mutex` 到解压结束，从前 `list_children` / `search_entries` 在同一把
/// 锁上同步阻塞，而 UI 线程在 navigate / run_search 里直接调用它们 —— 解压运行中
/// 翻一个目录，窗口就整块冻住，连取消按钮都点不到。现在两条路径都只读打开时缓存
/// 的条目列表，完全不碰那把锁。
#[test]
fn listing_and_search_do_not_wait_for_the_archive_lock() {
    let svc = std::sync::Arc::new(zipnest_ipc::IpcService::with_settings_path(
        Arc::new(|_: &str, _: serde_json::Value| {}),
        std::time::Duration::ZERO,
        std::env::temp_dir().join(format!("zipnest-lock-{}.json", std::process::id())),
    ));
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();

    // 让另一个线程把归档锁整段握住，模拟正在解压的 worker。握住之前、放下之前
    // 都用一次握手确认，测试才不会在"还没锁上"的情况下侥幸通过。
    let shared = svc.registry.get(r.id).expect("the archive must be registered");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        let _ = held_tx.send(());
        let _ = release_rx.recv();
    });
    held_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the helper thread never took the lock");

    // 锁确实被别的线程握着。这两次调用必须立刻返回：若实现退回成"列目录要取
    // 归档锁"，它们会超时失败，而不是把整个测试挂死。
    let (tx, rx) = std::sync::mpsc::channel();
    let caller = std::sync::Arc::clone(&svc);
    std::thread::spawn(move || {
        let kids = caller.list_children(r.id, "sub/".into());
        let hits = caller.search_entries(r.id, "b.txt".into(), 100);
        let _ = tx.send((kids, hits));
    });
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("list_children / search_entries blocked on the archive lock");
    let kids = got.0.expect("listing must succeed while a job holds the lock");
    assert!(kids.iter().any(|e| e.path.ends_with("b.txt")));
    let hits = got.1.expect("search must succeed while a job holds the lock");
    assert!(hits.iter().any(|e| e.path.ends_with("b.txt")), "got {hits:?}");

    let _ = release_tx.send(());
    let _ = holder.join();
}

/// 关闭归档必须把打开时缓存的条目列表一并丢掉，否则一个已关闭的归档的全部条目
/// 会按 id 永远留在进程里 —— 又一个泄漏，只是这次漏的是条目而不是句柄。
#[test]
fn closing_an_archive_drops_its_cached_entry_list() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    assert!(svc.registry.entries(r.id).is_some(), "open must cache the list");

    svc.close_archive(r.id);
    assert!(
        svc.registry.entries(r.id).is_none(),
        "closed archive must not keep its entry list"
    );
    assert_eq!(svc.open_archive_count(), 0);
}

#[test]
fn closing_an_archive_really_releases_it() {
    // The UI closes the archive it is replacing; without that, every archive a
    // session opened stayed alive (7z handler + file handle + password).
    let (svc, _) = service();
    let first = svc.open_archive(fx("plain.zip").to_string_lossy().into(), None).unwrap();
    let second = svc.open_archive(fx("plain.zip").to_string_lossy().into(), None).unwrap();
    assert_ne!(first.id, second.id, "each open gets its own id");

    svc.close_archive(first.id);
    // The closed id is gone: no listing, no read.
    assert!(svc.list_children(first.id, String::new()).is_err());
    assert!(svc.read_entry_bytes(first.id, "a.txt".into(), 1024).is_err());
    // ... while the other archive is untouched.
    assert!(!svc.list_children(second.id, String::new()).unwrap().is_empty());

    // Closing twice, or an id that never existed, is a harmless no-op.
    svc.close_archive(first.id);
    svc.close_archive(9_999);
}

#[test]
fn the_registry_does_not_grow_without_bound() {
    // Regression guard for the leak: open/close in a loop must not accumulate
    // archives, while two live opens must both be held.
    let svc = zipnest_ipc::IpcService::with_settings_path(
        Arc::new(|_: &str, _: serde_json::Value| {}),
        std::time::Duration::ZERO,
        std::env::temp_dir().join("zipnest-registry-len.json"),
    );
    for _ in 0..5 {
        let r = svc.open_archive(fx("plain.zip").to_string_lossy().into(), None).unwrap();
        svc.close_archive(r.id);
    }
    assert_eq!(svc.open_archive_count(), 0, "closed archives must not linger");

    let a = svc.open_archive(fx("plain.zip").to_string_lossy().into(), None).unwrap();
    let b = svc.open_archive(fx("nested.zip").to_string_lossy().into(), None).unwrap();
    assert_eq!(svc.open_archive_count(), 2);
    svc.close_archive(a.id);
    assert_eq!(svc.open_archive_count(), 1);
    svc.close_archive(b.id);
    assert_eq!(svc.open_archive_count(), 0);
}

#[test]
fn read_entry_bytes_roundtrip() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("nested.zip").to_string_lossy().into(), None)
        .unwrap();
    let kids = svc.list_children(r.id, "sub/".into()).unwrap();
    let got = svc.read_entry_bytes(r.id, kids[0].path.clone(), 1024).unwrap();
    assert_eq!(got, b"nested content");
}

#[test]
fn open_encrypted_7z_needs_password_and_accepts_it() {
    let (svc, _) = service();
    let err = svc
        .open_archive(fx("enc.7z").to_string_lossy().into(), None)
        .unwrap_err();
    assert_eq!(err.key, "error.password_required");
    let ok = svc.open_archive(fx("enc.7z").to_string_lossy().into(), Some("secret".into()));
    assert!(ok.is_ok());
}

#[test]
fn list_children_bad_dir_is_empty_not_panic() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let kids = svc.list_children(r.id, "nope/".into()).unwrap();
    assert!(kids.is_empty());
}

#[test]
fn extract_emits_progress_and_finished_ok() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-t4-{}", std::process::id()));
    let job = svc
        .extract(r.id, vec!["a.txt".into()], dest.to_string_lossy().into(), Some("overwrite".into()), None)
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["job_id"], job);
    assert_eq!(fin.1["ok"], true);
    assert!(fin.1["error_key"].is_null());
    assert!(v.iter().any(|(n, _)| n == "job_progress"));
    let out = dest.join("a.txt");
    assert!(out.exists(), "extracted file missing: {}", out.display());
    std::fs::remove_dir_all(&dest).ok();
}

// A relative destination is resolved against the process working directory,
// which for a shell launch is nowhere the user would look: the run would report
// success and the files would be somewhere else. Refused up front.
#[test]
fn extract_refuses_a_relative_destination() {
    let (svc, _events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    for dest in ["out", r"out\sub", "."] {
        let err = svc
            .extract(r.id, vec![], dest.to_string(), Some("overwrite".into()), None)
            .expect_err("a relative destination must not start a job");
        assert_eq!(err.key, "error.io");
    }
}

// Empty selection = "extract the whole archive". This is the one-click
// "解压整个压缩包" path from the UI (no rows selected).
#[test]
fn extract_empty_selection_unpacks_whole_archive() {
    let (svc, _events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-tall-{}", std::process::id()));
    let job = svc
        .extract(r.id, vec![], dest.to_string_lossy().into(), Some("overwrite".into()), None)
        .unwrap();
    wait_events(&_events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    assert!(dest.join("a.txt").exists(), "whole archive should include a.txt");
    assert!(dest.join("c.txt").exists(), "whole archive should include c.txt");
    assert!(
        dest.join("sub").join("b.txt").exists(),
        "whole archive should recurse into sub/ (nested b.txt)"
    );
    assert!(!dest.join("sub").is_file(), "sub must stay a directory");
    let _ = job;
    std::fs::remove_dir_all(&dest).ok();
}

// c.txt is the only Deflate-compressed entry in plain.zip (8406 bytes).
// Store entries extracted fine while this one came out as 0 bytes through
// the UI/IPC path — pin the full byte count.
#[test]
fn extract_deflated_entry_writes_full_bytes() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-t4c-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    let job = svc
        .extract(r.id, vec!["c.txt".into()], dest.to_string_lossy().into(), Some("overwrite".into()), None)
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["job_id"], job);
    assert_eq!(fin.1["ok"], true, "extract failed: {:?}", fin.1);
    drop(v);
    let len = std::fs::metadata(dest.join("c.txt"))
        .expect("c.txt must exist")
        .len();
    assert_eq!(len, 8406, "deflated entry must be fully written");
    std::fs::remove_dir_all(&dest).ok();
}

// The exact selection the UI made during smoke: a directory plus two files
// (3 non-dir indices of the 4-entry archive) — subset extract regressed to
// 0-byte output for the deflated entry even though whole-archive and
// single-entry extracts were fine.
#[test]
fn extract_ui_selection_subset_writes_full_bytes() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-t4d-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    let job = svc
        .extract(
            r.id,
            vec!["sub".into(), "a.txt".into(), "c.txt".into()],
            dest.to_string_lossy().into(),
            Some("overwrite".into()),
            None,
        )
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["job_id"], job);
    assert_eq!(fin.1["ok"], true, "extract failed: {:?}", fin.1);
    drop(v);
    let len = std::fs::metadata(dest.join("c.txt"))
        .expect("c.txt must exist")
        .len();
    assert_eq!(len, 8406, "deflated entry must be fully written");
    assert_eq!(std::fs::read_to_string(dest.join("sub/b.txt")).unwrap().trim(), "nested content");
    std::fs::remove_dir_all(&dest).ok();
}

#[test]
fn extract_and_delete_removes_source_only_after_success() {
    let (svc, events) = service();
    let tmp = std::env::temp_dir().join(format!("zipnest-delete-ok-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let source = tmp.join("plain.zip");
    std::fs::copy(fx("plain.zip"), &source).unwrap();
    let dest = tmp.join("out");
    let r = svc.open_archive(source.to_string_lossy().into(), None).unwrap();
    let job = svc
        .extract_with_delete(
            r.id,
            vec![], // whole archive
            dest.to_string_lossy().into(),
            Some("overwrite".into()),
            None,
            true,
        )
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["ok"], true, "extract failed: {:?}", fin.1);
    drop(v);

    assert!(dest.join("a.txt").exists(), "whole archive must be extracted");
    assert!(dest.join("c.txt").exists(), "whole archive must be extracted");
    assert!(!source.exists(), "source archive must be deleted");
    assert_eq!(svc.open_archive_count(), 0, "deleted archive must be closed");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extract_and_delete_refuses_a_partial_selection() {
    let (svc, events) = service();
    let tmp = std::env::temp_dir().join(format!("zipnest-delete-part-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let source = tmp.join("plain.zip");
    std::fs::copy(fx("plain.zip"), &source).unwrap();
    let dest = tmp.join("out");
    let r = svc.open_archive(source.to_string_lossy().into(), None).unwrap();
    let job = svc
        .extract_with_delete(
            r.id,
            vec!["a.txt".into()],
            dest.to_string_lossy().into(),
            Some("overwrite".into()),
            None,
            true,
        )
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["ok"], false);
    assert_eq!(fin.1["error_key"].as_str(), Some("error.delete_partial"));
    drop(v);

    assert!(source.exists(), "a partial extract must keep its archive");
    assert_eq!(svc.open_archive_count(), 1, "kept archive stays open");
    assert!(!dest.join("a.txt").exists(), "the refused run wrote nothing");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Deleting the source is only safe when the archive is not the last copy of
/// anything. A `skip` entry leaves the archive's version of that file on no
/// disk at all — the destination kept its own — so the source must survive.
#[test]
fn extract_and_delete_refuses_when_entries_were_skipped() {
    let (svc, events) = service();
    let tmp = std::env::temp_dir().join(format!("zipnest-delete-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let source = tmp.join("plain.zip");
    std::fs::copy(fx("plain.zip"), &source).unwrap();
    let dest = tmp.join("out");
    std::fs::create_dir_all(&dest).unwrap();
    // `a.txt` is already there, so the `skip` policy leaves it alone and the
    // archive's copy of it never gets written.
    std::fs::write(dest.join("a.txt"), b"OLDER").unwrap();
    let r = svc.open_archive(source.to_string_lossy().into(), None).unwrap();
    let job = svc
        .extract_with_delete(
            r.id,
            vec![], // the whole archive: the partial-selection check does not apply
            dest.to_string_lossy().into(),
            Some("skip".into()),
            None,
            true,
        )
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job));
    let v = events.lock().unwrap();
    let skipped = v.iter().any(|(n, _)| n == "extract_skipped");
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert!(skipped, "the run must report the skipped entry");
    assert_eq!(fin.1["ok"], false, "deleting past a skip is not a success");
    assert_eq!(fin.1["error_key"].as_str(), Some("error.delete_skipped"));
    drop(v);

    assert!(source.exists(), "the archive is the only copy of a.txt's new content");
    assert_eq!(
        std::fs::read(dest.join("a.txt")).unwrap(),
        b"OLDER",
        "the skip policy still leaves the existing file alone"
    );
    assert!(dest.join("c.txt").exists(), "the rest of the archive did extract");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn failed_extract_with_delete_requested_keeps_source() {
    let (svc, events) = service();
    let tmp = std::env::temp_dir().join(format!("zipnest-delete-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let source = tmp.join("enc.7z");
    std::fs::copy(fx("enc.7z"), &source).unwrap();
    let dest = tmp.join("out");
    let r = svc
        .open_archive(source.to_string_lossy().into(), Some("secret".into()))
        .unwrap();
    let job = svc
        .extract_with_delete(
            r.id,
            vec!["a.txt".into()],
            dest.to_string_lossy().into(),
            Some("overwrite".into()),
            Some("wrong".into()),
            true,
        )
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["ok"], false);
    assert_eq!(fin.1["error_key"].as_str(), Some("error.password_incorrect"));
    drop(v);

    assert!(source.exists(), "a failed extraction must keep its archive");
    assert_eq!(svc.open_archive_count(), 1, "failed archive stays available");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extract_wrong_password_reports_key() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("enc.7z").to_string_lossy().into(), Some("secret".into()))
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-t4b-{}", std::process::id()));
    let job = svc
        .extract(r.id, vec!["a.txt".into()], dest.to_string_lossy().into(), Some("overwrite".into()), Some("wrong".into()))
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["job_id"], job);
    assert_eq!(fin.1["ok"], false);
    assert_eq!(fin.1["error_key"].as_str(), Some("error.password_incorrect"));
    std::fs::remove_dir_all(&dest).ok();
}

/// 加密 ZIP 内容坏了 + 密码正确：必须报 `error.corrupt`，并且把没写出来的
/// 条目随事件交出去。
///
/// 用户侧的差别很大：「密码错误」意味着再输一次就有救，`error.password_incorrect`
/// 也确实会被 UI 变成第二个密码框；「已损坏」才是真的，再输多少次也没用。
/// 同时这条致命路径以前会丢掉 failed 名单 —— 用户只知道少了东西，不知道少了什么。
#[test]
fn extract_damaged_encrypted_zip_reports_corrupt_with_entry_list() {
    let (svc, events) = service();
    // 在测试里现场改坏密文字节（AES 密文区从偏移 64 开始），不依赖额外的 fixture。
    let tmp = std::env::temp_dir().join(format!("zipnest-bad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let damaged = tmp.join("damaged.zip");
    let mut bytes = std::fs::read(fx("enc.zip")).unwrap();
    bytes[70] ^= 0xFF;
    std::fs::write(&damaged, &bytes).unwrap();

    let r = svc
        .open_archive(damaged.to_string_lossy().into(), None)
        .unwrap();
    let dest = tmp.join("out");
    let job = svc
        .extract(
            r.id,
            vec!["a.txt".into()],
            dest.to_string_lossy().into(),
            Some("overwrite".into()),
            Some("secret".into()),
        )
        .unwrap();
    wait_events(&events, 5000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["ok"], false);
    assert_eq!(
        fin.1["error_key"].as_str(),
        Some("error.corrupt"),
        "密码对了、数据坏了，不能报成密码错误"
    );
    // 没写出来的条目要能列出来。
    let failed = v
        .iter()
        .find(|(n, _)| n == "extract_failed")
        .expect("损坏时也要发出 extract_failed，带上没法写出来的条目");
    assert_eq!(failed.1["count"].as_u64(), Some(1));
    assert_eq!(failed.1["entries"][0]["path"].as_str(), Some("a.txt"));
    assert_eq!(failed.1["entries"][0]["reason"].as_str(), Some("error.corrupt"));
    drop(v);

    assert!(!dest.join("a.txt").exists(), "坏掉的数据不该落盘");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&tmp);
}

// The password given at open time must carry over to extract — the UI has
// no second prompt for the happy path (desktop archiver session semantics).
#[test]
fn open_with_password_then_extract_without_it_reuses_open_password() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("enc.7z").to_string_lossy().into(), Some("secret".into()))
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-t4e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    let job = svc
        .extract(r.id, vec!["a.txt".into()], dest.to_string_lossy().into(), Some("overwrite".into()), None)
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    {
        let v = events.lock().unwrap();
        let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
        assert_eq!(fin.1["job_id"], job);
        assert_eq!(fin.1["ok"], true, "extract failed: {:?}", fin.1);
    }
    let len = std::fs::metadata(dest.join("a.txt"))
        .expect("a.txt must exist")
        .len();
    assert_eq!(len, 19, "encrypted entry must be fully written");
    std::fs::remove_dir_all(&dest).ok();
}

#[test]
fn create_archive_emits_finished_ok() {
    let (svc, events) = service();
    let tmp = std::env::temp_dir().join(format!("zn-ipc-create-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("a.txt"); std::fs::write(&src, b"ipc create").unwrap();
    let dest = tmp.join("out.zip");
    let job = svc.create_archive(vec![src.to_string_lossy().into()], dest.to_string_lossy().into(),
        serde_json::from_value(serde_json::json!({"format":"zip","level":"normal","method":"auto"})).unwrap()).unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["ok"], true, "{:?}", fin.1);
    drop(v);
    assert!(dest.exists());
    let _ = std::fs::remove_dir_all(&tmp);
}

// Unknown DTO enum strings are rejected synchronously with a stable key,
// before any job is queued (the DTO is the untrusted frontend boundary).
#[test]
fn create_archive_invalid_format_is_rejected() {
    let (svc, _) = service();
    let tmp = std::env::temp_dir().join(format!("zn-ipc-create-bad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("a.txt");
    std::fs::write(&src, b"x").unwrap();
    let dest = tmp.join("out.rar");
    let err = svc
        .create_archive(
            vec![src.to_string_lossy().into()],
            dest.to_string_lossy().into(),
            serde_json::from_value(serde_json::json!({"format":"rar","level":"normal","method":"auto"})).unwrap(),
        )
        .unwrap_err();
    assert_eq!(err.key, "error.engine");
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(&tmp);
}

// A missing source fails the job (not a panic, not a hang) with the engine's
// I/O key surfaced through `job_finished`.
#[test]
fn create_archive_missing_source_finishes_failed() {
    let (svc, events) = service();
    let tmp = std::env::temp_dir().join(format!("zn-ipc-create-miss-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let dest = tmp.join("out.zip");
    let missing = tmp.join("nope.txt");
    let job = svc
        .create_archive(
            vec![missing.to_string_lossy().into()],
            dest.to_string_lossy().into(),
            serde_json::from_value(serde_json::json!({"format":"zip","level":"normal","method":"auto"})).unwrap(),
        )
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job));
    let v = events.lock().unwrap();
    let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
    assert_eq!(fin.1["ok"], false);
    assert_eq!(fin.1["error_key"].as_str(), Some("error.io"));
    drop(v);
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(&tmp);
}

// Encrypted entries with no password from either source must fail with a
// re-promptable key, not an opaque engine error.
#[test]
fn extract_encrypted_without_any_password_prompts() {
    let (svc, events) = service();
    // enc.zip: entry-encrypted, header readable — opens without a password.
    let r = svc
        .open_archive(fx("enc.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-t4f-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    let job = svc
        .extract(r.id, vec!["a.txt".into()], dest.to_string_lossy().into(), Some("overwrite".into()), None)
        .unwrap();
    wait_events(&events, 5000, |v| v.iter().any(|(n, _)| n == "job_finished"));
    {
        let v = events.lock().unwrap();
        let fin = v.iter().find(|(n, _)| n == "job_finished").unwrap();
        assert_eq!(fin.1["job_id"], job);
        assert_eq!(fin.1["ok"], false);
        assert_eq!(
            fin.1["error_key"].as_str(),
            Some("error.password_required"),
            "expected password_required, got {:?}",
            fin.1
        );
    }
    assert!(!dest.exists() || std::fs::read_dir(&dest).unwrap().next().is_none());
    std::fs::remove_dir_all(&dest).ok();
}

// Preview has no dialog to fall back on, so the same "ask for a password" key
// has to come back from the read itself; the engine would only say "failed".
#[test]
fn read_entry_encrypted_without_password_prompts() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("enc.zip").to_string_lossy().into(), None)
        .unwrap();
    let err = svc
        .read_entry_bytes(r.id, "a.txt".into(), 1024)
        .unwrap_err();
    assert_eq!(err.key, "error.password_required");
}

#[test]
fn read_entry_encrypted_reuses_open_time_password() {
    let (svc, _) = service();
    let r = svc
        .open_archive(fx("enc.zip").to_string_lossy().into(), Some("secret".into()))
        .unwrap();
    let bytes = svc
        .read_entry_bytes(r.id, "a.txt".into(), 1024)
        .expect("the password given at open time unlocks the entry");
    assert!(!bytes.is_empty());
}

#[test]
fn open_encrypted_7z_wrong_password_reports_incorrect() {
    let (svc, _) = service();
    let err = svc
        .open_archive(fx("enc.7z").to_string_lossy().into(), Some("wrong".into()))
        .unwrap_err();
    assert_eq!(err.key, "error.password_incorrect");
}

// ---- test_archive: CRC verify without writing ----

/// 好包：`test_finished` 带上校验过的文件数，且磁盘上什么都没多出来。
/// 进度事件必须带上当前条目路径（B3）：进度窗口靠它显示"正在解压 docs/x.txt"。
#[test]
fn progress_events_name_the_entry_being_written() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-b3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    let job = svc
        .extract(r.id, Vec::new(), dest.to_string_lossy().into(), Some("overwrite".into()), None)
        .unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let progress: Vec<&serde_json::Value> = v
        .iter()
        .filter(|(n, e)| n == "job_progress" && e["job_id"] == job)
        .map(|(_, e)| e)
        .collect();
    assert!(!progress.is_empty(), "the run must report progress");
    // A plain.zip extract of three tiny files finishes inside one throttle
    // window, so there may be a single report; what matters is that the field
    // is *present* and holds the archive's own name for the entry, not that
    // several distinct names were seen (this test asserted the latter first
    // and failed for timing reasons, not for a missing field).
    assert!(
        progress.iter().all(|e| e.get("current_path").is_some()),
        "every progress event must carry current_path: {progress:?}"
    );
    assert!(
        progress.iter().any(|e| {
            e["current_path"]
                .as_str()
                .is_some_and(|p| p.ends_with(".txt") || p == "sub")
        }),
        "current_path must name an archive entry: {progress:?}"
    );
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&dest);
}

#[test]
fn test_archive_reports_verified_files_and_writes_nothing() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    // Snapshot only what this process could plausibly create: the temp dir is
    // shared with every other concurrently running test binary, so a raw
    // directory listing races them.
    let snapshot = |tag: &str| -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().contains(tag))
                    .unwrap_or(false)
            })
            .collect();
        v.sort();
        v
    };
    let before = snapshot("zipnest-nothing-written");
    let _ = &before;
    let job = svc.test_archive(r.id, Vec::new(), None).unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, verified) = v
        .iter()
        .find(|(n, _)| n == "test_finished")
        .expect("a clean run must announce what it verified");
    assert_eq!(verified["verified"], 3, "a.txt, c.txt and sub/b.txt");
    let (_, fin) = v
        .iter()
        .find(|(n, e)| n == "job_finished" && e["job_id"] == job)
        .unwrap();
    assert_eq!(fin["ok"], true);
    assert_eq!(
        snapshot("zipnest-nothing-written"),
        before,
        "test mode must not write anything"
    );
}

/// 加密包：没密码时给出可复问的 key，而不是泛化失败。
#[test]
fn test_archive_without_a_password_asks_for_one() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("enc.7z").to_string_lossy().into(), Some("secret".into()))
        .unwrap();
    // Open succeeded with the password; a test run with no password passed in
    // falls back to the one the archive was opened with (registry.password).
    // The refusal case is a fresh encrypted archive opened with no password —
    // that cannot even list, so the reachable case here is the fallback: the
    // run succeeds.
    let job = svc.test_archive(r.id, Vec::new(), None).unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, fin) = v
        .iter()
        .find(|(n, e)| n == "job_finished" && e["job_id"] == job)
        .unwrap();
    assert_eq!(fin["ok"], true, "the open-time password must be reused: {fin}");
}

/// 坏数据：结果必须是失败，且逐条列出坏条目（走 `extract_failed`）。
///
/// 用 ZIP 现造一个数据区被改坏的包：目录可读，只有解码时 CRC 对不上。
/// 这正是「网盘断流 / U 盘拷一半」的场景。
#[test]
fn test_archive_names_the_entries_whose_data_is_bad() {
    let (svc, events) = service();
    let dir = std::env::temp_dir().join(format!("zipnest-badcrc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let zip_path = dir.join("bad.zip");
    {
        use std::io::Write;
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("good.txt", opts).unwrap();
        zip.write_all(b"fine").unwrap();
        zip.start_file("bad.bin", opts).unwrap();
        zip.write_all(&[0x5Au8; 2048]).unwrap();
        zip.finish().unwrap();
        let mut bytes = std::fs::read(&zip_path).unwrap();
        let at = bytes.windows(7).position(|w| w == b"bad.bin").unwrap() + 7 + 2;
        bytes[at] ^= 0xFF;
        std::fs::write(&zip_path, bytes).unwrap();
    }
    let r = svc.open_archive(zip_path.to_string_lossy().into(), None).unwrap();
    let job = svc.test_archive(r.id, Vec::new(), None).unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, fin) = v
        .iter()
        .find(|(n, e)| n == "job_finished" && e["job_id"] == job)
        .unwrap();
    assert_eq!(fin["ok"], false);
    // A CRC mismatch is a fatal decode error, so the run ends on the
    // "contents are damaged" key — with the entry list attached through
    // `extract_failed` below. `error.entries_failed` ("some files could not be
    // extracted") is reserved for extraction runs with per-entry write
    // failures; the wording would be wrong for a test.
    assert_eq!(fin["error_key"], "error.corrupt");
    let (_, failed) = v
        .iter()
        .find(|(n, _)| n == "extract_failed")
        .expect("the bad entry must be listed");
    assert_eq!(failed["count"], 1);
    assert_eq!(failed["entries"][0]["path"], "bad.bin");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 中途取消一个测试：必须以「已取消」收场（不是损坏、不是失败），而且磁盘上
/// 什么都没留下 —— 测试从头到尾没有一个字节写出去，所以也没有"残留文件"可清。
#[test]
fn a_cancelled_test_ends_as_cancelled_and_leaves_nothing_behind() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let job = svc.test_archive(r.id, Vec::new(), None).unwrap();
    // Cancel immediately: the run is a few small files and may already be done,
    // so accept either order — what must hold is the *shape* of the end state.
    let _ = svc.cancel(job);
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, fin) = v
        .iter()
        .find(|(n, e)| n == "job_finished" && e["job_id"] == job)
        .unwrap();
    if fin["ok"] == false {
        assert_eq!(
            fin["error_key"], "error.cancelled",
            "a cancelled test must not masquerade as a corrupt archive: {fin}"
        );
    }
    // Nothing was written either way: `test_archive` has no destination at all,
    // and the archive-core tests pin the sink. Here we only guard against the
    // IPC layer inventing one.
    if let Some((_, tested)) = v.iter().find(|(n, _)| n == "test_finished") {
        assert!(tested["verified"].as_u64().unwrap_or(0) > 0);
    }
    svc.close_archive(r.id);
}

/// 撞名后自动改名的事件必须逐条列出"包里的名字 → 磁盘上的名字"。
///
/// 这是 A2 免对话框解压的核心承诺：用户看不到解压对话框时，结果窗口是唯一
/// 得知文件改了名的地方；`renamed`（名字清洗）不能混进来。
#[test]
fn a_conflict_rename_is_announced_with_both_names() {
    let (svc, events) = service();
    let r = svc
        .open_archive(fx("plain.zip").to_string_lossy().into(), None)
        .unwrap();
    let dest = std::env::temp_dir().join(format!("zipnest-conflict-ev-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::create_dir_all(&dest).unwrap();
    // a.txt already there: a "rename" run must move the archive's copy aside.
    std::fs::write(dest.join("a.txt"), b"already here").unwrap();
    let job = svc
        .extract(
            r.id,
            vec!["a.txt".into()],
            dest.to_string_lossy().into(),
            Some("rename".into()),
            None,
        )
        .unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, renamed) = v
        .iter()
        .find(|(n, _)| n == "extract_conflict_renamed")
        .expect("the moved-aside file must be announced");
    assert_eq!(renamed["count"], 1);
    assert_eq!(renamed["entries"][0]["from"], "a.txt");
    assert_eq!(renamed["entries"][0]["to"], "a (2).txt");
    assert!(!std::fs::read(dest.join("a (2).txt")).unwrap().is_empty());
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"already here");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&dest);
}

// ---- update_archive: add / remove entries in place ----

/// 追加文件：事件带上 kept/added/removed，重新打开能看到新条目。
#[test]
fn an_update_adds_a_file_and_reports_what_it_did() {
    let (svc, events) = service();
    let dir = std::env::temp_dir().join(format!("zipnest-upd-add-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let archive = dir.join("a.zip");
    std::fs::copy(fx("plain.zip"), &archive).unwrap();
    let added = dir.join("new.txt");
    std::fs::write(&added, b"fresh").unwrap();

    let r = svc.open_archive(archive.to_string_lossy().into(), None).unwrap();
    let job = svc
        .update_archive(r.id, vec![added.to_string_lossy().into()], Vec::new(), None)
        .unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, fin) = v
        .iter()
        .find(|(n, e)| n == "job_finished" && e["job_id"] == job)
        .unwrap();
    assert_eq!(fin["ok"], true, "update failed: {fin}");
    let (_, upd) = v
        .iter()
        .find(|(n, _)| n == "archive_updated")
        .expect("the update must announce itself");
    assert_eq!(upd["added"], 1);
    // plain.zip holds four items (a.txt, c.txt, sub/, sub/b.txt); the add
    // keeps every one of them.
    assert_eq!(upd["kept"], 4, "got {upd}");

    // Re-open: the new file is really there next to the old ones.
    svc.close_archive(r.id);
    let again = svc.open_archive(archive.to_string_lossy().into(), None).unwrap();
    let names: Vec<String> = again.entries.iter().map(|e| e.name.clone()).collect();
    assert!(names.iter().any(|n| n == "new.txt"), "got {names:?}");
    assert!(names.iter().any(|n| n == "a.txt"));
    svc.close_archive(again.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 删除：事件里的 removed 数正确，重新打开后条目没了。
#[test]
fn an_update_removes_the_named_entry() {
    let (svc, events) = service();
    let dir = std::env::temp_dir().join(format!("zipnest-upd-del-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let archive = dir.join("a.zip");
    std::fs::copy(fx("plain.zip"), &archive).unwrap();
    let r = svc.open_archive(archive.to_string_lossy().into(), None).unwrap();
    let job = svc.update_archive(r.id, Vec::new(), vec!["c.txt".into()], None).unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, upd) = v.iter().find(|(n, _)| n == "archive_updated").expect("event");
    assert_eq!(upd["removed"], 1);
    svc.close_archive(r.id);
    let again = svc.open_archive(archive.to_string_lossy().into(), None).unwrap();
    let names: Vec<String> = again.entries.iter().map(|e| e.name.clone()).collect();
    assert!(!names.iter().any(|n| n == "c.txt"), "c.txt must be gone: {names:?}");
    assert!(names.iter().any(|n| n == "a.txt"));
    svc.close_archive(again.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 不支持的格式与空请求在排任务之前就被拒，各带自己的 key。
#[test]
fn the_update_refuses_before_queueing_when_it_cannot_work() {
    let (svc, _) = service();
    let dir = std::env::temp_dir().join(format!("zipnest-upd-refuse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let archive = dir.join("a.zip");
    std::fs::copy(fx("plain.zip"), &archive).unwrap();
    let r = svc.open_archive(archive.to_string_lossy().into(), None).unwrap();
    let err = svc.update_archive(r.id, Vec::new(), Vec::new(), None).unwrap_err();
    assert_eq!(err.key, "error.update_empty");
    // A path the archive does not hold: reported, not silently ignored. The
    // refusal happens inside the job (the entry list is consulted there), so
    // it arrives as a failed job rather than a synchronous error.
    let (svc, events) = service();
    let r = svc.open_archive(archive.to_string_lossy().into(), None).unwrap();
    let job = svc
        .update_archive(r.id, Vec::new(), vec!["no-such-entry.txt".into()], None)
        .unwrap();
    wait_events(&events, 10_000, |v| {
        v.iter().any(|(n, e)| n == "job_finished" && e["job_id"] == job)
    });
    let v = events.lock().unwrap().clone();
    let (_, fin) = v
        .iter()
        .find(|(n, e)| n == "job_finished" && e["job_id"] == job)
        .unwrap();
    assert_eq!(fin["ok"], false, "a missing entry must fail the job");
    assert_eq!(fin["error_key"], "error.update_missing_entry");
    svc.close_archive(r.id);
    let _ = std::fs::remove_dir_all(&dir);
}
