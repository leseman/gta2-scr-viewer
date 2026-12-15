//! Syntax colouring for the decompiled-code view.
//!
//! Palette follows the One Dark / VS Code Dark family: purple control
//! keywords, blue command names, light-blue variables, orange numbers,
//! tan enum constants, green strings, grey comments, on a dark editor
//! background (the app forces dark visuals; see `main.rs`).

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Color32, FontFamily, FontId};

const COMMENT: Color32 = Color32::from_rgb(0x7F, 0x84, 0x8E);
const KEYWORD: Color32 = Color32::from_rgb(0xC6, 0x78, 0xDD);
const COMMAND: Color32 = Color32::from_rgb(0x61, 0xAF, 0xEF);
const CONSTANT: Color32 = Color32::from_rgb(0xE5, 0xC0, 0x7B);
const VAR: Color32 = Color32::from_rgb(0x9C, 0xDC, 0xFE);
const NUMBER: Color32 = Color32::from_rgb(0xD1, 0x9A, 0x66);
const STRING: Color32 = Color32::from_rgb(0x98, 0xC3, 0x79);
const PLAIN: Color32 = Color32::from_rgb(0xD4, 0xD4, 0xD4);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Comment,
    Keyword,
    Command,
    Constant,
    Var,
    Number,
    Str,
    Plain,
}

impl Kind {
    fn color(self) -> Color32 {
        match self {
            Kind::Comment => COMMENT,
            Kind::Keyword => KEYWORD,
            Kind::Command => COMMAND,
            Kind::Constant => CONSTANT,
            Kind::Var => VAR,
            Kind::Number => NUMBER,
            Kind::Str => STRING,
            Kind::Plain => PLAIN,
        }
    }
}

const KEYWORDS: &[&str] = &[
    "IF",
    "ELSE",
    "ENDIF",
    "WHILE",
    "WHILE_EXEC",
    "ENDWHILE",
    "FUNCTION",
    "RETURN",
    "AND",
    "OR",
    "NOT",
    "THEN",
];

fn format_for(kind: Kind) -> TextFormat {
    TextFormat {
        font_id: FontId::new(14.0, FontFamily::Monospace),
        color: kind.color(),
        ..Default::default()
    }
}

struct RunWriter<'a> {
    job: &'a mut LayoutJob,
    cur_kind: Option<Kind>,
    cur_text: String,
}

impl<'a> RunWriter<'a> {
    fn push(&mut self, kind: Kind, text: &str) {
        if self.cur_kind == Some(kind) {
            self.cur_text.push_str(text);
        } else {
            self.flush();
            self.cur_kind = Some(kind);
            self.cur_text = text.to_string();
        }
    }

    fn flush(&mut self) {
        if let Some(kind) = self.cur_kind.take() {
            if !self.cur_text.is_empty() {
                let text = std::mem::take(&mut self.cur_text);
                self.job.append(&text, 0.0, format_for(kind));
            }
        }
    }
}

fn is_all_caps(token: &str) -> bool {
    token.chars().any(|c| c.is_ascii_uppercase())
        && token
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn classify(token: &str, first_caps_seen: &mut bool) -> Kind {
    if KEYWORDS.contains(&token) {
        Kind::Keyword
    } else if is_all_caps(token) {
        if *first_caps_seen {
            Kind::Constant
        } else {
            *first_caps_seen = true;
            Kind::Command
        }
    } else if token.contains('.') {
        // Filenames such as bil_ke1.mis resolved from the string table.
        Kind::Str
    } else {
        Kind::Var
    }
}

fn push_line(writer: &mut RunWriter, line: &str) {
    if line.trim_start().starts_with("//") {
        writer.push(Kind::Comment, line);
        writer.push(Kind::Comment, "\n");
        return;
    }
    let chars: Vec<char> = line.chars().collect();
    let mut first_caps_seen = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            // Quoted string literal.
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                let closing = chars[i] == '"';
                i += 1;
                if closing {
                    break;
                }
            }
            let text: String = chars[start..i].iter().collect();
            writer.push(Kind::Str, &text);
        } else if c.is_ascii_digit()
            || (c == '-'
                && i + 1 < chars.len()
                && chars[i + 1].is_ascii_digit()
                && (i == 0 || matches!(chars[i - 1], ' ' | '(' | ',' | '=')))
        {
            let start = i;
            if c == '-' {
                i += 1;
            }
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            // Fractional part.
            if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let text: String = chars[start..i].iter().collect();
            writer.push(Kind::Number, &text);
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            // Dotted suffixes (filenames): consume `.ident` groups.
            while i + 1 < chars.len()
                && chars[i] == '.'
                && (chars[i + 1].is_ascii_alphanumeric() || chars[i + 1] == '_')
            {
                i += 1;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
            }
            let text: String = chars[start..i].iter().collect();
            let kind = classify(&text, &mut first_caps_seen);
            writer.push(kind, &text);
        } else {
            writer.push(Kind::Plain, &c.to_string());
            i += 1;
        }
    }
    writer.push(Kind::Plain, "\n");
}

/// Build a coloured layout job for a whole decompiled listing.
pub fn build_job(text: &str) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    {
        let mut writer = RunWriter {
            job: &mut job,
            cur_kind: None,
            cur_text: String::new(),
        };
        for line in text.lines() {
            push_line(&mut writer, line);
        }
        writer.flush();
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section_color(job: &LayoutJob, text: &str) -> Option<Color32> {
        job.sections
            .iter()
            .find(|s| job.text[s.byte_range.start.0..s.byte_range.end.0].trim() == text)
            .map(|s| s.format.color)
    }

    #[test]
    fn colors_by_token_kind() {
        let job = build_job(
            "// a comment line\nIF (count1 = 1 AND NOT (HAS_CHARACTER_DIED(chr1)))\n  SET count1 = 42\n  STORE_SCORE (p1, bil_ke1.mis)\n",
        );
        assert_eq!(section_color(&job, "// a comment line"), Some(COMMENT));
        assert_eq!(section_color(&job, "IF"), Some(KEYWORD));
        assert_eq!(section_color(&job, "AND"), Some(KEYWORD));
        assert_eq!(section_color(&job, "SET"), Some(COMMAND));
        assert_eq!(section_color(&job, "HAS_CHARACTER_DIED"), Some(COMMAND));
        assert_eq!(section_color(&job, "count1"), Some(VAR));
        assert_eq!(section_color(&job, "chr1"), Some(VAR));
        assert_eq!(section_color(&job, "p1"), Some(VAR));
        assert_eq!(section_color(&job, "42"), Some(NUMBER));
        assert_eq!(section_color(&job, "bil_ke1.mis"), Some(STRING));
    }

    #[test]
    fn enum_constants_after_command() {
        let job = build_job("SET_CHAR_SHOOTING_SKILL (chr1, CRACK_SHOT)\n");
        assert_eq!(
            section_color(&job, "SET_CHAR_SHOOTING_SKILL"),
            Some(COMMAND)
        );
        assert_eq!(section_color(&job, "CRACK_SHOT"), Some(CONSTANT));
    }
}
