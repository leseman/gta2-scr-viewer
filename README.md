# GTA2 SCR Viewer

A standalone, read-only desktop viewer for **Grand Theft Auto 2** mission
script (`.SCR`) files. It shows the script's base-pointer table, string table,
and a human-readable listing of every command decoded from the binary file.

The first supported test file is `Documents/GTA2/data/bil.scr`.

## Build and run

```sh
cargo build --release
cp target/release/gta-scr-viewer ./gta-scr-viewer
./gta-scr-viewer                       # opens the file picker
./gta-scr-viewer path/to/mission.scr   # loads a file at startup
```

Prebuilt binaries for macOS (arm64/x86_64), Linux, and Windows are published
with each GitHub Release (tag `v<version>` matching `Cargo.toml`); the file
in the project root during development is a local build and is git-ignored.

To print a decoded listing without opening the GUI:

```sh
./gta-scr-viewer --dump path/to/mission.scr
./gta-scr-viewer --decompile path/to/mission.scr
```

## Decompiled code view

A radio button above the text pane switches between the raw listing and a
decompiled, programming-style view. The first decompiler stage reconstructs
control flow from the binary command graph:

- `IF (cond) ... ELSE ... ENDIF`
- `WHILE (cond) ... ENDWHILE` and `WHILE_EXEC (...) ... ENDWHILE`
- `NOT (cond)`, and `AND` / `OR` condition chains

Generated variable names (assigned from declaration commands, e.g. `count1`,
`savecount95`, `gen4`, `chr3`; original source names are not stored in
`.SCR` files) and manual-style statement syntax for the
frequent command families (counter assignments/arithmetic, generator/door/
score calls, threat and objective setters, common boolean checks, basic
declarations/creations) were added in stages 2–3: raw `args[...]` fallbacks
dropped from 36.8% to zero across all 87 sample scripts — the 18 base
scripts plus the 69 smaller per-mission scripts, which the viewer also
opens. Function labels likewise get descriptive heuristic names where the
game mechanics make the role unambiguous (`krisgang_phone`,
`perform_save_game`, `launch_bil_ke1`, `mission_start`), falling back to
`functionN`. Opening a mission script automatically loads its sibling base
script (`data/<level>.scr`; CLI: `--base <path>`) so references to
base-script variables and strings resolve to names. The decompiled view is
syntax-coloured (keywords, commands, variables, values, comments in a dark
editor palette) and separates blocks with blank lines after `ENDIF`,
`ENDWHILE`, and function `RETURN`s. See
`PLAN-DECOMPILER.md` for the staged plan. The algorithm was developed from
the SCR command semantics in GTA2-RE / reG2 and validated against the sample
scripts in a GTA2 install (`bil.scr`, `ste.scr`, `wil.scr`, `mike1e.scr`,
`mike2e.scr`, `lorne2e.scr`); exec-heavy loops may still end with an
"unclosed block" warning comment, which is reported rather than hidden.

## What is shown

- **Base pointers:** the 6000-entry table of command offsets, with opcode names.
- **String table:** string IDs, zone/type, and text.
- **Commands:** each command's base-pointer index, opcode, decoded arguments,
  return value, next-command pointer, and raw bytes.

The decoder uses command layouts from GTA2-RE / reG2 (`ScriptThread.hpp` and
`ScriptManager.hpp`). Unknown or unusual commands fall back to a signed 16-bit
word dump, so no data is hidden.

## Format

A GTA2 `.SCR` file contains:

```text
u16 base_pointers[6000]  // offsets into script_data
u8  script_data[65536]
u16 string_table_size
u8  strings[5118]
```

Commands start with `SCR_CMD_HEADER { s16 cmd_this, u16 type, s16 cmd_next,
s16 return_value }`. `cmd_this` and `cmd_next` are indices into the base-pointer
table.

Per-mission scripts use a smaller container
(`u16 base_ptr_idx, u16 start_cmd, u32 data_len, u16 pointers[1536],
u8 script_data[data_len]`) designed to be copied into the base script's
tables at load time; the viewer parses them standalone with their combined
numbering preserved.

## Security

Run `cargo audit` to check dependencies for known vulnerabilities.

## License

MIT — see `LICENSE`.
