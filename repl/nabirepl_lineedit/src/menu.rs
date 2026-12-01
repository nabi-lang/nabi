//! The Tab list: candidates in columns down then across, each with its
//! kind, coloured as the input line colours them; a long list is cut.

use crate::str_width;
use nabic_core::term::{Depth, Role, paint_in};

/// Rows shown at most; the rest are counted.
const ROWS: usize = 10;
/// Spaces between columns.
const GAP: usize = 2;

/// What a candidate names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Function,
    Method,
    Field,
    Variable,
    Constant,
    Type,
    Struct,
    Enum,
    Trait,
    Variant,
    Module,
    Keyword,
}

impl Kind {
    /// The kind of an LSP `CompletionItemKind`.
    pub const fn from_lsp(k: u32) -> Self {
        match k {
            2 => Self::Method,
            3 | 4 => Self::Function,
            5 | 10 => Self::Field,
            9 => Self::Module,
            8 => Self::Trait,
            7 | 25 => Self::Type,
            13 => Self::Enum,
            14 => Self::Keyword,
            20 => Self::Variant,
            21 => Self::Constant,
            22 => Self::Struct,
            _ => Self::Variable,
        }
    }

    /// Its name, as the kernel reports it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Field => "field",
            Self::Variable => "variable",
            Self::Constant => "constant",
            Self::Type => "type",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Variant => "variant",
            Self::Module => "module",
            Self::Keyword => "keyword",
        }
    }

    /// Its tag in the list: the keyword that declares it, where one does.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Variable => "let",
            Self::Constant => "const",
            Self::Module => "mod",
            k => k.name(),
        }
    }

    /// The input line's colour for it.
    const fn role(self) -> Option<Role> {
        match self {
            Self::Keyword => Some(Role::Keyword),
            Self::Type | Self::Struct | Self::Enum | Self::Trait | Self::Variant => {
                Some(Role::Type)
            }
            _ => None,
        }
    }
}

/// A completion: the text that replaces the word and what it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub kind: Kind,
}

impl Candidate {
    pub fn new(text: impl Into<String>, kind: Kind) -> Self {
        Self {
            text: text.into(),
            kind,
        }
    }
}

/// `items` for a `width` columns wide terminal: `name  tag` cells in
/// columns, sorted down each column; past `ROWS` rows the rest are
/// counted on a last line. Lines end with `\r\n`.
pub fn menu(items: &[Candidate], width: usize, depth: Depth) -> String {
    let tag_w = items.iter().map(|c| c.kind.tag().len()).max().unwrap_or(0);
    let name_w = items
        .iter()
        .map(|c| str_width(&c.text))
        .max()
        .unwrap_or(0)
        .min(width.saturating_sub(tag_w + 1).max(8));
    let cell = name_w + 1 + tag_w;
    let per_row = ((width + GAP) / (cell + GAP)).max(1);
    let rows = items.len().div_ceil(per_row).min(ROWS);
    let shown = items.len().min(rows * per_row);
    // Down then across: the columns of the shown part.
    let rows = shown.div_ceil(per_row);
    let mut out = String::new();
    for r in 0..rows {
        let mut line = String::new();
        let mut c = 0;
        while let Some(item) = items[..shown].get(c * rows + r) {
            if c > 0 {
                line.push_str(&" ".repeat(GAP));
            }
            let name = clip(&item.text, name_w);
            let pad = name_w - str_width(&name);
            let tag = item.kind.tag();
            line.push_str(
                &item
                    .kind
                    .role()
                    .map_or_else(|| name.clone(), |role| paint_in(depth, role, &name)),
            );
            line.push_str(&" ".repeat(pad + 1));
            line.push_str(&paint_in(depth, Role::Comment, tag));
            line.push_str(&" ".repeat(tag_w - tag.len()));
            c += 1;
        }
        out.push_str(line.trim_end());
        out.push_str("\r\n");
    }
    if shown < items.len() {
        let more = format!("and {} more; type more letters", items.len() - shown);
        out.push_str(&paint_in(depth, Role::Comment, &more));
        out.push_str("\r\n");
    }
    out
}

/// `s` cut to `w` columns, a `…` marking the cut.
fn clip(s: &str, w: usize) -> String {
    if str_width(s) <= w {
        return s.to_owned();
    }
    let mut out = String::new();
    for ch in s.chars() {
        if str_width(&out) + crate::width(ch) + 1 > w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cands(names: &[(&str, Kind)]) -> Vec<Candidate> {
        names.iter().map(|(n, k)| Candidate::new(*n, *k)).collect()
    }

    #[test]
    fn columns_down_then_across() {
        let items = cands(&[
            ("abs", Kind::Function),
            ("List", Kind::Struct),
            ("max", Kind::Function),
            ("Option", Kind::Enum),
            ("while", Kind::Keyword),
        ]);
        // Cells are 6 + 1 + 7 wide: two fit in 30 columns, so 3 rows.
        let got = menu(&items, 30, Depth::Off);
        assert_eq!(
            got,
            "abs    fn       Option enum\r\n\
             List   struct   while  keyword\r\n\
             max    fn\r\n"
        );
        // One column when even one cell does not fit.
        assert_eq!(
            menu(&items[..2], 5, Depth::Off),
            "abs  fn\r\nList struct\r\n"
        );
    }

    #[test]
    fn long_lists_are_cut_with_a_count() {
        let items: Vec<Candidate> = (0..130)
            .map(|i| Candidate::new(format!("n{i:03}"), Kind::Variable))
            .collect();
        let got = menu(&items, 20, Depth::Off);
        let lines: Vec<&str> = got.lines().collect();
        // Cells are `n000 let` (8): two per row, `ROWS` rows.
        assert_eq!(lines.len(), ROWS + 1);
        assert_eq!(lines[0], "n000 let  n010 let");
        assert_eq!(lines[ROWS], "and 110 more; type more letters");
    }

    #[test]
    fn kinds_are_coloured_as_the_line_is() {
        let items = cands(&[("Point", Kind::Struct), ("go", Kind::Function)]);
        let got = menu(&items, 80, Depth::Ansi16);
        let ty = nabic_core::term::sgr(Depth::Ansi16, Role::Type);
        let dim = nabic_core::term::sgr(Depth::Ansi16, Role::Comment);
        assert!(
            got.starts_with(&format!("{ty}Point\x1b[0m {dim}struct")),
            "{got:?}"
        );
        // A function's name is plain, as on the line.
        assert!(got.contains("  go    "), "{got:?}");
        // Without colour, no escapes at all.
        assert!(!menu(&items, 80, Depth::Off).contains('\x1b'));
    }

    #[test]
    fn long_names_are_clipped() {
        let items = cands(&[("a_very_long_name", Kind::Function)]);
        assert_eq!(menu(&items, 10, Depth::Off), "a_very_… fn\r\n");
    }
}
