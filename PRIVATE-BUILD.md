# This fork: private build with Google Drive

This is a personal fork of [storytold/wordcraft](https://github.com/storytold/wordcraft). It keeps
WordCraft as it is, with two changes: it never contacts anyone on its own, and Google Drive is part
of File › Open, File › Save As and the title bar.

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

## Keeping up with upstream

```sh
git fetch upstream
git merge upstream/main
```

The test `no_community_chat_button_or_link_anywhere` fails if a merge brings a community button
back.
