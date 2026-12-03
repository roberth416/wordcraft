# Rebuild plan: AI, proofing, voice, business documents, history

> **Status:** proposal, waiting for approval before Milestone 1 · **Branch:** `ai-rebuild`
> (from `privacy-and-google-drive`) · **Written:** 2026-11-30

This fork is a personal tool. The goal is five milestones of features on top of WordCraft while
the fork stays easy to update from `storytold/wordcraft`. This page says what each milestone
builds, where the code goes, what it reuses, what could go wrong and how it is tested. The
decisions that need an answer from you are collected at the end.

## What already exists (and changes the plan)

I read the project docs and mapped the code before planning. Several things the milestones ask
for are already partly built, upstream or in the shared `craft-libs` crates WordCraft depends
on (pinned at `7097741`):

| Need | What exists | Consequence |
| --- | --- | --- |
| AI edits as tracked changes | Tracked changes record `Session.author`; `review.trackChanges`, `select.range` then `text.insert {raw}` makes a tracked replacement; `review.changes` lists changes with author | Milestone 1 needs **no new revision model**, only a cleaner "tracked replace as author X" command |
| AI comments | `review.newComment` (anchored to the selection, author from the session) | A small extension: explicit range and author |
| Cite a paragraph | `edit.goto {paragraph}`, `select.range`; the view scrolls to the selection | Citations work today by paragraph number; stable ids are the only gap |
| AI providers | `craft-ai` (OpenAI-compatible client over `ureq`, no streaming, no Anthropic, no system prompt) and `craft-ai-core` (data model: secret references, endpoints, streaming and tool-call events; no I/O) | Too thin to build on directly. I'll write our own provider crate and borrow `craft-ai-core`'s secret and endpoint types |
| Keychain | `craft-suite-account` wraps the `keyring` crate (macOS Keychain, Windows Credential Manager, Secret Service) | Use `keyring` directly for API keys, same as upstream does |
| Charts | Insert › Chart with **column, bar, line, area, pie, doughnut, scatter** (and radar from files); Chart Design, an Edit Data grid, `chart.*` commands; written to `.docx` as real chart parts, with unedited charts written back byte-for-byte; drawn through the same display list as pages and PDF | Every chart type asked for already exists. Milestone 2 adds "chart from a table" and the AI builder. **No plotting library is needed** (see Milestone 2) |
| Hunspell dictionaries | craft-proof reads Hunspell `.aff/.dic` itself and installs 61+ Language packs | Spellbook would duplicate this (see decision 1) |
| Version snapshots | Undo snapshots and local recovery copies; **review.compare** builds a tracked-changes diff | History reuses Compare for highlighting; the snapshot store is new |
| Fill-in fields | Content controls with tag and title, `developer.*` commands to set them, Restrict Editing for forms | Smart templates use content controls as their fields |
| Data for templates | Mail merge reads CSV, JSON rows, `.xlsx` and `.ods` into headers and rows | That shape becomes the data-source plug-in interface |
| Signatures | Word signature lines survive a save; craft-libs has a signature pad (`craft-review`), PDF password and permission encryption (`craft-pdf` `SecuritySettings`), CMS/X.509 signing (`craft-pkcs7`) and e-sign service traits (`craft-esign`) | Most of the signing pieces exist; we wire them up |
| Upstream AI work | Two upstream pull requests (Chat #178, In-app assistant #815) were **closed unmerged** | No conflict coming from upstream; their provider and key code is useful reference |

Things that do not exist anywhere: dictation, a grammar engine like Harper, custom rule checking,
brand kits, data connectors for Google Sheets, Shopify or QuickBooks, a snapshot timeline,
corkboard and story notes.

## Your fork today

One commit on top of upstream `main` (`353f2f30`): no update check or Discord, and Google Drive
in File › Open, File › Save As and the title bar. Nothing below changes that work. The new
`ui.drive.*` commands and the `google_drive` module stay as they are.

## How the work is laid out

### New crates

| Crate | Layer | Job | Builds for web? |
| --- | --- | --- | --- |
| `crates/ai` | L5, beside `mcp` | Providers (Anthropic, OpenAI-compatible for OpenAI, xAI, Ollama and custom), streaming, request building from a `Session`, turning model output into commands, AI review and Ask parsing, voice-profile prompts | Types and prompt code yes; the HTTP client and keychain are desktop-only |
| `crates/secrets` | L0 | API keys in the OS keychain (`keyring`), an in-memory store for tests, redaction helpers | Compiles to a stub that stores nothing |
| `crates/proof-extra` | L2 | A plug-in point for extra proofing engines: Harper grammar, your custom rules, results merged with craft-proof's | Yes (Harper is pure Rust and already runs in browsers) |
| `crates/voice` | L5 | Voice profiles: samples, style guide, learned preferences, the feedback log | Yes (storage desktop-only) |
| `crates/dictation` | app-side, desktop only | Microphone capture (`cpal`), local Whisper (`whisper-rs`), optional cloud transcription | No; the feature is hidden on the web |
| `crates/brand` | L5 | Brand kits: fonts, colours, logo, letterhead, styles, rule sets | Yes |
| `crates/templates` | L5 | Smart templates, the data-source trait and its sources (manual, CSV, Google Sheets, Shopify, QuickBooks) | Manual and CSV yes; network sources desktop-only |
| `crates/history` | L5 | Automatic snapshots, the timeline and restore | Desktop (the web has no folder to keep them in) |
| `crates/story` | L5 | Corkboard model, character and world notes, writing goals and streaks | Yes |

UI for all of these lives in `crates/ui-egui` (panes, dialogs, ribbon entries), and agent access in
`crates/mcp` and `apps/wordcraft-cli`.

### Changes to existing upstream code (kept small on purpose)

Every upstream file the fork edits is a possible merge conflict, so these edits are limited to
what the features cannot do without:

1. **Engine, Milestone 1:** `review.replaceRange {anchor, focus, text, author}` (a tracked
   replacement under a given author, without changing your user name); `review.newComment` takes
   optional `anchor`, `focus` and `author`; `review.acceptByAuthor` / `review.rejectByAuthor`; a
   public way to add commands (an extension list beside `cmd::registry()`), so the new crates
   register their own `ai.*`, `brand.*`, `template.*` and other commands instead of editing the
   engine's command files.
2. **Layout, Milestone 2:** one hook in `para/proof.rs::paragraph_issues` that also asks the
   registered extra engines, and a third underline style (custom rules) next to spelling (red
   wave) and grammar (blue double line).
3. **UI:** new panes, a Settings page for AI and dictation, ribbon entries, and the
   handful of `ui.*` command arms the UI needs.
4. **docx (Milestone 5):** nothing new is expected. Story notes and goals go in a custom XML
   part, which the reader and writer already keep through a round trip; I'll prove that with a
   test before relying on it.

A new file `docs/fork-touchpoints.md` will list every upstream file the fork changes and why, so
merging upstream is a checklist rather than detective work.

### Rules this fork departs from, on purpose

`AGENTS.md` has rules for upstream contributors that do not fit a personal fork. I'll follow the
rest (theme tokens, translation-ready English text, keyboard and screen-reader support, commands
for every panel action, no panics, no `unsafe` outside named modules, no document text in logs).

| Rule | Why the fork departs |
| --- | --- |
| 9: reusable code goes to craft-libs | New crates stay in this repository so you don't need a second fork |
| 10: git dependencies only from storytold | Harper, `whisper-rs` and the others come from crates.io or their own repositories |
| 26: new licences need an upstream RFC | Every new dependency's licence is listed below and in `ATTRIBUTION.md`; MPL-2.0 is the only copyleft one and is optional (decision 1) |
| 22: no other companies' product names | Provider names (Claude, ChatGPT, Grok, Google Sheets, Shopify, QuickBooks) are shown because you need to know where your data goes |

### Privacy, as a rule for every milestone

- Nothing leaves the computer unless you start it: an AI command, a dictation with a cloud
  provider, a data-source refresh. There are no background calls.
- Each AI action shows which provider it will send to. Ollama (local) is offered as the default.
- API keys live only in the OS keychain, under `WordCraft (private build)`, keyed by provider id.
  Settings files hold the provider id and model, never the key. Errors are redacted before they
  are shown or logged.
- Prompts, document text, transcripts and model replies are never logged. Upstream's rule
  stands, and a test greps the log output of the AI test runs for sample text to prove it.
- Dictation audio stays in memory and is dropped after transcription (local Whisper by default).
- The web build has no keychain and is reached by anyone with the page, so AI features are
  hidden there in Milestone 1 (decision 3).

## Milestone 1: AI provider layer and AI editing

### What gets built

1. **Provider layer (`crates/ai`, `crates/secrets`).**
   - `trait Provider { fn stream(&self, Request) -> Result<Stream, AiError>; fn models(&self); fn test(&self) }`
     with a `Request` of system prompt, messages, `max_tokens`, temperature and an optional JSON
     output schema, and a `Stream` of text deltas and a final result.
   - `Anthropic` (Messages API, streaming server-sent events).
   - `OpenAiCompatible`, configured for OpenAI, xAI (Grok), Ollama (`http://localhost:11434/v1`)
     and any custom endpoint (your Grok bot): base URL, model, optional key, optional extra
     headers.
   - HTTP over `ureq` (already in the build through the font store), on worker threads, never on
     the UI thread. Timeouts and cancellation; a reply over a size limit is cut off and reported.
   - A `MockProvider` scripted with replies, used by every test. No test touches the network.
2. **Settings › AI.** Add, edit, test and remove providers; pick a default; pick a provider per
   feature (Edit, Review, Ask, Proofread, Charts, Voice, Dictation cleanup). The settings file
   stores ids and models; the key field writes straight to the keychain and only shows whether a
   key is stored.
3. **AI edits as tracked changes.**
   - Select text (or nothing for the whole document), choose **AI › Rewrite…**, type an
     instruction or pick a preset ("Tighten", "Friendlier", "Fix grammar", "Shorter").
   - The request sends the paragraphs with numbers. The model returns the rewritten paragraphs as
     JSON `{paragraph, text}`.
   - For each paragraph the app computes a **word-level diff** between the old and new text and
     applies only the changed spans with `review.replaceRange` as the provider's name ("Claude",
     "Grok"), so untouched words keep their formatting and every change can be accepted or
     rejected on its own. The whole rewrite is one undo step.
   - Tables, pictures, fields and content controls are never rewritten: the request marks them as
     fixed and a reply that touches them is refused for that paragraph.
   - If the document changed while the model was answering, the result is offered, not applied
     ("The document changed: apply anyway?"), so nothing lands in the wrong place.
   - Long documents go in chunks of whole paragraphs under the model's context size.
   - **Review › Changes by AI**: accept or reject everything one provider suggested.
4. **AI review comments.** **AI › Review document** asks for findings as JSON
   `{paragraph, quote, kind, comment}` (contradiction, number that disagrees with a table,
   unclear sentence, missing reference, tone). Each finding becomes a comment authored as the
   provider, anchored to the quoted text (found inside its paragraph; a quote that is not found
   anchors to the whole paragraph). A run never adds a second comment on the same span.
5. **Ask your document.** A side pane like Comments. You ask; the answer streams in; every claim
   cites paragraphs as `[¶12]`, and clicking a citation selects that paragraph. Citations store
   the paragraph number **and** its first words, so a citation still finds its paragraph after
   edits above it (a search near the old number). Answers are read-only: Ask never edits.
6. **Agents.** The same features as commands, `ai.rewrite`, `ai.review`, `ai.ask`, `ai.providers`,
   so the CLI (`wordcraft-cli run --cmd 'ai.review'`), the control channel and the MCP server get
   them. MCP gets matching tools. Headless runs read keys from the keychain, or from an
   environment variable named in the provider's settings for servers.

### Engine detail that matters

Tracked changes delete an author's own pending insertion outright rather than marking it deleted.
That is correct for AI rewriting its own earlier suggestion (it was never accepted), and it never
hides your text: your text is always marked deleted, never removed. A test pins this.

### Risks

| Risk | Mitigation |
| --- | --- |
| A rewrite mangles formatting across runs | Word-level diff, replacements inherit the formatting where they land; tests on mixed bold, italic, links and fields |
| The model rewrites the wrong paragraph or invents numbering | Strict JSON schema, paragraph numbers checked against the request; unmatched output refused with a message |
| Slow or failed requests freeze the window | All network on workers, streaming progress, Cancel, timeouts |
| A key leaks into a log or settings file | Keys only through `crates/secrets`; redaction on every error path; a test scans settings and logs |
| Costs | Each request shows its provider and size before sending for whole-document actions |
| Upstream merge pain | Engine changes limited to the four commands and the extension list, all in new files where possible |

### Tests

- Unit: provider request and stream parsing against recorded replies (Anthropic and OpenAI
  formats), diff to `replaceRange` mapping, review and Ask parsing, citation lookup after edits.
- Engine: `review.replaceRange` and `review.newComment` with explicit range and author, undo,
  accept and reject by author, protected documents refuse them.
- Round trip: a document with AI tracked changes and AI comments saves to `.docx`, reopens with
  the same authors, and still accepts and rejects (plus the existing 69 round-trip tests).
- UI (egui_kittest): the AI settings page, Rewrite with a mock provider, Ask pane citations.
- Privacy: no key in settings files; no sample document text in logs.
- MCP and CLI: `ai.review` through `wordcraft-cli run` with the mock provider.
- After the milestone: full `cargo test` against the baseline (below), `cargo xtask wasm`.

## Milestone 2: Spelling, grammar and charts

### Proofing

- `crates/proof-extra` defines `trait ProofEngine { fn check(&self, text, lang) -> Vec<Issue> }`
  and a registry layout calls from its one hook. Results from all engines are merged and
  de-duplicated with craft-proof's, so the same mistake is never underlined twice.
- **Harper** (`harper-core`, Apache-2.0): offline English grammar and style. Its spelling checks
  are turned off where craft-proof already spells, so the two don't argue.
- **Spellbook**: see decision 1. craft-proof already reads Hunspell dictionaries and installs
  Language packs for 61+ locales, so I recommend adding Spellbook only if you want it as a
  second opinion.
- **AI proofread**: AI › Proofread runs the Milestone 1 rewrite path with a "fix errors only,
  change nothing else" instruction, so its fixes arrive as tracked changes.
- Settings › Proofing: craft-proof, Harper and AI proofread each on or off; craft-proof stays the
  default spell checker.

### Charts

- **Plotting library choice: neither egui_plot nor Plotters.** WordCraft already draws charts
  into its page display list, the same list that paints the screen, prints and writes PDFs.
  egui_plot draws only on screen, so charts would look different in print and PDF. Plotters
  would need a new drawing backend that converts into that display list, duplicating what
  exists. Building on the existing chart code keeps charts identical everywhere and keeps them
  real `.docx` chart parts. If you still want one, Plotters is the better fit (it can draw into
  any backend, egui_plot cannot leave egui), but I don't recommend adding either.
- All five requested types (bar, line, pie, area, scatter) exist. New work:
  - **Insert › Chart from table**: select a table, pick a type; the first row becomes series
    names and the first column categories (with a preview and a swap-rows-and-columns option).
  - **Build a chart with AI**: describe the chart or select a table and give an instruction. The
    model returns a chart definition as JSON in WordCraft's own chart format (type, categories,
    series, title, legend, labels), checked against the existing limits, then inserted as a normal
    editable chart.
- Round trip: every chart made by these paths is saved, reopened and compared, then opened by the
  existing chart reader tests. Charts are written with their data inline (no embedded
  spreadsheet, which upstream does today too): Word shows and prints them, but its "Edit Data in
  Excel" needs a workbook. Adding the workbook is a possible later step (risk below).

### Risks and tests

- Harper and craft-proof disagree or double-flag: merge rules plus tests on a set of sample
  sentences.
- Harper's speed on long documents: it runs per paragraph through layout's existing cache; a
  benchmark on the 188-page test document.
- Charts in Word: Word can't edit inline-data charts in Excel. Test documents opened in Word by
  you (I'll make them) before calling the milestone done.
- Tests: engine merge tests, underline tests in layout, chart-from-table and AI chart tests with
  the mock provider, `.docx` round trips for every chart type.

## Milestone 3: Voice profiles and dictation

### Voice profiles (`crates/voice`)

- A profile has a name, sample documents you give it (their text is analysed once and summarised
  into a style guide by the AI, then the samples' text is kept in the profile folder, not in the
  settings file), a style guide you can edit, and **learned preferences**.
- Rewrite, draft and proofread take an optional profile; it goes into the system prompt.
- **Learning:** when you accept, reject or edit a change authored by the AI, the app records
  `(original, suggestion, outcome, your edit)` in the profile's feedback log. After enough new
  entries (or when you click Update), the AI turns the log into short preference rules ("prefers
  'customers' to 'clients'", "keeps sentences under 20 words"). You can view, edit or delete
  each rule, and reset a profile to its samples alone.
- Storage: one folder per profile in WordCraft's settings folder. Nothing goes into documents.

### Dictation (`crates/dictation`, desktop only)

- Hold a shortcut (default ⌥ Space while WordCraft is focused; see decision 4) to record; on
  release the audio is transcribed and inserted at the caret as normal typing (one undo step).
- Local by default: `whisper-rs` (Unlicense; whisper.cpp MIT) with Metal on Apple silicon.
  The model (base.en, about 140 MB; small, about 460 MB, for better accuracy) downloads only when
  you click Download in Settings › Dictation, from Hugging Face, checked by SHA-256.
- Optional cloud transcription through a provider you configure (OpenAI's transcription API or a
  compatible endpoint).
- Optional AI cleanup: removes filler words, fixes punctuation, optionally uses a voice profile.
  The cleaned text is inserted directly, since it's your own dictation, not an edit of existing
  text. Cleanup can be shown as a tracked change instead if you prefer.
- Microphone capture with `cpal` (Apache-2.0); macOS asks for microphone permission the first
  time.
- Hidden on the web build.

### Risks and tests

- whisper.cpp needs a C++ compiler and CMake, so it's a heavy build. It sits behind a `dictation`
  feature on by default for desktop, so a build without a C++ toolchain still works with the
  feature off.
- Learning loops that drift: preference rules are always visible and editable, and resetting is
  one click.
- Tests: feedback log recording from accept and reject, rule extraction with the mock provider,
  profile prompts, dictation insertion with a fake transcriber. Microphone and Whisper themselves
  are checked by hand (I'll write the steps).

## Milestone 4: Business documents

### Brand kits (`crates/brand`)

- A kit holds theme fonts, theme colours, style overrides (Normal, headings, title), a logo, a
  letterhead (header and footer content kept as a small `.docx`), and the rule sets below.
- **Apply kit** is one undoable command built from existing commands (`design.themeFonts`,
  `design.themeColors`, style updates, header replacement), so switching kits is one click and
  one undo.
- Kits are stored in the settings folder and can be exported and imported as a single file.

### Smart templates (`crates/templates`)

- Fields are content controls with a tag (`{{customer_name}}`), using what exists. **Template ›
  Fill…** lists the fields; fill by hand or from a data source.
- `trait DataSource { fn describe(); fn fields() -> Vec<String>; fn rows(query) -> Vec<Row> }` with
  a registry, so a new source is one new file. One row fills a document; many rows make one
  document each (or one merged document, as mail merge does).
- Sources: **Manual**, **CSV** (and `.xlsx`/`.ods`, reusing mail merge's readers), **Google Sheets**
  (OAuth sign-in through the browser, token in the keychain), **Shopify** (a custom-app Admin API
  token: orders, customers, products), **QuickBooks Online** (OAuth; customers, invoices,
  estimates). Network sources are desktop-only and run only when you click Refresh.

### Custom rule checker (inside `crates/proof-extra`)

- Rules: banned phrase (with a suggested replacement), required phrase (must appear, e.g. a
  disclaimer), and a pattern rule (regular expression) with a message.
- Missing required phrases show as a document-level warning in the Proofing pane; the others as
  a third underline style (purple dotted). Rule sets belong to brand kits and switch with them.

### Signatures

- **Insert › Signature field** adds a signature content control (name, date, role).
- **Sign** opens the signature pad from `craft-review`: draw, or type in a script font, saved
  for reuse. The signature image, name and date fill the field. Signed fields are locked.
- **Export locked PDF**: the PDF is written with permissions set (no editing, no form changes)
  through `craft-pdf`'s encryption, and an optional open password.
- An optional cryptographic signature (PAdES, using `craft-pkcs7` and a certificate you supply)
  is designed for but scheduled after the milestone (decision 7).
- A `SigningService` adapter, following `craft-esign`'s traits, is where DocuSign would plug in.
  Not built now.

### Risks and tests

- OAuth for Google and QuickBooks needs developer apps you create (I'll write the steps); until
  then those sources show as "not connected". Shopify needs a custom-app token from your store.
- Brand kit switching must not lose your direct formatting: tests apply kit A, then kit B, then
  undo, and compare.
- Locked PDF: test that the permissions are set, and check by hand in Preview and Acrobat.
- Tests: data-source trait with a fake source, CSV fill, many-row generation, rule engine,
  underline merge, signature fill and lock, `.docx` round trip of signature fields.

## Milestone 5: Version history and story tools

### Version history (`crates/history`)

- Automatic snapshots: on every save, and every 10 minutes while there are unsaved changes, a
  compressed `.docx` copy goes into a history folder per document (keyed by the document's file,
  kept under a size cap you set, oldest thinned first). Snapshots never go into the document.
- **History pane:** a timeline slider; scrubbing shows that version read-only. **Compare** shows
  the version and the current document side by side with changes highlighted, built on
  `review.compare`. **Restore** replaces the document with the version (one undo step) or opens
  it as a copy.

### Story tools (`crates/story`)

- **Corkboard view:** each heading's section as a card (heading, first lines, word count). Drag a
  card to move its whole section, as the Navigation pane moves headings, so it is undoable.
- **Notes sidebar:** characters, places and world notes, saved inside the document in a custom
  XML part, so they travel with the `.docx` and Word keeps them untouched.
- **Writing goals:** a word goal per document and per day, progress in the status bar, and a
  daily streak kept in the settings folder.

### Risks and tests

- History disk use: size cap and thinning, shown in Settings.
- Custom XML through Word: a test document saved by WordCraft, opened and saved in Word by you,
  then reopened, before the milestone is called done.
- Tests: snapshot schedule, restore, compare results, corkboard moves with undo, notes round
  trip, streak counting across days with a fixed clock.

## Later, without building it now

- **Co-editing and offline sync:** every AI and feature change already goes through named
  commands. Keeping it that way means a future sync layer can replay commands or map them onto a
  shared document model. Nothing here writes the document behind the command system's back.
- **Publishing and ebooks:** HTML and Markdown export exist; EPUB would be a new writer in
  `crates/formats`. Brand kits will be usable for it.
- **Accessibility:** new panes follow the project's keyboard and screen-reader rules from the
  start.
- **Obsidian vault mode:** Markdown import and export exist; story notes are stored as plain
  structured data so they could map to vault notes later.

## Testing baseline and how each milestone is checked

- **Baseline first:** on this Mac 33 UI tests fail on unmodified upstream `main` because the test
  fonts aren't installed. Before Milestone 1 I'll check out `storytold/craft-fonts` and
  `storytold/craft-i18n` at the pinned commits (the inputs CI uses) to get a clean baseline, so a
  new failure is visible instead of hidden among old ones.
- **Every working step:** `cargo fmt`, `cargo clippy -D warnings` and tests for the crates
  touched, then a commit.
- **Every milestone:** the full test suite against the baseline, all `.docx` round-trip tests,
  `cargo xtask layers`, `cargo xtask wasm` (the web build), `cargo xtask assets`, headless
  screenshots of new UI, and a short summary for you: what works, what doesn't yet, how to try it,
  and what I need from you.

## New dependencies and their licences

| Dependency | Licence | Milestone | Where |
| --- | --- | --- | --- |
| `keyring` | MIT OR Apache-2.0 | 1 | `crates/secrets` (desktop) |
| `similar` (word diff) | Apache-2.0 | 1 | `crates/ai` |
| `harper-core` | Apache-2.0 | 2 | `crates/proof-extra` |
| `spellbook` (optional, decision 1) | MPL-2.0 | 2 | `crates/proof-extra` |
| `whisper-rs` / whisper.cpp | Unlicense / MIT | 3 | `crates/dictation` |
| `cpal` | Apache-2.0 | 3 | `crates/dictation` |
| `oauth2` (or a small loopback flow written here) | MIT OR Apache-2.0 | 4 | `crates/templates` |

`ureq`, `serde_json`, `kurbo` and the craft-libs crates are already in the build.

## Decisions needed from you

1. **Spellbook:** craft-proof already reads Hunspell dictionaries and installs Language packs.
   Recommend: skip Spellbook, use Harper for grammar and craft-proof's packs for more languages.
   Alternative: add Spellbook as a second spell checker (it adds the only MPL-2.0 dependency).
2. **Charts:** recommend no plotting library (above). Agree?
3. **Web build and AI:** recommend AI hidden on the web build in Milestone 1 (no keychain, and the
   page would have to hold your key). Alternative: allow web AI with only a local Ollama.
4. **Dictation shortcut:** while WordCraft is focused only (simple, recommended), or system-wide
   like FreeFlow (needs macOS accessibility permission, and dictates into other apps too, which
   is outside a word processor's job).
5. **Data sources:** are Google Sheets, Shopify and QuickBooks the right first three, and is it
   fine that Google and QuickBooks need developer apps you register (free; I'll write the
   steps)?
6. **History storage:** snapshots in WordCraft's settings folder with a default 1 GB cap?
7. **Locked PDF:** permission-locked PDF in Milestone 4 with a cryptographic signature later
   (recommended), or the cryptographic signature in Milestone 4 too?
8. **Your Grok bot:** its base URL and whether it speaks the OpenAI chat format (`/v1/chat/completions`).
   I'll build the custom endpoint generally either way; this tells me what to test against.

Once you approve (with any changes), Milestone 1 starts with the test baseline, then the provider
layer.
