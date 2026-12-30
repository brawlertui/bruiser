use crate::style::Style;

/// One cell in the terminal grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    symbol: String,
    style: Style,
    /// Display width in columns: `1` ordinary, `2` wide lead cell, `0` continuation.
    width: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank()
    }
}

impl Cell {
    pub fn blank() -> Self {
        Self {
            symbol: " ".to_string(),
            style: Style::default(),
            width: 1,
        }
    }

    pub fn continuation(style: Style) -> Self {
        Self {
            symbol: String::new(),
            style,
            width: 0,
        }
    }

    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    pub fn style(&self) -> Style {
        self.style
    }

    pub fn width(&self) -> u8 {
        self.width
    }

    pub fn is_continuation(&self) -> bool {
        self.width == 0
    }

    pub fn set_style(&mut self, style: Style) {
        self.style = style;
    }

    pub(crate) fn set_symbol(&mut self, symbol: impl Into<String>, width: u8, style: Style) {
        self.symbol = symbol.into();
        self.width = width;
        self.style = style;
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::blank();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    #[test]
    fn blank_cell_is_a_space() {
        let cell = Cell::blank();
        assert_eq!(cell.symbol(), " ");
        assert_eq!(cell.width(), 1);
        assert!(!cell.is_continuation());
    }

    #[test]
    fn continuation_has_no_symbol() {
        let cell = Cell::continuation(Style::new().fg(Color::Red));
        assert_eq!(cell.symbol(), "");
        assert!(cell.is_continuation());
        assert_eq!(cell.style().fg, Color::Red);
    }
}
