# 2026-12-23 — ZipNest UI: 澄空 Fluent (方案 A)

## Goal

Implement the selected **A · 澄空 / Fluent Air** visual direction in the egui
app (`apps/zipnest-native`) while keeping every existing behaviour and
keyboard/accessibility path intact.

Reference previews: `docs/ui-previews/2026-12-23/a-*.html|png`.

## Scope

In scope:

- Theme tokens: cool neutral surfaces, one Windows-blue accent, 8–14 pt radii,
  softer borders/shadows, larger row rhythm.
- Windows 11 icon font (`Segoe Fluent Icons` / `Segoe MDL2 Assets`) for toolbar
  and navigation glyphs.
- Archive toolbar + archive summary strip (`demo.zip` tile, title, format pill).
- Browser card and rows: 48–52 pt rows, rounded hover/selection, 3 pt accent
  indicator, quiet dividers, painted type badges.
- Empty state: centered drop guide, primary Open button, supported-format row.
- Job window: frameless modal card, dim overlay, progress header/percent/meta,
  current file, destination, cancel; finished success/failure states with the
  existing renamed/skipped lists.
- Settings page: page header with subtitle + version, centered 900 pt column,
  card styling, footer hint + right-aligned Cancel/Save.
- Default first-run window size 1000×700.

Out of scope:

- Create-wizard layout (it inherits the theme, but its form structure is not
  rebuilt in this pass).
- Any engine, IPC, security, settings data, or association behaviour change.
- New crates or dependencies.

## Files

- `apps/zipnest-native/src/theme.rs` — palette, radii, icon font, button/group
  helpers.
- `apps/zipnest-native/src/main.rs` — toolbar, archive strip, browser rows,
  empty state, job window, settings header/footer/body.
- `apps/zipnest-native/src/i18n.rs` — small new labels (supported formats,
  settings subtitle/footer, extracting title).
- Tests: theme contrast tests + any pure layout helper tests.

## Steps

1. Update theme palette and control metrics.
2. Load the Windows icon font and verify glyphs render in egui.
3. Restyle toolbar and add archive summary strip.
4. Restyle browser card, header and rows (check selection/keyboard ring).
5. Rebuild empty state as the drop-guide card.
6. Restyle job window as the progress/result modal, preserving all job kinds.
7. Restyle settings header, body surfaces and footer.
8. Add/update tests, run `cargo test --workspace` and
   `cargo clippy --workspace --all-targets`.
9. Launch the real app, capture main/empty/progress/settings screenshots, fix
   visual regressions, then commit with an English message.

## Verification

- `cargo test --workspace`
- `cargo clippy --workspace --all-targets`
- `scripts\dev-run.ps1` + `scripts\ui-shot.ps1` on Windows 11
- Manual: open an archive, select rows, navigate a folder, empty state, start
  an extract (cancel + finish), open settings and Save/Cancel.