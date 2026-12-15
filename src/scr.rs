//! Parser and human-readable formatter for GTA2 `.SCR` mission script files.
//!
//! Layout (from ScriptManager::Load_512330 / GTA2-RE):
//! - u16 base_pointers[6000]  (offsets into script_data)
//! - u8  script_data[65536]
//! - u16 string_table_size
//! - u8  strings[5118]
//!
//! Each command begins with SCR_CMD_HEADER { s16 cmd_this, u16 type, s16 next, s16 return_value }.
//! `cmd_this` and `cmd_next` are indices into the base-pointer table.

use std::collections::BTreeMap;

pub const BASE_POINTERS: usize = 6000;
pub const SCRIPT_DATA_OFFSET: usize = BASE_POINTERS * 2;
pub const SCRIPT_DATA_LEN: usize = 65536;
pub const STRING_TABLE_LEN: usize = 5118;
/// Mission scripts carry 1536 pointers after an 8-byte header
/// (base_ptr_idx, start_cmd, data_len) — see `ScriptManager::LoadMissionScript`.
pub const MISSION_POINTERS: usize = 1536;
pub const MISSION_HEADER_LEN: usize = 8 + MISSION_POINTERS * 2;

#[derive(Debug, Clone)]
pub struct ScrFile {
    pub base_pointers: Vec<u16>,
    pub script_data: Vec<u8>,
    pub string_table_size: u16,
    pub commands: Vec<Command>,
    pub strings: Vec<StringEntry>,
    pub warnings: Vec<String>,
    pub is_mission: bool,
    /// Variable/function names from a base script this mission was merged
    /// with (see `decompile::merge_base_names`); empty when standalone.
    pub external_vars: std::collections::HashMap<i16, String>,
    pub external_funcs: std::collections::HashMap<i16, String>,
}

#[derive(Debug, Clone)]
pub struct Command {
    pub offset: usize, // offset within script_data
    pub cmd_this: i16,
    pub cmd_type: u16,
    pub cmd_next: i16, // index of next command in the base-pointer table
    pub return_value: i16,
    pub bytes: Vec<u8>, // full command bytes (best-effort size)
    pub next_abs: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct StringEntry {
    pub offset: usize,
    pub str_id: i16,
    pub zone_idx: i16,
    pub kind: i16,
    pub length: u8,
    pub text: String,
}

impl ScrFile {
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        let base_len = SCRIPT_DATA_OFFSET + SCRIPT_DATA_LEN + 2 + STRING_TABLE_LEN;
        if data.len() >= base_len {
            Self::parse_base(data)
        } else if data.len() > MISSION_HEADER_LEN {
            Self::parse_mission(data)
        } else {
            Err(format!(
                "File too small for a GTA2 SCR: {} bytes (expected at least {} for a base script, or a mission script header)",
                data.len(),
                base_len
            ))
        }
    }

    fn parse_base(data: &[u8]) -> Result<Self, String> {
        let mut base_pointers = Vec::with_capacity(BASE_POINTERS);
        for i in 0..BASE_POINTERS {
            let v = u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]);
            base_pointers.push(v);
        }
        let script_data = data[SCRIPT_DATA_OFFSET..SCRIPT_DATA_OFFSET + SCRIPT_DATA_LEN].to_vec();
        let st_size_off = SCRIPT_DATA_OFFSET + SCRIPT_DATA_LEN;
        let string_table_size = u16::from_le_bytes([data[st_size_off], data[st_size_off + 1]]);
        let strings_raw = &data[st_size_off + 2..st_size_off + 2 + STRING_TABLE_LEN];
        let strings = parse_string_table(strings_raw, string_table_size as usize);

        let mut warnings = Vec::new();
        let commands = collect_commands(&base_pointers, &script_data, &mut warnings);

        Ok(Self {
            base_pointers,
            script_data,
            string_table_size,
            commands,
            strings,
            warnings,
            is_mission: false,
            external_vars: std::collections::HashMap::new(),
            external_funcs: std::collections::HashMap::new(),
        })
    }

    /// Parse a mission script (the smaller per-mission `.scr` files).
    ///
    /// Layout (from `ScriptManager::LoadMissionScript`):
    /// `u16 base_ptr_idx, u16 start_cmd, u32 data_len,
    ///  u16 pointers[1536], u8 script_data[data_len]`.
    /// Pointer entries are absolute offsets into the *combined* script
    /// data (base script first), and command headers use combined
    /// indices. To reuse the base-script machinery unchanged, we keep
    /// the combined numbering and prefix the mission data with zeros up
    /// to the first pointer's offset (the base script's size). Mission
    /// files have no string table of their own — in game, strings come
    /// from the base script — so string lookups fall back to `#id`.
    fn parse_mission(data: &[u8]) -> Result<Self, String> {
        let base_ptr_idx = u16::from_le_bytes([data[0], data[1]]) as usize;
        let data_len = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let mut entries = Vec::with_capacity(MISSION_POINTERS);
        for i in 0..MISSION_POINTERS {
            let off = 8 + i * 2;
            entries.push(u16::from_le_bytes([data[off], data[off + 1]]));
        }
        let prefix_len = entries
            .iter()
            .copied()
            .filter(|&e| e != 0)
            .min()
            .unwrap_or(0) as usize;
        let avail = data.len() - MISSION_HEADER_LEN;
        let take = data_len.min(avail);
        let mut warnings = Vec::new();
        if take < data_len {
            warnings.push(format!(
                "Mission script data truncated: header says {data_len} bytes, file has {avail}"
            ));
        }
        let mut script_data = vec![0u8; prefix_len];
        script_data.extend_from_slice(&data[MISSION_HEADER_LEN..MISSION_HEADER_LEN + take]);

        let mut base_pointers = vec![0u16; BASE_POINTERS];
        for (i, &entry) in entries.iter().enumerate() {
            let idx = base_ptr_idx + i;
            if idx < BASE_POINTERS {
                base_pointers[idx] = entry;
            }
        }
        let commands = collect_commands(&base_pointers, &script_data, &mut warnings);
        if commands.is_empty() {
            return Err("No commands found in mission script data.".to_string());
        }
        Ok(Self {
            base_pointers,
            script_data,
            string_table_size: 0,
            commands,
            strings: Vec::new(),
            warnings,
            is_mission: true,
            external_vars: std::collections::HashMap::new(),
            external_funcs: std::collections::HashMap::new(),
        })
    }

    /// Conventional sibling base script for a mission file:
    /// `.../data/<level>/<mission>.scr` -> `.../data/<level>.scr`.
    pub fn sibling_base_path(mission_path: &std::path::Path) -> Option<std::path::PathBuf> {
        let dir = mission_path.parent()?;
        let level = dir.file_name()?.to_str()?;
        let candidate = dir.parent()?.join(format!("{level}.scr"));
        candidate.is_file().then_some(candidate)
    }

    pub fn base_pointer_commands(&self) -> Vec<(usize, u16)> {
        self.base_pointers
            .iter()
            .enumerate()
            .filter_map(|(i, &off)| if off != 0 { Some((i, off)) } else { None })
            .collect()
    }
}

fn parse_string_table(raw: &[u8], table_size: usize) -> Vec<StringEntry> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let limit = table_size.min(raw.len());
    while pos + 9 <= limit {
        let str_id = i16::from_le_bytes([raw[pos], raw[pos + 1]]);
        let zone_idx = i16::from_le_bytes([raw[pos + 2], raw[pos + 3]]);
        let kind = i16::from_le_bytes([raw[pos + 4], raw[pos + 5]]);
        // padding at 6..8
        let length = raw[pos + 8];
        let name_start = pos + 9;
        let name_end = (name_start + length as usize).min(raw.len());
        let name_bytes = &raw[name_start..name_end];
        let text = decode_name(name_bytes);
        out.push(StringEntry {
            offset: pos,
            str_id,
            zone_idx,
            kind,
            length,
            text,
        });
        pos += length as usize + 9;
    }
    out
}

fn decode_name(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end]
        .iter()
        .map(|&b| {
            if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect()
}

fn collect_commands(
    base_pointers: &[u16],
    script: &[u8],
    warnings: &mut Vec<String>,
) -> Vec<Command> {
    // Base pointers are the authoritative command table: `mCmdThis`/`mCmdNext`
    // are indices into that table, not byte offsets.
    let mut offsets: BTreeMap<usize, ()> = BTreeMap::new();
    for &off in base_pointers.iter() {
        let off = off as usize;
        if off != 0 && off + 8 <= script.len() {
            offsets.insert(off, ());
        }
    }
    let sorted: Vec<usize> = offsets.keys().copied().collect();

    let mut cmds = Vec::with_capacity(sorted.len());
    for (i, &off) in sorted.iter().enumerate() {
        if off + 8 > script.len() {
            continue;
        }
        let cmd_this = i16::from_le_bytes([script[off], script[off + 1]]);
        let cmd_type = u16::from_le_bytes([script[off + 2], script[off + 3]]);
        let cmd_next = i16::from_le_bytes([script[off + 4], script[off + 5]]);
        let return_value = i16::from_le_bytes([script[off + 6], script[off + 7]]);
        let next_abs = if cmd_next >= 0 {
            let idx = cmd_next as usize;
            if idx < base_pointers.len() {
                let abs = base_pointers[idx] as usize;
                if abs + 8 <= script.len() {
                    Some(abs)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        // Size = distance to the next base-pointer offset (or 64 bytes for the last one).
        let mut size = if let Some(&next_off) = sorted.get(i + 1) {
            next_off.saturating_sub(off)
        } else {
            64
        };
        size = size.clamp(8, 256);
        if off + size > script.len() {
            size = script.len() - off;
        }

        cmds.push(Command {
            offset: off,
            cmd_this,
            cmd_type,
            cmd_next,
            return_value,
            bytes: script[off..off + size].to_vec(),
            next_abs,
        });
    }

    if cmds.is_empty() {
        warnings.push("No commands found in script data.".to_string());
    }
    cmds
}

pub fn read_i16(bytes: &[u8], off: usize) -> Option<i16> {
    bytes
        .get(off..off + 2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
}
pub fn read_u16(bytes: &[u8], off: usize) -> Option<u16> {
    bytes
        .get(off..off + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}
pub fn read_i32(bytes: &[u8], off: usize) -> Option<i32> {
    bytes
        .get(off..off + 4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
pub fn read_fix16(bytes: &[u8], off: usize) -> Option<f32> {
    read_i32(bytes, off).map(|v| v as f32 / 16384.0)
}
pub fn read_u8(bytes: &[u8], off: usize) -> Option<u8> {
    bytes.get(off).copied()
}

pub fn fmt_fix(v: f32) -> String {
    // show as clean number
    if (v - v.round()).abs() < 0.0001 {
        format!("{:.1}", v)
    } else {
        format!("{:.3}", v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mission_file() -> Vec<u8> {
        // Two commands at local offsets 0 and 12, placed at absolute
        // offset 100 in the combined script data, indices starting at 10.
        let mut mission_data = Vec::new();
        let mut cmd_a = vec![0u8; 12];
        cmd_a[0..2].copy_from_slice(&10i16.to_le_bytes());
        cmd_a[2..4].copy_from_slice(&6u16.to_le_bytes()); // CHAR_DEC
        cmd_a[4..6].copy_from_slice(&11i16.to_le_bytes());
        cmd_a[6..8].copy_from_slice(&1i16.to_le_bytes());
        mission_data.extend_from_slice(&cmd_a);
        let mut cmd_b = vec![0u8; 12];
        cmd_b[0..2].copy_from_slice(&11i16.to_le_bytes());
        cmd_b[2..4].copy_from_slice(&272u16.to_le_bytes()); // MISSIONSTART
        cmd_b[4..6].copy_from_slice(&(-1i16).to_le_bytes());
        mission_data.extend_from_slice(&cmd_b);

        let mut file = Vec::new();
        file.extend_from_slice(&10u16.to_le_bytes()); // base_ptr_idx
        file.extend_from_slice(&11u16.to_le_bytes()); // start_cmd
        file.extend_from_slice(&(mission_data.len() as u32).to_le_bytes());
        for i in 0..MISSION_POINTERS {
            let entry: u16 = match i {
                0 => 100,
                1 => 112,
                _ => 0,
            };
            file.extend_from_slice(&entry.to_le_bytes());
        }
        file.extend_from_slice(&mission_data);
        file
    }

    #[test]
    fn parses_mission_script() {
        let scr = ScrFile::parse(&mission_file()).expect("mission script parses");
        assert_eq!(scr.commands.len(), 2);
        assert_eq!(scr.commands[0].cmd_this, 10);
        assert_eq!(scr.commands[0].cmd_type, 6);
        assert_eq!(scr.commands[0].cmd_next, 11);
        assert_eq!(scr.commands[1].cmd_this, 11);
        assert_eq!(scr.commands[1].cmd_type, 272);
        assert_eq!(scr.base_pointers[10], 100);
        assert!(scr.strings.is_empty());
    }

    #[test]
    fn rejects_tiny_files() {
        assert!(ScrFile::parse(&[0u8; 100]).is_err());
    }
}
