use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::backend::Run;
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
        for (grapheme, width) in graphemes(text) {
            if width == 0 {
                // Attach only to a cell this call has already written, and only
                // while that cell still sits inside the drawing bounds.
                if col > x && col <= limit {
                    self.append_zero_width(col, y, grapheme);
                }
                continue;
            }
            if col.saturating_add(width) > limit {
                break;
            }
            if !self.put_grapheme(col, y, grapheme, width as u8, style) {
                break;
            }
            col = col.saturating_add(width);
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

    /// The cells that differ from `shown`, as horizontal runs.
    ///
    /// Both buffers must be the same size. A run never starts or ends inside a
    /// wide character of either buffer, so drawing it cannot leave half of an
    /// old character behind or print half of a new one.
    pub(crate) fn runs_since<'a>(&'a self, shown: &Buffer) -> Vec<Run<'a>> {
        debug_assert_eq!(self.area, shown.area);
        let mut runs = Vec::new();
        let width = usize::from(self.width());
        if width == 0 {
            return runs;
        }
        let rows = self
            .cells
            .chunks_exact(width)
            .zip(shown.cells.chunks_exact(width));
        for (y, (new, old)) in (0..self.height()).zip(rows) {
            let splits_wide = |x: usize| new[x].is_continuation() || old[x].is_continuation();
            let mut x = 0;
            while x < width {
                if new[x] == old[x] {
                    x += 1;
                    continue;
                }
                let mut start = x;
                while start > 0 && splits_wide(start) {
                    start -= 1;
                }
                let mut end = x + 1;
                while end < width && (new[end] != old[end] || splits_wide(end)) {
                    end += 1;
                }
                runs.push(Run {
                    x: start as u16,
                    y,
                    cells: &new[start..end],
                });
                x = end;
            }
        }
        runs
    }

    /// Copy a run into this buffer. Anything outside the buffer is ignored.
    pub(crate) fn apply(&mut self, run: &Run<'_>) {
        for (x, cell) in (run.x..self.width()).zip(run.cells) {
            if let Some(target) = self.get_mut(x, run.y) {
                target.clone_from(cell);
            }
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

/// Split `text` into the characters a [`Buffer`] draws, each with the number of
/// columns it takes: 0, 1 or 2.
///
/// Drawing uses this same function, so measuring with it always agrees with
/// what appears. A tab comes back as one space. Other control characters,
/// including line breaks, are left out, and so are the 12 invisible characters
/// that change the direction of the text around them. Any other zero-width
/// character joins the one drawn before it, and is dropped at the start of a
/// draw.
pub fn graphemes(text: &str) -> impl Iterator<Item = (&str, u16)> {
    text.graphemes(true).filter_map(|grapheme| {
        if grapheme == "\t" {
            Some((" ", 1))
        } else if grapheme
            .chars()
            .any(|c| c.is_control() || is_direction_control(c))
        {
            None
        } else {
            Some((grapheme, u16::from(display_width(grapheme))))
        }
    })
}

/// Whether `c` has Unicode's `Bidi_Control` property. A terminal that reorders
/// text could let one of these show a name or path in a false order.
///
/// Unicode never puts one in a cluster with other characters, so leaving out
/// its cluster loses nothing else.
fn is_direction_control(c: char) -> bool {
    matches!(
        c,
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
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

    fn runs(old: &str, new: &str) -> Vec<(u16, usize)> {
        let mut shown = Buffer::empty(8, 1);
        shown.set_string(0, 0, old, Style::default());
        let mut next = Buffer::empty(8, 1);
        next.set_string(0, 0, new, Style::default());
        let runs = next.runs_since(&shown);
        for run in &runs {
            shown.apply(run);
        }
        assert_eq!(shown, next);
        runs.iter().map(|run| (run.x, run.cells.len())).collect()
    }

    #[test]
    fn graphemes_measure_what_a_draw_covers() {
        for text in [
            "",
            "plain",
            "a\tb",
            "a\r\nb\u{7}c",
            "日本語 text",
            "e\u{301}e",
            "👩‍👩‍👧 family",
            "🇬🇧 flag",
            "a\u{200b}b",
        ] {
            let measured: u16 = graphemes(text).map(|(_, width)| width).sum();
            let mut buffer = Buffer::empty(40, 1);
            buffer.set_string(0, 0, text, Style::new().bold());
            let drawn = (0..40)
                .filter(|&x| buffer.get(x, 0).unwrap().style().bold)
                .count();
            assert_eq!(usize::from(measured), drawn, "{text:?}");
        }
    }

    #[test]
    fn graphemes_keep_clusters_whole_and_replace_controls() {
        let found: Vec<_> = graphemes("e\u{301}\t日\u{7}\n").collect();
        assert_eq!(found, [("e\u{301}", 1), (" ", 1), ("日", 2)]);
    }

    /// Every character Unicode gives the `Bidi_Control` property.
    const DIRECTION_CONTROLS: [char; 12] = [
        '\u{61c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
        '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ];

    /// Draw `text`, check that it covers the columns `graphemes` measured, and
    /// return the text left in those cells.
    fn draw_and_measure(text: &str) -> (String, u16) {
        let measured = graphemes(text).map(|(_, width)| width).sum();
        let mut buffer = Buffer::empty(40, 1);
        buffer.set_string(0, 0, text, Style::new().bold());
        let drawn: Vec<_> = (0..40)
            .map(|x| buffer.get(x, 0).unwrap())
            .filter(|cell| cell.style().bold)
            .collect();
        assert_eq!(drawn.len(), usize::from(measured), "{text:?}");
        assert_display_invariants(&buffer);
        (drawn.iter().map(|cell| cell.symbol()).collect(), measured)
    }

    #[test]
    fn direction_controls_are_left_out_wherever_they_appear() {
        for c in DIRECTION_CONTROLS {
            for (text, expected, width) in [
                (format!("{c}"), "", 0),
                (format!("{c}{c}"), "", 0),
                (format!("{c}ab"), "ab", 2),
                (format!("ab{c}"), "ab", 2),
                (format!("a{c}b"), "ab", 2),
                (format!("a{c}{c}b"), "ab", 2),
                (format!("日{c}本"), "日本", 4),
                (format!("e{c}\u{301}x"), "e\u{301}x", 2),
                (format!("e\u{301}{c}x"), "e\u{301}x", 2),
                (format!("א{c}ب"), "אب", 2),
                (format!("👩‍👩‍👧{c}!"), "👩‍👩‍👧!", 3),
                // Splitting a joined emoji leaves its parts measured apart.
                (format!("👩{c}\u{200d}👧"), "👩\u{200d}👧", 4),
            ] {
                assert_eq!(
                    draw_and_measure(&text),
                    (expected.to_string(), width),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn text_without_direction_controls_is_drawn_unchanged() {
        for text in [
            "مرحبا بالعالم",
            "مُحَمَّد",
            "שלום עולם",
            "שָׁלוֹם",
            "abc שלום 123",
            "می\u{200c}خواهم",
            "क्\u{200d}ष",
            "e\u{301} n\u{303}",
            "👩‍👩‍👧 👍🏽 🇬🇧",
            "❤\u{fe0f} 1\u{fe0f}\u{20e3}",
            // The nearest neighbours of the characters left out.
            "a\u{61b}\u{61d}",
            "a\u{200b}\u{200c}\u{200d}\u{2010}",
            "a\u{202f}",
            "a\u{2060}\u{2064}\u{206a}",
        ] {
            assert_eq!(draw_and_measure(text).0, text);
        }
    }

    #[test]
    fn equal_buffers_have_no_runs() {
        assert_eq!(runs("A日e\u{301}", "A日e\u{301}"), []);
        assert!(
            Buffer::empty(0, 3)
                .runs_since(&Buffer::empty(0, 3))
                .is_empty()
        );
    }

    #[test]
    fn runs_cover_only_the_changed_cells() {
        assert_eq!(runs("abcdefgh", "abXdeYZh"), [(2, 1), (5, 2)]);
    }

    #[test]
    fn runs_do_not_cross_rows() {
        let shown = Buffer::empty(2, 2);
        let mut next = shown.clone();
        next.set_string(1, 0, "a", Style::default());
        next.set_string(0, 1, "b", Style::default());
        let runs = next.runs_since(&shown);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].x, runs[0].y), (1, 0));
        assert_eq!((runs[1].x, runs[1].y), (0, 1));
    }

    #[test]
    fn runs_keep_wide_characters_whole() {
        assert_eq!(runs("日", "語"), [(0, 2)]);
        assert_eq!(runs("日", "ab"), [(0, 2)]);
        assert_eq!(runs("ab", "日"), [(0, 2)]);
        assert_eq!(runs("日", ""), [(0, 2)]);
        // Shifted by one column, so old and new pairs overlap.
        assert_eq!(runs("日本x", "a日本"), [(0, 5)]);
        assert_eq!(runs("a日本", "日本x"), [(0, 5)]);
    }

    #[test]
    fn a_change_beside_a_wide_character_leaves_it_alone() {
        assert_eq!(runs("a日b", "x日y"), [(0, 1), (3, 1)]);
    }

    #[test]
    fn a_combining_mark_alone_is_a_change() {
        assert_eq!(runs("ae", "ae\u{301}"), [(1, 1)]);
        assert_eq!(runs("日", "日\u{301}"), [(0, 2)]);
    }

    #[test]
    fn a_style_change_alone_is_a_change() {
        let mut shown = Buffer::empty(4, 1);
        shown.set_string(0, 0, "a日b", Style::default());
        let mut next = shown.clone();
        next.set_string(1, 0, "日", Style::new().bold());
        let runs = next.runs_since(&shown);
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].x, runs[0].cells.len()), (1, 2));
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
