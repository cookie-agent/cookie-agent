//! TeX math as terminal text. A formula in a line of prose reads as one
//! line of Unicode (`\alpha^2 + x_i` as `α² + xᵢ`, `\frac{a+b}{2}` as
//! `(a + b)/2`); a displayed formula is laid out in two dimensions, with
//! fractions stacked over a rule, matrices and `aligned` rows in columns
//! between tall delimiters, and the limits of a sum above and below it.
//! What it does not know it shows as written, so nothing a formula holds
//! is lost.

use unicode_width::UnicodeWidthStr;

/// `tex`, math within a line of text, as one line.
pub(super) fn inline(tex: &str) -> String {
    let mut parser = Parser::new(tex, false);
    let pieces = parser.top_level();
    let mut line = join(pieces, true).flat();
    line.truncate(line.trim_end().len());
    line.trim_start().to_owned()
}

/// `tex`, math displayed on lines of its own: rows split at `\\`, columns
/// at `&`, aligned as in an `aligned` environment.
pub(super) fn display(tex: &str) -> Vec<String> {
    let mut parser = Parser::new(tex, true);
    let rows = parser.rows();
    let block = if rows.len() == 1 && rows[0].len() == 1 {
        rows.into_iter()
            .next()
            .and_then(|row| row.into_iter().next())
            .unwrap_or_default()
    } else {
        grid(rows, &Environment::Aligned)
    };
    let lines = block
        .lines
        .into_iter()
        .map(|line| line.trim_end().to_owned())
        .collect::<Vec<_>>();
    // The common indentation of the formula's lines is the parser's.
    let indent = lines
        .iter()
        .filter(|line| !line.is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|line| line.get(indent..).unwrap_or_default().to_owned())
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Command(String),
    Char(char),
    Open,
    Close,
    Superscript,
    Subscript,
    Prime,
    Align,
    Space,
}

fn tokenize(tex: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = tex.chars().peekable();
    while let Some(c) = chars.next() {
        let token = match c {
            '\\' => match chars.next() {
                Some(letter) if letter.is_ascii_alphabetic() => {
                    let mut name = String::from(letter);
                    while let Some(&next) = chars.peek() {
                        if !next.is_ascii_alphabetic() {
                            break;
                        }
                        name.push(next);
                        chars.next();
                    }
                    if name == "operatorname" && chars.peek() == Some(&'*') {
                        chars.next();
                    }
                    Token::Command(name)
                }
                Some(other) => Token::Command(other.to_string()),
                None => Token::Char('\\'),
            },
            '{' => Token::Open,
            '}' => Token::Close,
            '^' => Token::Superscript,
            '_' => Token::Subscript,
            '\'' => Token::Prime,
            '&' => Token::Align,
            '~' => Token::Command(" ".to_owned()),
            // A comment runs to the end of its line.
            '%' => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
                continue;
            }
            c if c.is_whitespace() => {
                if tokens.last() == Some(&Token::Space) {
                    continue;
                }
                Token::Space
            }
            c if c.is_control() => continue,
            c => Token::Char(c),
        };
        tokens.push(token);
    }
    tokens
}

/// A laid-out piece of a formula: its lines, and which of them is its
/// baseline, where it lines up with what stands beside it.
#[derive(Clone, Debug, Default)]
struct Block {
    lines: Vec<String>,
    base: usize,
}

impl Block {
    fn text(text: impl Into<String>) -> Self {
        Self {
            lines: vec![text.into()],
            base: 0,
        }
    }

    fn width(&self) -> usize {
        self.lines
            .iter()
            .map(|line| line.width())
            .max()
            .unwrap_or(0)
    }

    fn height(&self) -> usize {
        self.lines.len()
    }

    fn is_flat(&self) -> bool {
        self.lines.len() <= 1
    }

    /// The block on one line.
    fn flat(&self) -> String {
        if self.is_flat() {
            return self.lines.first().cloned().unwrap_or_default();
        }
        self.lines
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `self` with `other` to its right, their baselines lined up.
    fn beside(mut self, other: Self) -> Self {
        if self.lines.is_empty() {
            return other;
        }
        if other.lines.is_empty() {
            return self;
        }
        if self.is_flat() && other.is_flat() {
            self.lines[0].push_str(&other.lines[0]);
            return self;
        }
        let above = self.base.max(other.base);
        let below = (self.height() - self.base).max(other.height() - other.base);
        let width = self.width();
        fn line(block: &Block, row: usize, above: usize) -> &str {
            (row + block.base)
                .checked_sub(above)
                .and_then(|index| block.lines.get(index))
                .map_or("", String::as_str)
        }
        let lines = (0..above + below)
            .map(|row| {
                let mut text = pad(line(&self, row, above), width);
                text.push_str(line(&other, row, above));
                text
            })
            .collect();
        Self { lines, base: above }
    }

    /// `top` above `self` above `bottom`, centred, `self`'s baseline kept.
    fn between(self, top: Option<Self>, bottom: Option<Self>) -> Self {
        let width = [Some(&self), top.as_ref(), bottom.as_ref()]
            .into_iter()
            .flatten()
            .map(Self::width)
            .max()
            .unwrap_or(0);
        let mut lines = Vec::new();
        let mut base = self.base;
        if let Some(top) = top {
            base += top.height();
            lines.extend(top.lines.iter().map(|line| centre(line, width)));
        }
        lines.extend(self.lines.iter().map(|line| centre(line, width)));
        if let Some(bottom) = bottom {
            lines.extend(bottom.lines.iter().map(|line| centre(line, width)));
        }
        Self { lines, base }
    }
}

fn pad(text: &str, width: usize) -> String {
    let mut padded = text.to_owned();
    padded.extend(std::iter::repeat_n(' ', width.saturating_sub(text.width())));
    padded
}

fn centre(text: &str, width: usize) -> String {
    let left = width.saturating_sub(text.width()) / 2;
    pad(&format!("{}{text}", " ".repeat(left)), width)
}

fn right(text: &str, width: usize) -> String {
    format!("{}{text}", " ".repeat(width.saturating_sub(text.width())))
}

/// What a piece is to the spacing around it, as TeX classes atoms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Class {
    Ord,
    /// A large operator or a function name, such as `∑` or `sin`.
    Op,
    Bin,
    Rel,
    Open,
    Close,
    Punct,
    /// Space the formula asks for itself.
    Space,
}

#[derive(Clone, Debug)]
struct Piece {
    block: Block,
    class: Class,
    /// A large operator whose scripts a display stacks above and below it.
    limits: bool,
}

impl Piece {
    fn new(block: Block, class: Class) -> Self {
        Self {
            block,
            class,
            limits: false,
        }
    }

    fn text(text: impl Into<String>, class: Class) -> Self {
        Self::new(Block::text(text), class)
    }
}

/// The pieces side by side, spaced as TeX spaces a formula when `spaced`
/// (around relations and binary operators, after punctuation and function
/// names); scripts are not.
fn join(pieces: Vec<Piece>, spaced: bool) -> Block {
    let mut block = Block::default();
    let mut previous: Option<Class> = None;
    for piece in pieces {
        let mut class = piece.class;
        // A sign where no operand comes before it is unary.
        if class == Class::Bin
            && matches!(
                previous,
                None | Some(Class::Bin | Class::Rel | Class::Open | Class::Punct | Class::Op)
            )
        {
            class = Class::Ord;
        }
        let space = spaced
            && match (previous, class) {
                (None, _) | (Some(Class::Space), _) | (_, Class::Space) => false,
                (Some(Class::Rel), Class::Rel) => false,
                (Some(Class::Open), _) | (_, Class::Close | Class::Punct) => false,
                (Some(Class::Rel | Class::Bin | Class::Punct), _)
                | (_, Class::Rel | Class::Bin) => true,
                (Some(Class::Op), Class::Ord | Class::Op) => true,
                _ => false,
            };
        if space {
            block = block.beside(Block::text(" "));
        }
        block = block.beside(piece.block);
        previous = Some(class);
    }
    block
}

/// The environments laid out in rows and columns, by how they align their
/// columns and what they stand between.
#[derive(Clone, Debug)]
enum Environment {
    Matrix {
        open: &'static str,
        close: &'static str,
    },
    Cases,
    Aligned,
    Gathered,
    Array(Vec<char>),
}

impl Environment {
    fn named(name: &str, columns: Option<&str>) -> Self {
        let matrix = |open, close| Self::Matrix { open, close };
        match name.trim_end_matches('*') {
            "pmatrix" => matrix("(", ")"),
            "bmatrix" => matrix("[", "]"),
            "Bmatrix" => matrix("{", "}"),
            "vmatrix" => matrix("|", "|"),
            "Vmatrix" => matrix("‖", "‖"),
            "matrix" | "smallmatrix" => matrix("", ""),
            "cases" | "dcases" => Self::Cases,
            "array" | "tabular" => Self::Array(
                columns
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| matches!(c, 'l' | 'c' | 'r'))
                    .collect(),
            ),
            "gather" | "gathered" | "equation" | "multline" => Self::Gathered,
            _ => Self::Aligned,
        }
    }
}

/// Rows of cells as columns, aligned as `environment` aligns them.
fn grid(rows: Vec<Vec<Block>>, environment: &Environment) -> Block {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(Block::width)
                .max()
                .unwrap_or(0)
        })
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    let mut row_bases = Vec::new();
    for row in &rows {
        let above = row.iter().map(|cell| cell.base).max().unwrap_or(0);
        let below = row
            .iter()
            .map(|cell| cell.height() - cell.base)
            .max()
            .unwrap_or(1);
        row_bases.push(lines.len() + above);
        for line in 0..above + below {
            let mut text = String::new();
            for (column, width) in widths.iter().copied().enumerate() {
                let cell = row
                    .get(column)
                    .and_then(|cell| {
                        (line + cell.base)
                            .checked_sub(above)
                            .and_then(|index| cell.lines.get(index))
                    })
                    .map_or("", String::as_str);
                let separator = match environment {
                    // `&=` begins the right half of an aligned pair.
                    Environment::Aligned if column % 2 == 1 => " ",
                    _ if column == 0 => "",
                    _ => "  ",
                };
                text.push_str(separator);
                let aligned = match environment {
                    Environment::Aligned if column % 2 == 0 => right(cell, width),
                    Environment::Aligned | Environment::Cases => pad(cell, width),
                    Environment::Array(align) => match align.get(column) {
                        Some('l') => pad(cell, width),
                        Some('r') => right(cell, width),
                        _ => centre(cell, width),
                    },
                    Environment::Matrix { .. } | Environment::Gathered => centre(cell, width),
                };
                text.push_str(&aligned);
            }
            lines.push(text);
        }
    }
    if lines.is_empty() {
        return Block::default();
    }
    // The baseline of a single row is its own; of several, the middle line.
    let base = if row_bases.len() == 1 {
        row_bases[0]
    } else {
        (lines.len() - 1) / 2
    };
    let block = Block { lines, base };
    match environment {
        Environment::Matrix { open, close } => delimited(open, block, close),
        Environment::Cases => delimited("{", block, ""),
        _ => block,
    }
}

/// The same rows on one line: cells apart by spaces, rows by `;`.
fn flat_grid(rows: &[Vec<Block>], environment: &Environment) -> Block {
    let separator = match environment {
        Environment::Aligned => " ",
        Environment::Cases => ", ",
        _ => " ",
    };
    let text = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(Block::flat)
                .collect::<Vec<_>>()
                .join(separator)
        })
        .collect::<Vec<_>>()
        .join("; ");
    match environment {
        Environment::Matrix { open, close } if !open.is_empty() => {
            Block::text(format!("{open}{text}{close}"))
        }
        Environment::Matrix { .. } => Block::text(format!("[{text}]")),
        Environment::Cases => Block::text(format!("{{{text}}}")),
        _ => Block::text(text),
    }
}

/// `block` between delimiters as tall as it.
fn delimited(open: &str, block: Block, close: &str) -> Block {
    let height = block.height();
    let base = block.base;
    tall_delimiter(open, height, base)
        .beside(block)
        .beside(tall_delimiter(close, height, base))
}

fn tall_delimiter(delimiter: &str, height: usize, base: usize) -> Block {
    if delimiter.is_empty() || delimiter == "." {
        return Block::default();
    }
    if height <= 1 {
        return Block::text(delimiter);
    }
    let pieces = match delimiter {
        "(" => Some(("⎛", "⎜", "⎝", None)),
        ")" => Some(("⎞", "⎟", "⎠", None)),
        "[" => Some(("⎡", "⎢", "⎣", None)),
        "]" => Some(("⎤", "⎥", "⎦", None)),
        "{" => Some(("⎧", "⎪", "⎩", Some("⎨"))),
        "}" => Some(("⎫", "⎪", "⎭", Some("⎬"))),
        "⌈" => Some(("⌈", "⎢", "⎢", None)),
        "⌉" => Some(("⌉", "⎥", "⎥", None)),
        "⌊" => Some(("⎢", "⎢", "⌊", None)),
        "⌋" => Some(("⎥", "⎥", "⌋", None)),
        "|" | "│" | "∣" => Some(("│", "│", "│", None)),
        "‖" => Some(("‖", "‖", "‖", None)),
        _ => None,
    };
    let lines = match pieces {
        Some((top, middle, bottom, centre)) => (0..height)
            .map(|row| {
                if row == 0 {
                    top
                } else if row == height - 1 {
                    bottom
                } else if centre.is_some() && row == (height - 1) / 2 {
                    centre.unwrap_or(middle)
                } else {
                    middle
                }
                .to_owned()
            })
            .collect(),
        None => (0..height)
            .map(|row| {
                if row == base {
                    delimiter.to_owned()
                } else {
                    " ".repeat(delimiter.width())
                }
            })
            .collect(),
    };
    Block { lines, base }
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    /// Laid out in two dimensions, unless within a script.
    display: bool,
    /// How many scripts deep the parser is: scripts are one line, unspaced.
    script: usize,
}

impl Parser {
    fn new(tex: &str, display: bool) -> Self {
        Self {
            tokens: tokenize(tex),
            at: 0,
            display,
            script: 0,
        }
    }

    fn two_dimensional(&self) -> bool {
        self.display && self.script == 0
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += usize::from(token.is_some());
        token
    }

    fn skip_spaces(&mut self) {
        while self.peek() == Some(&Token::Space) {
            self.at += 1;
        }
    }

    fn at_command(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Token::Command(command)) if command == name)
    }

    /// The whole formula, stray closers and separators read as text.
    fn top_level(&mut self) -> Vec<Piece> {
        let mut pieces = Vec::new();
        loop {
            pieces.extend(self.expression());
            match self.next() {
                None => return pieces,
                Some(Token::Command(command)) if command == "right" => {
                    let delimiter = self.delimiter();
                    pieces.push(Piece::text(delimiter, Class::Close));
                }
                Some(Token::Command(command)) if command == "end" => {
                    self.raw_group();
                }
                Some(Token::Command(command)) if command == "\\" || command == "cr" => {
                    self.optional_raw();
                    pieces.push(Piece::text(" ", Class::Space));
                }
                Some(_) => {}
            }
        }
    }

    /// Rows of cells up to the end of the formula or of an environment.
    fn rows(&mut self) -> Vec<Vec<Block>> {
        let spaced = self.script == 0;
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut cell = Vec::new();
        loop {
            cell.extend(self.expression());
            match self.next() {
                Some(Token::Align) => row.push(join(std::mem::take(&mut cell), spaced)),
                Some(Token::Command(command)) if command == "\\" || command == "cr" => {
                    self.optional_raw();
                    row.push(join(std::mem::take(&mut cell), spaced));
                    rows.push(std::mem::take(&mut row));
                }
                Some(Token::Command(command)) if command == "end" => {
                    self.raw_group();
                    break;
                }
                None => break,
                // A stray `\right` closes nothing here; it shows.
                Some(Token::Command(command)) if command == "right" => {
                    let delimiter = self.delimiter();
                    cell.push(Piece::text(delimiter, Class::Close));
                }
                // A stray `}` ends nothing.
                Some(_) => {}
            }
        }
        row.push(join(cell, spaced));
        if !(row.len() == 1 && row[0].lines.iter().all(|line| line.trim().is_empty())) {
            rows.push(row);
        }
        if rows.is_empty() {
            rows.push(vec![Block::default()]);
        }
        rows
    }

    /// Atoms up to what ends an expression: the end, `}`, `&`, `\\`,
    /// `\end`, or `\right`, which is left for the caller.
    fn expression(&mut self) -> Vec<Piece> {
        let mut pieces = Vec::new();
        loop {
            match self.peek() {
                None | Some(Token::Close | Token::Align) => return pieces,
                Some(Token::Command(command))
                    if matches!(command.as_str(), "\\" | "cr" | "end" | "right") =>
                {
                    return pieces;
                }
                Some(Token::Space) => {
                    self.at += 1;
                }
                _ => {
                    if let Some(piece) = self.atom() {
                        let piece = self.scripts(piece);
                        pieces.push(piece);
                    }
                }
            }
        }
    }

    /// One `{…}` group, or one token, as one piece.
    fn argument(&mut self) -> Piece {
        self.skip_spaces();
        match self.peek() {
            Some(Token::Open) => {
                self.at += 1;
                let pieces = self.expression();
                if self.peek() == Some(&Token::Close) {
                    self.at += 1;
                }
                let spaced = self.script == 0;
                let single = pieces.len() == 1;
                let block = join(pieces.clone(), spaced);
                // A group of one piece keeps what it is.
                match pieces.into_iter().next() {
                    Some(piece) if single => Piece { block, ..piece },
                    _ => Piece::new(block, Class::Ord),
                }
            }
            Some(Token::Close | Token::Align) | None => Piece::text("", Class::Ord),
            _ => self.atom().unwrap_or_else(|| Piece::text("", Class::Ord)),
        }
    }

    /// The text of a `{…}` group as written, for names and `\text`.
    fn raw_group(&mut self) -> String {
        self.skip_spaces();
        if self.peek() != Some(&Token::Open) {
            return match self.next() {
                Some(token) => raw(&token),
                None => String::new(),
            };
        }
        self.at += 1;
        let mut depth = 0usize;
        let mut text = String::new();
        while let Some(token) = self.next() {
            match token {
                Token::Open => depth += 1,
                Token::Close if depth == 0 => break,
                Token::Close => depth -= 1,
                _ => {}
            }
            if !matches!(token, Token::Open | Token::Close) {
                text.push_str(&raw(&token));
            }
        }
        text
    }

    /// A `[…]` argument as written, when one follows.
    fn optional_raw(&mut self) -> Option<String> {
        let start = self.at;
        self.skip_spaces();
        if self.peek() != Some(&Token::Char('[')) {
            self.at = start;
            return None;
        }
        self.at += 1;
        let mut text = String::new();
        while let Some(token) = self.next() {
            if token == Token::Char(']') {
                return Some(text);
            }
            text.push_str(&raw(&token));
        }
        Some(text)
    }

    /// The delimiter after `\left`, `\right`, or `\big`.
    fn delimiter(&mut self) -> String {
        self.skip_spaces();
        match self.next() {
            Some(Token::Char(c)) => c.to_string(),
            Some(Token::Command(command)) => match command.as_str() {
                "." => String::new(),
                _ => symbol(&command).map_or(command, |(text, _)| text.to_owned()),
            },
            _ => String::new(),
        }
    }

    fn atom(&mut self) -> Option<Piece> {
        let token = self.next()?;
        Some(match token {
            Token::Open => {
                self.at -= 1;
                self.argument()
            }
            Token::Char(c) => Piece::text(c.to_string(), char_class(c)),
            Token::Prime => Piece::text("′", Class::Ord),
            Token::Superscript | Token::Subscript => {
                // A script with nothing before it scripts nothing.
                let superscript = token == Token::Superscript;
                let script = self.script_text();
                Piece::text(attach_script("", &script, superscript), Class::Ord)
            }
            Token::Command(command) => return self.command(&command),
            Token::Close | Token::Align | Token::Space => return None,
        })
    }

    /// One script argument, on one line.
    fn script_text(&mut self) -> String {
        self.script += 1;
        let argument = self.argument();
        self.script -= 1;
        argument.block.flat()
    }

    /// `base` with the scripts that follow it.
    fn scripts(&mut self, base: Piece) -> Piece {
        let mut superscript = None::<String>;
        let mut subscript = None::<String>;
        loop {
            let start = self.at;
            self.skip_spaces();
            match self.peek() {
                Some(Token::Prime) => {
                    self.at += 1;
                    superscript.get_or_insert_default().push('′');
                }
                Some(Token::Superscript) => {
                    self.at += 1;
                    let text = self.script_text();
                    superscript.get_or_insert_default().push_str(&text);
                }
                Some(Token::Subscript) => {
                    self.at += 1;
                    let text = self.script_text();
                    subscript.get_or_insert_default().push_str(&text);
                }
                Some(Token::Command(command))
                    if matches!(command.as_str(), "limits" | "nolimits") =>
                {
                    self.at += 1;
                }
                _ => {
                    self.at = start;
                    break;
                }
            }
        }
        if superscript.is_none() && subscript.is_none() {
            return base;
        }
        if base.limits && self.two_dimensional() {
            let block = base
                .block
                .between(superscript.map(Block::text), subscript.map(Block::text));
            return Piece { block, ..base };
        }
        let mut text = String::new();
        if let Some(subscript) = subscript {
            text = attach_script(&text, &subscript, false);
        }
        if let Some(superscript) = superscript {
            text = attach_script(&text, &superscript, true);
        }
        Piece {
            block: base.block.beside(Block::text(text)),
            ..base
        }
    }

    fn command(&mut self, command: &str) -> Option<Piece> {
        if let Some((text, class)) = symbol(command) {
            let limits = matches!(
                command,
                "sum"
                    | "prod"
                    | "coprod"
                    | "bigcup"
                    | "bigcap"
                    | "bigoplus"
                    | "bigotimes"
                    | "bigvee"
                    | "bigwedge"
                    | "bigsqcup"
                    | "biguplus"
            );
            return Some(Piece {
                limits,
                ..Piece::text(text, class)
            });
        }
        if let Some(name) = function_name(command) {
            let limits = matches!(
                command,
                "lim"
                    | "limsup"
                    | "liminf"
                    | "max"
                    | "min"
                    | "sup"
                    | "inf"
                    | "det"
                    | "Pr"
                    | "gcd"
                    | "argmax"
                    | "argmin"
            );
            return Some(Piece {
                limits,
                ..Piece::text(name, Class::Op)
            });
        }
        Some(match command {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let numerator = self.argument().block;
                let denominator = self.argument().block;
                self.fraction(numerator, denominator)
            }
            "binom" | "dbinom" | "tbinom" => {
                let top = self.argument().block;
                let bottom = self.argument().block;
                if self.two_dimensional() {
                    let width = top.width().max(bottom.width());
                    let lines = vec![centre(&top.flat(), width), centre(&bottom.flat(), width)];
                    Piece::new(delimited("(", Block { lines, base: 0 }, ")"), Class::Ord)
                } else {
                    Piece::text(format!("C({}, {})", top.flat(), bottom.flat()), Class::Ord)
                }
            }
            "sqrt" => {
                let index = self.optional_raw();
                let radicand = self.argument().block;
                let sign = match index.as_deref().map(str::trim) {
                    None | Some("") => "√".to_owned(),
                    Some("3") => "∛".to_owned(),
                    Some("4") => "∜".to_owned(),
                    Some(index) => attach_script("", index, true) + "√",
                };
                let radicand = if radicand.is_flat() && simple(&radicand.flat()) {
                    radicand
                } else {
                    delimited("(", radicand, ")")
                };
                Piece::new(Block::text(sign).beside(radicand), Class::Ord)
            }
            "text" | "textrm" | "textit" | "textbf" | "textsf" | "texttt" | "textnormal"
            | "mbox" | "hbox" | "textup" | "emph" => {
                Piece::text(self.raw_group().replace('$', ""), Class::Ord)
            }
            "operatorname" | "mathop" => {
                let name = self.argument().block.flat();
                Piece::text(name, Class::Op)
            }
            "mathrm" | "mathit" | "mathsf" | "mathtt" | "mathbf" | "boldsymbol" | "bm" | "pmb"
            | "mathnormal" | "displaystyle" | "textstyle" | "scriptstyle" | "mathord"
            | "mathinner" => {
                if matches!(command, "displaystyle" | "textstyle" | "scriptstyle") {
                    return None;
                }
                self.argument()
            }
            "mathbin" => Piece {
                class: Class::Bin,
                ..self.argument()
            },
            "mathrel" => Piece {
                class: Class::Rel,
                ..self.argument()
            },
            "mathbb" | "mathcal" | "mathscr" | "mathfrak" | "Bbb" => {
                let text = self.argument().block.flat();
                Piece::text(styled_letters(command, &text), Class::Ord)
            }
            "hat" | "widehat" | "bar" | "overline" | "vec" | "overrightarrow" | "dot" | "ddot"
            | "tilde" | "widetilde" | "acute" | "grave" | "breve" | "check" | "mathring"
            | "underline" => {
                let argument = self.argument();
                let text = accented(command, &argument.block.flat());
                Piece::text(text, argument.class)
            }
            "overbrace" | "underbrace" | "boxed" | "fbox" | "phantom" | "hphantom" | "vphantom"
            | "cancel" | "bcancel" | "xcancel" | "smash" => {
                let argument = self.argument();
                match command {
                    "phantom" | "hphantom" | "vphantom" => {
                        Piece::text(" ".repeat(argument.block.width()), Class::Space)
                    }
                    "boxed" | "fbox" if self.two_dimensional() => {
                        Piece::new(boxed(argument.block), Class::Ord)
                    }
                    _ => argument,
                }
            }
            "overset" | "underset" | "stackrel" => {
                let script = self.argument().block;
                let base = self.argument();
                if self.two_dimensional() {
                    let block = if command == "underset" {
                        base.block.between(None, Some(script))
                    } else {
                        base.block.between(Some(script), None)
                    };
                    Piece { block, ..base }
                } else {
                    let script = script.flat();
                    let text = attach_script(&base.block.flat(), &script, command != "underset");
                    Piece::text(text, base.class)
                }
            }
            "xrightarrow" | "xleftarrow" => {
                self.optional_raw();
                let label = self.argument().block.flat();
                let arrow = if command == "xrightarrow" {
                    "→"
                } else {
                    "←"
                };
                if self.two_dimensional() && !label.is_empty() {
                    let width = label.width() + 2;
                    let line = if command == "xrightarrow" {
                        format!("{}→", "─".repeat(width - 1))
                    } else {
                        format!("←{}", "─".repeat(width - 1))
                    };
                    Piece::new(
                        Block::text(line).between(Some(Block::text(label)), None),
                        Class::Rel,
                    )
                } else {
                    Piece::text(attach_script(arrow, &label, true), Class::Rel)
                }
            }
            "not" => {
                let next = self.argument();
                let text = next.block.flat();
                let negated = match text.as_str() {
                    "=" => "≠".to_owned(),
                    "∈" => "∉".to_owned(),
                    "⊂" => "⊄".to_owned(),
                    "⊃" => "⊅".to_owned(),
                    "⊆" => "⊈".to_owned(),
                    "⊇" => "⊉".to_owned(),
                    "≡" => "≢".to_owned(),
                    "<" => "≮".to_owned(),
                    ">" => "≯".to_owned(),
                    "∼" => "≁".to_owned(),
                    "≈" => "≉".to_owned(),
                    _ => format!("{text}\u{0338}"),
                };
                Piece::text(negated, Class::Rel)
            }
            "left" | "bigl" | "Bigl" | "biggl" | "Biggl" | "big" | "Big" | "bigg" | "Bigg"
            | "bigr" | "Bigr" | "biggr" | "Biggr" | "bigm" | "Bigm" | "middle" => {
                let delimiter = self.delimiter();
                if command != "left" {
                    let class = match command {
                        "bigl" | "Bigl" | "biggl" | "Biggl" => Class::Open,
                        "bigr" | "Bigr" | "biggr" | "Biggr" => Class::Close,
                        _ => delimiter.chars().next().map_or(Class::Ord, char_class),
                    };
                    return Some(Piece::text(delimiter, class));
                }
                let inner = join(self.expression(), self.script == 0);
                let close = if self.at_command("right") {
                    self.at += 1;
                    self.delimiter()
                } else {
                    String::new()
                };
                Piece::new(delimited(&delimiter, inner, &close), Class::Ord)
            }
            "begin" => {
                let name = self.raw_group();
                let columns =
                    if matches!(name.as_str(), "array" | "tabular" | "alignat" | "alignat*") {
                        Some(self.raw_group())
                    } else {
                        None
                    };
                let environment = Environment::named(&name, columns.as_deref());
                let rows = self.rows();
                let block = if self.two_dimensional() {
                    grid(rows, &environment)
                } else {
                    flat_grid(&rows, &environment)
                };
                Piece::new(block, Class::Ord)
            }
            "pmod" => {
                let argument = self.argument().block.flat();
                Piece::text(format!(" (mod {argument})"), Class::Ord)
            }
            "bmod" | "mod" => Piece::text("mod", Class::Bin),
            "tag" => {
                let tag = self.raw_group();
                Piece::text(format!("    ({tag})"), Class::Space)
            }
            "color" | "label" | "hspace" | "vspace" | "hspace*" | "vspace*" | "kern" | "mkern"
            | "hskip" | "nonumber" | "notag" | "hline" | "mathstrut" | "strut" | "allowbreak"
            | "nobreak" | "colorbox" => {
                if !matches!(
                    command,
                    "nonumber"
                        | "notag"
                        | "hline"
                        | "mathstrut"
                        | "strut"
                        | "allowbreak"
                        | "nobreak"
                ) {
                    self.raw_group();
                }
                return None;
            }
            "textcolor" => {
                self.raw_group();
                self.argument()
            }
            "," | ":" | ";" | ">" | " " | "enspace" | "thinspace" | "medspace" | "thickspace" => {
                Piece::text(" ", Class::Space)
            }
            "quad" => Piece::text("  ", Class::Space),
            "qquad" => Piece::text("    ", Class::Space),
            "!" | "negthinspace" | "/" => return None,
            "\\" | "cr" => Piece::text(" ", Class::Space),
            other => {
                let mut text = format!("\\{other}");
                while self.peek() == Some(&Token::Open) {
                    let argument = self.argument().block.flat();
                    text.push_str(&format!("{{{argument}}}"));
                }
                Piece::text(text, Class::Ord)
            }
        })
    }

    fn fraction(&self, numerator: Block, denominator: Block) -> Piece {
        if self.two_dimensional() {
            let width = numerator.width().max(denominator.width());
            let rule = Block::text("─".repeat(width));
            let block = rule.between(Some(numerator), Some(denominator));
            // A fraction stands a space apart from what is beside it.
            let block = Block::text(" ").beside(block).beside(Block::text(" "));
            return Piece::new(block, Class::Ord);
        }
        let numerator = numerator.flat();
        let denominator = denominator.flat();
        if let Some(vulgar) = vulgar_fraction(&numerator, &denominator) {
            return Piece::text(vulgar, Class::Ord);
        }
        let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
        if digits(&numerator) && digits(&denominator) && self.script == 0 {
            return Piece::text(
                format!(
                    "{}⁄{}",
                    attach_script("", &numerator, true),
                    attach_script("", &denominator, false)
                ),
                Class::Ord,
            );
        }
        let wrap = |text: String| {
            if simple(&text) {
                text
            } else {
                format!("({text})")
            }
        };
        Piece::text(
            format!("{}/{}", wrap(numerator), wrap(denominator)),
            Class::Ord,
        )
    }
}

/// Whether `text` reads as one operand without parentheses.
fn simple(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '′' | '\u{0300}'..='\u{036f}'))
        || text.chars().count() == 1
}

/// A token as it was written.
fn raw(token: &Token) -> String {
    match token {
        Token::Char(c) => c.to_string(),
        Token::Space => " ".to_owned(),
        Token::Open => "{".to_owned(),
        Token::Close => "}".to_owned(),
        Token::Superscript => "^".to_owned(),
        Token::Subscript => "_".to_owned(),
        Token::Prime => "'".to_owned(),
        Token::Align => "&".to_owned(),
        Token::Command(command) => match command.as_str() {
            "{" | "}" | "$" | "%" | "&" | "#" | "_" => command.clone(),
            " " | "," | ";" | ":" => " ".to_owned(),
            "\\" => " ".to_owned(),
            other => format!("\\{other}"),
        },
    }
}

fn char_class(c: char) -> Class {
    match c {
        '+' | '-' | '*' | '×' | '÷' | '±' | '·' => Class::Bin,
        '=' | '<' | '>' | ':' | '≤' | '≥' | '≠' | '→' | '←' => Class::Rel,
        ',' | ';' => Class::Punct,
        '(' | '[' => Class::Open,
        ')' | ']' | '!' | '?' => Class::Close,
        _ => Class::Ord,
    }
}

/// `text` as a superscript or subscript of `base`: in Unicode's script
/// letters where it has every one, else after `^` or `_`, in parentheses
/// unless it is one character.
fn attach_script(base: &str, text: &str, superscript: bool) -> String {
    let text = text.trim();
    if text.is_empty() {
        return base.to_owned();
    }
    // Primes, degrees, daggers and stars stand as they are.
    if superscript
        && text
            .chars()
            .all(|c| matches!(c, '′' | '″' | '‴' | '°' | '†' | '‡' | '*' | '∗'))
    {
        return format!("{base}{text}");
    }
    if superscript && matches!(text, "∘" | "\\circ") {
        return format!("{base}°");
    }
    if superscript && matches!(text, "⊤" | "T") {
        return format!("{base}ᵀ");
    }
    let mapped = text
        .chars()
        .map(|c| {
            if superscript {
                superscript_char(c)
            } else {
                subscript_char(c)
            }
        })
        .collect::<Option<String>>();
    match mapped {
        Some(mapped) => format!("{base}{mapped}"),
        None => {
            let mark = if superscript { '^' } else { '_' };
            if text.chars().count() == 1 {
                format!("{base}{mark}{text}")
            } else {
                format!("{base}{mark}({text})")
            }
        }
    }
}

/// Characters already in a script's form, kept as they are when scripted
/// again, as the `²` of `e^{-t^2}`.
const SUPERSCRIPTS: &str = "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂᵅᵝᵞᵟᵋᶿᶥᵠᵡ′";
const SUBSCRIPTS: &str = "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓᵦᵧᵨᵩᵪ";

fn superscript_char(c: char) -> Option<char> {
    if SUPERSCRIPTS.contains(c) {
        return Some(c);
    }
    Some(match c {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' | '−' => '⁻',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        'a' => 'ᵃ',
        'b' => 'ᵇ',
        'c' => 'ᶜ',
        'd' => 'ᵈ',
        'e' => 'ᵉ',
        'f' => 'ᶠ',
        'g' => 'ᵍ',
        'h' => 'ʰ',
        'i' => 'ⁱ',
        'j' => 'ʲ',
        'k' => 'ᵏ',
        'l' => 'ˡ',
        'm' => 'ᵐ',
        'n' => 'ⁿ',
        'o' => 'ᵒ',
        'p' => 'ᵖ',
        'r' => 'ʳ',
        's' => 'ˢ',
        't' => 'ᵗ',
        'u' => 'ᵘ',
        'v' => 'ᵛ',
        'w' => 'ʷ',
        'x' => 'ˣ',
        'y' => 'ʸ',
        'z' => 'ᶻ',
        'A' => 'ᴬ',
        'B' => 'ᴮ',
        'D' => 'ᴰ',
        'E' => 'ᴱ',
        'G' => 'ᴳ',
        'H' => 'ᴴ',
        'I' => 'ᴵ',
        'J' => 'ᴶ',
        'K' => 'ᴷ',
        'L' => 'ᴸ',
        'M' => 'ᴹ',
        'N' => 'ᴺ',
        'O' => 'ᴼ',
        'P' => 'ᴾ',
        'R' => 'ᴿ',
        'T' => 'ᵀ',
        'U' => 'ᵁ',
        'V' => 'ⱽ',
        'W' => 'ᵂ',
        'α' => 'ᵅ',
        'β' => 'ᵝ',
        'γ' => 'ᵞ',
        'δ' => 'ᵟ',
        'ε' | 'ϵ' => 'ᵋ',
        'θ' => 'ᶿ',
        'ι' => 'ᶥ',
        'φ' | 'ϕ' => 'ᵠ',
        'χ' => 'ᵡ',
        '′' => '′',
        _ => return None,
    })
}

fn subscript_char(c: char) -> Option<char> {
    if SUBSCRIPTS.contains(c) {
        return Some(c);
    }
    Some(match c {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' | '−' => '₋',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        'a' => 'ₐ',
        'e' => 'ₑ',
        'h' => 'ₕ',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'k' => 'ₖ',
        'l' => 'ₗ',
        'm' => 'ₘ',
        'n' => 'ₙ',
        'o' => 'ₒ',
        'p' => 'ₚ',
        'r' => 'ᵣ',
        's' => 'ₛ',
        't' => 'ₜ',
        'u' => 'ᵤ',
        'v' => 'ᵥ',
        'x' => 'ₓ',
        'β' => 'ᵦ',
        'γ' => 'ᵧ',
        'ρ' => 'ᵨ',
        'φ' | 'ϕ' => 'ᵩ',
        'χ' => 'ᵪ',
        _ => return None,
    })
}

fn vulgar_fraction(numerator: &str, denominator: &str) -> Option<&'static str> {
    Some(match (numerator, denominator) {
        ("1", "2") => "½",
        ("1", "3") => "⅓",
        ("2", "3") => "⅔",
        ("1", "4") => "¼",
        ("3", "4") => "¾",
        ("1", "5") => "⅕",
        ("2", "5") => "⅖",
        ("3", "5") => "⅗",
        ("4", "5") => "⅘",
        ("1", "6") => "⅙",
        ("5", "6") => "⅚",
        ("1", "8") => "⅛",
        ("3", "8") => "⅜",
        ("5", "8") => "⅝",
        ("7", "8") => "⅞",
        _ => return None,
    })
}

/// Letters in the blackboard, calligraphic, or Fraktur alphabet.
fn styled_letters(command: &str, text: &str) -> String {
    text.chars()
        .map(|c| match command {
            "mathbb" | "Bbb" => match c {
                'C' => 'ℂ',
                'H' => 'ℍ',
                'N' => 'ℕ',
                'P' => 'ℙ',
                'Q' => 'ℚ',
                'R' => 'ℝ',
                'Z' => 'ℤ',
                'A'..='Z' => offset(0x1D538, c, 'A'),
                'a'..='z' => offset(0x1D552, c, 'a'),
                '0'..='9' => offset(0x1D7D8, c, '0'),
                _ => c,
            },
            "mathcal" | "mathscr" => match c {
                'B' => 'ℬ',
                'E' => 'ℰ',
                'F' => 'ℱ',
                'H' => 'ℋ',
                'I' => 'ℐ',
                'L' => 'ℒ',
                'M' => 'ℳ',
                'R' => 'ℛ',
                'A'..='Z' => offset(0x1D49C, c, 'A'),
                _ => c,
            },
            _ => match c {
                'C' => 'ℭ',
                'H' => 'ℌ',
                'I' => 'ℑ',
                'R' => 'ℜ',
                'Z' => 'ℨ',
                'A'..='Z' => offset(0x1D504, c, 'A'),
                'a'..='z' => offset(0x1D51E, c, 'a'),
                _ => c,
            },
        })
        .collect()
}

fn offset(start: u32, c: char, first: char) -> char {
    char::from_u32(start + (c as u32 - first as u32)).unwrap_or(c)
}

/// `text` under an accent: a combining mark after its last character, or
/// over or under every character for a line.
fn accented(command: &str, text: &str) -> String {
    let mark = match command {
        "hat" | "widehat" => '\u{0302}',
        "bar" => '\u{0304}',
        "overline" => '\u{0305}',
        "underline" => '\u{0332}',
        "vec" | "overrightarrow" => '\u{20D7}',
        "dot" => '\u{0307}',
        "ddot" => '\u{0308}',
        "tilde" | "widetilde" => '\u{0303}',
        "acute" => '\u{0301}',
        "grave" => '\u{0300}',
        "breve" => '\u{0306}',
        "check" => '\u{030C}',
        _ => '\u{030A}',
    };
    if text.is_empty() {
        return String::new();
    }
    if matches!(command, "overline" | "underline") {
        return text.chars().flat_map(|c| [c, mark]).collect();
    }
    format!("{text}{mark}")
}

/// `block` in a frame.
fn boxed(block: Block) -> Block {
    let width = block.width();
    let mut lines = vec![format!("┌{}┐", "─".repeat(width + 2))];
    lines.extend(
        block
            .lines
            .iter()
            .map(|line| format!("│ {} │", pad(line, width))),
    );
    lines.push(format!("└{}┘", "─".repeat(width + 2)));
    Block {
        lines,
        base: block.base + 1,
    }
}

/// A function name such as `\sin`, set upright.
fn function_name(command: &str) -> Option<&'static str> {
    Some(match command {
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "cot" => "cot",
        "sec" => "sec",
        "csc" => "csc",
        "arcsin" => "arcsin",
        "arccos" => "arccos",
        "arctan" => "arctan",
        "sinh" => "sinh",
        "cosh" => "cosh",
        "tanh" => "tanh",
        "coth" => "coth",
        "log" => "log",
        "ln" => "ln",
        "lg" => "lg",
        "exp" => "exp",
        "lim" => "lim",
        "limsup" => "lim sup",
        "liminf" => "lim inf",
        "max" => "max",
        "min" => "min",
        "sup" => "sup",
        "inf" => "inf",
        "argmax" => "arg max",
        "argmin" => "arg min",
        "det" => "det",
        "deg" => "deg",
        "dim" => "dim",
        "gcd" => "gcd",
        "lcm" => "lcm",
        "arg" => "arg",
        "ker" => "ker",
        "hom" => "hom",
        "Pr" => "Pr",
        "tr" => "tr",
        "rank" => "rank",
        "sgn" => "sgn",
        _ => return None,
    })
}

/// A command that stands for one symbol, and its class.
fn symbol(command: &str) -> Option<(&'static str, Class)> {
    use Class::{Bin, Close, Op, Open, Ord, Punct, Rel};
    Some(match command {
        // Greek
        "alpha" => ("α", Ord),
        "beta" => ("β", Ord),
        "gamma" => ("γ", Ord),
        "delta" => ("δ", Ord),
        "epsilon" => ("ϵ", Ord),
        "varepsilon" => ("ε", Ord),
        "zeta" => ("ζ", Ord),
        "eta" => ("η", Ord),
        "theta" => ("θ", Ord),
        "vartheta" => ("ϑ", Ord),
        "iota" => ("ι", Ord),
        "kappa" => ("κ", Ord),
        "lambda" => ("λ", Ord),
        "mu" => ("μ", Ord),
        "nu" => ("ν", Ord),
        "xi" => ("ξ", Ord),
        "omicron" => ("ο", Ord),
        "pi" => ("π", Ord),
        "varpi" => ("ϖ", Ord),
        "rho" => ("ρ", Ord),
        "varrho" => ("ϱ", Ord),
        "sigma" => ("σ", Ord),
        "varsigma" => ("ς", Ord),
        "tau" => ("τ", Ord),
        "upsilon" => ("υ", Ord),
        "phi" => ("ϕ", Ord),
        "varphi" => ("φ", Ord),
        "chi" => ("χ", Ord),
        "psi" => ("ψ", Ord),
        "omega" => ("ω", Ord),
        "Gamma" => ("Γ", Ord),
        "Delta" => ("Δ", Ord),
        "Theta" => ("Θ", Ord),
        "Lambda" => ("Λ", Ord),
        "Xi" => ("Ξ", Ord),
        "Pi" => ("Π", Ord),
        "Sigma" => ("Σ", Ord),
        "Upsilon" => ("Υ", Ord),
        "Phi" => ("Φ", Ord),
        "Psi" => ("Ψ", Ord),
        "Omega" => ("Ω", Ord),
        // Large operators
        "sum" => ("∑", Op),
        "prod" => ("∏", Op),
        "coprod" => ("∐", Op),
        "int" => ("∫", Op),
        "iint" => ("∬", Op),
        "iiint" => ("∭", Op),
        "oint" => ("∮", Op),
        "bigcup" => ("⋃", Op),
        "bigcap" => ("⋂", Op),
        "bigoplus" => ("⨁", Op),
        "bigotimes" => ("⨂", Op),
        "bigvee" => ("⋁", Op),
        "bigwedge" => ("⋀", Op),
        "bigsqcup" => ("⨆", Op),
        "biguplus" => ("⨄", Op),
        // Binary operators
        "pm" => ("±", Bin),
        "mp" => ("∓", Bin),
        "times" => ("×", Bin),
        "div" => ("÷", Bin),
        "cdot" => ("·", Bin),
        "ast" => ("∗", Bin),
        "star" => ("⋆", Bin),
        "circ" => ("∘", Bin),
        "bullet" => ("∙", Bin),
        "oplus" => ("⊕", Bin),
        "ominus" => ("⊖", Bin),
        "otimes" => ("⊗", Bin),
        "oslash" => ("⊘", Bin),
        "odot" => ("⊙", Bin),
        "cup" => ("∪", Bin),
        "cap" => ("∩", Bin),
        "sqcup" => ("⊔", Bin),
        "sqcap" => ("⊓", Bin),
        "uplus" => ("⊎", Bin),
        "setminus" => ("∖", Bin),
        "wedge" | "land" => ("∧", Bin),
        "vee" | "lor" => ("∨", Bin),
        "wr" => ("≀", Bin),
        "amalg" => ("⨿", Bin),
        // Relations
        "leq" | "le" => ("≤", Rel),
        "geq" | "ge" => ("≥", Rel),
        "leqslant" => ("⩽", Rel),
        "geqslant" => ("⩾", Rel),
        "neq" | "ne" => ("≠", Rel),
        "approx" => ("≈", Rel),
        "equiv" => ("≡", Rel),
        "sim" => ("∼", Rel),
        "simeq" => ("≃", Rel),
        "cong" => ("≅", Rel),
        "propto" => ("∝", Rel),
        "ll" => ("≪", Rel),
        "gg" => ("≫", Rel),
        "in" => ("∈", Rel),
        "notin" => ("∉", Rel),
        "ni" => ("∋", Rel),
        "subset" => ("⊂", Rel),
        "supset" => ("⊃", Rel),
        "subseteq" => ("⊆", Rel),
        "supseteq" => ("⊇", Rel),
        "subsetneq" => ("⊊", Rel),
        "supsetneq" => ("⊋", Rel),
        "sqsubseteq" => ("⊑", Rel),
        "sqsupseteq" => ("⊒", Rel),
        "perp" => ("⊥", Rel),
        "parallel" => ("∥", Rel),
        "mid" => ("∣", Rel),
        "nmid" => ("∤", Rel),
        "models" => ("⊨", Rel),
        "vdash" => ("⊢", Rel),
        "dashv" => ("⊣", Rel),
        "prec" => ("≺", Rel),
        "succ" => ("≻", Rel),
        "preceq" => ("⪯", Rel),
        "succeq" => ("⪰", Rel),
        "doteq" => ("≐", Rel),
        "asymp" => ("≍", Rel),
        "coloneqq" => ("≔", Rel),
        "triangleq" => ("≜", Rel),
        "lesssim" => ("≲", Rel),
        "gtrsim" => ("≳", Rel),
        // Arrows
        "to" | "rightarrow" => ("→", Rel),
        "leftarrow" | "gets" => ("←", Rel),
        "leftrightarrow" => ("↔", Rel),
        "Rightarrow" => ("⇒", Rel),
        "Leftarrow" => ("⇐", Rel),
        "Leftrightarrow" => ("⇔", Rel),
        "implies" | "Longrightarrow" => ("⟹", Rel),
        "impliedby" | "Longleftarrow" => ("⟸", Rel),
        "iff" | "Longleftrightarrow" => ("⟺", Rel),
        "mapsto" => ("↦", Rel),
        "longmapsto" => ("⟼", Rel),
        "longrightarrow" => ("⟶", Rel),
        "longleftarrow" => ("⟵", Rel),
        "longleftrightarrow" => ("⟷", Rel),
        "uparrow" => ("↑", Rel),
        "downarrow" => ("↓", Rel),
        "updownarrow" => ("↕", Rel),
        "Uparrow" => ("⇑", Rel),
        "Downarrow" => ("⇓", Rel),
        "hookrightarrow" => ("↪", Rel),
        "hookleftarrow" => ("↩", Rel),
        "rightharpoonup" => ("⇀", Rel),
        "rightleftharpoons" => ("⇌", Rel),
        "nearrow" => ("↗", Rel),
        "searrow" => ("↘", Rel),
        "nwarrow" => ("↖", Rel),
        "swarrow" => ("↙", Rel),
        "leadsto" => ("⇝", Rel),
        // Delimiters
        "langle" => ("⟨", Open),
        "rangle" => ("⟩", Close),
        "lceil" => ("⌈", Open),
        "rceil" => ("⌉", Close),
        "lfloor" => ("⌊", Open),
        "rfloor" => ("⌋", Close),
        "lvert" => ("|", Open),
        "rvert" => ("|", Close),
        "lVert" => ("‖", Open),
        "rVert" => ("‖", Close),
        "vert" => ("|", Ord),
        "Vert" | "|" => ("‖", Ord),
        "{" | "lbrace" => ("{", Open),
        "}" | "rbrace" => ("}", Close),
        "lbrack" => ("[", Open),
        "rbrack" => ("]", Close),
        // Other symbols
        "infty" => ("∞", Ord),
        "partial" => ("∂", Ord),
        "nabla" => ("∇", Ord),
        "forall" => ("∀", Ord),
        "exists" => ("∃", Ord),
        "nexists" => ("∄", Ord),
        "emptyset" | "varnothing" => ("∅", Ord),
        "ell" => ("ℓ", Ord),
        "hbar" | "hslash" => ("ℏ", Ord),
        "Re" => ("ℜ", Ord),
        "Im" => ("ℑ", Ord),
        "aleph" => ("ℵ", Ord),
        "beth" => ("ℶ", Ord),
        "wp" => ("℘", Ord),
        "angle" => ("∠", Ord),
        "measuredangle" => ("∡", Ord),
        "triangle" => ("△", Ord),
        "square" | "Box" => ("□", Ord),
        "blacksquare" | "qed" => ("■", Ord),
        "Diamond" | "diamond" => ("◇", Ord),
        "checkmark" => ("✓", Ord),
        "dagger" => ("†", Ord),
        "ddagger" => ("‡", Ord),
        "prime" => ("′", Ord),
        "degree" => ("°", Ord),
        "cdots" | "dotsb" | "dotsm" => ("⋯", Ord),
        "ldots" | "dots" | "dotsc" | "dotso" => ("…", Ord),
        "vdots" => ("⋮", Ord),
        "ddots" => ("⋱", Ord),
        "therefore" => ("∴", Rel),
        "because" => ("∵", Rel),
        "top" => ("⊤", Ord),
        "bot" => ("⊥", Ord),
        "neg" | "lnot" => ("¬", Ord),
        "flat" => ("♭", Ord),
        "sharp" => ("♯", Ord),
        "natural" => ("♮", Ord),
        "clubsuit" => ("♣", Ord),
        "diamondsuit" => ("♢", Ord),
        "heartsuit" => ("♡", Ord),
        "spadesuit" => ("♠", Ord),
        "imath" => ("ı", Ord),
        "jmath" => ("ȷ", Ord),
        "complement" => ("∁", Ord),
        "S" => ("§", Ord),
        "P" => ("¶", Ord),
        "copyright" => ("©", Ord),
        "pounds" => ("£", Ord),
        "colon" => (":", Punct),
        "$" => ("$", Ord),
        "%" => ("%", Ord),
        "&" => ("&", Ord),
        "#" => ("#", Ord),
        "_" => ("_", Ord),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{display, inline};

    #[test]
    fn inline_math_reads_as_unicode() {
        assert_eq!(inline("\\alpha^2 + x_i"), "α² + xᵢ");
        assert_eq!(inline("e^{i\\pi} = -1"), "e^(iπ) = -1");
        assert_eq!(inline("\\sum_{i=1}^{n} i"), "∑ᵢ₌₁ⁿ i");
        assert_eq!(inline("\\frac{1}{2}"), "½");
        assert_eq!(inline("\\frac{a+b}{c}"), "(a + b)/c");
        assert_eq!(inline("x \\in \\mathbb{R}^n"), "x ∈ ℝⁿ");
        assert_eq!(inline("\\sqrt{x+1}"), "√(x + 1)");
        assert_eq!(inline("f'(x)"), "f′(x)");
        assert_eq!(inline("\\sin x \\cdot \\cos(y)"), "sin x · cos(y)");
        assert_eq!(inline("a \\not= b"), "a ≠ b");
    }

    #[test]
    fn scripts_without_unicode_forms_keep_their_marks() {
        assert_eq!(inline("x^{q}"), "x^q");
        assert_eq!(inline("x_{\\max}"), "xₘₐₓ");
        assert_eq!(inline("x_{\\theta}"), "x_θ");
        assert_eq!(inline("A^{\\top}"), "Aᵀ");
        assert_eq!(inline("90^\\circ"), "90°");
        assert_eq!(inline("e^{-t^2}"), "e⁻ᵗ²");
    }

    #[test]
    fn unknown_commands_and_text_show_as_written() {
        assert_eq!(inline("\\foo{x}"), "\\foo{x}");
        assert_eq!(inline("\\text{if } x > 0"), "if x > 0");
    }

    #[test]
    fn a_displayed_fraction_stacks_over_a_rule() {
        let lines = display("\\frac{a+b}{2}");
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains("a + b"), "{lines:?}");
        assert!(
            lines[1].chars().filter(|c| *c == '─').count() >= 5,
            "{lines:?}"
        );
        assert!(lines[2].contains('2'), "{lines:?}");
    }

    #[test]
    fn displayed_rows_and_matrices_take_a_line_each() {
        let lines = display("a &= b \\\\ c &= d + e");
        assert_eq!(lines.len(), 2, "{lines:?}");
        // The `=` signs line up.
        assert_eq!(lines[0].find('='), lines[1].find('='), "{lines:?}");
        let lines = display("\\begin{pmatrix} 1 & 2 \\\\ 3 & 4 \\\\ 5 & 6 \\end{pmatrix}");
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[2].contains('5') && lines[2].contains('6'),
            "{lines:?}"
        );
        // A sum's limits stand above and below it.
        let lines = display("\\sum_{k=0}^{\\infty} x^k");
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].contains('∞') && lines[2].contains("k=0"),
            "{lines:?}"
        );
    }

    #[test]
    fn malformed_math_never_panics() {
        for tex in [
            "",
            "}",
            "{",
            "^",
            "_",
            "\\",
            "\\frac",
            "\\frac{",
            "\\sqrt[",
            "\\left(",
            "\\right)",
            "\\begin{pmatrix}",
            "\\end{pmatrix}",
            "a & b \\\\",
            "x^^y__z",
            "\\begin{array}{",
            "\\left( \\frac{a}{b} \\right",
            "&&&",
            "\\\\\\\\",
            "😀^{😀}",
            "\\not",
            "\\binom{",
        ] {
            let _ = inline(tex);
            let _ = display(tex);
        }
    }
}
