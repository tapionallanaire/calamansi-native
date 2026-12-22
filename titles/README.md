# Per-title code

`<TITLE ID>/overrides/<build>/*.c` are C functions compiled into a game in place of its own
(`recompiler/docs/overrides.md`). They are compiled into the app with the runtime, so a changed file makes
the games it goes into ask for a rebuild.

An override names an address, and every revision of a game has its functions elsewhere. The folder says
which build a file is made for, by the remaster version in that build's exheader (the `remaster_version` in
a built game's `manifest.json`; it is not the "Rev" in a dump's file name):

| folder | goes into |
|---|---|
| `cartridge-<N>` | the game file whose remaster version is N |
| `update-<N>` | the game built with the update whose remaster version is N |
| `cartridge` | any game file, never an update: only for files made before the version was written down |

A build with no folder gets no overrides. A file outside these folders fails the build of `ctr-runtime`.
Overrides may include the C library's headers and use libc, libm and libdl.
