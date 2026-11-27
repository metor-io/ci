//! ANSI escape handling for log lines: SGR styles become spans, every other escape sequence is
//! dropped.
//!
//! A style runs on across lines until reset, as in a terminal, so parsing a line starts from
//! the style the previous line ended in.

use std::ops::Range;

/// A text color as SGR names it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    /// The theme's text color (or no background).
    #[default]
    Default,
    /// One of the 256 indexed colors: 0–7 normal, 8–15 bright, then the 6×6×6 cube and grays.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    /// The RGB value of an indexed color outside the 16 the theme supplies, or of an RGB color.
    pub fn rgb(self) -> Option<(u8, u8, u8)> {
        match self {
            Self::Default => None,
            Self::Rgb(r, g, b) => Some((r, g, b)),
            Self::Indexed(n @ 16..=231) => {
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                let n = n - 16;
                Some((level(n / 36), level(n / 6 % 6), level(n % 6)))
            }
            Self::Indexed(n @ 232..=255) => {
                let v = 8 + (n - 232) * 10;
                Some((v, v, v))
            }
            Self::Indexed(_) => None,
        }
    }
}

/// The SGR attributes in effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl Style {
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }

    /// Applies one SGR parameter list, such as `1;31` or `38;5;208`.
    fn apply(&mut self, params: &str) {
        let mut codes = params.split([';', ':']).map(|p| {
            if p.is_empty() {
                0
            } else {
                p.parse::<u16>().unwrap_or(u16::MAX)
            }
        });
        while let Some(code) = codes.next() {
            match code {
                0 => *self = Self::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                7 => self.inverse = true,
                22 => (self.bold, self.dim) = (false, false),
                23 => self.italic = false,
                24 => self.underline = false,
                27 => self.inverse = false,
                30..=37 => self.fg = Color::Indexed((code - 30) as u8),
                38 => self.fg = extended(&mut codes).unwrap_or(self.fg),
                39 => self.fg = Color::Default,
                40..=47 => self.bg = Color::Indexed((code - 40) as u8),
                48 => self.bg = extended(&mut codes).unwrap_or(self.bg),
                49 => self.bg = Color::Default,
                90..=97 => self.fg = Color::Indexed((code - 90 + 8) as u8),
                100..=107 => self.bg = Color::Indexed((code - 100 + 8) as u8),
                _ => {}
            }
        }
    }
}

/// The color after a 38 or 48: `5;n` or `2;r;g;b`.
fn extended(codes: &mut impl Iterator<Item = u16>) -> Option<Color> {
    let byte = |v: Option<u16>| v.and_then(|v| u8::try_from(v).ok());
    match codes.next()? {
        5 => byte(codes.next()).map(Color::Indexed),
        2 => Some(Color::Rgb(
            byte(codes.next())?,
            byte(codes.next())?,
            byte(codes.next())?,
        )),
        _ => None,
    }
}

/// A run of text in one style, as a byte range of [`Styled::text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

/// A line with its escapes removed and its styles as spans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Styled {
    pub text: String,
    /// Non-overlapping spans in order. Text outside every span is plain.
    pub spans: Vec<Span>,
}

const TAB_WIDTH: usize = 8;

/// Parses one line (without its newline), starting in style `start`. Returns the styled text
/// and the style in effect at its end.
///
/// A carriage return inside the line drops what came before it, as a terminal overwrites a
/// progress line; tabs expand to the next multiple of eight columns.
pub fn parse(line: &str, start: Style) -> (Styled, Style) {
    let mut out = Styled::default();
    let mut style = start;
    let mut run_start = 0;
    let mut column = 0;
    let mut chars = line.char_indices().peekable();

    let close_run = |out: &mut Styled, run_start: &mut usize, style: Style| {
        if !style.is_plain() && *run_start < out.text.len() {
            out.spans.push(Span {
                range: *run_start..out.text.len(),
                style,
            });
        }
        *run_start = out.text.len();
    };

    while let Some((at, c)) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek().map(|&(_, c)| c) {
                Some('[') => {
                    chars.next();
                    let params_start = at + 2;
                    let mut end = None;
                    for (i, c) in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            end = Some((i, c));
                            break;
                        }
                    }
                    if let Some((i, 'm')) = end {
                        close_run(&mut out, &mut run_start, style);
                        style.apply(&line[params_start..i]);
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ESC \.
                    chars.next();
                    while let Some((_, c)) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek().map(|&(_, c)| c) == Some('\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\r' => {
                if chars.peek().is_some() {
                    out = Styled::default();
                    run_start = 0;
                    column = 0;
                }
            }
            '\t' => {
                let spaces = TAB_WIDTH - column % TAB_WIDTH;
                out.text.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
            }
            c if c.is_control() => {}
            c => {
                out.text.push(c);
                column += 1;
            }
        }
    }
    close_run(&mut out, &mut run_start, style);
    (out, style)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(line: &str) -> Vec<(&str, Style)> {
        let (styled, _) = parse(line, Style::default());
        let text: &'static str = Box::leak(styled.text.clone().into_boxed_str());
        styled
            .spans
            .iter()
            .map(|s| (&text[s.range.clone()], s.style))
            .collect()
    }

    #[test]
    fn plain_text_has_no_spans() {
        let (styled, end) = parse("hello world", Style::default());
        assert_eq!(styled.text, "hello world");
        assert!(styled.spans.is_empty() && end.is_plain());
    }

    #[test]
    fn colors_and_attributes_become_spans() {
        let red_bold = Style {
            fg: Color::Indexed(1),
            bold: true,
            ..Style::default()
        };
        assert_eq!(
            spans("ok \u{1b}[1;31mFAIL\u{1b}[0m done"),
            [("FAIL", red_bold)]
        );
        let (styled, _) = parse("ok \u{1b}[1;31mFAIL\u{1b}[0m done", Style::default());
        assert_eq!(styled.text, "ok FAIL done");
    }

    #[test]
    fn extended_colors_parse() {
        let mut style = Style::default();
        style.apply("38;5;208;48;2;10;20;30");
        assert_eq!(style.fg, Color::Indexed(208));
        assert_eq!(style.bg, Color::Rgb(10, 20, 30));
        style.apply("39;49;92");
        assert_eq!(style.fg, Color::Indexed(10));
        assert_eq!(style.bg, Color::Default);
        // A truncated truecolor sequence leaves the color alone.
        style.apply("38;2;1");
        assert_eq!(style.fg, Color::Indexed(10));
        style.apply("");
        assert!(style.is_plain());
    }

    #[test]
    fn styles_carry_across_lines() {
        let (_, end) = parse("\u{1b}[32mgreen starts", Style::default());
        let (next, end2) = parse("still green\u{1b}[39m", end);
        assert_eq!(next.spans.len(), 1);
        assert_eq!(next.spans[0].style.fg, Color::Indexed(2));
        assert!(end2.is_plain());
    }

    #[test]
    fn other_escapes_are_dropped() {
        let (styled, _) = parse(
            "\u{1b}[2K\u{1b}[1Gclean \u{1b}]0;title\u{7}text\u{1b}]8;;http://x\u{1b}\\link",
            Style::default(),
        );
        assert_eq!(styled.text, "clean textlink");
    }

    #[test]
    fn carriage_returns_overwrite_and_tabs_expand() {
        let (styled, _) = parse("10%\r50%\r100%", Style::default());
        assert_eq!(styled.text, "100%");
        let (crlf, _) = parse("windows\r", Style::default());
        assert_eq!(crlf.text, "windows");
        let (tabs, _) = parse("a\tbc\td", Style::default());
        assert_eq!(tabs.text, "a       bc      d");
    }

    #[test]
    fn indexed_colors_beyond_sixteen_have_rgb() {
        assert_eq!(Color::Indexed(1).rgb(), None);
        assert_eq!(Color::Indexed(16).rgb(), Some((0, 0, 0)));
        assert_eq!(Color::Indexed(231).rgb(), Some((255, 255, 255)));
        assert_eq!(Color::Indexed(232).rgb(), Some((8, 8, 8)));
        assert_eq!(Color::Rgb(1, 2, 3).rgb(), Some((1, 2, 3)));
    }
}
