//! Best-effort decompiler for GTA2 `.SCR` scripts.
//!
//! The first slice reconstructs control flow (`IF`, `ELSE`, `WHILE`,
//! `WHILE_EXEC`, `NOT`, `AND`, `OR`) from the binary command graph. Other
//! commands are emitted with the shared compact command formatter.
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
use crate::scr::{read_u16, read_u8, Command, ScrFile};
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

pub fn render_code(scr: &ScrFile) -> String {
    let mut ordered: Vec<&Command> = scr.commands.iter().collect();
    ordered.sort_by_key(|c| c.cmd_this);

    let mut by_index: HashMap<i16, &Command> = HashMap::new();
    for cmd in &ordered {
        by_index.entry(cmd.cmd_this).or_insert(cmd);
    }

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
                let text = command_summary(scr, by_index[&elem.atom]);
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
                push_line(&mut out, indent, "FUNCTION");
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
            _ => push_line(&mut out, indent, &command_summary(scr, cmd)),
        }
        first_line = false;
    }

    if indent > 0 {
        out.push_str(&format!(
            "// warning: {indent} unclosed block(s) at end of script\n"
        ));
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
        let mut bytes = vec![0u8; 12];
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
        assert!(out.contains("IF (S_EQUAL_I #160 = 0)"), "{out}");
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
        let then_pos = out.find("REMOVE_ARROW args[1, 0]").expect("then body");
        let else_pos = out.find("\nELSE\n").expect("ELSE line");
        let else_body = out.find("REMOVE_ARROW args[0, 0]").expect("else body");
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
        assert!(out.contains("AND NOT (CHECK_SCORE"), "{out}");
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
        assert!(
            out.contains("S_EQUAL_I #1 = 1 OR S_EQUAL_I #2 = 2"),
            "{out}"
        );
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
