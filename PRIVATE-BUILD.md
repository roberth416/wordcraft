# This fork: private build with Google Drive

This is a personal fork of [storytold/wordcraft](https://github.com/storytold/wordcraft). It never
contacts anyone on its own, Google Drive is part of File › Open, File › Save As and the title bar,
and it adds AI features (your own providers, every edit a tracked change), Harper proofing and
charts from tables.

## Privacy

WordCraft upstream has no analytics, crash reporting or usage tracking. This fork removes the rest:

| What | Upstream | This fork |
| --- | --- | --- |
| Update check | Asks GitHub for a newer release at every start | Off. Help › Check for Updates says so and contacts nothing |
| Community chat | Discord button in the title bar, the ribbon's Help tab, the File menu and About | Removed, with its setting and icons |
| Agent server text | Advertised the Discord and the project site | Names the source repository only |

Downloads that only happen after you click something are unchanged: **Add a language…** (language
packs) and **Get the missing fonts** (free fonts from their publishers, offered when a document
uses fonts you don't have; File › Options › General turns the offer off). The About box's links
open your browser only when clicked. The local control channel (`--control`) listens on
`127.0.0.1` only and needs the token WordCraft writes to its settings folder.

## Google Drive

WordCraft never talks to Google. It uses the folder **Google Drive for desktop** keeps in sync, so
there is nothing to sign in to inside WordCraft, no token stored, and every save keeps AutoSave,
recovery copies and the recent list.

- **File › Open** has a Google Drive section: the account Drive for desktop is signed in with,
  **Browse Google Drive…**, and your Drive's word-processing documents, most recently changed first.
- **File › Save As** has **Save to Google Drive…**, which opens the Save dialog in your Drive (or
  in the document's own Drive folder).
- **The title bar** says *Saved to Google Drive* for a document in your Drive, with a cloud button
  that goes to File › Open.
- **Automation**: `ui.drive.status`, `ui.drive.recent`, `ui.drive.browse`, `ui.drive.saveAs`.

Where the folder is found: macOS `~/Library/CloudStorage/GoogleDrive-<account>/My Drive`, Windows
`<letter>:\My Drive`. Set `WORDCRAFT_GOOGLE_DRIVE_DIR` to use any other synced folder.

## AI

Review › AI opens the AI pane: **Rewrite** (an instruction or a preset, on the selected paragraphs
or the whole document), **Review** (comments on contradictions, numbers that don't match,
unclear sentences, missing references), **Ask** (answers that cite paragraphs; click a citation to
go there) and **Settings**.

- Providers: Claude (Anthropic), ChatGPT (OpenAI), Grok (xAI), Ollama on this computer, and any
  OpenAI-compatible endpoint (your own bot). Pick a default and a provider per task.
- Every edit is a tracked change, and every review note a comment, authored by the provider's
  name, so you accept or reject each one (or all of one provider's at once). One Undo takes a
  whole rewrite back. A paragraph you edit while the AI is working is left alone.
- Keys go into the operating system's keychain from the masked key field. `ai.json` in the
  settings folder holds providers, models and choices only. Nothing is sent until you run an AI
  command, and nothing logs document text, replies or keys.
- **Proofread with AI** (Review › AI, or the pane's Review part) fixes spelling, grammar and
  punctuation only, as tracked changes; wording and style are left alone.
- **Chart with AI** (the pane's Chart part): say what chart you want; the AI reads the table the
  cursor is in (or the selection, or the document) and the chart goes in as a tracked insertion
  you can reject. It is told to use only numbers from the text, and any value it gives that isn't
  in the text is pointed out.
- Agents and scripts: `ai.providers`, `ai.rewrite`, `ai.proofread`, `ai.review`, `ai.ask`,
  `ai.chart`, `ai.applyEdits`, `ai.applyComments`, `ai.applyChart`, `ai.goToCitation`
  (`wordcraft-cli run --cmd 'ai.review'`, or the MCP server's `execute` tool). Headless runs read
  keys from the keychain or from the environment variable a provider names in `keyEnv`.
- The web build has no AI features.

## Voice profiles

The AI pane's **Voice** part describes how you write, and every AI rewrite is written in that
voice (proofreading isn't: it changes no style).

- **Your notes**: type how you write ("short sentences, British spelling"), or click **Suggest
  notes from my choices** to have the AI draft them from what it learned; nothing is saved until
  you click Save.
- **What it learns**: each AI change you keep, edit before keeping, or reject. Only changes by
  an AI provider's name count, never yours or other people's. The last 10 are listed with
  **Forget**; **Learning: on/off** stops it; **Reset what it learned** clears it.
- **Profiles**: make several (letters, fiction) and switch between them.
- Kept in `voice.json` in the settings folder, on this computer only. Learned examples hold short
  snippets (160 characters at most, 40 per profile) of the text concerned; reset to remove them.
- Scripts: `voice.profiles`, `voice.update`, `voice.reset`, `voice.forget`, `voice.add`,
  `voice.remove`, `voice.activate`, `ai.voiceNotes`.

## Dictation (desktop only)

**Hold F5** while WordCraft is focused (fn+F5 on a Mac laptop), or click **Home › Dictate**
once to start and again to stop, and speak. [Whisper](https://github.com/ggml-org/whisper.cpp)
writes it at the cursor, on this computer: the audio stays in memory and is dropped once
written down, and nothing is sent anywhere.

- The first time, it offers to download a speech model (Base, 142 MB; Tiny and Small too) from
  the whisper.cpp project on Hugging Face, only when you click Download, and keeps it only if its
  checksum matches. Models live in `models/` in the settings folder; AI pane › Voice ›
  Dictation picks, downloads or deletes them (`dictation.json`).
- **AI clean-up** (off by default): your dictation provider then fixes punctuation, capitals,
  filler words and mis-heard words in what you said, as tracked changes you accept or reject.
- macOS asks once for microphone access (for Terminal when run with `cargo run`).
- Building it needs CMake (`brew install cmake`). The web version has no dictation.

## Brand kits and house style

**Design › Brand › Brand Kits** opens the Brand pane. A kit holds a brand's colours (text,
background, up to six accents), heading and body fonts, a logo, and house-style rules.

- **Apply to document** sets the theme colours and fonts, so headings and accents follow the
  brand (one Undo takes it back).
- **Check house style** underlines what the kit's rules avoid, as you type, with the preferred
  wording as the fix: words or phrases (`utilize => use`), patterns (`/\d+ percent/ => %`), and
  the longest sentence allowed. **List every house-style issue** gives them with paragraph
  numbers.
- **Insert logo** puts the logo at the cursor (copied into `brand/` in the settings folder when
  the kit is saved).
- Kept in `brand.json`; scripts: `brand.kits`, `brand.save`, `brand.apply`, `brand.activate`,
  `brand.insertLogo`, `brand.check`, `brand.remove`.

## Smart templates

Write `{{Field name}}` where a value goes. In the Brand pane's **Templates** part:

- **Fill now**: type the values; each placeholder becomes its text (one Undo puts them back).
- **Turn into merge fields**, then **Load data**: rows from a CSV file, Google Sheets, Shopify
  (orders, products, customers) or QuickBooks (customers, invoices, items…) become the mail
  merge's recipients, and Mailings › Preview Results and Finish & Merge make one copy per row,
  as WordCraft's own mail merge always has.
- Keys go into the keychain from masked fields: a Google API key (the sheet shared with anyone
  with the link), a Shopify custom app's Admin API token, and an Intuit app's client id, secret
  and a company refresh token (refreshed tokens replace the stored one). `templates.json` keeps
  the saved sources without keys.
- Scripts: `template.fields`, `template.fill`, `template.convert`, `template.load`,
  `template.useTable`, `template.sources`, `template.saveSource`, `template.removeSource`.

## Signatures and Lock as PDF

The Brand pane's **Sign** part (Design › Brand › Sign & Lock):

- **Draw** a signature with the mouse or a pen; it goes in as transparent ink, and can be kept
  for next time (`signatures/` in the settings folder). Or **type** it in a handwriting font, and
  add a **signature block** (line, name, title, date).
- **Lock as PDF** exports a PDF that opens without a password but can't be edited, copied from
  or annotated; printing stays allowed (AES-256). The password that would lift the lock is
  random and discarded unless you give one (`sign.lockPdf`'s `ownerPassword`, used once, never
  stored). This is not a digital signature: it stops casual editing, and proves nothing about
  who signed. DocuSign or a certificate signature can be added later as a signing service.

## Version history

**View › Writing › Version History** opens the Writer pane's History part.

- Every save keeps a version (a `.docx` copy); **Keep this version** keeps one by hand with a
  label. A save that changed nothing adds none.
- **Compare with now** shows that version beside the document, paragraph by paragraph: changed
  paragraphs amber, removed red, added green, with only the changes shown by default.
- **Restore** goes back to a version in one undo step, after keeping the version you had, so
  nothing is ever lost.
- Kept in `history/` in the settings folder, a folder per document, at most 1 GB in all: the
  oldest automatic versions go first, then the oldest labelled ones; each document's newest
  always stays. History starts with a document's first save.
- Scripts: `history.list`, `history.snapshot`, `history.compare`, `history.restore`,
  `history.delete`, `history.usage`.

## Story tools

View › Writing › **Corkboard**, **Story Notes** and **Writing Goals**:

- **Corkboard**: each heading (Heading 1 to 3) is a card with its first words, length, and a
  note, status (idea, draft, revised, done) and colour you give it. **Move up / Move down**
  moves the chapter or scene with everything under it, past its neighbour at the same level (one
  undo step); **Go to** jumps there.
- **Story notes**: characters, places, things and other notes, with descriptions and tags.
- **Writing goals**: a target length and deadline for the document (with the words a day it
  takes to finish), your daily word goal, today's words, and your streak and best streak.
- Card notes, story notes and the document's goal are saved **inside the `.docx`** (custom
  document properties `WordCraftStory.0`, `.1`…, 250 characters each, which Word keeps), so
  they go wherever the document goes. Daily words and the daily goal are yours, in
  `writing.json` in the settings folder; deleting text never takes back a day's writing.
- Scripts: `story.cards`, `story.setCard`, `story.moveCard`, `story.entries`,
  `story.saveEntry`, `story.removeEntry`, `story.goal`, `story.progress`.

## Proofing

Two engines check as you type, each switched on or off in Review › Proofing (saved as
`proofing.json` in the settings folder; `proof.engines` for scripts):

- **Built-in Checker**: WordCraft's own spelling (every installed language, your custom
  dictionary) and English grammar rules.
- **Harper** ([Automattic, Apache-2.0](https://github.com/automattic/harper)): English grammar,
  style and word-choice rules, run on this computer. With the built-in checker on, Harper adds
  grammar only and leaves spelling to the built-in checker; with it off, Harper checks spelling
  too. Where both flag the same words, the built-in checker's note is shown.

Both feed the same squiggles and the Spelling & Grammar pane. Nothing is sent anywhere.

## Charts

- **Insert › Chart from Table** (or the AI pane's Chart part) charts the table the cursor is in:
  first row as series names, first column as labels, on a new line under the table
  (`chart.fromTable`, with `type`, `title` and `seriesIn: "rows"`). It is an ordinary WordCraft
  chart: Chart Design edits it and it saves inside the `.docx` with its data.
- With Track Changes on, the new chart is a tracked insertion.

The full plan for this and the next milestones is [docs/rebuild-plan.md](docs/rebuild-plan.md);
every upstream file the fork touches is in [docs/fork-touchpoints.md](docs/fork-touchpoints.md).

## Keeping up with upstream

```sh
git fetch upstream
git merge upstream/main
```

The test `no_community_chat_button_or_link_anywhere` fails if a merge brings a community button
back.
