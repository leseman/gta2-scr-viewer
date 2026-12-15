//! Best-effort decompiler for GTA2 `.SCR` scripts.
//!
//! Stage 1 reconstructs control flow (`IF`, `ELSE`, `WHILE`, `WHILE_EXEC`,
//! `NOT`, `AND`, `OR`) from the binary command graph. Stage 2 adds generated
//! variable names (variable names are not stored in the file; they are
//! assigned from declaration commands and resolved through pointer indices,
//! e.g. `count1`, `gen2`, `chr3`) and statement/expression syntax for the
//! most frequent command families (counter assignments and arithmetic,
//! generator/door/score calls, character objectives, common boolean checks,
//! and basic declarations/creations). Everything else falls back to the
//! shared compact command formatter with named `#index` references
//! substituted.
//!
//! How the compiler lays out control flow (verified against the sample
//! scripts in a GTA2 install):
//!
//! - A condition chain is one or more boolean commands. Each boolean's
//!   `cmd_next` points to a `NOT` (optional) and then to an `IF_JUMP`.
//! - An `IF_JUMP` with `return_value == 0` and `is_or == 0` is a terminator:
//!   when the condition is false it jumps to `else_endif_pointer`, otherwise
//!   execution falls through via `cmd_next` to the body.
//! - An `IF_JUMP` with `return_value == 1` is an `AND` link (jump when false)
//!   or, with `is_or == 1`, an `OR` link (jump when true). Its target is the
//!   terminator (or, inside `WHILE_EXEC` loops, the loop-back `GOTO`).
//! - `ELSE`: a terminator whose jump target lies *before* it in pointer
//!   order. The THEN block sits between the condition and that target, the
//!   ELSE block between the target and the terminator.
//! - `WHILE`: a terminator followed (three pointers later, after two null
//!   slots) by a `GOTO` whose argument is the terminator and whose
//!   `cmd_next` is the first condition. `WHILE_EXEC` is the same shape inside
//!   an exec block, where the condition commands carry `return_value == 1`.
//! - Inside exec blocks the `IF_JUMP` link/terminator distinction blurs, so
//!   an `IF_JUMP` whose jump target is not another `IF_JUMP` is treated as a
//!   terminator for its own single-condition IF. This mirrors the reference
//!   decompiler's heuristic and keeps indentation balanced, at the cost of
//!   occasionally splitting a `WHILE_EXEC` condition chain.
use crate::decode::command_summary;
use crate::model_names::{object_name, sound_name};
use crate::scr::{fmt_fix, read_fix16, read_i16, read_i32, read_u16, read_u8, Command, ScrFile};
use std::collections::{HashMap, HashSet};

const T_FUNCTION: u16 = 67;
const T_RETURN: u16 = 68;
const T_NOT: u16 = 71;
const T_GOTO: u16 = 77;
const T_IF_JUMP: u16 = 98;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    And,
    Or,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Op::And => "AND",
            Op::Or => "OR",
        }
    }
}

struct AtomInfo {
    negated: bool,
    jump: i16,
    nots: Vec<i16>,
}

struct ChainElem {
    atom: i16,
    negated: bool,
    link: i16,
    /// Operator of this element's following `IF_JUMP` link: connects this
    /// element to the next one in the chain.
    op: Op,
}

fn if_jump_or(cmd: &Command) -> u8 {
    read_u8(&cmd.bytes, 0x08).unwrap_or(0)
}

fn if_jump_target(cmd: &Command) -> i16 {
    read_u16(&cmd.bytes, 0x0A).map(|v| v as i16).unwrap_or(-1)
}

fn goto_arg(cmd: &Command) -> i16 {
    read_u16(&cmd.bytes, 0x08).map(|v| v as i16).unwrap_or(-1)
}

/// Plain terminator: falls/jumps exactly as `IF (cond) ... ENDIF` compiles.
fn is_plain_terminator(cmd: &Command) -> bool {
    cmd.cmd_type == T_IF_JUMP && cmd.return_value == 0 && if_jump_or(cmd) == 0
}

/// Index of the loop-back `GOTO` belonging to terminator `term`, if any:
/// two null pointers sit between the terminator and the `GOTO`.
fn while_goto(by_index: &HashMap<i16, &Command>, term: i16) -> Option<i16> {
    let goto = by_index.get(&(term + 3))?;
    if goto.cmd_type == T_GOTO && goto_arg(goto) == term {
        Some(term + 3)
    } else {
        None
    }
}

struct Names {
    vars: HashMap<i16, String>,
    funcs: HashMap<i16, String>,
}

impl Names {
    fn var(&self, idx: i16) -> String {
        self.vars
            .get(&idx)
            .cloned()
            .unwrap_or_else(|| format!("#{idx}"))
    }

    fn func(&self, idx: i16) -> String {
        self.funcs
            .get(&idx)
            .cloned()
            .unwrap_or_else(|| format!("#{idx}"))
    }
}

fn decl_prefix(typ: u16) -> Option<&'static str> {
    Some(match typ {
        5 => "p",
        6..=8 => "chr",
        9..=13 | 425..=428 => "auto",
        14..=20 => "obj",
        21 | 22 => "count",
        23 => "arrow",
        24 => "thread",
        25..=27 => "conv",
        28..=32 => "gen",
        33..=35 => "des",
        36..=39 => "crane",
        40 => "crusher",
        210..=214 => "trigger",
        217 | 218 | 302 => "light",
        233 => "timer",
        275 | 276 => "savecount",
        287 => "radio",
        326 | 327 => "sound",
        375..=380 => "door",
        401 => "bonus",
        413 => "onscreen",
        _ => return None,
    })
}

fn build_names(scr: &ScrFile, ordered: &[&Command]) -> Names {
    // Seed with names from a merged base script (mission viewing), and
    // continue each prefix's numbering after the highest base number.
    let mut names = Names {
        vars: scr.external_vars.clone(),
        funcs: scr.external_funcs.clone(),
    };
    let mut counters: HashMap<&'static str, usize> = HashMap::new();
    for name in names.vars.values() {
        let split = name
            .rfind(|c: char| !c.is_ascii_digit())
            .map(|i| i + 1)
            .unwrap_or(0);
        if let Ok(n) = name[split..].parse::<usize>() {
            if let Some(prefix) = PREFIXES.iter().find(|p| **p == &name[..split]) {
                let entry = counters.entry(prefix).or_insert(0);
                *entry = (*entry).max(n);
            }
        }
    }
    let mut func_count = names
        .funcs
        .values()
        .filter_map(|n| n.strip_prefix("function"))
        .filter_map(|s| s.parse::<usize>().ok())
        .max()
        .unwrap_or(0);
    for cmd in ordered {
        if let Some(prefix) = decl_prefix(cmd.cmd_type) {
            let n = counters.entry(prefix).or_insert(0);
            *n += 1;
            names
                .vars
                .entry(cmd.cmd_this)
                .or_insert_with(|| format!("{prefix}{n}"));
        }
        if cmd.cmd_type == T_FUNCTION {
            func_count += 1;
            names
                .funcs
                .entry(cmd.cmd_this)
                .or_insert_with(|| format!("function{func_count}"));
        }
    }
    heuristic_function_names(scr, ordered, &mut names);
    names
}

/// Original source names are not stored in `.SCR` files (only pointer
/// indices survive compilation), so functions start out as `functionN`.
/// Where the game mechanics make a function's role unambiguous — the
/// thread trigger that launches it, or distinctive commands in its body
/// (perform-save-game, phone templates, mission launches, bonus starts) —
/// replace the generic name with a descriptive one. Ambiguous functions
/// keep `functionN`. Duplicate descriptive names get a numeric suffix.
fn heuristic_function_names(scr: &ScrFile, ordered: &[&Command], names: &mut Names) {
    fn sanitize(raw: &str) -> String {
        let cleaned: String = raw
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        cleaned.trim_matches('_').to_string()
    }

    let mut trigger_of: HashMap<i16, u16> = HashMap::new();
    for cmd in ordered {
        if matches!(cmd.cmd_type, 210..=214 | 434) {
            let func = idx_at(cmd, 0x0E);
            if func >= 0 {
                trigger_of.entry(func).or_insert(cmd.cmd_type);
            }
        }
    }

    let func_positions: Vec<usize> = ordered
        .iter()
        .enumerate()
        .filter(|(_, c)| c.cmd_type == T_FUNCTION)
        .map(|(i, _)| i)
        .collect();
    let mut used: HashMap<String, usize> = HashMap::new();
    for (fi, &pos) in func_positions.iter().enumerate() {
        let func_idx = ordered[pos].cmd_this;
        let end = func_positions.get(fi + 1).copied().unwrap_or(ordered.len());
        let body = &ordered[pos + 1..end];
        let find = |pred: &dyn Fn(u16) -> bool| body.iter().find(|c| pred(c.cmd_type));

        let candidate: Option<String> = if find(&|t| t == 438).is_some() {
            Some("perform_save_game".to_string())
        } else if let Some(phone) = find(&|t| matches!(t, 263 | 329)) {
            let gang = string_ref(scr, idx_at(phone, 0x18));
            let gang = sanitize(&gang);
            if gang.is_empty() || gang.starts_with('#') {
                Some("phone_template".to_string())
            } else {
                Some(format!("{gang}_phone"))
            }
        } else if let Some(launch) = find(&|t| t == 274) {
            let mission = string_ref(scr, idx_at(launch, 0x08));
            let stem = mission
                .rsplit_once('.')
                .map(|(s, _)| s)
                .unwrap_or(&mission)
                .to_string();
            let stem = sanitize(&stem);
            if stem.is_empty() || stem.starts_with('#') {
                None
            } else {
                Some(format!("launch_{stem}"))
            }
        } else if let Some(bonus) = find(&|t| (288..=291).contains(&t)) {
            Some(format!("start_{}", names.var(idx_at(bonus, 0x18))))
        } else if let Some(trigger_type) = trigger_of.get(&func_idx) {
            Some(
                match trigger_type {
                    213 => "answer_phone",
                    211 => "char_in_car",
                    212 => "char_in_block",
                    214 => "char_in_area",
                    434 => "char_in_area_any_means",
                    _ => "thread_trigger",
                }
                .to_string(),
            )
        } else if find(&|t| t == 319).is_some() {
            Some("finish_level".to_string())
        } else if find(&|t| t == 272).is_some() {
            Some("mission_start".to_string())
        } else {
            None
        };

        if let Some(candidate) = candidate {
            let count = used.entry(candidate.clone()).or_insert(0);
            *count += 1;
            let name = if *count == 1 {
                candidate
            } else {
                format!("{candidate}{count}")
            };
            names.funcs.insert(func_idx, name);
        }
    }
}

const PREFIXES: &[&str] = &[
    "p",
    "chr",
    "auto",
    "obj",
    "count",
    "savecount",
    "arrow",
    "thread",
    "conv",
    "gen",
    "des",
    "crane",
    "crusher",
    "trigger",
    "light",
    "timer",
    "radio",
    "sound",
    "door",
    "bonus",
    "onscreen",
];

/// Merge a base script's generated names (and string table, when the
/// mission has none) into a mission script so references to base-script
/// declarations resolve to names instead of `#index`.
pub fn merge_base_names(scr: &mut ScrFile, base: &ScrFile) {
    let mut base_ordered: Vec<&Command> = base.commands.iter().collect();
    base_ordered.sort_by_key(|c| c.cmd_this);
    let base_names = build_names(base, &base_ordered);
    scr.external_vars = base_names.vars;
    scr.external_funcs = base_names.funcs;
    if scr.strings.is_empty() {
        scr.strings = base.strings.clone();
    }
}

fn idx_at(cmd: &Command, off: usize) -> i16 {
    read_u16(&cmd.bytes, off).map(|v| v as i16).unwrap_or(-1)
}

fn val16(cmd: &Command, off: usize) -> i16 {
    read_i16(&cmd.bytes, off).unwrap_or(0)
}

fn val32(cmd: &Command, off: usize) -> i32 {
    read_i32(&cmd.bytes, off).unwrap_or(0)
}

fn fix_at(cmd: &Command, off: usize) -> String {
    read_fix16(&cmd.bytes, off)
        .map(fmt_fix)
        .unwrap_or_else(|| "?".to_string())
}

fn pos3(cmd: &Command, off: usize) -> String {
    format!(
        "{}, {}, {}",
        fix_at(cmd, off),
        fix_at(cmd, off + 4),
        fix_at(cmd, off + 8)
    )
}

/// Rectangle argument of ONE_VAR_RECT commands: centre pos + size, flattened
/// the way the manual writes `LOCATE_CHARACTER_ANY_MEANS (char, X, Y, Z, W, H)`.
fn rect_args(cmd: &Command) -> String {
    format!(
        "{}, {}, {}, {}, {}",
        fix_at(cmd, 0x0C),
        fix_at(cmd, 0x10),
        fix_at(cmd, 0x14),
        fix_at(cmd, 0x18),
        fix_at(cmd, 0x1C)
    )
}

fn uc_pos3(cmd: &Command, off: usize) -> String {
    format!(
        "{}, {}, {}",
        read_u8(&cmd.bytes, off).unwrap_or(0),
        read_u8(&cmd.bytes, off + 1).unwrap_or(0),
        read_u8(&cmd.bytes, off + 2).unwrap_or(0)
    )
}

fn flag_name(bit: u16, yes: &'static str, no: &'static str) -> &'static str {
    if bit == 0 {
        no
    } else {
        yes
    }
}

fn rot_name(info: u16) -> u16 {
    [0, 90, 180, 270][((info >> 14) & 3) as usize]
}

/// Light radius with the compiler quirk the reference decompiler documents:
/// a stored radius of 8.0 or more actually means slightly under 8.0.
fn light_radius(cmd: &Command) -> String {
    let raw = val32(cmd, 0x1C);
    let adjusted = if raw >= 131000 { raw - 164 } else { raw };
    fmt_fix(adjusted as f32 / 16384.0)
}

/// Colour stored as BGR bytes; rendered as (R, G, B) like the manual.
fn light_colour(cmd: &Command) -> String {
    format!(
        "{}, {}, {}",
        read_u8(&cmd.bytes, 0x1A).unwrap_or(0),
        read_u8(&cmd.bytes, 0x19).unwrap_or(0),
        read_u8(&cmd.bytes, 0x18).unwrap_or(0)
    )
}

fn face_name(idx: u8) -> String {
    match idx {
        1 => "LEFT".to_string(),
        2 => "RIGHT".to_string(),
        3 => "TOP".to_string(),
        4 => "BOTTOM".to_string(),
        5 => "LID".to_string(),
        other => other.to_string(),
    }
}

fn door_open_name(idx: u8) -> String {
    match idx {
        0 => "ANY_PLAYER".to_string(),
        1 => "ANY_CAR".to_string(),
        2 => "ONE_CAR".to_string(),
        3 => "ONE_MODEL".to_string(),
        4 => "ONE_CHAR_ON_FOOT".to_string(),
        5 => "NONE".to_string(),
        6 => "ANY_PLAYER_ONE_CAR".to_string(),
        other => other.to_string(),
    }
}

fn door_close_name(idx: u8) -> String {
    match idx {
        0 => "CLOSE_NEVER".to_string(),
        1 => "CLOSE_TIME_DELAY".to_string(),
        2 => "CLOSE_WHEN_CLEAR".to_string(),
        3 => "CLOSE_WHEN_OPEN_RULE_FAILS".to_string(),
        other => other.to_string(),
    }
}

fn onoff16(cmd: &Command, off: usize) -> String {
    match idx_at(cmd, off) {
        0 => "OFF".to_string(),
        1 => "ON".to_string(),
        other => other.to_string(),
    }
}

fn crane_home(cmd: &Command, names: &Names) -> String {
    let home = idx_at(cmd, 0x0C);
    if home == 0 {
        "NO_HOMECRANE".to_string()
    } else {
        names.var(home)
    }
}

fn string_ref(scr: &ScrFile, idx: i16) -> String {
    scr.strings
        .iter()
        .find(|s| s.str_id == idx && !s.text.is_empty())
        .map(|s| s.text.clone())
        .unwrap_or_else(|| format!("#{idx}"))
}

const CARS: [&str; 87] = [
    "ALFA",
    "ALLARD",
    "AMDB4",
    "APC",
    "BANKVAN",
    "BMW",
    "BOXCAR",
    "BOXTRUCK",
    "BUG",
    "CAR9",
    "BUICK",
    "BUS",
    "COPCAR",
    "DART",
    "EDSEL",
    "CAR15",
    "FIAT",
    "FIRETRUK",
    "GRAHAM",
    "GT24640",
    "CAR20",
    "GTRUCK",
    "GUNJEEP",
    "HOTDOG",
    "HOTDOG_D1",
    "HOTDOG_D2",
    "HOTDOG_D3",
    "ICECREAM",
    "ISETLIMO",
    "ISETTA",
    "JEEP",
    "JEFFREY",
    "LIMO",
    "LIMO2",
    "MEDICAR",
    "MERC",
    "MESSER",
    "MIURA",
    "MONSTER",
    "MORGAN",
    "MORRIS",
    "PICKUP",
    "RTYPE",
    "CAR43",
    "SPIDER",
    "SPRITE",
    "STINGRAY",
    "STRATOS",
    "STRATOSB",
    "STRIPETB",
    "STYPE",
    "STYPECAB",
    "SWATVAN",
    "T2000GT",
    "TANK",
    "TANKER",
    "TAXI",
    "TBIRD",
    "TOWTRUCK",
    "TRAIN",
    "TRAINCAB",
    "TRAINFB",
    "TRANCEAM",
    "TRUKCAB1",
    "TRUKCAB2",
    "TRUKCONT",
    "TRUKTRNS",
    "TVVAN",
    "VAN",
    "VESPA",
    "VTYPE",
    "WBTWIN",
    "WRECK0",
    "WRECK1",
    "WRECK2",
    "WRECK3",
    "WRECK4",
    "WRECK5",
    "WRECK6",
    "WRECK7",
    "WRECK8",
    "WRECK9",
    "XK120",
    "ZCX5",
    "EDSELFBI",
    "HOTDOG_D4",
    "KRSNABUS",
];

fn car_name(idx: i16) -> String {
    if idx >= 0 {
        if let Some(name) = CARS.get(idx as usize) {
            return name.to_string();
        }
    }
    idx.to_string()
}

fn occupation_name(idx: i16) -> String {
    let name = match idx {
        0 => "PLAYER",
        3 => "DUMMY",
        5 => "DRIVER",
        14 => "PSYCHO",
        15 => "MUGGER",
        16 => "CARTHIEF",
        17 => "BANK_ROBBER",
        18 => "CRIMINAL",
        22 => "ELVIS",
        24 => "POLICE",
        25 => "SWAT",
        26 => "FBI",
        27 => "ARMY",
        28 => "GUARD",
        32 => "GUARD_AGAINST_PLAYER",
        33 => "CRIMINAL_TYPE1",
        34 => "CRIMINAL_TYPE2",
        35 => "SPECIAL_GROUP_MEMBER",
        36 => "TANK_DRIVER",
        38 => "FIREMAN",
        39 => "ROAD_BLOCK_TANK_MAN",
        41 => "DRONE",
        43 => "STAND_STILL_BLOKE",
        44 => "ELVIS_LEADER",
        45 => "REFUGEES",
        46 => "ANY_LAW_ENFORCEMENT",
        47 => "ANY_EMERGENCY_SERVICE_MAN",
        48 => "ANY_GANG_MEMBER",
        49 => "ANY_ELVIS",
        51 => "NO_OCCUPATION",
        _ => return idx.to_string(),
    };
    name.to_string()
}

fn objective_name(idx: i16) -> String {
    let name = match idx {
        0 => "NO_OBJ",
        1 => "FLEE_ON_FOOT_TILL_SAFE",
        2 => "FLEE_CHAR_ON_FOOT_TILL_SAFE",
        3 => "FLEE_CHAR_ON_FOOT_ALWAYS",
        12 => "GOTO_AREA_ON_FOOT",
        14 => "GOTO_AREA_IN_CAR",
        16 => "GOTO_CHAR_ON_FOOT",
        19 => "KILL_CHAR_ANY_MEANS",
        20 => "KILL_CHAR_ON_FOOT",
        24 => "GUARD_SPOT",
        25 => "GUARD_AREA",
        26 => "WAIT_ON_FOOT",
        27 => "WAIT_IN_CAR",
        35 => "ENTER_CAR_AS_DRIVER",
        36 => "LEAVE_CAR",
        55 => "FOLLOW_CAR_IN_CAR",
        56 => "FOLLOW_CAR_ON_FOOT_WITH_OFFSET",
        57 => "FIRE_AT_OBJECT_FROM_VEHICLE",
        58 => "DESTROY_OBJECT",
        59 => "DESTROY_CAR",
        _ => return idx.to_string(),
    };
    name.to_string()
}

fn weapon_name(idx: i16) -> String {
    let name = match idx {
        0 => "PISTOL",
        1 => "MACHINE_GUN",
        2 => "ROCKET_LAUNCHER",
        3 => "ELECTRO_GUN",
        4 => "MOLOTOV",
        5 => "GRENADE",
        6 => "SHOTGUN",
        7 => "ELECTRO_BATON",
        8 => "FLAME_THROWER",
        9 => "SILENCED_MACHINE_GUN",
        10 => "DUAL_PISTOL",
        15 => "CAR_BOMB",
        16 => "CAR_OIL",
        17 => "CAR_MINE",
        18 => "CAR_MACHINE_GUN",
        19 => "TANK_GUN",
        20 => "WATER_CANNON",
        21 => "CAR_FLAMETHROWER",
        22 => "JEEP_GUN",
        23 => "CAR_BOMB_INSTANT",
        28 => "NO_WEAPON",
        _ => return idx.to_string(),
    };
    name.to_string()
}

fn accuracy_name(idx: i16) -> String {
    match idx {
        0 => "CRAP_SHOT".to_string(),
        1 => "NORMAL_SHOT".to_string(),
        2 => "CRACK_SHOT".to_string(),
        other => other.to_string(),
    }
}

fn threat_search_name(idx: i16) -> String {
    let name = match idx {
        0 => "NO_THREATS",
        1 => "LINE_OF_SIGHT",
        2 => "AREA",
        3 => "AREA_PLAYER_THREAT_ONLY",
        4 => "LINE_OF_SIGHT_PLAYER_THREAT_ONLY",
        5 => "AREA_PLAYER_ONLY",
        6 => "LINE_OF_SIGHT_PLAYER_ONLY",
        _ => return idx.to_string(),
    };
    name.to_string()
}

fn killed_by_name(idx: i16) -> String {
    let name = match idx {
        0 => "NOT_DAMAGED",
        1 => "BY_VEHICLE",
        2 => "BY_TRAIN_TRACKS",
        3 => "BY_OWN_VEHICLE",
        4 => "BY_EXPLOSION",
        5 => "BY_DROWNING",
        6 => "BY_POLICE",
        7 => "BY_DUMMY_CAR",
        8 => "BY_PUBLIC_TRANSPORT",
        9 => "BY_UNKNOWN_WEAPON",
        10 => "BY_PUNCH",
        11 => "BY_GUN",
        12 => "BY_CAR_BOMB",
        13 => "BY_FIRE",
        14 => "BY_FLAMETHROWER",
        15 => "BY_GRENADE",
        16 => "BY_MOLOTOV",
        17 => "BY_ROCKET_LAUNCHER",
        18 => "BY_ELECTRO_WEAPON",
        19 => "BY_SHOTGUN",
        20 => "BY_WATER_CANNON",
        21 => "BY_CAR_MINE",
        22 => "BY_ANY_FOOT_WEAPON",
        23 => "BY_ANY_WEAPON",
        _ => return idx.to_string(),
    };
    name.to_string()
}

fn lock_name(idx: i16) -> String {
    let name = match idx {
        0 => "NO_LOCK",
        1 => "LOCKED",
        2 => "LOCKOUT_THIEF",
        3 => "UNLOCKED",
        4 => "LOCKED_PERMANENTLY",
        5 => "LOCKOUT_PLAYER",
        _ => return idx.to_string(),
    };
    name.to_string()
}

/// Trailing field of INT/STR object variants: for STR (shop) variants the
/// value selects a shop type, otherwise it is a remap integer.
fn shop_value(cmd: &Command, is_str_variant: bool) -> String {
    let value = val16(cmd, 0x1C);
    if is_str_variant {
        match value {
            250 => "MACHINEGUN_SHOP".to_string(),
            251 => "OILSLICK_SHOP".to_string(),
            252 => "MINES_SHOP".to_string(),
            254 => "BOMB_SHOP".to_string(),
            other => other.to_string(),
        }
    } else {
        value.to_string()
    }
}

fn play_name(idx: u8) -> String {
    match idx {
        0 => "PLAY_FOREVER".to_string(),
        1 => "PLAY_INSTANT".to_string(),
        other => other.to_string(),
    }
}

fn threat_reaction_name(idx: i16) -> String {
    let name = match idx {
        0 => "NO_REACTION",
        1 => "REACT_AS_EMERGENCY",
        2 => "REACT_AS_NORMAL",
        3 => "RUN_AWAY",
        _ => return idx.to_string(),
    };
    name.to_string()
}

fn bonus_name(idx: i16) -> String {
    let name = match idx {
        0 => "NO_BONUS",
        1 => "BONUS_1",
        2 => "BONUS_2",
        3 => "BONUS_3",
        _ => return idx.to_string(),
    };
    name.to_string()
}

/// Replace `#<idx>` tokens with generated variable names where known.
fn replace_named_refs(text: &str, names: &Names) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '#' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > start {
                let digits: String = chars[start..j].iter().collect();
                if let Ok(n) = digits.parse::<i16>() {
                    if let Some(name) = names.vars.get(&n) {
                        out.push_str(name);
                        i = j;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn comparison_text(cmd: &Command, names: &Names) -> Option<String> {
    let op = match cmd.cmd_type {
        86 | 87 => "<",
        88 | 89 => "<=",
        90 | 91 => ">",
        92 | 93 => ">=",
        94 | 95 => "=",
        _ => return None,
    };
    let rhs = if cmd.cmd_type % 2 == 1 {
        names.var(idx_at(cmd, 0x0A))
    } else {
        val16(cmd, 0x0A).to_string()
    };
    Some(format!("{} {op} {rhs}", names.var(idx_at(cmd, 0x08))))
}

/// Boolean checks in manual syntax (also used for condition atoms).
fn bool_text(scr: &ScrFile, cmd: &Command, names: &Names) -> Option<String> {
    let n1 = || names.var(idx_at(cmd, 0x08));
    let n2 = || names.var(idx_at(cmd, 0x0A));
    let v2 = || idx_at(cmd, 0x0A);
    let text = match cmd.cmd_type {
        261 => "HAS_PARK_FINISHED()".to_string(),
        300 => "HAS_MODELCHECK_HAPPENED()".to_string(),
        325 => "IS_BRIEF_ONSCREEN()".to_string(),
        443 => "CHECK_DEATHARREST_EXECUTED()".to_string(),
        121 => format!("IS_CHARACTER_IN_CAR({}, {})", n1(), n2()),
        122 => format!("IS_CHARACTER_IN_MODEL({}, {})", n1(), car_name(v2())),
        123 => format!("IS_CHARACTER_IN_ANY_CAR({})", n1()),
        124 => format!("IS_CHARACTER_STOPPED({})", n1()),
        125 => format!("IS_CHAR_STUNNED({})", n1()),
        126 => format!("CHECK_CHARACTER_HEALTH({}, {})", n1(), val16(cmd, 0x0A)),
        127 => format!("HAS_CHARACTER_DIED({})", n1()),
        129 => format!("CHECK_CAR_DAMAGE_LEVEL({}, {})", n1(), val16(cmd, 0x0A)),
        130 => format!("CHECK_CAR_HAS_DRIVER({})", n1()),
        134 => format!("IS_CHAR_OBJECTIVE_PASSED({})", n1()),
        135 => format!("IS_CHAR_OBJECTIVE_FAILED({})", n1()),
        139 => format!("IS_CAR_IN_BLOCK({}, {})", n1(), pos3(cmd, 0x0C)),
        145 => format!("LOCATE_CHARACTER_ANY_MEANS({}, {})", n1(), rect_args(cmd)),
        146 => format!("LOCATE_CHARACTER_ON_FOOT({}, {})", n1(), rect_args(cmd)),
        147 => format!("LOCATE_CHARACTER_BY_CAR({}, {})", n1(), rect_args(cmd)),
        148 => format!(
            "LOCATE_STOPPED_CHARACTER_ANY_MEANS({}, {})",
            n1(),
            rect_args(cmd)
        ),
        149 => format!(
            "LOCATE_STOPPED_CHARACTER_ON_FOOT({}, {})",
            n1(),
            rect_args(cmd)
        ),
        150 => format!(
            "LOCATE_STOPPED_CHARACTER_BY_CAR({}, {})",
            n1(),
            rect_args(cmd)
        ),
        154 => format!("IS_CAR_WRECKED({})", n1()),
        157 => format!("CHECK_CAR_MODEL({}, {})", n1(), car_name(v2())),
        158 => format!("CHECK_CAR_REMAP({}, {})", n1(), val16(cmd, 0x0A)),
        159 => format!(
            "CHECK_CAR_MODEL_AND_REMAP({}, {}, {})",
            n1(),
            car_name(v2()),
            val16(cmd, 0x0C)
        ),
        160 => format!("IS_ITEM_ONSCREEN({})", n1()),
        162 => format!("DELAY({})", v2()),
        165 => format!("IS_CHAR_FIRING_ONSCREEN({})", n1()),
        176 => format!("IS_CHAR_FIRING_IN_AREA({}, {})", n1(), rect_args(cmd)),
        189 => format!("CHECK_CAR_WRECKED_IN_AREA({}, {})", n1(), rect_args(cmd)),
        190 => format!("HAS_CAR_JUST_SUNK({})", n1()),
        191 => format!("IS_CAR_IN_AIR({})", n1()),
        192 => format!("CHECK_NUM_LIVES_GREATER({}, {})", n1(), val16(cmd, 0x0A)),
        194 => format!("CHECK_SCORE_GREATER({}, {})", n1(), val32(cmd, 0x0C)),
        196 => format!("CHECK_MULTIPLIER_GREATER({}, {})", n1(), val16(cmd, 0x0A)),
        198 => format!(
            "CHECK_RESPECT_GREATER({}, {}, {})",
            n1(),
            string_ref(scr, idx_at(cmd, 0x0C)),
            val16(cmd, 0x0A)
        ),
        199 => format!(
            "CHECK_RESPECT_LOWER({}, {}, {})",
            n1(),
            string_ref(scr, idx_at(cmd, 0x0C)),
            val16(cmd, 0x0A)
        ),
        201 => format!("CHECK_PASSENGER_COUNT({}, {})", n1(), val16(cmd, 0x0A)),
        202 => format!("IS_CHAR_FALLING({})", n1()),
        203 => format!("HAS_CHAR_JUST_SUNK({})", n1()),
        227 => format!("CHECK_ANSWERED_PHONE({})", n1()),
        228 => format!("CHECK_FAIL_PHONE_TIMER({})", n1()),
        231 => format!(
            "CHECK_RESPECT_EQUAL({}, {}, {})",
            n1(),
            string_ref(scr, idx_at(cmd, 0x0C)),
            val16(cmd, 0x0A)
        ),
        232 => format!("IS_CHAR_IN_GANGZONE({}, {})", n1(), string_ref(scr, v2())),
        234 => format!(
            "CHECK_NUMBER_ALIVE_IN_GROUP({}, {})",
            n1(),
            val16(cmd, 0x0A)
        ),
        241 => format!("HAS_CAR_GOT_WEAPON({}, {})", n1(), weapon_name(v2())),
        242 => format!("IS_CHAR_IN_ZONE({}, {})", n1(), string_ref(scr, v2())),
        244 => format!("IS_CHAR_CAR_CAPACITY({}, {})", n1(), val16(cmd, 0x0A)),
        246 => format!("IS_TRAILER_ATTACHED({}, {})", n1(), n2()),
        247 => format!("IS_CAR_ON_TRAILER({}, {})", n1(), n2()),
        250 => format!("HAS_CAR_GOT_DRIVER({}, {})", n1(), n2()),
        251 => format!("HAS_CHAR_SPOTTED_PLAYER({})", n1()),
        270 => format!("IS_CAR_IN_BLOCK({}, {})", n1(), rect_args(cmd)),
        292 => format!("HAS_BONUS_PASSED({})", n1()),
        293 => format!("HAS_BONUS_FAILED({})", n1()),
        294 => format!("HAS_BONUS_FINISHED({})", n1()),
        314 => format!("IS_ALARM_RINGING({})", n1()),
        318 => format!("CHECK_HEADS_GREATER({}, {})", n1(), val16(cmd, 0x0A)),
        324 => format!("IS_CHAR_ON_FIRE({})", n1()),
        356 => format!("IS_ITEM_ACCURATELY_ONSCREEN({})", n1()),
        409 => format!("IS_GROUP_IN_AREA({}, {})", n1(), rect_args(cmd)),
        355 => format!("HAS_CHAR_BEEN_ARRESTED({})", n1()),
        362 => format!(
            "CHECK_OBJ_MODEL({}, {})",
            n1(),
            object_name(idx_at(cmd, 0x0C))
        ),
        367 => format!(
            "LOCATE_ANOTHER_CHARACTER_ON_FOOT({}, {}, {}, {})",
            n1(),
            n2(),
            fix_at(cmd, 0x0C),
            fix_at(cmd, 0x10)
        ),
        381 => format!(
            "LOCATE_ANOTHER_CHARACTER_BY_CAR({}, {}, {}, {})",
            n1(),
            n2(),
            fix_at(cmd, 0x0C),
            fix_at(cmd, 0x10)
        ),
        382 => format!(
            "LOCATE_ANOTHER_CHARACTER_ANY_MEANS({}, {}, {}, {})",
            n1(),
            n2(),
            fix_at(cmd, 0x0C),
            fix_at(cmd, 0x10)
        ),
        188 => format!("GET_CAR_INFO_FROM_CRANE({}, {})", n1(), n2()),
        243 => format!("IS_CHAR_PRESSING_HORN({})", n1()),
        254 => format!("IS_GROUP_IN_CAR({})", n1()),
        284 => format!("IS_POINT_ONSCREEN({})", pos3(cmd, 0x08)),
        305 => format!("IS_CARBOMB_ACTIVE({})", n1()),
        358 => format!(
            "CHECK_WEAPON_TYPE_HIT_CAR({}, {})",
            n1(),
            killed_by_name(idx_at(cmd, 0x0C))
        ),
        417 => format!("ARE_EMERG_LIGHTS_ON({})", n1()),
        420 => format!(
            "CHECK_CHAR_CURR_WEAPON({}, {})",
            n1(),
            weapon_name(idx_at(cmd, 0x0C))
        ),
        264 => format!("CHECK_CHAR_BEEN_PUNCHED_BY({}, {})", n1(), n2()),
        267 => format!("IS_CAR_CRUSHED({})", n1()),
        366 => format!("CHECK_ANY_WEAPON_TYPE_HIT_CAR({})", n1()),
        369 => format!("IS_BUS_FULL({})", n1()),
        449 => format!("IS_CHARACTER_MOTHER_FAT({})", n1()),
        _ => return None,
    };
    Some(text)
}

fn atom_text(scr: &ScrFile, cmd: &Command, names: &Names) -> String {
    if let Some(text) = comparison_text(cmd, names) {
        return text;
    }
    if let Some(text) = bool_text(scr, cmd, names) {
        return text;
    }
    replace_named_refs(&command_summary(scr, cmd), names)
}

fn trailer_suffix(cmd: &Command) -> String {
    match val16(cmd, 0x1E) {
        -2 => " MINI_CAR".to_string(),
        -1 => String::new(),
        other => format!(" {}", car_name(other)),
    }
}

/// One decompiled statement line.
fn statement_text(scr: &ScrFile, cmd: &Command, names: &Names) -> String {
    if let Some(text) = comparison_text(cmd, names) {
        return text;
    }
    if let Some(text) = bool_text(scr, cmd, names) {
        return text;
    }
    let self_name = || names.var(cmd.cmd_this);
    let n1 = || names.var(idx_at(cmd, 0x08));
    let n2 = || names.var(idx_at(cmd, 0x0A));
    let n3 = || names.var(idx_at(cmd, 0x0C));
    let text =
        match cmd.cmd_type {
            // Declarations (name assigned from this command's own pointer slot).
            5 => format!(
                "PLAYER_PED {} = ({}) {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18)
            ),
            6 => format!("CHAR_DATA {}", self_name()),
            7 | 8 => format!(
                "CHAR_DATA {} = ({}) {} {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18),
                occupation_name(idx_at(cmd, 0x1C))
            ),
            41 | 42 => format!(
                "{} = CREATE_CHAR ({}) {} {} {} END",
                n1(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18),
                occupation_name(idx_at(cmd, 0x1C))
            ),
            9 => format!("CAR_DATA {}", self_name()),
            10..=13 => format!(
                "CAR_DATA {} = ({}) {} {} {}{}",
                self_name(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18),
                car_name(idx_at(cmd, 0x1C)),
                trailer_suffix(cmd)
            ),
            43..=46 => format!(
                "{} = CREATE_CAR ({}) {} {} {}{} END",
                n1(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18),
                car_name(idx_at(cmd, 0x1C)),
                trailer_suffix(cmd)
            ),
            394..=397 => format!(
                "{} = CREATE_GANG_CAR ({}) {} {} {}{} END",
                n1(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18),
                car_name(idx_at(cmd, 0x1C)),
                trailer_suffix(cmd)
            ),
            14 => format!("OBJ_DATA {}", self_name()),
            15 | 16 => format!(
                "OBJ_DATA {} = ({}) {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                idx_at(cmd, 0x1A),
                object_name(idx_at(cmd, 0x18))
            ),
            17..=20 => format!(
                "OBJ_DATA {} = ({}) {} {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                idx_at(cmd, 0x1A),
                object_name(idx_at(cmd, 0x18)),
                shop_value(cmd, matches!(cmd.cmd_type, 19 | 20))
            ),
            47 | 48 => format!(
                "{} = CREATE_OBJ ({}) {} {} END",
                n1(),
                pos3(cmd, 0x0C),
                idx_at(cmd, 0x1A),
                object_name(idx_at(cmd, 0x18))
            ),
            49..=52 => format!(
                "{} = CREATE_OBJ ({}) {} {} {} END",
                n1(),
                pos3(cmd, 0x0C),
                idx_at(cmd, 0x1A),
                object_name(idx_at(cmd, 0x18)),
                shop_value(cmd, matches!(cmd.cmd_type, 51 | 52))
            ),
            34 | 35 => format!(
                "DESTRUCTOR {} = ({}, {}) ({}, {})",
                self_name(),
                fix_at(cmd, 0x0C),
                fix_at(cmd, 0x10),
                fix_at(cmd, 0x14),
                fix_at(cmd, 0x18)
            ),
            36 => format!("CRANE_DATA {}", self_name()),
            38 => format!(
                "CRANE_DATA {} = ({}, {}) {} {} {} ({}, {}) {}",
                self_name(),
                fix_at(cmd, 0x10),
                fix_at(cmd, 0x14),
                idx_at(cmd, 0x18),
                crane_home(cmd, names),
                if idx_at(cmd, 0x1A) == 0 {
                    "FIRST"
                } else {
                    "SECOND"
                },
                fix_at(cmd, 0x1C),
                fix_at(cmd, 0x20),
                idx_at(cmd, 0x24)
            ),
            39 => format!(
                "CRANE_DATA {} = ({}, {}) {} {}",
                self_name(),
                fix_at(cmd, 0x10),
                fix_at(cmd, 0x14),
                idx_at(cmd, 0x18),
                crane_home(cmd, names)
            ),
            40 => format!(
                "CRUSHER {} = ({}, {})",
                self_name(),
                fix_at(cmd, 0x0C),
                fix_at(cmd, 0x10)
            ),
            21 | 22 => format!("COUNTER {} = {}", self_name(), val32(cmd, 0x08)),
            23 => format!("ARROW_DATA {}", self_name()),
            25 => format!("CONVEYOR {}", self_name()),
            26 | 27 => format!(
                "CONVEYOR {} = ({}) ({}, {}) {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                fix_at(cmd, 0x18),
                fix_at(cmd, 0x1C),
                read_u8(&cmd.bytes, 0x20).unwrap_or(0) as i8,
                read_u8(&cmd.bytes, 0x21).unwrap_or(0) as i8
            ),
            28 => format!("GENERATOR {}", self_name()),
            29..=32 => {
                let mut text = format!(
                    "GENERATOR {} = ({}) {} {} {} {}",
                    self_name(),
                    pos3(cmd, 0x0C),
                    idx_at(cmd, 0x18),
                    object_name(idx_at(cmd, 0x1A)),
                    idx_at(cmd, 0x1C),
                    idx_at(cmd, 0x1E)
                );
                if matches!(cmd.cmd_type, 29 | 30) {
                    text.push_str(&format!(" {}", read_u8(&cmd.bytes, 0x20).unwrap_or(0)));
                }
                text
            }
            33 => format!("DESTRUCTOR {}", self_name()),
            217 => format!(
                "LIGHT {} = ({}) {} {} ({})",
                self_name(),
                pos3(cmd, 0x0C),
                light_radius(cmd),
                read_u8(&cmd.bytes, 0x20).unwrap_or(0),
                light_colour(cmd)
            ),
            218 => format!("LIGHT {}", self_name()),
            219 => format!(
                "{} = CREATE_LIGHT ({}) {} {} ({})",
                n1(),
                pos3(cmd, 0x0C),
                light_radius(cmd),
                read_u8(&cmd.bytes, 0x20).unwrap_or(0),
                light_colour(cmd)
            ),
            301 => format!(
                "{} = CREATE_LIGHT ({}) {} {} ({}) {} {} {}",
                n1(),
                pos3(cmd, 0x0C),
                light_radius(cmd),
                read_u8(&cmd.bytes, 0x20).unwrap_or(0),
                light_colour(cmd),
                read_u8(&cmd.bytes, 0x21).unwrap_or(0),
                read_u8(&cmd.bytes, 0x22).unwrap_or(0),
                read_u8(&cmd.bytes, 0x23).unwrap_or(0)
            ),
            302 => format!(
                "LIGHT {} = ({}) {} {} ({}) {} {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                light_radius(cmd),
                read_u8(&cmd.bytes, 0x20).unwrap_or(0),
                light_colour(cmd),
                read_u8(&cmd.bytes, 0x21).unwrap_or(0),
                read_u8(&cmd.bytes, 0x22).unwrap_or(0),
                read_u8(&cmd.bytes, 0x23).unwrap_or(0)
            ),
            233 => format!("TIMER_DATA {}", self_name()),
            275 => format!("SAVED_COUNTER {}", self_name()),
            276 => format!("SAVED_COUNTER {} = {}", self_name(), val32(cmd, 0x08)),
            326 => format!("SOUND {}", self_name()),
            // Door declares (SCR_DOOR_DATA_DEC): S1/D1 plain, S2/D2 with a
            // car/char/model target, S3/D3 with an integer value.
            375..=380 => {
                let style = if cmd.cmd_type <= 377 {
                    "SINGLE"
                } else {
                    "DOUBLE"
                };
                let check = if val32(cmd, 0x20) == 0 && val32(cmd, 0x24) == 0 {
                    "0.0, 0.0, 0.0, 0.0, 0.0".to_string()
                } else {
                    format!(
                        "{}, {}, {}, {}, {}",
                        fix_at(cmd, 0x14),
                        fix_at(cmd, 0x18),
                        fix_at(cmd, 0x1C),
                        fix_at(cmd, 0x20),
                        fix_at(cmd, 0x24)
                    )
                };
                let open_type = read_u8(&cmd.bytes, 0x11).unwrap_or(0);
                let mut text = format!(
                    "DOOR_DATA {} = {} ({}) ({}) {} {} {} {} {} {} {}",
                    self_name(),
                    style,
                    uc_pos3(cmd, 0x0C),
                    check,
                    face_name(read_u8(&cmd.bytes, 0x0F).unwrap_or(0)),
                    read_u8(&cmd.bytes, 0x10).unwrap_or(0),
                    door_open_name(open_type),
                    door_close_name(read_u8(&cmd.bytes, 0x12).unwrap_or(0)),
                    read_u8(&cmd.bytes, 0x13).unwrap_or(0),
                    flag_name(
                        read_u8(&cmd.bytes, 0x28).unwrap_or(0) as u16,
                        "FLIP_RIGHT",
                        "NOT_FLIPPED"
                    ),
                    flag_name(
                        read_u8(&cmd.bytes, 0x29).unwrap_or(0) as u16,
                        "REVERSED",
                        "NOT_REVERSED"
                    )
                );
                match cmd.cmd_type {
                    376 | 379 => {
                        let some = idx_at(cmd, 0x2A);
                        let target = if open_type == 3 {
                            car_name(some)
                        } else {
                            names.var(some)
                        };
                        text.push(' ');
                        text.push_str(&target);
                    }
                    377 | 380 => {
                        text.push_str(&format!(" {}", idx_at(cmd, 0x2A)));
                    }
                    _ => {}
                }
                text
            }
            400 => format!(
                "SET_ENTER_CONTROL_STATUS ({}, {})",
                n1(),
                onoff16(cmd, 0x0A)
            ),
            408 => format!(
                "SET_FAVOURITE_MODEL ({}, {})",
                n1(),
                car_name(idx_at(cmd, 0x0C))
            ),
            401 => format!("BONUS {}", self_name()),
            413 => format!("ONSCREEN_COUNTER {}", self_name()),
            // Counter assignments and arithmetic (manual "Counters" section).
            340 => format!("SET {} = {}", n1(), val16(cmd, 0x0A)),
            341 => format!("SET {} = {}", n1(), n2()),
            96 => format!("++ {}", n1()),
            97 => format!("-- {}", n1()),
            79 => format!("{} + {}", n1(), val16(cmd, 0x0A)),
            80 => format!("{} + {}", val16(cmd, 0x08), n2()),
            81 => format!("{} + {}", n1(), n2()),
            82 => format!("{} - {}", n1(), val16(cmd, 0x0A)),
            83 => format!("{} - {}", val16(cmd, 0x08), n2()),
            84 => format!("{} - {}", n1(), n2()),
            308 => format!("SET {} = ({} - {})", n1(), n2(), n3()),
            309 => format!("SET {} = ({} + {})", n1(), n2(), n3()),
            332 => format!("SET {} = ({} - {})", n1(), n2(), val16(cmd, 0x0C)),
            333 => format!("SET {} = ({} + {})", n1(), n2(), val16(cmd, 0x0C)),
            334 => format!("SET {} = ({} / {})", n1(), n2(), val16(cmd, 0x0C)),
            335 => format!("SET {} = ({} * {})", n1(), n2(), val16(cmd, 0x0C)),
            336 => format!("SET {} = ({} MOD {})", n1(), n2(), val16(cmd, 0x0C)),
            337 => format!("SET {} = ({} / {})", n1(), n2(), n3()),
            338 => format!("SET {} = ({} * {})", n1(), n2(), n3()),
            339 => format!("SET {} = ({} MOD {})", n1(), n2(), n3()),
            // Frequent calls.
            61 => format!(
                "{} = CREATE_THREAD {}:",
                n2(),
                names.func(idx_at(cmd, 0x08))
            ),
            62 => format!("STOP_THREAD ({})", n2()),
            78 => format!("GOSUB {}:", names.func(idx_at(cmd, 0x08))),
            100 => format!("MAKE_CAR_A_DUMMY ({})", n1()),
            113 => format!(
                "POINT_ARROW_AT ({}, {})",
                names.var(idx_at(cmd, 0x0C)),
                n1()
            ),
            440 => format!(
                "LEVEL_END_POINT_ARROW_AT ({}, {})",
                names.var(idx_at(cmd, 0x0C)),
                n1()
            ),
            441 => format!(
                "LEVEL_END_POINT_ARROW_AT ({}, {})",
                names.var(idx_at(cmd, 0x14)),
                pos3(cmd, 0x08)
            ),
            114 => format!(
                "POINT_ARROW_AT ({}, {})",
                names.var(idx_at(cmd, 0x14)),
                pos3(cmd, 0x08)
            ),
            115 => format!("ARROW_COLOUR ({}, {})", n1(), val16(cmd, 0x0A)),
            116 => format!("REMOVE_ARROW ({})", n1()),
            119 => format!("DISPLAY_TIMER ({}, {})", n1(), idx_at(cmd, 0x0A)),
            120 => format!("CLEAR_TIMER ({})", n1()),
            138 => format!("GIVE_WEAPON ({}, {})", n1(), weapon_name(idx_at(cmd, 0x0A))),
            140 => format!("DELETE_ITEM ({})", n1()),
            144 => format!("EXPLODE ({})", n1()),
            164 => format!("ALTER_WANTED_LEVEL ({}, {})", n1(), idx_at(cmd, 0x0A)),
            182 => format!("ADD_NEW_BLOCK ({})", uc_pos3(cmd, 0x08)),
            183 => format!(
                "REMOVE_BLOCK ({}, {})",
                uc_pos3(cmd, 0x08),
                match read_u8(&cmd.bytes, 0x0B).unwrap_or(0) {
                    1 => "DO_DROP".to_string(),
                    _ => "DONT_DROP".to_string(),
                }
            ),
            // CHANGE_BLOCK family (SCR_CHANGE_BLOCK): XYZ bytes, a change-type
            // byte, and a packed info word. SIDE: tile:10 | wall:1 | bullet:1 |
            // flat:1 | flip:1 | rot:2. LID reuses bits 10-11 as lighting, TYPE
            // uses type:2 | slope:6.
            185 => {
                let info = read_u16(&cmd.bytes, 0x0C).unwrap_or(0);
                let face = face_name(read_u8(&cmd.bytes, 0x0B).unwrap_or(0));
                format!(
                    "CHANGE_BLOCK SIDE ({}) {} {} {} {} {} {} {}",
                    uc_pos3(cmd, 0x08),
                    face,
                    flag_name((info >> 10) & 1, "WALL", "NOT_WALL"),
                    flag_name((info >> 11) & 1, "BULLET", "NOT_BULLET"),
                    flag_name((info >> 12) & 1, "FLAT", "NOT_FLAT"),
                    flag_name((info >> 13) & 1, "FLIP", "NOT_FLIP"),
                    rot_name(info),
                    info & 0x3FF
                )
            }
            186 => {
                let info = read_u16(&cmd.bytes, 0x0C).unwrap_or(0);
                format!(
                    "CHANGE_BLOCK LID ({}) {} {} {} {} {}",
                    uc_pos3(cmd, 0x08),
                    flag_name((info >> 12) & 1, "FLAT", "NOT_FLAT"),
                    flag_name((info >> 13) & 1, "FLIP", "NOT_FLIP"),
                    (info >> 10) & 3,
                    rot_name(info),
                    info & 0x3FF
                )
            }
            187 => {
                let info = read_u16(&cmd.bytes, 0x0C).unwrap_or(0);
                format!(
                    "CHANGE_BLOCK TYPE ({}) {} {}",
                    uc_pos3(cmd, 0x08),
                    ["AIR", "ROAD", "PAVEMENT", "FIELD"][(info & 3) as usize],
                    (info >> 2) & 0x3F
                )
            }
            173 => format!("SET_CAR_NO_COLLIDE ({})", n1()),
            229 => format!("STOP_PHONE ({})", n1()),
            230 => format!(
                "DECLARE_DOOR_INFO ({}, {}, {})",
                idx_at(cmd, 0x08),
                idx_at(cmd, 0x0A),
                idx_at(cmd, 0x0C)
            ),
            240 => format!("DECLARE_MISSION_FLAG ({}, {})", n1(), n2()),
            // Mission/secrets flag declarations (SCR_TWO_PARAMS): flag commands
            // take the counter in var1; totals take the value in var2; the
            // finish score is a full 32-bit word at 0x08.
            343 => format!("DECLARE_FINISH_SCORE ({})", val32(cmd, 0x08)),
            344 => format!("DECLARE_TOTAL_MISSIONS ({})", val16(cmd, 0x0A)),
            345 => format!("DECLARE_TOTAL_SECRETS ({})", val16(cmd, 0x0A)),
            346 => format!("DECLARE_MISSIONS_PASSED_FLAG ({})", n1()),
            347 => format!("DECLARE_GANG_ONE_MISSIONS_PASSED_FLAG ({})", n1()),
            348 => format!("DECLARE_GANG_TWO_MISSIONS_PASSED_FLAG ({})", n1()),
            349 => format!("DECLARE_GANG_THREE_MISSIONS_PASSED_FLAG ({})", n1()),
            386 => format!("DECLARE_GANG_ONE_MISSIONS_TOTAL ({})", val16(cmd, 0x0A)),
            387 => format!("DECLARE_GANG_TWO_MISSIONS_TOTAL ({})", val16(cmd, 0x0A)),
            388 => format!("DECLARE_GANG_THREE_MISSIONS_TOTAL ({})", val16(cmd, 0x0A)),
            389 => format!("DECLARE_SECRETS_PASSED_FLAG ({})", n1()),
            390 => format!("DECLARE_SECRETS_FAILED_FLAG ({})", n1()),
            429 => format!("DECLARE_GANG_ONE_MISSION_FLAG ({}, {})", n1(), n2()),
            430 => format!("DECLARE_GANG_TWO_MISSION_FLAG ({}, {})", n1(), n2()),
            431 => format!("DECLARE_GANG_THREE_MISSION_FLAG ({}, {})", n1(), n2()),
            435 => format!(
                "DECLARE_GANG_ONE_DEATH_BASE_BRIEF ({}, {})",
                n1(),
                idx_at(cmd, 0x0C)
            ),
            436 => format!(
                "DECLARE_GANG_TWO_DEATH_BASE_BRIEF ({}, {})",
                n1(),
                idx_at(cmd, 0x0C)
            ),
            437 => format!(
                "DECLARE_GANG_THREE_DEATH_BASE_BRIEF ({}, {})",
                n1(),
                idx_at(cmd, 0x0C)
            ),
            262 => format!(
                "CHANGE_GANG_CHAR_RESPECT ({}, {}, {})",
                string_ref(scr, idx_at(cmd, 0x08)),
                n3(),
                val16(cmd, 0x0A)
            ),
            263 => format!(
                "DO_PHONE_TEMPLATE ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
                idx_at(cmd, 0x08),
                string_ref(scr, idx_at(cmd, 0x1C)),
                string_ref(scr, idx_at(cmd, 0x0E)),
                names.var(idx_at(cmd, 0x0A)),
                names.var(idx_at(cmd, 0x10)),
                names.var(idx_at(cmd, 0x0C)),
                names.var(idx_at(cmd, 0x12)),
                names.var(idx_at(cmd, 0x14)),
                names.var(idx_at(cmd, 0x16)),
                string_ref(scr, idx_at(cmd, 0x18)),
                idx_at(cmd, 0x1A)
            ),
            // Map-zone density/ratio setters (SCR_MAP_SET_ZONE_INFO):
            // zone string id @0x08, unused @0x0A, value @0x0C.
            103..=112 => {
                let name = match cmd.cmd_type {
                    103 => "SET_CARDENSITY",
                    104 => "SET_GOODCAR_RATIO",
                    105 => "SET_BADCAR_RATIO",
                    106 => "SET_POLICECAR_RATIO",
                    107 => "SET_PEDDENSITY",
                    108 => "SET_MUGGER_RATIO",
                    109 => "SET_CARTHIEF_RATIO",
                    110 => "SET_ELVIS_RATIO",
                    111 => "SET_GANG_RATIO",
                    _ => "SET_POLICEPED_RATIO",
                };
                format!(
                    "{name} ({}, {})",
                    string_ref(scr, idx_at(cmd, 0x08)),
                    idx_at(cmd, 0x0C)
                )
            }
            248 => format!("ENABLE_CRANE ({})", n1()),
            249 => format!("DISABLE_CRANE ({})", n1()),
            278 => format!(
                "CHANGE_CAR_LOCK ({}, {})",
                n1(),
                lock_name(idx_at(cmd, 0x0A))
            ),
            286 => format!(
                "SET_STATION_INFO ({}, NO_TRAIN)",
                string_ref(scr, idx_at(cmd, 0x08))
            ),
            288..=291 => {
                let subtype = read_u8(&cmd.bytes, 0x0A).unwrap_or(0);
                let is_char = subtype & 1 == 1;
                let is_gang = subtype & 2 == 2;
                let target = idx_at(cmd, 0x0E);
                let extra1 = if target < 0 {
                    "NONE".to_string()
                } else if is_gang {
                    string_ref(scr, target)
                } else if is_char {
                    occupation_name(target)
                } else {
                    car_name(target)
                };
                let remap = read_u8(&cmd.bytes, 0x0B).unwrap_or(0) as i8;
                let lastparams = match cmd.cmd_type {
                    288 => extra1,
                    289 => format!("{extra1}, NONE"),
                    _ => format!(
                        "{extra1}, {}",
                        if remap == -2 {
                            "NONE".to_string()
                        } else {
                            remap.to_string()
                        }
                    ),
                };
                let zone_idx = idx_at(cmd, 0x08);
                let zone = if zone_idx < 0 {
                    "NO_ZONE".to_string()
                } else {
                    string_ref(scr, zone_idx)
                };
                let car_idx = idx_at(cmd, 0x12);
                format!(
                    "{} = START_BONUS_CHECK ({}, {}, {}, {}, {}, {}, {}, {}, {})",
                    names.var(idx_at(cmd, 0x18)),
                    zone,
                    idx_at(cmd, 0x10),
                    read_u8(&cmd.bytes, 0x0C).unwrap_or(0),
                    val32(cmd, 0x14),
                    if is_char { "CHAR" } else { "CAR" },
                    flag_name(
                        read_u8(&cmd.bytes, 0x0D).unwrap_or(0) as u16,
                        "EXCLUSIVE",
                        "NOT_EXCLUSIVE"
                    ),
                    killed_by_name(idx_at(cmd, 0x1A)),
                    if car_idx < 0 {
                        "NONE".to_string()
                    } else {
                        car_name(car_idx)
                    },
                    lastparams
                )
            }
            142 => format!("EXPLODE ({})", pos3(cmd, 0x08)),
            143 => format!(
                "EXPLODE_WALL ({}) {}",
                pos3(cmd, 0x08),
                face_name(read_u8(&cmd.bytes, 0x14).unwrap_or(0))
            ),
            153 => format!("ADD_GROUP_TO_CHARACTER ({}, {})", n1(), idx_at(cmd, 0x0A)),
            163 => format!("CLEAR_WANTED_LEVEL ({})", n1()),
            205 => format!("ADD_PATROL_POINT ({}, {})", n1(), pos3(cmd, 0x0C)),
            245 => format!("SET_PHONE_DEAD ({})", n1()),
            258 => format!(
                "ADD_CHAR_TO_GANG ({}, {})",
                n1(),
                string_ref(scr, idx_at(cmd, 0x0A))
            ),
            307 => format!("SET_CHAR_MAX_DRIVESPEED ({}, {})", n1(), fix_at(cmd, 0x0C)),
            393 => format!(
                "CHANGE_GANG_CHAR_RESPECT_AND_UPDATE ({}, {}, {})",
                string_ref(scr, idx_at(cmd, 0x08)),
                n3(),
                val16(cmd, 0x0A)
            ),
            398 => format!("EXPLODE_LARGE ({})", n1()),
            399 => format!("EXPLODE_LARGE ({})", pos3(cmd, 0x08)),
            403 => format!("EXPLODE_SMALL ({})", n1()),
            404 => format!("EXPLODE_SMALL ({})", pos3(cmd, 0x08)),
            405 => format!("EXPLODE_NO_RING ({})", n1()),
            406 => format!("EXPLODE_NO_RING ({})", pos3(cmd, 0x08)),
            444 => format!("FORCE_CLEANUP ({})", n1()),
            128 => format!("STORE_CAR_CHARACTER_IS_IN ({}, {})", n1(), n2()),
            236 => format!("REMOVE_CHAR_FROM_GROUP ({}, {})", n1(), n2()),
            253 => format!("KILL_ALL_PASSENGERS ({})", n1()),
            259 => format!("MAKE_NEW_LEADER_OF_GROUP ({}, {})", n1(), n2()),
            260 => format!("PARK ({}, {})", n1(), n2()),
            265 => format!("UPDATE_DOOR_TARGET ({}, {})", n1(), n2()),
            330 => format!(
                "{} = CREATE_CHAR_INSIDE_CAR ({}) {} {} END",
                n1(),
                names.var(idx_at(cmd, 0x10)),
                val16(cmd, 0x0C),
                occupation_name(idx_at(cmd, 0x0E))
            ),
            359 => format!(
                "SET_GROUP_TYPE ({}, {})",
                n1(),
                match idx_at(cmd, 0x0C) {
                    0 => "EMPTY".to_string(),
                    1 => "CHAIN".to_string(),
                    2 => "MOB".to_string(),
                    other => other.to_string(),
                }
            ),
            364 => format!(
                "SET_CHAR_GRAPHIC_TYPE ({}, {}, {})",
                n1(),
                match idx_at(cmd, 0x0C) {
                    0 => "DUMMY_GRAPHIC".to_string(),
                    1 => "GANG_GRAPHIC".to_string(),
                    2 => "EMERG_GRAPHIC".to_string(),
                    other => other.to_string(),
                },
                val16(cmd, 0x0A)
            ),
            365 => format!("MAKE_ALL_CHARS_MUGGERS ({})", onoff16(cmd, 0x0A)),
            402 => format!("STORE_BONUS_COUNT ({}, {})", n1(), n2()),
            419 => format!("DESTROY_GROUP ({})", n1()),
            171 => format!("ORDER_CHAR_TO_BACKDOOR ({}, {})", n1(), n2()),
            184 => format!(
                "LOWER_LEVEL ({}, {}) ({}, {})",
                read_u8(&cmd.bytes, 0x08).unwrap_or(0),
                read_u8(&cmd.bytes, 0x09).unwrap_or(0),
                read_u8(&cmd.bytes, 0x0A).unwrap_or(0),
                read_u8(&cmd.bytes, 0x0B).unwrap_or(0)
            ),
            235 => format!("ADD_EXISTING_CHAR_TO_GROUP ({}, {})", n1(), n2()),
            271 => format!("TAKE_REMOTE_CONTROL_OF_CAR ({}, {})", n1(), n2()),
            306 => format!(
                "SET_CHAR_DRIVE_AGGRESSION ({}, {})",
                n1(),
                onoff16(cmd, 0x0A)
            ),
            315 => format!(
                "SET_CHAR_OBJECTIVE ({}, {}, {}, {}, {})",
                n1(),
                objective_name(val16(cmd, 0x0A)),
                names.var(idx_at(cmd, 0x0C)),
                idx_at(cmd, 0x0E),
                fix_at(cmd, 0x10)
            ),
            363 => format!("SET_CHAR_INVINCIBLE ({}, {})", n1(), onoff16(cmd, 0x0A)),
            410 => format!(
                "SET_CHAR_OCCUPATION ({}, {})",
                n1(),
                occupation_name(idx_at(cmd, 0x0C))
            ),
            442 => format!(
                "SET_RECYCLE_MODEL_WANTED ({})",
                if idx_at(cmd, 0x0A) < 0 {
                    "NONE".to_string()
                } else {
                    car_name(idx_at(cmd, 0x0A))
                }
            ),
            167 => format!("ORDER_CHAR_TO_DRIVE_CAR ({}, {})", n1(), n2()),
            175 => format!("MAKE_CAR_DRIVE_AWAY ({})", n1()),
            299 => format!("SETUP_MODELCHECK_DESTROY ({})", car_name(idx_at(cmd, 0x08))),
            361 => format!("SET_CAR_EMERG_LIGHTS ({}, {})", n1(), onoff16(cmd, 0x0A)),
            370 => format!(
                "STOP_CHARS_GETTING_OFF_BUS ({}, {})",
                n1(),
                onoff16(cmd, 0x0A)
            ),
            371 => format!("KILL_CHAR ({})", n1()),
            407 => format!("SET_ALL_CONTROLS_STATUS ({}, {})", n1(), onoff16(cmd, 0x0A)),
            418 => format!("CHANGE_POLICE_LEVEL ({})", idx_at(cmd, 0x0A)),
            421 => format!(
                "ALTER_WANTED_LEVEL_NO_DROP ({}, {})",
                n1(),
                idx_at(cmd, 0x0A)
            ),
            166 => format!("ORDER_DRIVER_OUT_CAR ({})", n1()),
            237 => format!(
                "SET_MIN_MEMBERS_BEFORE_GROUP_SPLITS ({}, {})",
                n1(),
                idx_at(cmd, 0x0A)
            ),
            368 => format!("STOP_CHAR_DRIVING ({})", n1()),
            282 => format!("ADD_MULTIPLIER ({}, {})", n1(), idx_at(cmd, 0x0A)),
            360 => format!("MAKE_CHAR_DO_NOTHING ({})", n1()),
            283 => format!(
                "SET_DIR_OF_TV_VANS ({}, {})",
                fix_at(cmd, 0x08),
                fix_at(cmd, 0x0C)
            ),
            350 => format!(
                "SUPPRESS_THIS_CAR_MODEL ({})",
                if idx_at(cmd, 0x08) < 0 {
                    "NONE".to_string()
                } else {
                    car_name(idx_at(cmd, 0x08))
                }
            ),
            353 => {
                let models: Vec<String> = (0..19)
                    .map(|i| car_name(read_u8(&cmd.bytes, 0x08 + i).unwrap_or(0) as i16))
                    .collect();
                format!("DECLARE_POWERUP_CARLIST ({})", models.join(", "))
            }
            329 => format!(
                "DO_EASY_PHONE_TEMPLATE ({}, {}, {}, {}, {}, {}, {}, {}, {})",
                idx_at(cmd, 0x08),
                string_ref(scr, idx_at(cmd, 0x1C)),
                names.var(idx_at(cmd, 0x0A)),
                names.var(idx_at(cmd, 0x10)),
                names.var(idx_at(cmd, 0x12)),
                names.var(idx_at(cmd, 0x14)),
                names.var(idx_at(cmd, 0x16)),
                string_ref(scr, idx_at(cmd, 0x18)),
                idx_at(cmd, 0x1A)
            ),
            303 => format!("SET_CAR_NUMBER_GRAPHIC ({}, {})", n1(), idx_at(cmd, 0x0C)),
            304 => format!("DECLARE_POLICELEVEL ({})", idx_at(cmd, 0x0A)),
            311 => format!("SET_CAR_BULLETPROOF ({}, {})", n1(), onoff16(cmd, 0x0A)),
            312 => format!("SET_CAR_ROCKETPROOF ({}, {})", n1(), onoff16(cmd, 0x0A)),
            313 => format!("SET_CAR_FLAMEPROOF ({}, {})", n1(), onoff16(cmd, 0x0A)),
            316 => format!("PUT_CAR_ON_TRAILER ({}, {})", n1(), n2()),
            327 => format!(
                "SOUND {} = ({}) {} {}",
                self_name(),
                pos3(cmd, 0x0C),
                sound_name(read_u8(&cmd.bytes, 0x18).unwrap_or(0) as i16),
                play_name(read_u8(&cmd.bytes, 0x19).unwrap_or(0))
            ),
            328 => format!(
                "{} = CREATE_SOUND ({}) {} {} END",
                n1(),
                pos3(cmd, 0x0C),
                sound_name(read_u8(&cmd.bytes, 0x18).unwrap_or(0) as i16),
                play_name(read_u8(&cmd.bytes, 0x19).unwrap_or(0))
            ),
            357 => format!(
                "WARP_FROM_CAR_TO_POINT ({}, {}, {})",
                n1(),
                pos3(cmd, 0x0C),
                idx_at(cmd, 0x0A)
            ),
            439 => format!(
                "DECLARE_CRANE_POWERUP ({}, {}, {})",
                n1(),
                n2(),
                uc_pos3(cmd, 0x0C)
            ),
            141 => format!("ADD_SCORE ({}, {})", n1(), val32(cmd, 0x0C)),
            151 => format!(
                "SET_CHAR_THREAT_SEARCH ({}, {})",
                n1(),
                threat_search_name(idx_at(cmd, 0x0A))
            ),
            152 => format!(
                "SET_CHAR_THREAT_REACTION ({}, {})",
                n1(),
                threat_reaction_name(idx_at(cmd, 0x0A))
            ),
            161 => format!("DELAY_HERE ({})", idx_at(cmd, 0x0A)),
            // STORE_* getters: source var in var1, destination counter in var2.
            193 => format!("STORE_NUM_LIVES ({}, {})", n1(), n2()),
            195 => format!("STORE_SCORE ({}, {})", n1(), n2()),
            197 => format!("STORE_MULTIPLIER ({}, {})", n1(), n2()),
            206 => format!("STORE_CAR_CURRENT_SPEED ({}, {})", n1(), n2()),
            207 => format!("STORE_CHAR_CAR_CURRENT_SPEED ({}, {})", n1(), n2()),
            209 => format!("STORE_CAR_MAX_SPEED ({}, {})", n1(), n2()),
            252 => format!("STORE_LAST_CHAR_PUNCHED ({}, {})", n1(), n2()),
            256 => format!("REMOVE_WEAPONS ({})", n1()),
            238 => format!(
                "SET_CHAR_SHOOTING_SKILL ({}, {})",
                n1(),
                accuracy_name(idx_at(cmd, 0x0A))
            ),
            177 => format!("OPEN_DOOR ({})", n1()),
            178 => format!("CLOSE_DOOR ({})", n1()),
            179 => format!("MAKE_DOOR_AUTOMATIC ({})", n1()),
            180 => format!("MAKE_DOOR_MANUAL ({})", n1()),
            131 => format!(
                "SET_CHAR_OBJECTIVE ({}, {})",
                n1(),
                objective_name(val16(cmd, 0x0A))
            ),
            132 => {
                let objective = val16(cmd, 0x0A);
                let label = if objective == 35 {
                    if val16(cmd, 0x0E) == 0 {
                        "ENTER_CAR_AS_DRIVER".to_string()
                    } else {
                        "ENTER_CAR_AS_PASSENGER".to_string()
                    }
                } else {
                    objective_name(objective)
                };
                format!("SET_CHAR_OBJECTIVE ({}, {}, {})", n1(), label, n3())
            }
            133 => format!(
                "SET_CHAR_OBJECTIVE ({}, {}, {})",
                n1(),
                objective_name(val16(cmd, 0x0A)),
                pos3(cmd, 0x0C)
            ),
            210 => format!("THREAD_TRIGGER {}", self_name()),
            211 | 213 => {
                let what = if cmd.cmd_type == 213 {
                    "ANSWER_PHONE"
                } else {
                    "CHAR_IN_CAR"
                };
                format!(
                    "THREAD_TRIGGER {} = THREAD_WAIT_FOR_{} ({}, {}, {}:)",
                    self_name(),
                    what,
                    names.var(idx_at(cmd, 0x10)),
                    names.var(idx_at(cmd, 0x12)),
                    names.func(idx_at(cmd, 0x0E))
                )
            }
            212 => format!(
                "THREAD_TRIGGER {} = THREAD_WAIT_FOR_CHAR_IN_BLOCK ({}, {}, {}, {}, {}:)",
                self_name(),
                names.var(idx_at(cmd, 0x10)),
                read_u8(&cmd.bytes, 0x12).unwrap_or(0),
                read_u8(&cmd.bytes, 0x13).unwrap_or(0),
                read_u8(&cmd.bytes, 0x14).unwrap_or(0),
                names.func(idx_at(cmd, 0x0E))
            ),
            214 | 434 => {
                format!(
            "THREAD_TRIGGER {} = THREAD_WAIT_FOR_CHAR_IN_AREA{} ({}, {}, {}, {}, {}, {}, {}:)",
            self_name(),
            if cmd.cmd_type == 434 { "_ANY_MEANS" } else { "" },
            names.var(idx_at(cmd, 0x24)),
            fix_at(cmd, 0x10),
            fix_at(cmd, 0x14),
            fix_at(cmd, 0x18),
            fix_at(cmd, 0x1C),
            fix_at(cmd, 0x20),
            names.func(idx_at(cmd, 0x0E))
        )
            }
            215 => format!("ENABLE_THREAD_TRIGGER ({})", n1()),
            216 => format!("DISABLE_THREAD_TRIGGER ({})", n1()),
            224 => format!(
                "SET_GANG_KILL_REACTION ({}, {}, {})",
                string_ref(scr, idx_at(cmd, 0x08)),
                string_ref(scr, idx_at(cmd, 0x0C)),
                val16(cmd, 0x0A)
            ),
            226 => format!(
                "SET_AMBIENT_LEVEL ({}, {})",
                fix_at(cmd, 0x08),
                idx_at(cmd, 0x0C)
            ),
            266 => format!(
                "GIVE_WEAPON ({}, {}, {})",
                n1(),
                weapon_name(idx_at(cmd, 0x0A)),
                val16(cmd, 0x0C)
            ),
            268 => format!(
                "SWITCH_GENERATOR ({}, {})",
                n1(),
                if idx_at(cmd, 0x0A) < 0 { "ON" } else { "OFF" }
            ),
            269 => format!("SWITCH_GENERATOR ({}, {})", n1(), val16(cmd, 0x0A)),
            274 => format!("LAUNCH_MISSION ({})", string_ref(scr, idx_at(cmd, 0x08))),
            277 => "SAVE_GAME ()".to_string(),
            432 => format!("SET_DEATHARREST_STATE ({}, {})", n1(), onoff16(cmd, 0x0A)),
            438 => format!(
                "PERFORM_SAVE_GAME ({}, {}, {}, {}, {}, {})",
                names.var(idx_at(cmd, 0x08)),
                fix_at(cmd, 0x0C),
                fix_at(cmd, 0x10),
                fix_at(cmd, 0x14),
                fix_at(cmd, 0x18),
                fix_at(cmd, 0x1C)
            ),
            285 => format!(
                "SET_STATION_INFO ({}, {}, {}, {})",
                string_ref(scr, idx_at(cmd, 0x08)),
                read_u8(&cmd.bytes, 0x0A).unwrap_or(0),
                read_u8(&cmd.bytes, 0x0B).unwrap_or(0),
                read_u8(&cmd.bytes, 0x0C).unwrap_or(0)
            ),
            310 => format!("GIVE_CAR_ALARM ({})", n1()),
            319 => format!("FINISH_LEVEL ({})", bonus_name(val16(cmd, 0x0A))),
            342 => format!("ADD_SCORE ({}, {})", n1(), n3()),
            373 => format!("SET_SHADING_LEVEL ({})", idx_at(cmd, 0x0A)),
            392 => format!("ADD_SCORE_NO_MULT ({}, {})", n1(), val32(cmd, 0x0C)),
            414 => format!("ADD_ONSCREEN_COUNTER ({}, {})", n1(), n2()),
            415 => format!("CLEAR_ONSCREEN_COUNTER ({})", n1()),
            416 => format!("CLEAR_CLOCK_ONLY ({})", n1()),
            424 => format!("SET_BONUS_RATING_TEXT_ID ({})", idx_at(cmd, 0x0A)),
            425..=428 => format!(
                "PARKED_CAR_DATA {} = ({}) {} {} {}{}",
                self_name(),
                pos3(cmd, 0x0C),
                val16(cmd, 0x1A),
                idx_at(cmd, 0x18),
                car_name(idx_at(cmd, 0x1C)),
                trailer_suffix(cmd)
            ),
            433 => format!("ADD_TIME_TO_TIMER ({}, {})", n1(), val16(cmd, 0x0C)),
            _ => return replace_named_refs(&command_summary(scr, cmd), names),
        };
    text
}

pub fn render_code(scr: &ScrFile) -> String {
    let mut ordered: Vec<&Command> = scr.commands.iter().collect();
    ordered.sort_by_key(|c| c.cmd_this);

    let mut by_index: HashMap<i16, &Command> = HashMap::new();
    for cmd in &ordered {
        by_index.entry(cmd.cmd_this).or_insert(cmd);
    }
    let names = build_names(scr, &ordered);

    // Condition atoms: commands whose execution continues (after optional
    // NOT toggles) at an IF_JUMP.
    let mut atoms: HashMap<i16, AtomInfo> = HashMap::new();
    for cmd in &ordered {
        if matches!(cmd.cmd_type, T_IF_JUMP | T_NOT | T_GOTO) {
            continue;
        }
        let mut negated = false;
        let mut nots = Vec::new();
        let mut cur: &Command = cmd;
        let mut found = None;
        for _ in 0..16 {
            let Some(next) = by_index.get(&cur.cmd_next).copied() else {
                break;
            };
            if next.cmd_type == T_NOT {
                negated = !negated;
                nots.push(next.cmd_this);
                cur = next;
            } else if next.cmd_type == T_IF_JUMP {
                found = Some(next.cmd_this);
                break;
            } else {
                break;
            }
        }
        if let Some(jump) = found {
            atoms.insert(
                cmd.cmd_this,
                AtomInfo {
                    negated,
                    jump,
                    nots,
                },
            );
        }
    }

    // Terminators: plain terminators, exec-block terminators, and any
    // IF_JUMP that owns a loop-back GOTO.
    let mut finals: HashSet<i16> = HashSet::new();
    for cmd in &ordered {
        if is_plain_terminator(cmd) {
            finals.insert(cmd.cmd_this);
        }
    }
    let followed: HashSet<i16> = atoms.values().map(|a| a.jump).collect();
    for &j in &followed {
        let Some(jc) = by_index.get(&j).copied() else {
            continue;
        };
        if finals.contains(&j) || jc.return_value != 1 || if_jump_or(jc) != 0 {
            continue;
        }
        let target_idx = if_jump_target(jc);
        let Some(target) = by_index.get(&target_idx).copied() else {
            continue;
        };
        if target.cmd_type == T_IF_JUMP {
            continue;
        }
        // A jump to a loop-back GOTO belongs to that loop's terminator.
        if target.cmd_type == T_GOTO
            && by_index
                .get(&(target_idx - 3))
                .map(|c| is_plain_terminator(c))
                .unwrap_or(false)
        {
            continue;
        }
        finals.insert(j);
    }
    for cmd in &ordered {
        if cmd.cmd_type == T_IF_JUMP && while_goto(&by_index, cmd.cmd_this).is_some() {
            finals.insert(cmd.cmd_this);
        }
    }

    // Assign each atom to a terminator, forming one condition chain per
    // terminator.
    let mut atom_ids: Vec<i16> = atoms.keys().copied().collect();
    atom_ids.sort_unstable();
    let mut chains: HashMap<i16, Vec<ChainElem>> = HashMap::new();
    let mut unassigned = 0usize;
    for atom in atom_ids {
        let info = &atoms[&atom];
        let jc = by_index[&info.jump];
        let (term, op) = if finals.contains(&info.jump) {
            (info.jump, Op::And)
        } else {
            let tgt = if_jump_target(jc);
            let link_op = if if_jump_or(jc) == 1 { Op::Or } else { Op::And };
            if finals.contains(&tgt) {
                (tgt, link_op)
            } else if by_index
                .get(&tgt)
                .map(|g| {
                    g.cmd_type == T_GOTO && finals.contains(&(tgt - 3)) && goto_arg(g) == tgt - 3
                })
                .unwrap_or(false)
            {
                (tgt - 3, link_op)
            } else {
                unassigned += 1;
                continue;
            }
        };
        chains.entry(term).or_default().push(ChainElem {
            atom,
            negated: info.negated,
            link: info.jump,
            op,
        });
    }
    for chain in chains.values_mut() {
        chain.sort_by_key(|e| e.atom);
    }

    let mut header_at: HashMap<i16, i16> = HashMap::new();
    let mut skip: HashSet<i16> = HashSet::new();
    for (term, chain) in &chains {
        header_at.insert(chain[0].atom, *term);
        for elem in chain.iter().skip(1) {
            skip.insert(elem.atom);
        }
        for elem in chain {
            if let Some(info) = atoms.get(&elem.atom) {
                skip.extend(info.nots.iter().copied());
            }
            if elem.link != *term {
                skip.insert(elem.link);
            }
        }
    }

    // ELSE starts: plain terminators jumping backwards.
    let mut else_at: HashMap<i16, i16> = HashMap::new();
    for term in chains.keys() {
        let tc = by_index[term];
        if is_plain_terminator(tc) {
            let tgt = if_jump_target(tc);
            if tgt < *term && by_index.contains_key(&tgt) {
                else_at.insert(tgt, *term);
            }
        }
    }

    let mut while_gotos: HashSet<i16> = HashSet::new();
    for term in chains.keys() {
        if let Some(g) = while_goto(&by_index, *term) {
            while_gotos.insert(g);
        }
    }

    let mut out = String::new();
    out.push_str("// GTA2 SCR viewer - decompiled code (best-effort)\n");
    out.push_str(
        "// Control-flow reconstruction: IF / ELSE / WHILE / WHILE_EXEC / NOT / AND / OR\n",
    );
    out.push_str("// Statement syntax & generated variable names: stage 2\n");
    out.push_str(&format!(
        "// commands: {}, strings: {}, control blocks: {}",
        scr.commands.len(),
        scr.strings.len(),
        chains.len()
    ));
    if unassigned > 0 {
        out.push_str(&format!(", unassigned conditions: {unassigned}"));
    }
    out.push('\n');
    for warning in &scr.warnings {
        out.push_str(&format!("// warning: {warning}\n"));
    }
    out.push('\n');

    let mut indent = 0usize;
    let mut func_base: Option<usize> = None;
    let mut first_line = true;

    for cmd in &ordered {
        let idx = cmd.cmd_this;

        if else_at.contains_key(&idx) {
            indent = indent.saturating_sub(1);
            push_line(&mut out, indent, "ELSE");
            indent += 1;
            first_line = false;
        }

        if let Some(&term) = header_at.get(&idx) {
            let chain = &chains[&term];
            let mut expr = String::new();
            for (k, elem) in chain.iter().enumerate() {
                if k > 0 {
                    expr.push(' ');
                    expr.push_str(chain[k - 1].op.as_str());
                    expr.push(' ');
                }
                let text = atom_text(scr, by_index[&elem.atom], &names);
                if elem.negated {
                    expr.push_str(&format!("NOT ({text})"));
                } else {
                    expr.push_str(&text);
                }
            }
            let keyword = if while_goto(&by_index, term).is_some() {
                let exec = chain.iter().any(|e| by_index[&e.atom].return_value == 1);
                if exec {
                    "WHILE_EXEC"
                } else {
                    "WHILE"
                }
            } else {
                "IF"
            };
            push_line(&mut out, indent, &format!("{keyword} ({expr})"));
            indent += 1;
            first_line = false;
            continue;
        }

        if skip.contains(&idx) || while_gotos.contains(&idx) {
            continue;
        }

        if finals.contains(&idx) && chains.contains_key(&idx) {
            indent = indent.saturating_sub(1);
            let kw = if while_goto(&by_index, idx).is_some() {
                "ENDWHILE"
            } else {
                "ENDIF"
            };
            push_line(&mut out, indent, kw);
            first_line = false;
            continue;
        }

        match cmd.cmd_type {
            T_FUNCTION => {
                if let Some(base) = func_base {
                    indent = base;
                }
                if !first_line {
                    out.push('\n');
                }
                func_base = Some(indent);
                push_line(&mut out, indent, &format!("FUNCTION {}:", names.func(idx)));
                indent += 1;
            }
            T_RETURN => {
                if let Some(base) = func_base {
                    if indent == base + 1 {
                        indent = base;
                    }
                }
                func_base = None;
                push_line(&mut out, indent, "RETURN");
            }
            _ => push_line(&mut out, indent, &statement_text(scr, cmd, &names)),
        }
        first_line = false;
    }

    if indent > 0 {
        out.push_str(&format!(
            "// warning: {indent} unclosed block(s) at end of script\n"
        ));
    }
    add_block_spacing(&out)
}

/// Insert a blank line after block terminators (`ENDIF`, `ENDWHILE`,
/// `RETURN`) for readability, without separating nested closers or
/// doubling blanks that are already there.
fn add_block_spacing(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len() + 64);
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            // Collapse consecutive blank lines to one.
            if out.ends_with("\n\n") || out.is_empty() {
                continue;
            }
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if matches!(trimmed, "ENDIF" | "ENDWHILE" | "RETURN") {
            if let Some(next) = lines.get(i + 1) {
                let next_trimmed = next.trim();
                if !next_trimmed.is_empty() && !matches!(next_trimmed, "ENDIF" | "ENDWHILE") {
                    out.push('\n');
                }
            }
        }
    }
    out
}

fn push_line(out: &mut String, indent: usize, text: &str) {
    for _ in 0..indent {
        out.push_str("  ");
    }
    out.push_str(text);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(this: i16, typ: u16, next: i16, ret: i16, args: &[(usize, u16)]) -> Command {
        let mut bytes = vec![0u8; 48];
        bytes[0..2].copy_from_slice(&this.to_le_bytes());
        bytes[2..4].copy_from_slice(&typ.to_le_bytes());
        bytes[4..6].copy_from_slice(&next.to_le_bytes());
        bytes[6..8].copy_from_slice(&ret.to_le_bytes());
        for &(off, val) in args {
            bytes[off..off + 2].copy_from_slice(&val.to_le_bytes());
        }
        Command {
            offset: this as usize * 16,
            cmd_this: this,
            cmd_type: typ,
            cmd_next: next,
            return_value: ret,
            bytes,
            next_abs: None,
        }
    }

    fn if_jump(this: i16, next: i16, ret: i16, is_or: u8, jump: i16) -> Command {
        let mut c = cmd(this, T_IF_JUMP, next, ret, &[(0x0A, jump as u16)]);
        c.bytes[0x08] = is_or;
        c
    }

    fn scr(commands: Vec<Command>) -> ScrFile {
        ScrFile {
            base_pointers: Vec::new(),
            script_data: Vec::new(),
            string_table_size: 0,
            commands,
            strings: Vec::new(),
            warnings: Vec::new(),
            is_mission: false,
            external_vars: HashMap::new(),
            external_funcs: HashMap::new(),
        }
    }

    fn seq<const N: usize>(cmds: [Command; N]) -> Vec<Command> {
        cmds.into_iter().collect()
    }

    #[test]
    fn simple_if() {
        let s = scr(seq([
            cmd(1, 94, 3, 0, &[(0x08, 160), (0x0A, 0)]),
            cmd(2, 116, 4, 0, &[(0x08, 6)]),
            if_jump(3, 2, 0, 0, 4),
            cmd(4, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("IF (#160 = 0)"), "{out}");
        assert!(out.contains("  REMOVE_ARROW"), "{out}");
        assert!(out.contains("\nENDIF\n"), "{out}");
    }

    #[test]
    fn if_else() {
        let s = scr(seq([
            cmd(1, 94, 4, 0, &[(0x08, 518), (0x0A, 1)]),
            cmd(2, 116, 5, 0, &[(0x08, 1)]),
            cmd(3, 116, 5, 0, &[(0x08, 0)]),
            if_jump(4, 2, 0, 0, 3),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        let then_pos = out.find("REMOVE_ARROW (#1)").expect("then body");
        let else_pos = out.find("\nELSE\n").expect("ELSE line");
        let else_body = out.find("REMOVE_ARROW (#0)").expect("else body");
        assert!(then_pos < else_pos && else_pos < else_body, "{out}");
    }

    #[test]
    fn and_not_chain() {
        let s = scr(seq([
            cmd(1, 94, 3, 0, &[(0x08, 182), (0x0A, 1)]),
            cmd(2, 94, 5, 0, &[(0x08, 144), (0x0A, 0)]),
            if_jump(3, 2, 1, 0, 8),
            cmd(4, 194, 6, 0, &[(0x08, 1)]),
            if_jump(5, 4, 1, 0, 8),
            cmd(6, T_NOT, 8, 0, &[]),
            cmd(7, 116, 9, 0, &[(0x08, 6)]),
            if_jump(8, 7, 0, 0, 9),
            cmd(9, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("AND NOT (CHECK_SCORE_GREATER(#1, 0))"),
            "{out}"
        );
        assert!(out.contains("  REMOVE_ARROW"), "{out}");
        assert!(out.contains("\nENDIF\n"), "{out}");
    }

    #[test]
    fn or_chain() {
        let s = scr(seq([
            cmd(1, 94, 2, 0, &[(0x08, 1), (0x0A, 1)]),
            if_jump(2, 3, 1, 1, 4),
            cmd(3, 94, 4, 0, &[(0x08, 2), (0x0A, 2)]),
            if_jump(4, 5, 0, 0, 6),
            cmd(5, 116, 6, 0, &[(0x08, 6)]),
            cmd(6, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("#1 = 1 OR #2 = 2"), "{out}");
    }

    #[test]
    fn counter_assignments() {
        let s = scr(seq([
            cmd(5, 21, 6, 0, &[(0x08, 7)]),
            cmd(6, 340, 7, 0, &[(0x08, 5), (0x0A, 42)]),
            cmd(7, 96, 8, 0, &[(0x08, 5)]),
            cmd(8, 333, 9, 0, &[(0x08, 5), (0x0A, 5), (0x0C, 3)]),
            cmd(9, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("COUNTER count1 = 7"), "{out}");
        assert!(out.contains("SET count1 = 42"), "{out}");
        assert!(out.contains("++ count1"), "{out}");
        assert!(out.contains("SET count1 = (count1 + 3)"), "{out}");
    }

    #[test]
    fn generator_and_score_calls() {
        let s = scr(seq([
            cmd(10, 28, 11, 0, &[]),
            cmd(11, 268, 12, 0, &[(0x08, 10), (0x0A, 0xFFFF)]),
            cmd(12, 141, 13, 0, &[(0x08, 5), (0x0C, 500)]),
            cmd(13, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("GENERATOR gen1"), "{out}");
        assert!(out.contains("SWITCH_GENERATOR (gen1, ON)"), "{out}");
        assert!(out.contains("ADD_SCORE (#5, 500)"), "{out}");
    }

    #[test]
    fn create_char_and_named_condition() {
        let s = scr(seq([
            cmd(2, 6, 3, 0, &[]),
            cmd(3, 42, 4, 0, &[(0x08, 2)]),
            cmd(4, 127, 6, 0, &[(0x08, 2)]),
            cmd(5, 116, 7, 0, &[(0x08, 6)]),
            if_jump(6, 5, 0, 0, 7),
            cmd(7, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("chr1 = CREATE_CHAR (0.0, 0.0, 0.0) 0 0 PLAYER END"),
            "{out}"
        );
        assert!(out.contains("IF (HAS_CHARACTER_DIED(chr1))"), "{out}");
    }

    #[test]
    fn change_block_family() {
        // Values mirroring ste.scr: bottom face tile 791, top face flat.
        let s = scr(seq([
            cmd(
                1,
                185,
                2,
                0,
                &[(0x08, 200 | (125 << 8)), (0x0A, 2 | (4 << 8)), (0x0C, 791)],
            ),
            cmd(
                2,
                185,
                3,
                0,
                &[
                    (0x08, 200 | (125 << 8)),
                    (0x0A, 2 | (3 << 8)),
                    (0x0C, 1 << 12),
                ],
            ),
            // LID: tile 123, lighting 2, flat, rot 180.
            cmd(
                3,
                186,
                4,
                0,
                &[
                    (0x08, 1 | (2 << 8)),
                    (0x0A, 3),
                    (0x0C, 123 | (2 << 10) | (1 << 12) | (2 << 14)),
                ],
            ),
            // TYPE: FIELD (3), slope 5.
            cmd(
                4,
                187,
                5,
                0,
                &[(0x08, 1 | (2 << 8)), (0x0A, 3), (0x0C, 3 | (5 << 2))],
            ),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains(
                "CHANGE_BLOCK SIDE (200, 125, 2) BOTTOM NOT_WALL NOT_BULLET NOT_FLAT NOT_FLIP 0 791"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "CHANGE_BLOCK SIDE (200, 125, 2) TOP NOT_WALL NOT_BULLET FLAT NOT_FLIP 0 0"
            ),
            "{out}"
        );
        assert!(
            out.contains("CHANGE_BLOCK LID (1, 2, 3) FLAT NOT_FLIP 2 180 123"),
            "{out}"
        );
        assert!(out.contains("CHANGE_BLOCK TYPE (1, 2, 3) FIELD 5"), "{out}");
    }

    #[test]
    fn light_decset2_and_phones() {
        let s = scr(seq([
            cmd(2, 218, 3, 0, &[]),
            // var=2, pos=(10.0, 5.0, 0.0), BGR=(10,20,30), radius 2.0,
            // intensity 255, on 7, off 9, shape 3.
            cmd(
                3,
                301,
                4,
                0,
                &[
                    (0x08, 2),
                    (0x0C, 32768),
                    (0x0E, 2),
                    (0x10, 16384),
                    (0x12, 1),
                    (0x18, 10 | (20 << 8)),
                    (0x1A, 30),
                    (0x1C, 32768),
                    (0x20, 255 | (7 << 8)),
                    (0x22, 9 | (3 << 8)),
                ],
            ),
            // DO_EASY_PHONE words: brief 3098, c1 10, c2 11, c3 12, c4 13,
            // c5 14, gang 45, respect 2, mission1 765.
            cmd(
                4,
                329,
                5,
                0,
                &[
                    (0x08, 3098),
                    (0x0A, 10),
                    (0x0C, 99),
                    (0x0E, 88),
                    (0x10, 11),
                    (0x12, 12),
                    (0x14, 13),
                    (0x16, 14),
                    (0x18, 45),
                    (0x1A, 2),
                    (0x1C, 765),
                ],
            ),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("LIGHT light1"), "{out}");
        assert!(
            out.contains("light1 = CREATE_LIGHT (10.0, 5.0, 0.0) 2.0 255 (30, 20, 10) 7 9 3"),
            "{out}"
        );
        assert!(
            out.contains("DO_EASY_PHONE_TEMPLATE (3098, #765, #10, #11, #12, #13, #14, #45, 2)"),
            "{out}"
        );
    }

    #[test]
    fn carlist_tvvan_suppress() {
        let s = scr(seq([
            // 19 packed model bytes: SPIDER(44), GRAHAM(18), ALFA(0), ALLARD(1), rest 0.
            cmd(1, 353, 2, 0, &[(0x08, 44 | (18 << 8)), (0x0A, 1 << 8)]),
            // XY pos (44.5, 101.0) as Fix16 pairs.
            cmd(
                2,
                283,
                3,
                0,
                &[(0x08, 8192), (0x0A, 11), (0x0C, 16384), (0x0E, 25)],
            ),
            cmd(3, 350, 4, 0, &[(0x08, 27)]),
            cmd(4, 350, 5, 0, &[(0x08, 0xFFFF)]),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("DECLARE_POWERUP_CARLIST (SPIDER, GRAHAM, ALFA, ALLARD, ALFA"),
            "{out}"
        );
        assert!(out.contains("SET_DIR_OF_TV_VANS (44.500, 101.0)"), "{out}");
        assert!(out.contains("SUPPRESS_THIS_CAR_MODEL (ICECREAM)"), "{out}");
        assert!(out.contains("SUPPRESS_THIS_CAR_MODEL (NONE)"), "{out}");
    }

    #[test]
    fn gang_density_ratios() {
        let mut s = scr(seq([
            cmd(1, 103, 2, 0, &[(0x08, 5), (0x0C, 600)]),
            cmd(2, 104, 3, 0, &[(0x08, 5), (0x0C, 400)]),
            cmd(3, 112, 4, 0, &[(0x08, 6), (0x0C, 50)]),
            cmd(4, 60, -1, 0, &[]),
        ]));
        s.strings.push(crate::scr::StringEntry {
            offset: 0,
            str_id: 5,
            zone_idx: 0,
            kind: 10,
            length: 3,
            text: "B05".to_string(),
        });
        let out = render_code(&s);
        assert!(out.contains("SET_CARDENSITY (B05, 600)"), "{out}");
        assert!(out.contains("SET_GOODCAR_RATIO (B05, 400)"), "{out}");
        assert!(out.contains("SET_POLICEPED_RATIO (#6, 50)"), "{out}");
    }

    #[test]
    fn conveyor_decsets() {
        let s = scr(seq([
            // pos (167.5, 39.5, 3.0), size (5.0, 1.0), speed (-1, 0).
            cmd(
                3,
                27,
                4,
                0,
                &[
                    (0x0C, 57344),
                    (0x0E, 41),
                    (0x10, 57344),
                    (0x12, 9),
                    (0x14, 49152),
                    (0x18, 16384),
                    (0x1A, 1),
                    (0x1C, 16384),
                    (0x20, 255),
                ],
            ),
            cmd(4, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("CONVEYOR conv1 = (167.500, 39.500, 3.0) (5.0, 1.0) -1 0"),
            "{out}"
        );
    }

    #[test]
    fn mission_flag_declarations() {
        let s = scr(seq([
            cmd(10, 276, 11, 0, &[]),
            cmd(11, 346, 12, 0, &[(0x08, 10)]),
            // 5000000 as two words, matching bil.scr's finish score.
            cmd(12, 343, 13, 0, &[(0x08, 19264), (0x0A, 76)]),
            cmd(13, 344, 14, 0, &[(0x0A, 22)]),
            cmd(14, 389, 15, 0, &[(0x08, 10)]),
            cmd(15, 386, 16, 0, &[(0x0A, 7)]),
            cmd(16, 429, 17, 0, &[(0x08, 10), (0x0A, 10)]),
            cmd(17, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("DECLARE_MISSIONS_PASSED_FLAG (savecount1)"),
            "{out}"
        );
        assert!(out.contains("DECLARE_FINISH_SCORE (5000000)"), "{out}");
        assert!(out.contains("DECLARE_TOTAL_MISSIONS (22)"), "{out}");
        assert!(
            out.contains("DECLARE_SECRETS_PASSED_FLAG (savecount1)"),
            "{out}"
        );
        assert!(out.contains("DECLARE_GANG_ONE_MISSIONS_TOTAL (7)"), "{out}");
        assert!(
            out.contains("DECLARE_GANG_ONE_MISSION_FLAG (savecount1, savecount1)"),
            "{out}"
        );
    }

    #[test]
    fn door_declares() {
        let s = scr(seq([
            // S1: block (16,31,3), BOTTOM, ANY_PLAYER_ONE_CAR, close-on-fail.
            cmd(
                1,
                375,
                2,
                0,
                &[
                    (0x0C, 16 | (31 << 8)),
                    (0x0E, 3 | (4 << 8)),
                    (0x10, 6 << 8),
                    (0x12, 3),
                ],
            ),
            // D2: block (10,20,2), TOP, gr 1, ONE_MODEL, delay 5, check rect,
            // flip, target model 27 (ICECREAM).
            cmd(
                2,
                379,
                3,
                0,
                &[
                    (0x0C, 10 | (20 << 8)),
                    (0x0E, 2 | (3 << 8)),
                    (0x10, 1 | (3 << 8)),
                    (0x12, 5 << 8),
                    (0x14, 40960),
                    (0x16, 2),
                    (0x1A, 5),
                    (0x1C, 32768),
                    (0x22, 1),
                    (0x24, 32768),
                    (0x28, 1),
                    (0x2A, 27),
                ],
            ),
            cmd(3, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains(
                "DOOR_DATA door1 = SINGLE (16, 31, 3) (0.0, 0.0, 0.0, 0.0, 0.0) BOTTOM 0 ANY_PLAYER_ONE_CAR CLOSE_WHEN_OPEN_RULE_FAILS 0 NOT_FLIPPED NOT_REVERSED"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "DOOR_DATA door2 = DOUBLE (10, 20, 2) (10.500, 20.0, 2.0, 4.0, 2.0) TOP 1 ONE_MODEL CLOSE_NEVER 5 FLIP_RIGHT NOT_REVERSED ICECREAM"
            ),
            "{out}"
        );
    }

    #[test]
    fn perform_save_game() {
        let s = scr(seq([
            cmd(7, 214, 8, 0, &[]),
            // trigger 7, rect (44.5, 100.5, 2.0) size (3.0, 1.0), as in bil.scr.
            cmd(
                8,
                438,
                9,
                0,
                &[
                    (0x08, 7),
                    (0x0C, 8192),
                    (0x0E, 11),
                    (0x10, 8192),
                    (0x12, 25),
                    (0x14, 32768),
                    (0x18, 49152),
                    (0x1C, 16384),
                ],
            ),
            cmd(9, 277, 10, 0, &[]),
            cmd(10, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("PERFORM_SAVE_GAME (trigger1, 44.500, 100.500, 2.0, 3.0, 1.0)"),
            "{out}"
        );
        assert!(out.contains("SAVE_GAME ()"), "{out}");
    }

    #[test]
    fn death_arrest_state() {
        let s = scr(seq([
            cmd(1, 5, 2, 0, &[]),
            cmd(2, 432, 3, 0, &[(0x08, 1), (0x0A, 1)]),
            cmd(3, 432, 4, 0, &[(0x08, 1), (0x0A, 0)]),
            cmd(4, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("SET_DEATHARREST_STATE (p1, ON)"), "{out}");
        assert!(out.contains("SET_DEATHARREST_STATE (p1, OFF)"), "{out}");
    }

    #[test]
    fn level_end_arrows() {
        let s = scr(seq([
            cmd(6, 23, 7, 0, &[]),
            // pos (44.5, 99.0, 3.0), arrow 6 — the bil.scr values.
            cmd(
                7,
                441,
                8,
                0,
                &[
                    (0x08, 8192),
                    (0x0A, 11),
                    (0x0C, 49152),
                    (0x0E, 24),
                    (0x10, 49152),
                    (0x14, 6),
                ],
            ),
            cmd(8, 440, 9, 0, &[(0x08, 6), (0x0C, 6)]),
            cmd(9, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("LEVEL_END_POINT_ARROW_AT (arrow1, 44.500, 99.0, 3.0)"),
            "{out}"
        );
        assert!(
            out.contains("LEVEL_END_POINT_ARROW_AT (arrow1, arrow1)"),
            "{out}"
        );
    }

    #[test]
    fn store_getters() {
        let s = scr(seq([
            cmd(1, 5, 48, 0, &[]),
            cmd(48, 276, 2, 0, &[]),
            cmd(2, 195, 3, 0, &[(0x08, 1), (0x0A, 48)]),
            cmd(3, 197, 4, 0, &[(0x08, 1), (0x0A, 48)]),
            cmd(4, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("STORE_SCORE (p1, savecount1)"), "{out}");
        assert!(out.contains("STORE_MULTIPLIER (p1, savecount1)"), "{out}");
    }

    #[test]
    fn remove_weapons() {
        let s = scr(seq([
            cmd(1, 5, 2, 0, &[]),
            cmd(2, 256, 3, 0, &[(0x08, 1)]),
            cmd(3, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("REMOVE_WEAPONS (p1)"), "{out}");
    }

    #[test]
    fn set_char_shooting_skill() {
        let s = scr(seq([
            cmd(457, 6, 2, 0, &[]),
            cmd(2, 238, 3, 0, &[(0x08, 457), (0x0A, 2)]),
            cmd(3, 238, 4, 0, &[(0x08, 457), (0x0A, 0)]),
            cmd(4, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("SET_CHAR_SHOOTING_SKILL (chr1, CRACK_SHOT)"),
            "{out}"
        );
        assert!(
            out.contains("SET_CHAR_SHOOTING_SKILL (chr1, CRAP_SHOT)"),
            "{out}"
        );
    }

    #[test]
    fn singles_fav_nocollide_stopphone() {
        let s = scr(seq([
            cmd(459, 6, 2, 0, &[]),
            cmd(165, 9, 3, 0, &[]),
            cmd(266, 14, 4, 0, &[]),
            cmd(2, 408, 3, 0, &[(0x08, 459), (0x0C, 70)]),
            cmd(3, 173, 4, 0, &[(0x08, 165)]),
            cmd(4, 229, 5, 0, &[(0x08, 266)]),
            cmd(5, 400, 6, 0, &[(0x08, 459), (0x0A, 1)]),
            cmd(6, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("SET_FAVOURITE_MODEL (chr1, VTYPE)"), "{out}");
        assert!(out.contains("SET_ENTER_CONTROL_STATUS (chr1, ON)"), "{out}");
        assert!(out.contains("SET_CAR_NO_COLLIDE (auto1)"), "{out}");
        assert!(out.contains("STOP_PHONE (obj1)"), "{out}");
    }

    #[test]
    fn pairs_cranes_station_bonus_lock() {
        let s = scr(seq([
            cmd(30, 36, 31, 0, &[]),
            cmd(457, 6, 458, 0, &[]),
            cmd(764, 9, 765, 0, &[]),
            cmd(20, 401, 21, 0, &[]),
            cmd(3, 248, 4, 0, &[(0x08, 30)]),
            cmd(4, 249, 5, 0, &[(0x08, 30)]),
            cmd(5, 286, 6, 0, &[(0x08, 1063)]),
            cmd(6, 360, 7, 0, &[(0x08, 457)]),
            cmd(7, 278, 8, 0, &[(0x08, 764), (0x0A, 5)]),
            // START_BONUS3: NO_ZONE, CHAR, count 30, time 3600, occupation
            // 51, attack car 54 (MERC), by rocket launcher, bonus var 20.
            cmd(
                8,
                290,
                9,
                0,
                &[
                    (0x08, 0xFFFF),
                    (0x0A, 1 | (0xFE << 8)),
                    (0x0C, 30),
                    (0x0E, 51),
                    (0x10, 3600),
                    (0x12, 54),
                    (0x18, 20),
                    (0x1A, 17),
                ],
            ),
            cmd(9, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("ENABLE_CRANE (crane1)"), "{out}");
        assert!(out.contains("DISABLE_CRANE (crane1)"), "{out}");
        assert!(out.contains("SET_STATION_INFO (#1063, NO_TRAIN)"), "{out}");
        assert!(out.contains("MAKE_CHAR_DO_NOTHING (chr1)"), "{out}");
        assert!(
            out.contains("CHANGE_CAR_LOCK (auto1, LOCKOUT_PLAYER)"),
            "{out}"
        );
        assert!(
            out.contains(
                "bonus1 = START_BONUS_CHECK (NO_ZONE, 3600, 30, 0, CHAR, NOT_EXCLUSIVE, BY_ROCKET_LAUNCHER, TANK, NO_OCCUPATION, NONE)"
            ),
            "{out}"
        );
    }

    #[test]
    fn blank_lines_after_blocks() {
        let spaced = add_block_spacing(
            "IF (x)\n  DO_NOWT\nENDIF\nSET count1 = 1\nWHILE (y)\n  DO_NOWT\nENDWHILE\nRETURN\n\nFUNCTION function2:\n",
        );
        // Blank after ENDIF and ENDWHILE, none between them and closers,
        // and no doubled blank before the next FUNCTION.
        assert!(spaced.contains("ENDIF\n\nSET count1 = 1"), "{spaced}");
        assert!(spaced.contains("ENDWHILE\n\nRETURN"), "{spaced}");
        assert!(spaced.contains("RETURN\n\nFUNCTION function2:"), "{spaced}");
        assert!(!spaced.contains("\n\n\n"), "{spaced}");

        let nested = add_block_spacing("WHILE (y)\n  IF (x)\n    DO_NOWT\n  ENDIF\nENDWHILE\n");
        assert!(
            nested.contains("ENDIF\nENDWHILE\n"),
            "nested closers stay together:\n{nested}"
        );
    }

    #[test]
    fn model_names_in_declarations() {
        let s = scr(seq([
            // OBJ_DECSET_3D: pos zero, rot 90, model 130 (CAR_SHOP).
            cmd(5, 16, 6, 0, &[(0x18, 130), (0x1A, 90)]),
            // OBJ_DECSET_2D_STR: model 130, shop type 250.
            cmd(6, 19, 7, 0, &[(0x18, 130), (0x1A, 90), (0x1C, 250)]),
            // GENERATOR_DECSET4: rot 0, obj 281 (POWERGEN), delays 100/200.
            cmd(7, 32, 8, 0, &[(0x1A, 281), (0x1C, 100), (0x1E, 200)]),
            // SOUND_DECSET: sound 33 (BOMB_TICK), play instant.
            cmd(8, 327, 9, 0, &[(0x18, 33 | (1 << 8))]),
            // PARKED_CAR_DECSET_3D: remap 0, rot 90, model 54 (TANK).
            cmd(9, 426, 10, 0, &[(0x18, 90), (0x1C, 54), (0x1E, 0xFFFF)]),
            cmd(10, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("OBJ_DATA obj1 = (0.0, 0.0, 0.0) 90 CAR_SHOP"),
            "{out}"
        );
        assert!(
            out.contains("OBJ_DATA obj2 = (0.0, 0.0, 0.0) 90 CAR_SHOP MACHINEGUN_SHOP"),
            "{out}"
        );
        assert!(
            out.contains("GENERATOR gen1 = (0.0, 0.0, 0.0) 0 POWERGEN 100 200"),
            "{out}"
        );
        assert!(
            out.contains("SOUND sound1 = (0.0, 0.0, 0.0) BOMB_TICK PLAY_INSTANT"),
            "{out}"
        );
        assert!(
            out.contains("PARKED_CAR_DATA auto1 = (0.0, 0.0, 0.0) 0 90 TANK"),
            "{out}"
        );
    }

    #[test]
    fn thread_declares() {
        let s = scr(seq([
            cmd(1, 5, 2, 0, &[]),
            cmd(2, 213, 3, 0, &[(0x0E, 20), (0x10, 1), (0x12, 30)]),
            cmd(
                3,
                212,
                4,
                0,
                &[(0x0E, 20), (0x10, 1), (0x12, 130 | (109 << 8)), (0x14, 6)],
            ),
            cmd(
                4,
                214,
                5,
                0,
                &[
                    (0x0E, 20),
                    (0x10, 49152),
                    (0x12, 39),
                    (0x14, 16384),
                    (0x16, 34),
                    (0x18, 32768),
                    (0x1E, 1),
                    (0x20, 16384),
                    (0x24, 1),
                ],
            ),
            cmd(5, 210, 6, 0, &[]),
            cmd(20, T_FUNCTION, 21, 0, &[]),
            cmd(30, 9, 31, 0, &[]),
            cmd(31, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains(
                "THREAD_TRIGGER trigger1 = THREAD_WAIT_FOR_ANSWER_PHONE (p1, auto1, answer_phone:)"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "THREAD_TRIGGER trigger2 = THREAD_WAIT_FOR_CHAR_IN_BLOCK (p1, 130, 109, 6, answer_phone:)"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "THREAD_TRIGGER trigger3 = THREAD_WAIT_FOR_CHAR_IN_AREA (p1, 159.0, 137.0, 2.0, 4.0, 1.0, answer_phone:)"
            ),
            "{out}"
        );
        assert!(out.contains("THREAD_TRIGGER trigger4\n"), "{out}");
    }

    #[test]
    fn mission_frequency_batch() {
        let s = scr(seq([
            cmd(50, 14, 51, 0, &[]),
            // CHECK_OBJ_MODEL (50, 282) in an IF.
            cmd(1, 362, 3, 0, &[(0x08, 50), (0x0C, 282)]),
            cmd(2, 444, 4, 0, &[(0x08, 50)]),
            if_jump(3, 2, 0, 0, 4),
            cmd(4, 205, 5, 0, &[(0x08, 50)]),
            // EXPLODE_NO_RING2 at (2.0, 3.0, 4.0) as Fix16 i32s.
            cmd(5, 406, 6, 0, &[(0x08, 32768), (0x0C, 49152), (0x12, 1)]),
            cmd(6, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("IF (CHECK_OBJ_MODEL(obj1, POWERGEN_DEAD))"),
            "{out}"
        );
        assert!(out.contains("FORCE_CLEANUP (obj1)"), "{out}");
        assert!(
            out.contains("ADD_PATROL_POINT (obj1, 0.0, 0.0, 0.0)"),
            "{out}"
        );
        assert!(out.contains("EXPLODE_NO_RING (2.0, 3.0, 4.0)"), "{out}");
    }

    #[test]
    fn mission_batch_two() {
        let s = scr(seq([
            cmd(50, 6, 51, 0, &[]),
            cmd(1, 355, 3, 0, &[(0x08, 50)]),
            cmd(2, 364, 4, 0, &[(0x08, 50), (0x0A, 7), (0x0C, 1)]),
            if_jump(3, 2, 0, 0, 4),
            cmd(
                4,
                330,
                5,
                0,
                &[(0x08, 50), (0x0C, 0), (0x0E, 51), (0x10, 50)],
            ),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("IF (HAS_CHAR_BEEN_ARRESTED(chr1))"), "{out}");
        assert!(
            out.contains("SET_CHAR_GRAPHIC_TYPE (chr1, GANG_GRAPHIC, 7)"),
            "{out}"
        );
        assert!(
            out.contains("chr1 = CREATE_CHAR_INSIDE_CAR (chr1) 0 NO_OCCUPATION END"),
            "{out}"
        );
    }

    #[test]
    fn mission_batch_three() {
        let s = scr(seq([
            cmd(50, 6, 51, 0, &[]),
            cmd(1, 188, 3, 0, &[(0x08, 50), (0x0A, 50)]),
            cmd(2, 306, 4, 0, &[(0x08, 50), (0x0A, 1)]),
            if_jump(3, 2, 0, 0, 4),
            cmd(4, 315, 5, 0, &[(0x08, 50), (0x0A, 56), (0x0C, 51)]),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(
            out.contains("IF (GET_CAR_INFO_FROM_CRANE(chr1, chr1))"),
            "{out}"
        );
        assert!(
            out.contains("SET_CHAR_DRIVE_AGGRESSION (chr1, ON)"),
            "{out}"
        );
        assert!(
            out.contains("SET_CHAR_OBJECTIVE (chr1, FOLLOW_CAR_ON_FOOT_WITH_OFFSET, #51, 0, 0.0)"),
            "{out}"
        );
    }

    #[test]
    fn mission_batch_four() {
        let s = scr(seq([
            cmd(50, 6, 51, 0, &[]),
            cmd(1, 369, 3, 0, &[(0x08, 50)]),
            cmd(2, 407, 4, 0, &[(0x08, 50), (0x0A, 0)]),
            if_jump(3, 2, 0, 0, 4),
            cmd(4, 299, 5, 0, &[(0x08, 54)]),
            cmd(5, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("IF (IS_BUS_FULL(chr1))"), "{out}");
        assert!(out.contains("SET_ALL_CONTROLS_STATUS (chr1, OFF)"), "{out}");
        assert!(out.contains("SETUP_MODELCHECK_DESTROY (TANK)"), "{out}");
    }

    #[test]
    fn final_singles() {
        let s = scr(seq([
            cmd(50, 6, 51, 0, &[]),
            cmd(1, 166, 2, 0, &[(0x08, 50)]),
            cmd(2, 368, 3, 0, &[(0x08, 50)]),
            cmd(3, 237, 4, 0, &[(0x08, 50), (0x0A, 3)]),
            cmd(4, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("ORDER_DRIVER_OUT_CAR (chr1)"), "{out}");
        assert!(out.contains("STOP_CHAR_DRIVING (chr1)"), "{out}");
        assert!(
            out.contains("SET_MIN_MEMBERS_BEFORE_GROUP_SPLITS (chr1, 3)"),
            "{out}"
        );
    }

    #[test]
    fn merge_base_names_resolves_mission_refs() {
        let mut base = scr(seq([
            cmd(1, 5, 10, 0, &[]),
            cmd(10, 276, 11, 0, &[]),
            cmd(11, 21, 20, 0, &[]),
            cmd(20, T_FUNCTION, 21, 0, &[]),
            cmd(21, 60, -1, 0, &[]),
        ]));
        base.strings.push(crate::scr::StringEntry {
            offset: 0,
            str_id: 45,
            zone_idx: 0,
            kind: 17,
            length: 9,
            text: "krisgang".to_string(),
        });
        let mut mission = scr(seq([
            cmd(50, 6, 1130, 0, &[]),
            cmd(1130, 340, 1131, 0, &[(0x08, 10), (0x0A, 5)]),
            cmd(1131, 21, 1132, 0, &[]),
            cmd(1132, 258, 1133, 0, &[(0x08, 50), (0x0A, 45)]),
            cmd(1133, 60, -1, 0, &[]),
        ]));
        mission.is_mission = true;
        merge_base_names(&mut mission, &base);
        let out = render_code(&mission);
        // Base-script counter resolves; mission counter continues numbering.
        assert!(out.contains("SET savecount1 = 5"), "{out}");
        assert!(out.contains("COUNTER count2 = 0"), "{out}");
        // Gang name comes from the adopted base string table.
        assert!(out.contains("ADD_CHAR_TO_GANG (chr1, krisgang)"), "{out}");
    }

    #[test]
    fn heuristic_function_names() {
        let mut s = scr(seq([
            cmd(20, T_FUNCTION, 21, 0, &[]),
            // Phone-template body with gang string 45.
            cmd(21, 329, 22, 0, &[(0x18, 45)]),
            cmd(22, T_RETURN, 30, 0, &[]),
            cmd(30, T_FUNCTION, 31, 0, &[]),
            cmd(31, 438, 32, 0, &[(0x08, 99)]),
            cmd(32, T_RETURN, 40, 0, &[]),
            cmd(40, T_FUNCTION, 41, 0, &[]),
            cmd(41, 274, 42, 0, &[(0x08, 60)]),
            cmd(42, T_RETURN, 60, 0, &[]),
            cmd(60, 78, 61, 0, &[(0x08, 20)]),
            cmd(61, 60, -1, 0, &[]),
        ]));
        s.strings.push(crate::scr::StringEntry {
            offset: 0,
            str_id: 45,
            zone_idx: 0,
            kind: 17,
            length: 9,
            text: "krisgang".to_string(),
        });
        s.strings.push(crate::scr::StringEntry {
            offset: 20,
            str_id: 60,
            zone_idx: 0,
            kind: 21,
            length: 11,
            text: "bil_ke1.mis".to_string(),
        });
        let out = render_code(&s);
        assert!(out.contains("FUNCTION krisgang_phone:"), "{out}");
        assert!(out.contains("FUNCTION perform_save_game:"), "{out}");
        assert!(out.contains("FUNCTION launch_bil_ke1:"), "{out}");
        // GOSUB references pick up the descriptive name too.
        assert!(out.contains("GOSUB krisgang_phone:"), "{out}");
    }

    #[test]
    fn while_exec() {
        let s = scr(seq([
            cmd(1, 242, 5, 1, &[(0x08, 7)]),
            cmd(2, 257, 8, 1, &[]),
            if_jump(5, 2, 0, 0, 9),
            cmd(8, T_GOTO, 1, 1, &[(0x08, 5)]),
            cmd(9, 60, -1, 0, &[]),
        ]));
        let out = render_code(&s);
        assert!(out.contains("WHILE_EXEC (IS_CHAR_IN_ZONE"), "{out}");
        assert!(out.contains("\nENDWHILE\n"), "{out}");
        assert!(!out.contains("GOTO"), "{out}");
    }
}
