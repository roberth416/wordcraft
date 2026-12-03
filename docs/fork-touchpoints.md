# Fork touchpoints

Every upstream file this fork changes, and why. When merging `upstream/main`, a conflict can only
happen in these files; everything else the fork adds lives in its own files (listed at the end).
Keep this list current with each change.

## Privacy and Discord removal (`privacy-and-google-drive`)

| File | Change |
| --- | --- |
| `apps/wordcraft/src/main.rs` | No update check at start |
| `crates/ui-egui/src/updates_ui.rs` | The updater's source never contacts a server (`private_check`) |
| `crates/ui-egui/src/chrome/title_bar.rs` | Discord pill removed; "Saved to Google Drive" and the Drive cloud button |
| `crates/ui-egui/src/backstage.rs` | Discord link removed from the File menu |
| `crates/ui-egui/src/app/commands.rs` | `ui.discord` removed; `ui.drive.*` and `ui.ai` added |
| `crates/ui-egui/src/ribbon/review.rs` | Help › Community Discord removed; Review › AI group added |
| `crates/ui-egui/src/keytips.rs`, `credits.rs`, `options.rs`, `prefs.rs`, `window_ui.rs`, `icons.rs`, `theme/legacy.rs` | Discord entries, setting and icons removed |
| `crates/mcp/src/server.rs`, `crates/mcp/src/tests/oracle.rs` | Agent server text names the source only |
| Tests: `ui-egui/src/tests.rs`, `tests/chrome.rs`, `chrome/tests.rs`, `backstage/tests.rs` | Discord tests replaced by `no_community_chat_button_or_link_anywhere` |
| `ATTRIBUTION.md` | Discord icons removed; `cloudFolder` and `aiSpark` icons added |

## Google Drive

| File | Change |
| --- | --- |
| `crates/ui-egui/src/lib.rs` | `mod google_drive` |
| `crates/ui-egui/src/backstage/home.rs` | File › Open: Google Drive section |
| `crates/ui-egui/src/backstage/pages.rs` | File › Save As: Save to Google Drive… |
| `crates/ui-egui/src/file_dialogs.rs` | `save_as_in`, `open_dialog_in` (start in a given folder) |

## Milestone 1: AI (`ai-rebuild`)

| File | Change |
| --- | --- |
| `crates/engine/src/cmd.rs` | `mod fork`; the registry includes `fork::specs` (the fork's commands and other crates' extensions) |
| `crates/ui-egui/Cargo.toml` | Depends on `wordcraft-ai`, `wordcraft-secrets` |
| `crates/ui-egui/src/lib.rs` | `mod ai_ui`; `WordApp.ai` |
| `crates/ui-egui/src/app.rs` | Registers `ai.*` and installs the AI runtime in `WordApp::new`; ticks AI jobs in `logic` |
| `crates/ui-egui/src/window_ui.rs` | `ai` is app-wide across window swaps |
| `crates/ui-egui/src/panes.rs`, `panes/state.rs`, `panes/host.rs` | `Pane::Ai` |
| `apps/wordcraft-cli/Cargo.toml`, `apps/wordcraft-cli/src/main.rs` | Registers `ai.*` and installs the AI runtime for `run` and `mcp` |
| `xtask/src/layers.rs` | `secrets` (standalone) and `ai` (layer 5, before `mcp`) |

## Milestone 2: proofing and charts

| File | Change |
| --- | --- |
| `crates/layout/Cargo.toml`, `crates/layout/src/para/proof.rs` | `paragraph_issues` asks `wordcraft_proofing::issues` (built-in checker and Harper) instead of craft-proof directly |
| `crates/layout/src/cache.rs` | The layout key includes `wordcraft_proofing::generation()`, so switching an engine re-proofs |
| `crates/engine/Cargo.toml` | Depends on `wordcraft-proofing` (`proof.engines` in `cmd/fork.rs`) |
| `crates/ui-egui/Cargo.toml` | Depends on `wordcraft-proofing`, `wordcraft-charts` |
| `crates/ui-egui/src/ribbon/review.rs` | Review › Proofing: Built-in Checker and Harper switches; Review › AI: Proofread and Chart |
| `crates/ui-egui/src/ribbon/insert.rs` | Insert › Illustrations: Chart from Table |
| `apps/wordcraft-cli/Cargo.toml`, `apps/wordcraft-cli/src/main.rs` | Installs the saved proofing engines |
| `xtask/src/layers.rs` | `proofing` (layer 1), `charts` (layer 5, before `ai`) |

## Milestone 3: voice profiles and dictation

| File | Change |
| --- | --- |
| `crates/engine/src/session/run.rs` | `Session::run` calls `cmd::fork::before`/`after` around each top-level command (observers; none: no effect) |
| `crates/ui-egui/Cargo.toml` | Depends on `wordcraft-voice`; `wordcraft-dictation` on the desktop only |
| `crates/ui-egui/src/lib.rs` | `mod dictation_ui` (desktop only) |
| `crates/ui-egui/src/app.rs` | `logic` ticks dictation (desktop only) |
| `crates/ui-egui/src/app/command_board.rs`, `crates/ui-egui/src/ribbon/tests.rs` | Tests no longer expect `tools.dictate` to be an unimplemented placeholder |
| `apps/wordcraft-cli/Cargo.toml`, `apps/wordcraft-cli/src/main.rs` | Installs voice profiles |
| `xtask/src/layers.rs` | `dictation` (layer 1), `voice` (layer 5, before `ai`) |

## Milestone 4: brand kits, smart templates, signatures

| File | Change |
| --- | --- |
| `crates/ui-egui/Cargo.toml`, `crates/ui-egui/src/lib.rs` | `wordcraft-brand`, `-templates`, `-sign`; `mod brand_ui` |
| `crates/ui-egui/src/panes.rs`, `panes/state.rs`, `panes/host.rs` | `Pane::Brand` |
| `crates/ui-egui/src/app/commands.rs` | `ui.brand` |
| `crates/ui-egui/src/ribbon/design.rs` | Design › Brand group |
| `apps/wordcraft-cli/Cargo.toml`, `apps/wordcraft-cli/src/main.rs` | Installs brand kits, templates, signatures |
| `xtask/src/layers.rs` | `brand`, `templates`, `sign` (layer 5) |

## Milestone 5: version history and story tools

| File | Change |
| --- | --- |
| `crates/ui-egui/Cargo.toml`, `crates/ui-egui/src/lib.rs` | `wordcraft-history`, `wordcraft-story`; `mod writer_ui` |
| `crates/ui-egui/src/panes.rs`, `panes/state.rs`, `panes/host.rs` | `Pane::Writer` |
| `crates/ui-egui/src/app/commands.rs` | `ui.writer` |
| `crates/ui-egui/src/ribbon/view.rs` | View › Writing group |
| `apps/wordcraft-cli/Cargo.toml`, `apps/wordcraft-cli/src/main.rs` | Installs history and story tools |
| `xtask/src/layers.rs` | `history`, `story` (layer 5) |
| `crates/ui-egui/src/i18n/audit.rs` | Corkboard text counts as document content |
| `apps/wordcraft-cli/tests/it/mcp_roots.rs` | Runs with its own settings folder (saves keep versions) |

## Fork-only files (no conflicts possible)

`crates/history/`, `crates/story/`, `crates/ui-egui/src/writer_ui.rs`,
`crates/brand/`, `crates/templates/`, `crates/sign/`, `crates/ui-egui/src/brand_ui.rs`,
`crates/proofing/src/rules.rs`, `crates/voice/`, `crates/dictation/`, `crates/ui-egui/src/dictation_ui.rs`,
`crates/proofing/`, `crates/charts/`,
`crates/ai/`, `crates/secrets/`, `crates/engine/src/cmd/fork.rs`, `crates/ui-egui/src/ai_ui.rs`,
`crates/ui-egui/src/google_drive.rs`, `crates/ui-egui/icons/aiSpark.svg`,
`crates/ui-egui/icons/cloudFolder.svg`, `PRIVATE-BUILD.md`, `docs/rebuild-plan.md`, this file.
