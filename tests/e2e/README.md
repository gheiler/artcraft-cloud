# Headless browser checks

Not run in CI (they need the Crafting Apps installed and Chrome). They drive the real shell and apps
in headless Chrome with a software renderer.

```sh
npm install                 # puppeteer-core only; uses the system Chrome (CHROME=/path/to/chrome)
# server on 127.0.0.1:8090 with ARTCRAFT_DATA=data, admin / $ARTCRAFT_ADMIN_PASSWORD, apps installed,
# and hello.docx, Book1.xlsx, sample.jpg, sample.pdf, sample.dxf, Presentation1.deckcraft in admin's files
node ui-check.js            # drive, People on first open (regression), share dialog, new-file cards, docs
node features.js all        # in-app Open, picture picker, discard, GridCraft autosave, options, zips, new doc, dialogs
node features.js others     # in-app Open in DeckCraft and CADCraft; `pdf` for PdfCraft (Ctrl+O)
node settings.js            # Settings: light/dark, shell language (German), WordCraft opened in German under the
                            # Settings name with nothing stored (user jonas; E2E_USER / E2E_PASS to change)
```

Screenshots go to `shots/` (`OUT=` to change). A run passes when every line looks right and
`errors []` is printed: page errors, native `alert`/`confirm`/`prompt` dialogs and console errors
are collected there.

## mobile.js

The phone layout at 390 (dark and light) and 768 and the desktop at 1440: no sideways scroll on any
page, the drawer menu, one overflow menu per file row, icon-only app chips, compact app cards, the
add-person form and the sandbox isolation table. Same server as `ui-check.js`, plus a file named
`Meeting-notes.docx` and a second person. Screenshots go to `$OUT`; `ALL OK` ends a passing run.

## files.js

My files: drops of files and folders (real CDP drag events), the folder picker, upload progress and
cancel, selection, bulk star/move/delete, zip downloads and phone layout. Start an empty server (see
above), then `FIXTURES=/path/to/fixtures node files.js`: `fixtures/` holds `tree/` (`a.txt`, `sub/b.txt`,
`sub/deep/c.bin`, an empty `empty/`), `big.bin` (tens of MB), `one.txt` and `two.txt`.

## library.js

Recent, Starred, the trash page (30-day note, restore, delete forever, empty), the storage meter and a WebDAV
delete landing in the trash. Needs an empty drive for the user and `ARTCRAFT_TRASH_DAYS` unset; no fixtures.

## mail.js

Mail against a real Stalwart (see [docs/mail.md](../../docs/mail.md#testing-against-a-real-stalwart)):
the Mail page and its DNS records, a person created with a mailbox, unlink and delete, a password
change, and MailCraft opening the inbox through the JMAP proxy. Needs MailCraft installed
(`artcraft-cloud apps update mailcraft`), `jonas` with a mailbox, and `MAIL_URL`, `MAIL_ADMIN`,
`MAIL_PASS` unless the mail server is already connected. Screenshots go to `$OUT`.
