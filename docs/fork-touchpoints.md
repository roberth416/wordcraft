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

## Fork-only files (no conflicts possible)

`crates/ai/`, `crates/secrets/`, `crates/engine/src/cmd/fork.rs`, `crates/ui-egui/src/ai_ui.rs`,
`crates/ui-egui/src/google_drive.rs`, `crates/ui-egui/icons/aiSpark.svg`,
`crates/ui-egui/icons/cloudFolder.svg`, `PRIVATE-BUILD.md`, `docs/rebuild-plan.md`, this file.
