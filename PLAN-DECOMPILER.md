# Decompiler plan

Goal: show GTA2 `.SCR` mission scripts as programming-style source code, in
addition to the existing raw command listing.

## Stage 1 — control flow (done)

- Reconstruct `IF` / `ELSE`, `WHILE` / `WHILE_EXEC`, `NOT`, `AND` and `OR` from
  the command graph.
- Keep all other commands as the existing human-readable command text.
- Radio-button view switch above the text pane:
  - `Raw listing` — current base pointers, strings and commands.
  - `Decompiled code` — structured source-like view (`--decompile` on the CLI).
- Validate against `Documents/GTA2/data/bil.scr` (7 control blocks, incl. an
  `AND`/`NOT` chain inside a `WHILE`) and the other base scripts in a GTA2
  install: `ste.scr` (16 `ELSE`), `wil.scr` (9 `ELSE`, 7 `WHILE_EXEC`),
  `mike1e.scr`, `mike2e.scr`, `lorne2e.scr`. Known approximation: condition
  chains inside exec blocks can split into nested IFs; `mike2e.scr`/`wil.scr`
  report one unclosed block at the end.

The C++ project <https://github.com/DeusMaveriX/gta2-decompiler> is used only
as an algorithm reference. Its licence excludes commercial use, so the Rust
implementation is written independently and no source is copied.

## Stage 2 — expressions and variables

Give counters, variables and string IDs meaningful source names; emit official
scripting syntax for the remaining command families from `docs/Scripting
manual.docx`.

## Stage 3 — full command coverage

Decode all command layouts, including mission/thread boundaries and typed
declarations, then compare the output with the official scripting manual.
