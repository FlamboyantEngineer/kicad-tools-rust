# A running KiCad

The module `ipc` needs the feature `ipc` and a native target. It adds no dependency. It talks to KiCad with `live::Client`, which that feature
has too, with KiCad's messages and the commands for libraries ([LIVE.md](LIVE.md)). `prepare` finds every KiCad itself; `prepare_with` takes
the clients that a program has.
On Windows 11, `prepare` found two KiCad 11.0.0-rc1 API servers on editor-style pipes and ignored
a private `live::Server`. The unsaved-edit and reload tests use a stand-in for the library editor.

## KT-IPC-1 Order

- **1.1** Call `prepare` before changing a library, write the files, then call `Prepared::reload`. `ipc` does not write files.

## KT-IPC-2 Finding KiCad

- **2.1** KiCad names its own socket in `KICAD_API_SOCKET` for the plugins it starts. When that is set and not empty, its socket comes first
  and the others follow, each once. The others are `api*.sock` directly in the temporary
  folder's `kicad` directory (`/tmp/kicad` on macOS), on Linux also in `/tmp/kicad` and in the Flatpak's. On Windows, open the named pipe
  `\\.\pipe\<socket path>`. Skip subdirectories.
- **2.2** A socket that is missing, refuses, or belongs to another user is skipped.
- **2.3** Running programs of this user named `kicad`, `eeschema` or `pcbnew` are counted, on Windows those of the same session. When more run than answer, the result is `IpcError::NoApi`.
- **2.4** When no KiCad runs, `prepare` succeeds and `reload` does nothing.

## KT-IPC-3 What prepare checks

- **3.1** A KiCad older than 11 gives `TooOld` with its version.
- **3.2** The global and project tables are searched for the library. A location with a variable KiCad did not expand matches when the
  rest of the path does. When only the file name matches, the library is checked and loaded again too, but it does not count
  as listed.
- **3.3** An item of the library open in an editor with unsaved changes gives `Unsaved`; one whose state KiCad does not tell gives
  `Unknown`. Both name the item.

## KT-IPC-4 Reload

- **4.1** `reload` asks KiCad to load the library again in every table that lists it. KiCad loads in the background, so the change shows a
  moment later.
- **4.2** `kicad_lists_it` is true when KiCad runs and every instance lists the library for certain. Otherwise the project has to be opened
  again to show it.
- **4.3** KiCad has no command to change its library tables. A new library is listed with `library::put_table_row`.

## KT-IPC-5 Connection

- **5.1** Messages are Protocol Buffers over NNG's request and reply protocol. An answer may take 5 seconds and have 64 MiB. After a failure
  the connection is closed and not used again. A named pipe on Windows cannot be closed while it waits; after 8 of them a command
  fails until KiCad answers. An answer over the limit is an error that names its size.
- **5.2** Any other refusal or a broken connection gives `Failed` with the error of the client as its source.
- **5.3** A KiCad that is busy is asked again as in KT-LIVE-2.2.
