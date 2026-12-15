use crate::opcodes::opcode_name;
use crate::scr::{
    fmt_fix, read_fix16, read_i16, read_i32, read_u16, read_u8, Command, ScrFile, StringEntry,
};

pub fn render_script(scr: &ScrFile) -> String {
    let mut out = String::new();
    out.push_str("// GTA2 SCR viewer - decompiled listing (best-effort)\n");
    out.push_str(&format!(
        "// script_data: {} bytes, string_table_size: {}, strings: {}, commands: {}\n",
        scr.script_data.len(),
        scr.string_table_size,
        scr.strings.len(),
        scr.commands.len()
    ));
    for w in &scr.warnings {
        out.push_str(&format!("// warning: {w}\n"));
    }
    out.push('\n');

    out.push_str("// --- Base pointers (non-zero) ---\n");
    for (i, off) in scr.base_pointer_commands().iter().take(400) {
        if let Some(cmd) = scr.commands.iter().find(|c| c.offset == *off as usize) {
            out.push_str(&format!(
                "// ptr[{:>4}] -> {:>5}  (cmd_this {:>4}, type {:>4} {})\n",
                i,
                off,
                cmd.cmd_this,
                cmd.cmd_type,
                opcode_name(cmd.cmd_type)
            ));
        } else {
            out.push_str(&format!("// ptr[{:>4}] -> {:>5}\n", i, off));
        }
    }
    let total_ptrs = scr.base_pointer_commands().len();
    if total_ptrs > 400 {
        out.push_str(&format!(
            "// ... ({} more base pointers)\n",
            total_ptrs - 400
        ));
    }
    out.push('\n');

    out.push_str("// --- String table ---\n");
    for (idx, s) in scr.strings.iter().enumerate().take(500) {
        out.push_str(&format!(
            "// str#{:<3} @{:<5} id={:<5} zone={:<4} type={:<4} len={:<3} {:?}\n",
            idx, s.offset, s.str_id, s.zone_idx, s.kind, s.length, s.text
        ));
    }
    if scr.strings.len() > 500 {
        out.push_str(&format!(
            "// ... ({} more strings)\n",
            scr.strings.len() - 500
        ));
    }
    out.push('\n');

    out.push_str("// --- Commands ---\n");
    for cmd in &scr.commands {
        out.push_str(&format_command(scr, cmd));
        out.push('\n');
    }
    out
}

/// Compact `NAME args` form used for condition atoms and decompiled lines.
pub fn command_summary(scr: &ScrFile, cmd: &Command) -> String {
    let name = opcode_name(cmd.cmd_type);
    let args = decode_args(scr, cmd);
    if args.is_empty() {
        name.to_string()
    } else {
        format!("{} {}", name, args)
    }
}

/// Substitute merged base-script names for `#index` references in listing
/// lines (mission scripts opened together with their base script).
fn substitute_external(text: &str, scr: &ScrFile) -> String {
    if scr.external_vars.is_empty() {
        return text.to_string();
    }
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
                    if let Some(name) = scr.external_vars.get(&n) {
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

pub fn format_command(scr: &ScrFile, cmd: &Command) -> String {
    let name = opcode_name(cmd.cmd_type);
    let args = substitute_external(&decode_args(scr, cmd), scr);
    let next = if cmd.cmd_next < 0 {
        "END".to_string()
    } else if let Some(abs) = cmd.next_abs {
        format!("next=#{}(@{})", cmd.cmd_next, abs)
    } else {
        format!("next=#{}", cmd.cmd_next)
    };
    let raw = hex_preview(&cmd.bytes, 48);
    format!(
        "{:05} [{:04}] {:<32} {:<68} ret={} {}  {}",
        cmd.offset, cmd.cmd_this, name, args, cmd.return_value, next, raw
    )
}

fn hex_preview(bytes: &[u8], max: usize) -> String {
    let n = bytes.len().min(max);
    let mut s = String::new();
    for (i, b) in bytes[..n].iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{:02X}", b));
    }
    if bytes.len() > max {
        s.push_str(" ...");
    }
    format!("[{}]", s)
}

fn decode_args(scr: &ScrFile, cmd: &Command) -> String {
    let b = &cmd.bytes;
    match cmd.cmd_type {
        0 => String::new(),
        5 => format!(
            "ped=#{} pos={} rot={} remap={}",
            read_u16(b, 0x08).unwrap_or(0),
            fmt_pos(b, 0x0C),
            read_u16(b, 0x18).unwrap_or(0),
            read_i16(b, 0x1A).unwrap_or(0)
        ),
        6 => format!("ped=#{}", read_u16(b, 0x08).unwrap_or(0)),
        7 | 8 => format!(
            "ped=#{} pos={} rot={} remap={} occupation={} ({})",
            read_u16(b, 0x08).unwrap_or(0),
            fmt_pos(b, 0x0C),
            read_u16(b, 0x18).unwrap_or(0),
            read_i16(b, 0x1A).unwrap_or(0),
            read_i16(b, 0x1C).unwrap_or(0),
            occupation_name(read_i16(b, 0x1C).unwrap_or(0))
        ),
        9 => format!("car=#{}", read_u16(b, 0x08).unwrap_or(0)),
        10..=13 => format!(
            "car=#{} pos={} rot={} remap={} model={} trailer={}",
            read_u16(b, 0x08).unwrap_or(0),
            fmt_pos(b, 0x0C),
            read_u16(b, 0x18).unwrap_or(0),
            read_i16(b, 0x1A).unwrap_or(0),
            read_i16(b, 0x1C).unwrap_or(0),
            read_i16(b, 0x1E).unwrap_or(-1)
        ),
        14 => format!("obj=#{}", read_u16(b, 0x08).unwrap_or(0)),
        15 | 16 | 17 | 18 | 19 | 20 | 587 | 588 => {
            let model = read_u16(b, 0x18).unwrap_or(0);
            format!(
                "obj=#{} pos={} model=#{} ({}) rot={} value/shop={}",
                read_u16(b, 0x08).unwrap_or(0),
                fmt_pos(b, 0x0C),
                model,
                object_name(model),
                read_u16(b, 0x1A).unwrap_or(0),
                read_u8(b, 0x1C).unwrap_or(0)
            )
        }
        21 | 22 => format!(
            "counter=#{} value={}",
            read_u16(b, 0x08).unwrap_or(0),
            read_i16(b, 0x0A).unwrap_or(0)
        ),
        23 => "cleared at load (no args)".to_string(),
        27..=32 => format!(
            "obj=#{} pos={} rot={} id={} delay={}-{} ammo={}",
            read_u16(b, 0x08).unwrap_or(0),
            fmt_pos(b, 0x0C),
            read_u16(b, 0x18).unwrap_or(0),
            read_u16(b, 0x1A).unwrap_or(0),
            read_u16(b, 0x1C).unwrap_or(0),
            read_u16(b, 0x1E).unwrap_or(0),
            read_u8(b, 0x20).unwrap_or(0)
        ),
        59 => "level_start".to_string(),
        60 => "level_end".to_string(),
        61 => format!(
            "thread=#{} start=#{}",
            read_u16(b, 0x08).unwrap_or(0),
            read_u16(b, 0x0A).unwrap_or(0)
        ),
        62 => format!("thread=#{}", read_u16(b, 0x0A).unwrap_or(0)),
        67 => "function".to_string(),
        68 => "return".to_string(),
        74 => format!(
            "is_or={} jump=#{}",
            read_u8(b, 0x08).unwrap_or(0),
            read_u16(b, 0x0A).unwrap_or(0)
        ),
        76 => "else".to_string(),
        86 => format!("#{} < {}", read_u16(b, 0x08).unwrap_or(0), read_i16(b, 0x0A).unwrap_or(0)),
        87 => format!("#{} < #{}", read_u16(b, 0x08).unwrap_or(0), read_u16(b, 0x0A).unwrap_or(0)),
        88 => format!("#{} <= {}", read_u16(b, 0x08).unwrap_or(0), read_i16(b, 0x0A).unwrap_or(0)),
        89 => format!("#{} <= #{}", read_u16(b, 0x08).unwrap_or(0), read_u16(b, 0x0A).unwrap_or(0)),
        90 => format!("#{} > {}", read_u16(b, 0x08).unwrap_or(0), read_i16(b, 0x0A).unwrap_or(0)),
        91 => format!("#{} > #{}", read_u16(b, 0x08).unwrap_or(0), read_u16(b, 0x0A).unwrap_or(0)),
        92 => format!("#{} >= {}", read_u16(b, 0x08).unwrap_or(0), read_i16(b, 0x0A).unwrap_or(0)),
        93 => format!("#{} >= #{}", read_u16(b, 0x08).unwrap_or(0), read_u16(b, 0x0A).unwrap_or(0)),
        94 => format!("#{} = {}", read_u16(b, 0x08).unwrap_or(0), read_i16(b, 0x0A).unwrap_or(0)),
        95 => format!("#{} = #{}", read_u16(b, 0x08).unwrap_or(0), read_u16(b, 0x0A).unwrap_or(0)),
        85 => format_raw_words(b, 0x08, 16),
        98 => format!(
            "is_or={} jump=#{}",
            read_u8(b, 0x08).unwrap_or(0),
            read_u16(b, 0x0A).unwrap_or(0)
        ),
        96 | 97 => format!("counter=#{}", read_u16(b, 0x08).unwrap_or(0)),
        101 | 323 => format!("zone {}", format_raw_words(b, 0x08, 16)),
        102 => format!(
            "cars={} good={} bad={} police_car={} peds={} mugger={} car_thief={} elvis={} gang_ped={} police_ped={} gang_car={}",
            read_u16(b, 0x08).unwrap_or(0),
            read_u16(b, 0x0A).unwrap_or(0),
            read_u16(b, 0x0C).unwrap_or(0),
            read_u16(b, 0x0E).unwrap_or(0),
            read_u16(b, 0x10).unwrap_or(0),
            read_u16(b, 0x12).unwrap_or(0),
            read_u16(b, 0x14).unwrap_or(0),
            read_u16(b, 0x16).unwrap_or(0),
            read_u16(b, 0x18).unwrap_or(0),
            read_u16(b, 0x1A).unwrap_or(0),
            read_u16(b, 0x1C).unwrap_or(0)
        ),
        117 | 118 | 279 | 321 | 489 => {
            let id = read_i16(b, 0x08).or_else(|| read_i16(b, 0x0A)).unwrap_or(0);
            match lookup_string(scr, id) {
                Some(s) => format!("id={} ({:?})", id, s.text),
                None => format!("id={}", id),
            }
        }
        211..=214 => format!(
            "thread=#{} id={} start=#{} ped=#{} car/phone=#{}",
            read_u16(b, 0x08).unwrap_or(0),
            read_i16(b, 0x0C).unwrap_or(0),
            read_u16(b, 0x0E).unwrap_or(0),
            read_u16(b, 0x10).unwrap_or(0),
            read_u16(b, 0x12).unwrap_or(0)
        ),
        223 => format!(
            "gang=#{}{} weapons=[{}, {}, {}] arrow={} kill_respect={} pos={} car_model={} car_remap={}",
            string_or_id(scr, read_i16(b, 0x08).unwrap_or(0)),
            remap_suffix(read_u8(b, 0x0A)),
            read_u8(b, 0x0B).unwrap_or(0),
            read_u8(b, 0x0C).unwrap_or(0),
            read_u8(b, 0x0D).unwrap_or(0),
            read_u8(b, 0x0E).unwrap_or(0),
            read_u8(b, 0x0F).unwrap_or(0),
            fmt_pos(b, 0x10),
            read_u16(b, 0x1C).unwrap_or(0),
            read_i16(b, 0x1E).unwrap_or(0)
        ),
        226 => format!(
            "level={} time={}",
            read_i32(b, 0x08).unwrap_or(0),
            read_u16(b, 0x0C).unwrap_or(0)
        ),
        263 => named_words(
            b,
            0x08,
            &[
                "brief", "counter1", "counter3b", "mission2", "counter2", "counter3", "counter4",
                "counter5", "gang", "respect", "mission1",
            ],
        ),
        272 => "mission_start".to_string(),
        273 => "mission_end".to_string(),
        275 | 276 => format!("counter=#{}", read_u16(b, 0x08).unwrap_or(0)),
        285 => named_words(
            b,
            0x08,
            &["platform", "passengers", "freight", "boxcar"],
        ),
        287 => format!(
            "pos=({}, {}) station_type={}",
            read_fix16(b, 0x08).map(fmt_fix).unwrap_or("?".into()),
            read_fix16(b, 0x0C).map(fmt_fix).unwrap_or("?".into()),
            read_u8(b, 0x10).unwrap_or(0)
        ),
        288 => format!(
            "zone={} subtype={} remap={} target={} exclusive={} id={} time={} alt_car={} reward={} ptr=#{} death={}",
            string_or_id(scr, read_i16(b, 0x08).unwrap_or(0)),
            read_u8(b, 0x0A).unwrap_or(0),
            read_i16(b, 0x0B).unwrap_or(0),
            read_u8(b, 0x0C).unwrap_or(0),
            read_u8(b, 0x0D).unwrap_or(0),
            read_u16(b, 0x0E).unwrap_or(0),
            read_u16(b, 0x10).unwrap_or(0),
            read_i16(b, 0x12).unwrap_or(0),
            read_u16(b, 0x14).unwrap_or(0),
            read_u16(b, 0x18).unwrap_or(0),
            read_u8(b, 0x1A).unwrap_or(0)
        ),
        327 => format!(
            "sound=#{} pos={} id={} play_type={}",
            read_u16(b, 0x08).unwrap_or(0),
            fmt_pos(b, 0x0C),
            read_u8(b, 0x18).unwrap_or(0),
            read_u8(b, 0x19).unwrap_or(0)
        ),
        373 => format!("level={}", read_u16(b, 0x0A).unwrap_or(0)),
        378..=381 => format!(
            "door=#{} block=({},{},{}) face={} group={} open={} close={} delay={}",
            read_u16(b, 0x08).unwrap_or(0),
            read_u8(b, 0x0C).unwrap_or(0),
            read_u8(b, 0x0D).unwrap_or(0),
            read_u8(b, 0x0E).unwrap_or(0),
            read_u8(b, 0x0F).unwrap_or(0),
            read_u8(b, 0x10).unwrap_or(0),
            read_u8(b, 0x11).unwrap_or(0),
            read_u8(b, 0x12).unwrap_or(0),
            read_u8(b, 0x13).unwrap_or(0)
        ),
        401 => named_words(
            b,
            0x08,
            &["bonus", "counter", "unknown1", "unknown2"],
        ),
        422 => named_words(
            b,
            0x08,
            &["trigger", "brief", "obj", "player", "weapon", "unused"],
        ),
        423 => format!(
            "bonus={} timer={} time_limit={} onscreen={} counter={} target={} brief={} player={} reward_type={} reward={}",
            read_u16(b, 0x08).unwrap_or(0),
            read_u16(b, 0x0A).unwrap_or(0),
            read_i32(b, 0x0C).unwrap_or(0),
            read_u16(b, 0x10).unwrap_or(0),
            read_u16(b, 0x12).unwrap_or(0),
            read_u16(b, 0x14).unwrap_or(0),
            read_u16(b, 0x16).unwrap_or(0),
            read_u16(b, 0x18).unwrap_or(0),
            read_u16(b, 0x1A).unwrap_or(0),
            read_i32(b, 0x1C).unwrap_or(0)
        ),
        425..=428 => format!(
            "car=#{} pos={} rot={} remap={} model=#{} trailer={}",
            read_u16(b, 0x08).unwrap_or(0),
            fmt_pos(b, 0x0C),
            read_u16(b, 0x18).unwrap_or(0),
            read_u8(b, 0x1A).unwrap_or(0),
            read_u16(b, 0x1C).unwrap_or(0),
            read_i16(b, 0x1E).unwrap_or(-1)
        ),
        _ => format_raw_words(b, 0x08, 16),
    }
}

fn fmt_pos(b: &[u8], off: usize) -> String {
    let v = |o| read_fix16(b, o).map(fmt_fix).unwrap_or("?".into());
    format!("({}, {}, {})", v(off), v(off + 4), v(off + 8))
}

fn format_raw_words(b: &[u8], start: usize, count_bytes: usize) -> String {
    let end = (start + count_bytes).min(b.len());
    let mut parts = Vec::new();
    let mut off = start;
    while off + 2 <= end {
        parts.push(read_i16(b, off).unwrap_or(0).to_string());
        off += 2;
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("args[{}]", parts.join(", "))
    }
}

fn named_words(b: &[u8], start: usize, names: &[&str]) -> String {
    let parts: Vec<String> = names
        .iter()
        .enumerate()
        .map(|(i, name)| format!("{}={}", name, read_i16(b, start + i * 2).unwrap_or(0)))
        .collect();
    parts.join(" ")
}

fn remap_suffix(v: Option<u8>) -> String {
    match v {
        Some(0) | None => String::new(),
        Some(v) => format!(" remap={}", v as i8),
    }
}

fn lookup_string(scr: &ScrFile, id: i16) -> Option<&StringEntry> {
    scr.strings.iter().find(|s| s.str_id == id)
}

fn string_or_id(scr: &ScrFile, id: i16) -> String {
    match lookup_string(scr, id) {
        Some(s) if !s.text.is_empty() => format!("\"{}\"", s.text),
        _ => format!("#{}", id),
    }
}

fn object_name(id: u16) -> &'static str {
    match id {
        266 => "SECRET_TOKEN",
        278 => "POWERUP_BOMB",
        279 => "POWERUP_SHIELD",
        280 => "POWERUP_INVULNERABILITY",
        281 => "POWERUP_FAST_RELOAD",
        282 => "POWERUP_ELECTRO_GUN",
        283 => "POWERUP_INVISIBILITY",
        284 => "POWERUP_DOUBLE_DAMAGE",
        285 => "POWERUP_GETOUTTAJAILFREE",
        286 => "POWERUP_COP_BRIBE",
        287 => "POWERUP_KILL_FRENZY",
        288 => "POWERUP_MULTIPLIER",
        289 => "POWERUP_LIFE",
        290 => "POWERUP_HEALTH",
        291 => "POWERUP_ARMOR",
        _ => "OBJ",
    }
}

fn occupation_name(id: i16) -> &'static str {
    match id {
        0 => "PLAYER",
        1 => "EMPTY",
        2 => "GUARD",
        3 => "POLICE",
        4 => "ARMY",
        5 => "GANG",
        _ => "OCC",
    }
}
