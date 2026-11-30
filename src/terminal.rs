use crate::mouse;
use alloc::{format, vec, vec::Vec};

const HISTORY: usize = 4096;
const CSI_MAX: usize = 128;
pub const PALETTE: [u32; 16] = [
    0x000000, 0xb40000, 0x00a000, 0xb57800, 0x3b69c6, 0xb000b0, 0x00a0a0, 0xdadada, 0x606060,
    0xff3b30, 0x55d82c, 0xeac34b, 0x83aaff, 0xf06df0, 0x3cdddd, 0xffffff,
];
const DEFAULT_FG: u32 = PALETTE[7];
const DEFAULT_BG: u32 = PALETTE[0];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub marks: [char; 3],
    pub span: u8,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
}
impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            marks: ['\0'; 3],
            span: 1,
            fg: DEFAULT_FG,
            bg: DEFAULT_BG,
            bold: false,
        }
    }
}

struct Screen {
    rows: Vec<Vec<Cell>>,
    x: usize,
    y: usize,
    saved: (usize, usize),
    top: usize,
    bottom: usize,
    wrapped: bool,
}
impl Screen {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            rows: vec![vec![Cell::default(); cols]; rows],
            x: 0,
            y: 0,
            saved: (0, 0),
            top: 0,
            bottom: rows - 1,
            wrapped: false,
        }
    }

    fn resize(&mut self, cols: usize, rows: usize, mut history: Option<&mut History>) -> usize {
        let scroll = self.y.saturating_sub(rows - 1);
        for row in self.rows.drain(..scroll) {
            if let Some(history) = history.as_deref_mut() {
                history.push(&row);
            }
        }
        self.rows.resize_with(rows, Vec::new);
        for row in &mut self.rows {
            if row.len() < cols {
                row.resize(cols, Cell::default());
            }
        }
        self.x = self.x.min(cols - 1);
        self.y -= scroll;
        self.saved.0 = self.saved.0.min(cols - 1);
        self.saved.1 = self.saved.1.saturating_sub(scroll).min(rows - 1);
        self.top = 0;
        self.bottom = rows - 1;
        self.wrapped = false;
        scroll
    }
}

struct History {
    cells: Vec<Cell>,
    columns: usize,
    oldest: usize,
}

impl History {
    fn new(columns: usize) -> Self {
        Self {
            cells: Vec::new(),
            columns,
            oldest: 0,
        }
    }

    fn len(&self) -> usize {
        self.cells.len() / self.columns
    }

    fn row(&self, index: usize) -> &[Cell] {
        let slot = (self.oldest + index) % HISTORY;
        &self.cells[slot * self.columns..(slot + 1) * self.columns]
    }

    fn push(&mut self, row: &[Cell]) {
        if self.len() == HISTORY {
            let start = self.oldest * self.columns;
            let slot = &mut self.cells[start..start + self.columns];
            slot[..row.len()].copy_from_slice(row);
            slot[row.len()..].fill(Cell::default());
            self.oldest = (self.oldest + 1) % HISTORY;
        } else {
            if self.cells.capacity() == 0 {
                // Reserve one mapping; Linux commits its pages as rows arrive.
                self.cells.reserve_exact(self.columns * HISTORY);
            }
            let end = self.cells.len() + self.columns;
            self.cells.extend_from_slice(row);
            self.cells.resize(end, Cell::default());
        }
    }

    fn widen(&mut self, columns: usize) {
        if columns > self.columns {
            let mut wider = Self::new(columns);
            for index in 0..self.len() {
                wider.push(self.row(index));
            }
            *self = wider;
        }
    }

    fn clear(&mut self) {
        self.cells = Vec::new();
        self.oldest = 0;
    }
}

enum Parser {
    Text,
    Escape,
    Charset(u8),
    Csi(usize),
    String { escape: bool },
}

pub struct Terminal {
    pub cols: usize,
    pub rows: usize,
    screen: Screen,
    primary: Option<Screen>,
    history: History,
    offset: usize,
    parser: Parser,
    csi_bytes: [u8; CSI_MAX],
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_expected: usize,
    style: Cell,
    dec_charset: [bool; 2],
    charset: usize,
    inverse: bool,
    pub cursor: bool,
    pub bracketed_paste: bool,
    pub application_cursor: bool,
    pub mouse: mouse::Modes,
    pub autowrap: bool,
    pub selection: Option<(usize, usize)>,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        assert!(cols > 0 && rows > 0);
        Self {
            cols,
            rows,
            screen: Screen::new(cols, rows),
            primary: None,
            history: History::new(cols),
            offset: 0,
            parser: Parser::Text,
            csi_bytes: [0; CSI_MAX],
            utf8: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            style: Cell::default(),
            dec_charset: [false; 2],
            charset: 0,
            inverse: false,
            cursor: true,
            bracketed_paste: false,
            application_cursor: false,
            mouse: mouse::Modes::default(),
            autowrap: true,
            selection: None,
        }
    }

    pub fn viewport_row(&self, y: usize) -> &[Cell] {
        let row = self.history.len() - self.offset + y;
        let cells = if self.offset > 0 && row < self.history.len() {
            self.history.row(row)
        } else if self.offset > 0 {
            &self.screen.rows[row - self.history.len()]
        } else {
            &self.screen.rows[y]
        };
        &cells[..self.cols]
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        self.history.widen(cols);
        if let Some(screen) = &mut self.primary {
            screen.resize(cols, rows, Some(&mut self.history));
            self.screen.resize(cols, rows, None);
        } else {
            let scrolled = self.screen.resize(cols, rows, Some(&mut self.history));
            if self.offset != 0 {
                self.offset = (self.offset + scrolled).min(self.history.len());
            }
        }
        self.cols = cols;
        self.rows = rows;
        self.selection = None;
    }

    pub fn cursor_position(&self) -> Option<usize> {
        (self.cursor && self.offset == 0).then_some(self.screen.y * self.cols + self.screen.x)
    }

    pub fn alternate_screen(&self) -> bool {
        self.primary.is_some()
    }

    pub fn scroll_view(&mut self, amount: isize) {
        if self.primary.is_none() {
            self.offset = self
                .offset
                .saturating_add_signed(amount)
                .min(self.history.len());
            self.selection = None;
        }
    }

    pub fn follow_output(&mut self) {
        self.offset = 0;
        self.selection = None;
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        self.selection.map(|(a, b)| (a.min(b), a.max(b)))
    }

    // Iterate twice when copying: first measure, then write directly to protected memory.
    pub fn selection_chars(&self, mut visit: impl FnMut(char)) {
        let Some((start, end)) = self.selection_range() else {
            return;
        };
        for y in (start / self.cols)..=(end / self.cols) {
            let from = if y == start / self.cols {
                start % self.cols
            } else {
                0
            };
            let to = if y == end / self.cols {
                end % self.cols + 1
            } else {
                self.cols
            };
            let line = self.viewport_row(y);
            let from = if line[from].span == 0 {
                from.saturating_sub(1)
            } else {
                from
            };
            let row = &line[from..to];
            let len = row
                .iter()
                .rposition(|cell| cell.ch != ' ')
                .map_or(0, |i| i + 1);
            for cell in &row[..len] {
                if cell.span != 0 {
                    visit(cell.ch);
                    for mark in cell.marks.into_iter().filter(|&mark| mark != '\0') {
                        visit(mark);
                    }
                }
            }
            if y != end / self.cols {
                visit('\n');
            }
        }
    }

    fn blank(&self) -> Cell {
        let mut cell = self.style;
        if self.inverse {
            core::mem::swap(&mut cell.fg, &mut cell.bg);
        }
        cell
    }

    fn shift_up(&mut self, start: usize, end: usize, count: usize, keep: bool) {
        let count = count.min(end - start + 1);
        let blank = self.blank();
        for _ in 0..count {
            let mut row = self.screen.rows.remove(start);
            if keep && self.primary.is_none() && start == 0 && end == self.rows - 1 {
                self.history.push(&row);
                if self.offset > 0 {
                    self.offset = (self.offset + 1).min(self.history.len());
                }
            }
            row.fill(blank);
            self.screen.rows.insert(end, row);
        }
    }

    fn shift_down(&mut self, start: usize, end: usize, count: usize) {
        let blank = self.blank();
        for _ in 0..count.min(end - start + 1) {
            let mut row = self.screen.rows.remove(end);
            row.fill(blank);
            self.screen.rows.insert(start, row);
        }
    }

    fn newline(&mut self) {
        if self.screen.y == self.screen.bottom {
            self.shift_up(self.screen.top, self.screen.bottom, 1, true);
        } else {
            self.screen.y = (self.screen.y + 1).min(self.rows - 1);
        }
        self.screen.wrapped = false;
    }

    fn print(&mut self, ch: char) {
        let width = if ch.is_ascii() {
            1
        } else {
            crate::unicode::width(ch)
        };
        if width == 0 {
            let row = &mut self.screen.rows[self.screen.y];
            let x = self.screen.x;
            let Some(mut previous) = (if self.screen.wrapped {
                Some(x)
            } else {
                x.checked_sub(1)
            }) else {
                return;
            };
            if row[previous].span == 0 {
                previous = previous.saturating_sub(1);
            }
            if let Some(mark) = row[previous].marks.iter_mut().find(|mark| **mark == '\0') {
                *mark = ch;
            }
            return;
        }
        let width = width.min(self.cols);
        if self.screen.wrapped || (self.autowrap && self.screen.x + width > self.cols) {
            self.screen.x = 0;
            self.newline();
        }
        let x = self.screen.x;
        if x + width > self.cols {
            return;
        }
        let blank = self.blank();
        let mut cell = blank;
        cell.ch = ch;
        cell.span = width as u8;
        let row = &mut self.screen.rows[self.screen.y];
        for col in x..x + width {
            if row[col].span == 0 && col > 0 {
                row[col - 1] = blank;
            }
            if row[col].span == 2 && col + 1 < row.len() {
                row[col + 1] = blank;
            }
        }
        row[x] = cell;
        if width == 2 {
            row[x + 1] = Cell { span: 0, ..blank };
        }
        if x + width == self.cols {
            self.screen.x = self.cols - 1;
            self.screen.wrapped = self.autowrap;
        } else {
            self.screen.x += width;
        }
    }

    pub fn feed(&mut self, input: &[u8], mut reply: impl FnMut(&[u8])) {
        if input.is_empty() {
            return;
        }
        self.selection = None;
        for &byte in input {
            if self.utf8_len > 0 {
                if byte & 0xc0 == 0x80 {
                    self.utf8[self.utf8_len] = byte;
                    self.utf8_len += 1;
                    if self.utf8_len == self.utf8_expected {
                        let ch = core::str::from_utf8(&self.utf8[..self.utf8_len])
                            .ok()
                            .and_then(|text| text.chars().next())
                            .unwrap_or('\u{fffd}');
                        self.utf8_len = 0;
                        self.print(ch);
                    }
                    continue;
                }
                self.utf8_len = 0;
                self.print('\u{fffd}');
            }
            let mode = core::mem::replace(&mut self.parser, Parser::Text);
            if matches!(byte, 0x18 | 0x1a) {
                continue;
            }
            self.parser = match mode {
                Parser::Text => self.text(byte),
                Parser::Escape => match byte {
                    b'[' => Parser::Csi(0),
                    b']' | b'P' | b'^' | b'_' | b'X' => Parser::String { escape: false },
                    b'(' | b')' | b'*' | b'+' | b'#' | b'%' => Parser::Charset(byte),
                    _ => {
                        self.escape(byte);
                        Parser::Text
                    }
                },
                Parser::Charset(slot) => {
                    if matches!(slot, b'(' | b')') {
                        self.dec_charset[usize::from(slot == b')')] = byte == b'0';
                    }
                    Parser::Text
                }
                Parser::String { escape } => {
                    if byte == 7 || escape && byte == b'\\' {
                        Parser::Text
                    } else {
                        Parser::String {
                            escape: byte == 0x1b,
                        }
                    }
                }
                Parser::Csi(len) => {
                    if (0x40..=0x7e).contains(&byte) {
                        let params = self.csi_bytes;
                        self.csi(byte, &params[..len], &mut reply);
                        Parser::Text
                    } else if byte == 0x1b {
                        Parser::Escape
                    } else if len < CSI_MAX && (0x20..=0x3f).contains(&byte) {
                        self.csi_bytes[len] = byte;
                        Parser::Csi(len + 1)
                    } else {
                        Parser::Text
                    }
                }
            };
        }
    }

    fn text(&mut self, byte: u8) -> Parser {
        match byte {
            0x1b => return Parser::Escape,
            8 => {
                self.screen.x = self.screen.x.saturating_sub(1);
                self.screen.wrapped = false;
            }
            9 => {
                self.screen.x = ((self.screen.x / 8 + 1) * 8).min(self.cols - 1);
            }
            10..=12 => self.newline(),
            13 => {
                self.screen.x = 0;
                self.screen.wrapped = false;
            }
            14 => self.charset = 1,
            15 => self.charset = 0,
            0x20..=0x7e => self.print(if self.dec_charset[self.charset] {
                dec_graphic(byte)
            } else {
                byte as char
            }),
            0xc2..=0xf4 => {
                self.utf8[0] = byte;
                self.utf8_len = 1;
                self.utf8_expected = if byte < 0xe0 {
                    2
                } else if byte < 0xf0 {
                    3
                } else {
                    4
                };
            }
            0x80..=0xff => self.print('\u{fffd}'),
            _ => {}
        }
        Parser::Text
    }

    fn escape(&mut self, command: u8) {
        match command {
            b'7' => self.screen.saved = (self.screen.x, self.screen.y),
            b'8' => (self.screen.x, self.screen.y) = self.screen.saved,
            b'D' => self.newline(),
            b'E' => {
                self.screen.x = 0;
                self.newline();
            }
            b'M' => {
                if self.screen.y == self.screen.top {
                    self.shift_down(self.screen.top, self.screen.bottom, 1);
                } else {
                    self.screen.y = self.screen.y.saturating_sub(1);
                }
            }
            b'c' => *self = Self::new(self.cols, self.rows),
            _ => {}
        }
    }

    fn csi(&mut self, command: u8, params: &[u8], reply: &mut impl FnMut(&[u8])) {
        let private = params.first() == Some(&b'?');
        let params = if private { &params[1..] } else { params };
        if params
            .iter()
            .any(|byte| !matches!(byte, b'0'..=b'9' | b';' | b':'))
        {
            return;
        }
        let number = |arg: &[u8]| {
            core::str::from_utf8(arg)
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(0) as usize
        };
        let mut storage = [0; CSI_MAX + 1];
        let mut len = 0;
        for group in params.split(|&byte| byte == b';') {
            if command == b'm' && group.contains(&b':') {
                let mut parts = [0; 6];
                let mut count = 0;
                for field in group.split(|&byte| byte == b':') {
                    if count == parts.len() {
                        count += 1;
                        break;
                    }
                    parts[count] = number(field);
                    count += 1;
                }
                let rgb = match (count, parts) {
                    (5, [kind @ (38 | 48), 2, r, g, b, _])
                    | (6, [kind @ (38 | 48), 2, 0, r, g, b]) => Some([kind, 2, r, g, b]),
                    _ => None,
                };
                if let Some(rgb) = rgb {
                    storage[len..len + rgb.len()].copy_from_slice(&rgb);
                    len += rgb.len();
                } else if let (3, [kind @ (38 | 48), 5, value, ..]) = (count, parts) {
                    storage[len..len + 3].copy_from_slice(&[kind, 5, value]);
                    len += 3;
                }
            } else {
                storage[len] = number(group);
                len += 1;
            }
        }
        let args = &storage[..len];
        if args.is_empty() {
            return;
        }
        let n = args[0].max(1);
        let (x, y) = (self.screen.x, self.screen.y);
        if private {
            if matches!(command, b'h' | b'l') {
                let enable = command == b'h';
                for &mode in args {
                    match mode {
                        1 => self.application_cursor = enable,
                        7 => self.autowrap = enable,
                        25 => self.cursor = enable,
                        47 | 1047 | 1049 if enable && self.primary.is_none() => {
                            self.primary = Some(core::mem::replace(
                                &mut self.screen,
                                Screen::new(self.cols, self.rows),
                            ));
                            self.offset = 0;
                        }
                        47 | 1047 | 1049 if !enable => {
                            if let Some(screen) = self.primary.take() {
                                self.screen = screen;
                            }
                        }
                        2004 => self.bracketed_paste = enable,
                        _ => self.mouse.update(command, mode),
                    }
                }
            } else if matches!(command, b's' | b'r') {
                for &mode in args {
                    self.mouse.update(command, mode);
                }
            }
            return;
        }
        let blank = self.blank();
        if matches!(command, b'A'..=b'H' | b'`' | b'd' | b'f' | b'u') {
            self.screen.wrapped = false;
        }
        match command {
            b'A' => self.screen.y = y.saturating_sub(n),
            b'B' | b'e' => self.screen.y = (y + n).min(self.rows - 1),
            b'C' | b'a' => self.screen.x = (x + n).min(self.cols - 1),
            b'D' => self.screen.x = x.saturating_sub(n),
            b'E' => {
                self.screen.x = 0;
                self.screen.y = (y + n).min(self.rows - 1);
            }
            b'F' => {
                self.screen.x = 0;
                self.screen.y = y.saturating_sub(n);
            }
            b'G' | b'`' => self.screen.x = (n - 1).min(self.cols - 1),
            b'd' => self.screen.y = (n - 1).min(self.rows - 1),
            b'H' | b'f' => {
                self.screen.y = (n - 1).min(self.rows - 1);
                self.screen.x = args
                    .get(1)
                    .copied()
                    .unwrap_or(1)
                    .saturating_sub(1)
                    .min(self.cols - 1);
            }
            b'J' => match args[0] {
                0 => {
                    self.screen.rows[y][x..].fill(blank);
                    for row in &mut self.screen.rows[y + 1..] {
                        row.fill(blank);
                    }
                }
                1 => {
                    self.screen.rows[y][..=x].fill(blank);
                    for row in &mut self.screen.rows[..y] {
                        row.fill(blank);
                    }
                }
                2 => self.screen.rows.iter_mut().for_each(|row| row.fill(blank)),
                3 => {
                    self.history.clear();
                    self.offset = 0;
                }
                _ => {}
            },
            b'K' => match args[0] {
                0 => self.screen.rows[y][x..].fill(blank),
                1 => self.screen.rows[y][..=x].fill(blank),
                2 => self.screen.rows[y].fill(blank),
                _ => {}
            },
            b'@' | b'P' | b'X' => {
                let row = &mut self.screen.rows[y][x..self.cols];
                let count = n.min(row.len());
                match command {
                    b'@' => {
                        row.rotate_right(count);
                        row[..count].fill(blank);
                    }
                    b'P' => {
                        row.rotate_left(count);
                        let end = row.len();
                        row[end - count..].fill(blank);
                    }
                    _ => row[..count].fill(blank),
                }
            }
            b'L' if (self.screen.top..=self.screen.bottom).contains(&y) => {
                self.shift_down(y, self.screen.bottom, n)
            }
            b'M' if (self.screen.top..=self.screen.bottom).contains(&y) => {
                self.shift_up(y, self.screen.bottom, n, false)
            }
            b'S' => self.shift_up(self.screen.top, self.screen.bottom, n, true),
            b'T' => self.shift_down(self.screen.top, self.screen.bottom, n),
            b'm' => self.sgr(args),
            b'r' => {
                let bottom = args
                    .get(1)
                    .copied()
                    .filter(|v| *v > 0)
                    .unwrap_or(self.rows)
                    .min(self.rows);
                if n < bottom {
                    self.screen.top = n - 1;
                    self.screen.bottom = bottom - 1;
                    self.screen.x = 0;
                    self.screen.y = 0;
                }
            }
            b's' => self.screen.saved = (x, y),
            b'u' => (self.screen.x, self.screen.y) = self.screen.saved,
            b'n' if args[0] == 5 => reply(b"\x1b[0n"),
            b'n' if args[0] == 6 => reply(format!("\x1b[{};{}R", y + 1, x + 1).as_bytes()),
            b'c' => reply(b"\x1b[?1;2c"),
            _ => {}
        }
        if matches!(command, b'J' | b'K' | b'@' | b'P' | b'X') {
            let row = &mut self.screen.rows[y];
            for col in 0..row.len() {
                if row[col].span == 0 && (col == 0 || row[col - 1].span != 2)
                    || row[col].span == 2 && (col + 1 == row.len() || row[col + 1].span != 0)
                {
                    row[col] = blank;
                }
            }
        }
    }

    fn sgr(&mut self, args: &[usize]) {
        let mut i = 0;
        while i < args.len() {
            match args[i] {
                0 => {
                    self.style = Cell::default();
                    self.inverse = false;
                }
                1 => self.style.bold = true,
                22 => self.style.bold = false,
                7 => self.inverse = true,
                27 => self.inverse = false,
                30..=37 => self.style.fg = PALETTE[args[i] - 30],
                40..=47 => self.style.bg = PALETTE[args[i] - 40],
                90..=97 => self.style.fg = PALETTE[args[i] - 90 + 8],
                100..=107 => self.style.bg = PALETTE[args[i] - 100 + 8],
                39 => self.style.fg = DEFAULT_FG,
                49 => self.style.bg = DEFAULT_BG,
                38 | 48 => {
                    let foreground = args[i] == 38;
                    let color = match args.get(i + 1) {
                        Some(2) if i + 4 < args.len() => {
                            let r = args[i + 2].min(255) as u32;
                            let g = args[i + 3].min(255) as u32;
                            let b = args[i + 4].min(255) as u32;
                            i += 4;
                            Some(r << 16 | g << 8 | b)
                        }
                        Some(5) if i + 2 < args.len() => {
                            i += 2;
                            Some(indexed_color(args[i].min(255)))
                        }
                        _ => None,
                    };
                    if let Some(color) = color {
                        if foreground {
                            self.style.fg = color;
                        } else {
                            self.style.bg = color;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

fn dec_graphic(byte: u8) -> char {
    const SYMBOLS: [char; 32] = [
        ' ', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻',
        '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    if byte >= b'_' {
        SYMBOLS[(byte - b'_') as usize]
    } else {
        byte as char
    }
}

fn indexed_color(index: usize) -> u32 {
    match index {
        0..=15 => PALETTE[index],
        16..=231 => {
            const LEVELS: [u32; 6] = [0, 95, 135, 175, 215, 255];
            let n = index - 16;
            LEVELS[n / 36] << 16 | LEVELS[n / 6 % 6] << 8 | LEVELS[n % 6]
        }
        _ => ((index as u32 - 232) * 10 + 8) * 0x010101,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truecolor_and_alternate_screen() {
        let mut terminal = Terminal::new(8, 3);
        terminal.feed(b"\x1b[38;2;27;27;27mA\x1b[?1049hB", |_| {});
        assert_eq!(terminal.viewport_row(0)[0].ch, 'B');
        terminal.feed(b"\x1b[?1049l", |_| {});
        assert_eq!(terminal.viewport_row(0)[0].ch, 'A');
        assert_eq!(terminal.viewport_row(0)[0].fg, 0x1b1b1b);
    }

    #[test]
    fn scrollback_and_multiline_selection() {
        let mut terminal = Terminal::new(5, 2);
        terminal.feed(b"one\r\ntwo\r\nthree", |_| {});
        terminal.scroll_view(1);
        terminal.selection = Some((0, 9));
        let mut selection = String::new();
        terminal.selection_chars(|ch| selection.push(ch));
        assert_eq!(selection, "one\ntwo");
    }

    #[test]
    fn split_utf8_and_csi_arrive_intact() {
        let mut terminal = Terminal::new(8, 3);
        let bytes = "\x1b[48;2;27;27;27mé\x1b[6n".as_bytes();
        let mut reply = Vec::new();
        for byte in bytes {
            terminal.feed(core::slice::from_ref(byte), |part| {
                reply.extend_from_slice(part)
            });
        }
        let cell = terminal.viewport_row(0)[0];
        assert_eq!(cell.ch, 'é');
        assert_eq!(cell.bg, 0x1b1b1b);
        assert_eq!(reply, b"\x1b[1;2R");
    }

    #[test]
    fn scrollback_and_control_sequence_lengths_are_bounded() {
        let mut terminal = Terminal::new(8, 2);
        for _ in 0..HISTORY + 1024 {
            terminal.feed(b"line\r\n", |_| {});
        }
        assert_eq!(terminal.history.len(), HISTORY);
        terminal.scroll_view(isize::MAX);
        assert_eq!(terminal.offset, HISTORY);
        terminal.feed(b"\x1b[3J", |_| {});
        assert!(terminal.history.len() == 0);
        terminal.feed(b"\x1b[", |_| {});
        for _ in 0..500 {
            terminal.feed(b"9", |_| {});
        }
        terminal.feed(b"\r\x1b[HOK", |_| {});
        assert_eq!(terminal.viewport_row(0)[0].ch, 'O');
        assert_eq!(terminal.viewport_row(0)[1].ch, 'K');
    }

    #[test]
    fn resize_keeps_scrollback_and_text_hidden_by_a_narrower_grid() {
        let mut terminal = Terminal::new(8, 4);
        terminal.feed(b"old line\r\n12345678\r\nthird\r\nlast", |_| {});
        terminal.resize(4, 2);
        assert_eq!(terminal.cursor_position(), Some(7));
        assert_eq!(terminal.viewport_row(0)[0].ch, 't');
        terminal.scroll_view(1);
        assert_eq!(terminal.viewport_row(0)[3].ch, '4');
        terminal.resize(10, 4);
        assert_eq!(terminal.viewport_row(0)[7].ch, '8');
        assert_eq!(terminal.viewport_row(0)[9].ch, ' ');
        terminal.scroll_view(1);
        assert_eq!(terminal.viewport_row(0)[0].ch, 'o');
    }

    #[test]
    fn resize_keeps_the_saved_screen_valid_while_an_application_is_open() {
        let mut terminal = Terminal::new(8, 4);
        terminal.feed(b"prompt\x1b[?1049h\x1b[4;8H\x1b[s", |_| {});
        terminal.resize(4, 2);
        assert_eq!(terminal.cursor_position(), Some(7));
        terminal.feed(b"\x1b[H\x1b[u", |_| {});
        assert_eq!(terminal.cursor_position(), Some(7));
        terminal.resize(9, 5);
        terminal.feed(b"\x1b[?1049l", |_| {});
        assert_eq!(terminal.viewport_row(0)[5].ch, 't');
        assert_eq!(terminal.viewport_row(4).len(), 9);
    }

    #[test]
    fn arbitrary_stream_chunks_keep_screen_coordinates_in_bounds() {
        let mut terminal = Terminal::new(17, 5);
        let mut state = 0x8ef7_3315u32;
        let mut bytes = [0; 64];
        for iteration in 0..2048 {
            for byte in &mut bytes {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                *byte = state as u8;
            }
            terminal.feed(&bytes, |_| {});
            if iteration % 13 == 0 {
                terminal.resize(iteration % 21 + 1, iteration % 8 + 1);
            }
            terminal.scroll_view((iteration % 7) as isize - 3);
            assert!(terminal.screen.x < terminal.cols && terminal.screen.y < terminal.rows);
            assert!(terminal.history.len() <= HISTORY);
            for y in 0..terminal.rows {
                assert_eq!(terminal.viewport_row(y).len(), terminal.cols);
            }
        }
    }

    #[test]
    fn dec_graphics_and_colon_rgb() {
        let mut terminal = Terminal::new(10, 2);
        terminal.feed(
            b"\x1b(0lqk\x1b(Ba\x1b)0\x0ex\x0f\x1b[1;38:2::27:27:27;48:5:123mZ",
            |_| {},
        );
        let row = terminal.viewport_row(0);
        assert_eq!(
            row[..6]
                .iter()
                .map(|cell| cell.ch)
                .collect::<alloc::string::String>(),
            "┌─┐a│Z"
        );
        assert_eq!(row[5].fg, 0x1b1b1b);
        assert_eq!(row[5].bg, indexed_color(123));
        assert!(row[5].bold);
    }

    #[test]
    fn unicode_width_and_clipboard_preserve_codepoints() {
        let mut terminal = Terminal::new(10, 2);
        terminal.feed("界😀e\u{0301}Z".as_bytes(), |_| {});
        let row = terminal.viewport_row(0);
        assert_eq!(
            (row[0].span, row[1].span, row[2].span, row[3].span),
            (2, 0, 2, 0)
        );
        assert_eq!(row[4].marks[0], '\u{0301}');
        assert_eq!(row[5].ch, 'Z');
        terminal.selection = Some((0, 5));
        let mut output = alloc::string::String::new();
        terminal.selection_chars(|ch| output.push(ch));
        assert_eq!(output, "界😀e\u{0301}Z");
        terminal.feed(b"\x1b[2GX", |_| {});
        assert_eq!(terminal.viewport_row(0)[0].ch, ' ');
        assert_eq!(terminal.viewport_row(0)[1].ch, 'X');
    }

    #[test]
    fn history_reuses_storage_and_keeps_rows_in_order_after_wrap() {
        let mut history = History::new(2);
        for n in 0..HISTORY + 3 {
            let cell = Cell {
                fg: n as u32,
                ..Cell::default()
            };
            history.push(&[cell; 2]);
        }
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history.row(0)[0].fg, 3);
        assert_eq!(history.row(HISTORY - 1)[1].fg, (HISTORY + 2) as u32);
        assert_eq!(history.cells.capacity(), HISTORY * 2);
        history.clear();
        assert_eq!(history.cells.capacity(), 0);
        history.push(&[Cell::default(); 2]);
        assert_eq!(history.row(0)[0].fg, DEFAULT_FG);
    }
}
