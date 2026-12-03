# My files: uploads, selection and zip downloads

## Uploading

- Drop files or folders anywhere on the *My files* window. A drop overlay names the folder that
  receives them. Dropped folders keep their structure, empty folders included.
- **Upload** picks files, **Upload folder** picks a folder (`webkitdirectory`).
- A name that is already taken is never overwritten: the new file becomes `name (1).ext`.
- Uploads run three at a time with the browser's `XMLHttpRequest`, so the *Transfers* panel shows
  progress per file and overall, and a transfer can be cancelled (a cancelled file leaves nothing
  behind: the server writes to a partial file and renames it when the body is complete). The page
  warns before it is closed while an upload runs.
- Server side, `POST /api/files/upload?path=<folder>&parents=1` creates the missing parent folders
  (`mkdir_p`, safe when several files of one folder arrive at once). `POST /api/files/mkdir?parents=1`
  is idempotent. `ARTCRAFT_MAX_UPLOAD_MB` still limits one file.

## Selecting

- Every row has a tick box; shift-click ticks a range; the box in the header ticks everything in the
  folder (a dash means some). Ctrl/Cmd+A selects all, Escape clears (outside text fields).
- The bulk bar offers **Download**, **Star**/**Unstar**, **Move** and **Delete** (to the trash).
  `POST /api/files/bulk` `{op: trash|move|star|unstar, paths, to_dir?}` does each item on its own
  and returns `{done, failed: [{path, error}]}`, so one bad item never stops the rest.
- Stars are one flag per path (`file_stars`). They follow renames and moves (including WebDAV) and
  are dropped when the item goes to the trash.

## Downloading

- One file downloads as itself. A folder, or several items, downloads as a zip:
  `GET /api/files/zip?path=<folder>&name=<a>&name=<b>` (no `name` zips the whole folder);
  `&info=1` returns the counts and sizes instead.
- The zip is streamed. A worker thread walks the tree, deflates each file (already compressed
  types such as jpg, mp4 and zip are stored) and sends 64 KiB chunks through a channel of four, so the
  server holds a few hundred KiB per download whatever the size. A client that goes away stops
  the worker at the next chunk. Three zips run at a time (a fourth gets 429), up to 100,000 entries.
  The writer is hand-made (data descriptors, so nothing is buffered to learn a size or CRC) and
  switches to zip64 for large archives. Symlinks and in-flight partial uploads are left out.
- The browser collects the stream with `fetch` to show progress, up to 256 MB; bigger downloads are
  handed to the browser as a plain link so they never sit in page memory (its own download list
  then shows the progress).

## Tests

`cargo test -p artcraft-cloud-server` covers folder uploads, parallel uploads into one new folder,
bulk actions, stars, per-user isolation and the streamed zip (round trip, zip64, cancelled client).
`tests/e2e/files.js` drives the real shell in Chrome (see its header for the fixtures).
