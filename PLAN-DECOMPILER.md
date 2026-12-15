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

## Stage 2 — expressions, variables and statements (done)

Priority was chosen by frequency across the sample scripts (9,730 commands),
not command-by-command requests: the raw `args[]` fallback covered 36.8% of
listing lines before this stage.

- Generated variable names from declaration commands, resolved through
  pointer indices (`count1`, `savecount95`, `gen4`, `chr3`, `auto22`,
  `arrow5`, `p1`, `function3`, …). String-table names are used for gangs,
  zones and mission files (`LAUNCH_MISSION (bil_end.mis)`).
- Official-style syntax for the frequent families: counter declarations and
  assignments (`COUNTER count1 = 7`, `SET count1 = 42`, `++ count1`,
  `SET x = (a MOD b)`), generators/doors/scores (`SWITCH_GENERATOR`,
  `ADD_SCORE`, `FINISH_LEVEL (BONUS_1)`), threat/objective setters, common
  boolean checks (`HAS_CHARACTER_DIED(chr1)`,
  `LOCATE_CHARACTER_ANY_MEANS(...)`, `CHECK_SCORE_GREATER(p1, 4999999)`),
  basic declarations/creations, and a long tail of one-/two-parameter calls.
- Result measured on the 18 base scripts: raw `args[]` lines fell from 36.8%
  to 2.4% (`bil.scr` 3.2%), with control-block balance unchanged.

`CHANGE_BLOCK SIDE/LID/TYPE` followed (bitfield-packed info word), bringing
the measured raw share to 1.9%.

`LIGHT_DECSET2` (and the other light forms) plus `DO_EASY_PHONE_TEMPLATE` /
`DO_PHONE_TEMPLATE` followed, bringing the measured raw share to 1.5%.

`DECLARE_CARLIST`, `SET_DIR_OF_TVVAN`, and `SUPPRESS_MODEL` followed,
bringing the measured raw share to 1.3%.

The gang density ratio setters (`SET_CARDENSITY` … `SET_POLICEPED_RATIO`)
followed, bringing the measured raw share to 1.1%.

Conveyor decsets followed, bringing the measured raw share to 1.0%.

The mission-flag declarations followed (passed/secrets flags, totals,
finish score, gang mission/death-base flags), bringing the measured raw
share to 0.4% (37 of 9,232 lines).

Door declares (single + double), `PERFORM_SAVE_GAME`/`SAVE_GAME`,
`SET_DEATHARREST_STATE`, level-end arrows, the `STORE_*` getters,
`REMOVE_WEAPONS`, and `SET_CHAR_SHOOTING_SKILL` followed; the crane/station/char/bonus/lock pairs closed the tail.
Measured raw share across the 18 sample base scripts: **0 of 9,232 lines**.

## Stage 3 — full command coverage (done for base scripts)

All command families occurring in the 18 sample base scripts now decode to
named syntax (0 raw fallback lines). Remaining possible work:

- Mission scripts: done — the smaller per-mission `.scr` files open
  standalone (combined pointer numbering preserved), and opening one also
  loads its sibling base script (`data/<level>.scr`, or `--base <path>` on
  the CLI) so base-script variables and strings resolve to names. Remaining
  numeric references in sample output: 165 `IF_JUMP` jump targets on
  unassigned exec-loop links.
- Enum names for object/sound model IDs (done since: `OBJ_DATA`,
  `CREATE_OBJ`, generator and parked-car declarations, and sound
  declarations now print model names such as `GREEN_PHONE`, `BIN`,
  `POWER_PLANT`).
- Rare opcodes that never occur in the sample scripts (e.g. `FOR_LOOP`,
  `DO_WHILE`) still fall back to the compact summary. Thread declares
  (1–5) now render their `THREAD_WAIT_FOR_*` forms, leaving only 3
  `jump=#…` targets on unassigned exec-loop `IF_JUMP` links (lorne) as
  numeric references in the sample output.
