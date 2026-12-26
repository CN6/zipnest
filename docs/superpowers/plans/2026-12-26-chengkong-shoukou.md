# 2026-12-26 — 澄空收口：补齐 v0.6.0 改版留下的界面不一致（串 A）

## Goal

Close the gaps the v0.6.0 "澄空" UI rewrite left behind, so the interface is
consistent rather than "new shell, two kinds of dialogs". Four user-visible
items plus one documentation marker. No engine, no write path, no new
dependency, no telemetry, no feature gate.

Baseline: v0.6.0. Survey that produced this scope:
`docs/research-2026-12-25.md` (section 4, 方向一).

## Scope

In scope:

1. **B8 剩余遮罩** — the 9 dialogs still drawn as a bare `egui::Window`
   (`help_window` 2435, `add_files_choice_dialog` 3017, `remove_confirm_dialog`
   3101, `extract_dialog` 4678, `password_dialog` 5039, `donate_dialog` 6400,
   `update_window` 6429 with its 5 state branches, `error_window` 6720) move to
   `egui::Modal` through one new `theme::modal_card` helper. The two that are
   already modalities (`conflict_dialog` 5171, `job_window` 6802) are routed
   through the same helper, so every dialog in the app shares one backdrop,
   one frame and one place to change them next time.
2. **B9 拖放悬停** — while a drag holds files over the window
   (`raw_input.hovered_files`, currently ignored — only `dropped_files` at
   7764 is handled), paint one overlay saying what dropping will do:
   open the archive, or pack the dropped items.
3. **B7a 状态栏** — the status bar's left edge permanently carries
   "格式 · 总大小" (compression ratio stays out: it needs A6's pack sizes).
4. **搜索截断提示** — when a search hits `SEARCH_MAX` (3737) the UI says so
   ("仅显示前 N 个，请加长关键词") instead of silently truncating.
5. **建议文档标记** — one line at the top of
   `docs/proposals/2026-11-27-improvement-proposals.md` saying it has landed
   in v0.5.3/v0.6.0 and that `docs/research-2026-12-25.md` is the current
   picture. The body stays untouched (it is the historical record).

Out of scope:

- A6 ratio column, A7 batch extract, A8 legacy code pages (directions two/three).
- Window 1px border, Mica/tray/self-drawn title bar (still declined).
- Any change to `apps/zipnest-native`'s write or extract paths — the
  "nothing is ever lost" invariants are not touched at all. The only non-UI
  edit is one extra read-only field on the open-archive response.

## Design notes

### Dialogs

One helper, `theme::modal_card(ctx, id, body) -> (R, backdrop_clicked)`:

```rust
pub fn modal_card<R>(
    ctx: &egui::Context,
    id: &str,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> (R, bool)
```

It wraps `egui::Modal::new(Id::new(id))` with the shared `dialog_frame` and the
same backdrop the job window already uses (`black alpha 120` dark / `70` light).
Every call site keeps its own controls:

- **Esc** — still read inside the body (`ui.input(...)`) or after the call, as
  each dialog did before. Modal does not swallow Esc.
- **Enter** — unchanged; `extract_dialog` keeps the `prompt_open` guard so a
  password prompt on top still owns the keyboard.
- **Close (×) in the header** — still `theme::dialog_header`, unchanged.
- **Width** — `Window::default_width` has no equivalent inside a Modal body, so
  each dialog sets `ui.set_width(<same number>)` where it used to pass
  `default_width`.
- **Position** — the Modal centres itself, so the `default_pos(...)` +
  `content_rect().center()` arithmetic goes away (it was only ever a manual
  re-implementation of centring).
- **`open`** — every one of these windows used `title_bar(false)`, so
  `.open(&mut open)` never had a close button to flip it; `open` was always
  true and the `|| !open` guards were dead. They are dropped, and the
  `dismissed` flags keep closing the dialog.
- **Dragging** — the windows are not draggable today in any way a Modal loses
  (`title_bar(false)`); nothing to preserve.

Behaviour change worth stating: a Modal blocks clicks on the window behind it.
These dialogs already behaved as questions that must be answered (the two
existing modalities set the precedent), so this is the intended end state
rather than a regression. `update_window`'s five branches keep their state
transitions exactly — `dismissed` (or the branch's own button) still moves the
state to `Idle`, cancels the download, or starts the installer; what is lost is
only the vestigial `open`.

### Status bar

`sum(size)` of what the UI holds is the *current listing*, and directory
entries carry size 0 — so summing the rows would under-count any archive that
wraps its payload in a folder. The service already has every entry at open
time, so `OpenArchiveResult` gains `total_bytes` (files only, uncompressed),
computed once in `open_archive` from the cached entry list. Read-only.

The status bar then shows `ZIP · 1.2G` on the left (secondary ink, hover text
"格式 · 总大小（解压后）"), followed by the existing transient notice / count
text, which keeps its priority slot.

### Search

`SEARCH_MAX` is the service-side cap, so "at the cap" is the only signal the
UI has. At the cap the row reads `找到 1000 个匹配项` plus, in the warning
colour, `仅显示前 1000 个，请加长关键词` (hover shows the full text; the label
truncates in a narrow window). One match away from the cap behaves as before.

### Drag hover

`raw_input.hovered_files` gives paths while the drag is over the window. The
overlay is painted directly on a foreground layer (`layer_painter`), not built
from widgets, so it cannot eat a click or a drop and costs no layout:

- wash over the content rect, an inset accent hairline, one centred line;
- "松手即可打开" when exactly one held item looks like an archive, otherwise
  "松手即可打包";
- a second, smaller line names the file or counts the items.

## Files

- `apps/zipnest-native/src/theme.rs` — `modal_card`.
- `apps/zipnest-native/src/main.rs` — the 9 conversions, status bar, search note,
  drag overlay.
- `apps/zipnest-native/src/i18n.rs` — four new keys, zh-CN + en-US:
  `status.summary`, `status.summary_hint`, `search.truncated`,
  `drop.hover.open`, `drop.hover.pack` (five with the hint).
- `crates/zipnest-ipc/src/service.rs` — `OpenArchiveResult::total_bytes`.
- `docs/proposals/2026-11-27-improvement-proposals.md` — the marker line.
- `CHANGELOG.md` — one user-visible section for the next release.

## Tests (written before the code, per AGENTS.md)

- `i18n.rs`: the two tables already have to agree key for key
  (`both_tables_carry_exactly_the_same_keys`); the new keys are additionally
  pinned by name in `the_dynamically_built_keys_all_exist`-style list so a
  rename cannot silently drop one.
- `main.rs`: `status_summary_text("zip", 0)`, `"zip"`, bytes/MB/GB rounding,
  and an empty archive — pure function, no UI.
- `main.rs`: `search_cap_note(hits)` returns `Some` only at/over `SEARCH_MAX`
  and `None` below it.
- `main.rs`: `drop_hint_key(&[OneArchive])` → `drop.hover.open`;
  two archives / one folder / no path → `drop.hover.pack`; empty → `None`.
- `main.rs`: a guard test that the source no longer contains
  `egui::Window::new(` — the whole point of the helper is that the next
  restyle has one place to change.
- `zipnest-ipc`: `total_bytes` ignores directory entries and sums files
  (folded into the existing open/close test module rather than a new file).

## Steps

1. Write this plan; write the failing tests above.
2. Add the i18n keys (zh-CN + en-US).
3. Add `theme::modal_card`; convert the nine dialogs; route the two existing
   modalities through it too.
4. Status bar summary (service field + UI).
5. Search cap note.
6. Drag-hover overlay.
7. Proposals marker; CHANGELOG entry.
8. Verify (below).

## Verification

`cargo test --workspace` green, `cargo clippy --workspace --all-targets` clean,
then the real-machine pass with `scripts\dev-run.ps1` / `scripts\ui-shot.ps1`
under `pwsh` 7 (`[Console]::OutputEncoding=[Text.UTF8Encoding]::new()` first):

- open a `.zip`, capture the status bar (format + size);
- open each dialog in turn — help, 添加文件, 删除确认, 解压到, 密码, 捐助,
  检查更新 (force a manual check), 错误 — and confirm the backdrop, the
  card, Esc and the header ×;
- 解压到 with a selected row vs. the whole archive; the password prompt on top
  of the extract dialog (Enter still belongs to the password);
- 删除确认: Enter/Esc, and that Cancel leaves the archive untouched;
- 更新窗: run a manual check through `Checking` → `Found` → `Downloading` →
  `Ready` → `Installing`/`Failed`, confirming the transitions survive the
  conversion;
- a search with a one-letter query in a big archive: the truncated note;
- drag a `.zip` over the window (don't drop): "松手即可打开"; drag two files:
  "松手即可打包"; release outside: overlay gone.

Commits (English, one per task, per AGENTS.md): i18n keys, dialogs, status bar,
search note, drag overlay, docs marker. `CHANGELOG.md` gets one user-visible
section; nothing about tests, helpers or refactors.

## Session note

This session has **no shell** (Virtual Machine Platform is off), so it cannot
run `cargo`, `git` or the screenshot scripts. The commands above are handed to
the user to run; this plan records that the code changes were made unverified
by a compiler in this session, and that any error found has to be fixed in a
session that can build.
