use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::cell::Cell;
use crate::layout::Rect;
use crate::style::Style;

/// A 2D grid of cells. Widgets draw into this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Buffer {
    area: Rect,
    cells: Vec<Cell>,
}

impl Buffer {
    pub fn empty(width: u16, height: u16) -> Self {
        let area = Rect::new(0, 0, width, height);
        let len = usize::from(width) * usize::from(height);
        Self {
            area,
            cells: vec![Cell::blank(); len],
        }
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn width(&self) -> u16 {
        self.area.width
    }

    pub fn height(&self) -> u16 {
        self.area.height
    }

    pub fn reset(&mut self) {
        for cell in &mut self.cells {
            cell.reset();
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        *self = Self::empty(width, height);
    }

    pub fn get(&self, x: u16, y: u16) -> Option<&Cell> {
        self.index(x, y).map(|i| &self.cells[i])
    }

    /// Mutable access is crate-private so a caller cannot replace a lead or
    /// continuation cell and break the wide-character pairs.
    pub(crate) fn get_mut(&mut self, x: u16, y: u16) -> Option<&mut Cell> {
        self.index(x, y).map(|i| &mut self.cells[i])
    }

    /// Write `text` starting at `(x, y)`. Wide characters take two columns.
    /// Text that would not fit is left out rather than split.
    pub fn set_string(&mut self, x: u16, y: u16, text: &str, style: Style) {
        self.set_string_until(x, y, self.width(), text, style);
    }

    /// Write `text` starting at `(x, y)`, stopping before column `right`.
    pub fn set_string_until(&mut self, x: u16, y: u16, right: u16, text: &str, style: Style) {
        if y >= self.height() {
            return;
        }

        let limit = right.min(self.width());
        let mut col = x;
        for grapheme in text.graphemes(true) {
            if grapheme.chars().any(char::is_control) {
                if grapheme == "\t" {
                    if col >= limit || !self.put_grapheme(col, y, " ", 1, style) {
                        break;
                    }
                    col = col.saturating_add(1);
                }
                continue;
            }

            let width = display_width(grapheme);
            if width == 0 {
                // Attach only to a cell this call has already written, and only
                // while that cell still sits inside the drawing bounds.
                if col > x && col <= limit {
                    self.append_zero_width(col, y, grapheme);
                }
                continue;
            }
            if col.saturating_add(u16::from(width)) > limit {
                break;
            }
            if !self.put_grapheme(col, y, grapheme, width, style) {
                break;
            }
            col = col.saturating_add(u16::from(width));
        }
    }

    pub fn fill(&mut self, symbol: &str, style: Style) {
        let width = self.width();
        let height = self.height();
        self.reset();
        if symbol.is_empty() || symbol == " " {
            if style != Style::default() {
                for cell in &mut self.cells {
                    cell.set_style(style);
                }
            }
            return;
        }
        for y in 0..height {
            self.set_string(0, y, &symbol.repeat(usize::from(width)), style);
        }
    }

    fn put_grapheme(&mut self, x: u16, y: u16, grapheme: &str, width: u8, style: Style) -> bool {
        if width == 0 {
            return true;
        }
        if x >= self.width() || y >= self.height() {
            return false;
        }
        if width == 2 && x.saturating_add(1) >= self.width() {
            return false;
        }

        self.clear_overlapping(x, y);
        if width == 2 {
            self.clear_overlapping(x + 1, y);
        }

        if let Some(cell) = self.get_mut(x, y) {
            cell.set_symbol(grapheme, width, style);
        }
        if width == 2 {
            if let Some(cell) = self.get_mut(x + 1, y) {
                *cell = Cell::continuation(style);
            }
        }
        true
    }

    fn append_zero_width(&mut self, col: u16, y: u16, grapheme: &str) {
        let target = if col == 0 { None } else { Some(col - 1) };
        let Some(mut x) = target else {
            return;
        };
        if let Some(cell) = self.get(x, y) {
            if cell.is_continuation() && x > 0 {
                x -= 1;
            }
        }
        if let Some(cell) = self.get_mut(x, y) {
            if !cell.is_continuation() {
                let mut symbol = cell.symbol().to_string();
                symbol.push_str(grapheme);
                let width = cell.width();
                let style = cell.style();
                cell.set_symbol(symbol, width, style);
            }
        }
    }

    fn clear_overlapping(&mut self, x: u16, y: u16) {
        let Some(cell) = self.get(x, y) else {
            return;
        };
        if cell.is_continuation() {
            if x > 0 {
                if let Some(lead) = self.get_mut(x - 1, y) {
                    lead.reset();
                }
            }
            if let Some(cont) = self.get_mut(x, y) {
                cont.reset();
            }
        } else if cell.width() == 2 {
            if let Some(lead) = self.get_mut(x, y) {
                lead.reset();
            }
            if let Some(cont) = self.get_mut(x.saturating_add(1), y) {
                cont.reset();
            }
        }
    }

    fn index(&self, x: u16, y: u16) -> Option<usize> {
        if x < self.area.width && y < self.area.height {
            Some(usize::from(y) * usize::from(self.area.width) + usize::from(x))
        } else {
            None
        }
    }
}

fn display_width(grapheme: &str) -> u8 {
    match UnicodeWidthStr::width(grapheme) {
        0 => 0,
        1 => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    #[test]
    fn empty_buffer_is_spaces() {
        let buffer = Buffer::empty(3, 2);
        assert_eq!(buffer.area(), Rect::new(0, 0, 3, 2));
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), " ");
        assert!(buffer.get(3, 0).is_none());
    }

    #[test]
    fn set_string_writes_and_clips() {
        let mut buffer = Buffer::empty(5, 1);
        buffer.set_string(2, 0, "abcd", Style::new().fg(Color::Green));
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), "a");
        assert_eq!(buffer.get(4, 0).unwrap().symbol(), "c");
        assert_eq!(buffer.get(4, 0).unwrap().style().fg, Color::Green);
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), " ");
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let mut buffer = Buffer::empty(6, 1);
        buffer.set_string(0, 0, "日本", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "日");
        assert_eq!(buffer.get(0, 0).unwrap().width(), 2);
        assert!(buffer.get(1, 0).unwrap().is_continuation());
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), "本");
        assert!(buffer.get(3, 0).unwrap().is_continuation());
        assert_display_invariants(&buffer);
    }

    #[test]
    fn wide_character_is_not_split_at_the_edge() {
        let mut buffer = Buffer::empty(3, 1);
        buffer.set_string(2, 0, "日", Style::default());
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), " ");
    }

    #[test]
    fn combining_mark_stays_with_its_letter() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "e\u{301}", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "e\u{301}");
        assert_eq!(buffer.get(0, 0).unwrap().width(), 1);
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), " ");
    }

    #[test]
    fn overwriting_a_wide_lead_clears_the_continuation() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "日", Style::default());
        buffer.set_string(0, 0, "A", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "A");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), " ");
        assert!(!buffer.get(1, 0).unwrap().is_continuation());
    }

    #[test]
    fn overwriting_a_continuation_clears_the_lead() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "日", Style::default());
        buffer.set_string(1, 0, "A", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), " ");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "A");
    }

    #[test]
    fn reset_clears_written_text() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "Hi", Style::new().bold());
        buffer.reset();
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), " ");
        assert!(!buffer.get(0, 0).unwrap().style().bold);
    }

    #[test]
    fn overwriting_a_wide_lead_with_a_wide_character_keeps_invariants() {
        let mut buffer = Buffer::empty(6, 1);
        buffer.set_string(0, 0, "日本", Style::default());
        buffer.set_string(0, 0, "漢", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "漢");
        assert!(buffer.get(1, 0).unwrap().is_continuation());
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), "本");
        assert_wide_invariants(&buffer);
    }

    #[test]
    fn overwriting_a_continuation_with_a_wide_character_clears_the_old_lead() {
        let mut buffer = Buffer::empty(6, 1);
        buffer.set_string(0, 0, "日本", Style::default());
        buffer.set_string(1, 0, "漢", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), " ");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "漢");
        assert!(buffer.get(2, 0).unwrap().is_continuation());
        assert_eq!(buffer.get(3, 0).unwrap().symbol(), " ");
        assert_wide_invariants(&buffer);
    }

    #[test]
    fn wide_character_is_not_split_at_a_clip_edge() {
        let mut buffer = Buffer::empty(6, 1);
        buffer.set_string_until(0, 0, 3, "A日", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "A");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "日");
        assert!(buffer.get(2, 0).unwrap().is_continuation());
        assert_eq!(buffer.get(3, 0).unwrap().symbol(), " ");

        buffer.reset();
        buffer.set_string_until(0, 0, 2, "A日", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "A");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), " ");
        assert_wide_invariants(&buffer);
    }

    #[test]
    fn combining_mark_after_a_wide_character_stays_with_the_lead() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "日\u{301}", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "日\u{301}");
        assert_eq!(buffer.get(0, 0).unwrap().width(), 2);
        assert!(buffer.get(1, 0).unwrap().is_continuation());
        assert_wide_invariants(&buffer);
    }

    #[test]
    fn mixed_overwrites_keep_wide_invariants() {
        let mut buffer = Buffer::empty(8, 1);
        buffer.set_string(0, 0, "A日本B", Style::default());
        buffer.set_string(2, 0, "C", Style::default());
        buffer.set_string(1, 0, "語", Style::default());
        buffer.set_string(4, 0, "字", Style::default());
        assert_display_invariants(&buffer);
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "A");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "語");
        assert!(buffer.get(2, 0).unwrap().is_continuation());
        assert_eq!(buffer.get(4, 0).unwrap().symbol(), "字");
        assert!(buffer.get(5, 0).unwrap().is_continuation());
    }

    #[test]
    fn zero_width_grapheme_does_not_cross_the_start_of_a_draw() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "AB", Style::default());
        buffer.set_string_until(2, 0, 4, "\u{301}C", Style::default());
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "B");
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), "C");
        assert_display_invariants(&buffer);
    }

    #[test]
    fn zero_width_grapheme_does_not_write_past_the_buffer_edge() {
        let mut buffer = Buffer::empty(3, 1);
        buffer.set_string(0, 0, "XY", Style::default());
        buffer.set_string(3, 0, "\u{301}", Style::default());
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), " ");
        assert_display_invariants(&buffer);
    }

    #[test]
    fn zero_width_grapheme_in_an_empty_clip_leaves_the_buffer_alone() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "AB", Style::default());
        buffer.set_string_until(2, 0, 2, "\u{301}", Style::default());
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "B");
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), " ");
        assert_display_invariants(&buffer);
    }

    #[test]
    fn zero_width_grapheme_still_joins_a_character_written_inside_the_bounds() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string_until(1, 0, 3, "e\u{200B}", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), " ");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "e\u{200B}");
        assert_eq!(buffer.get(1, 0).unwrap().width(), 1);
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), " ");
        assert_display_invariants(&buffer);
    }

    #[test]
    fn trailing_zero_width_grapheme_joins_the_last_written_cell() {
        let mut buffer = Buffer::empty(3, 1);
        buffer.set_string_until(0, 0, 2, "A\u{200B}", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "A\u{200B}");
        assert_eq!(buffer.get(0, 0).unwrap().width(), 1);
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), " ");
        assert_display_invariants(&buffer);
    }

    #[test]
    fn zero_width_grapheme_after_a_wide_character_keeps_display_width() {
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "日\u{200B}", Style::default());
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "日\u{200B}");
        assert_eq!(buffer.get(0, 0).unwrap().width(), 2);
        assert!(buffer.get(1, 0).unwrap().is_continuation());
        assert_eq!(buffer.get(1, 0).unwrap().width(), 0);
        assert_display_invariants(&buffer);
    }

    fn assert_wide_invariants(buffer: &Buffer) {
        for y in 0..buffer.height() {
            for x in 0..buffer.width() {
                let cell = buffer.get(x, y).unwrap();
                if cell.width() == 2 {
                    assert!(x + 1 < buffer.width(), "wide lead at the last column");
                    assert!(
                        buffer.get(x + 1, y).unwrap().is_continuation(),
                        "wide lead without a continuation"
                    );
                }
                if cell.is_continuation() {
                    assert!(x > 0, "continuation in column 0");
                    assert_eq!(
                        buffer.get(x - 1, y).unwrap().width(),
                        2,
                        "continuation without a wide lead"
                    );
                }
            }
        }
    }

    fn assert_display_invariants(buffer: &Buffer) {
        assert_wide_invariants(buffer);
        for y in 0..buffer.height() {
            let mut columns = 0u16;
            let mut x = 0u16;
            while x < buffer.width() {
                let cell = buffer.get(x, y).unwrap();
                if cell.is_continuation() {
                    x = x.saturating_add(1);
                    continue;
                }
                columns = columns.saturating_add(u16::from(cell.width()));
                x = x.saturating_add(u16::from(cell.width().max(1)));
            }
            assert_eq!(
                columns,
                buffer.width(),
                "row {y} display width drifted from the buffer width"
            );
        }
    }
}
